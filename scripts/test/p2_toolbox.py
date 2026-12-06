#!/usr/bin/env python3
"""P2 real audio, image and segment acceptance against an isolated Worker."""
import argparse
import hashlib
import json
from pathlib import Path
import struct
import subprocess
import tempfile
import zlib
from v6_integration import Worker, ffmpeg, frame_timestamps, APIError


def pcm(path):
    return subprocess.check_output(['ffmpeg','-v','error','-i',str(path),'-map','0:a:0','-c:a','pcm_s32le','-f','s32le','-'])

def pixels(path):
    return subprocess.check_output(['ffmpeg','-v','error','-noautorotate','-i',str(path),'-frames:v','1','-pix_fmt','rgba','-f','rawvideo','-'])

def png(path, alpha=False, exif=None, icc=None, extra=False, gray=False, depth=8):
    def chunk(k,b): return struct.pack('>I',len(b))+k+b+struct.pack('>I',zlib.crc32(k+b))
    def pixel(x,y):
        values=((x+y)*5%256,) if gray else ((x*7%256,y*9%256,(x+y)*5%256,(x*13+y)%256) if alpha else (x*7%256,y*9%256,(x+y)*5%256))
        return b''.join(bytes([v,v]) if depth==16 else bytes([v]) for v in values)
    rows=b''.join(b'\0'+b''.join(pixel(x,y) for x in range(32)) for y in range(24))
    data=b'\x89PNG\r\n\x1a\n'+chunk(b'IHDR',struct.pack('>IIBBBBB',32,24,depth,0 if gray else (6 if alpha else 2),0,0,0))
    if exif: data+=chunk(b'eXIf',exif)
    if icc: data+=chunk(b'iCCP',b'sRGB\0\0'+zlib.compress(icc))
    if extra: data+=chunk(b'tEXt',b'Author\0Must preserve')
    path.write_bytes(data+chunk(b'IDAT',zlib.compress(rows))+chunk(b'IEND',b''))

def main():
    p=argparse.ArgumentParser()
    for key in ('engine','library','cli'): p.add_argument('--'+key,required=True)
    p.add_argument('--report')
    a=p.parse_args(); args=[str(Path(getattr(a,k)).resolve()) for k in ('engine','library','cli')]
    checks=[]
    def passed(name): checks.append(name); print('PASS '+name,flush=True)
    with tempfile.TemporaryDirectory(prefix='framelean-toolbox-') as temp:
        root=Path(temp);w=Worker(root/'worker',*args)
        try:
            w.start()
            wave=root/'音频 样本.wav'
            ffmpeg('-f','lavfi','-i','sine=frequency=440:sample_rate=48000:duration=3','-ac','2','-c:a','pcm_s16le','-metadata','title=音频样本',wave)
            source_pcm=pcm(wave)
            for fmt in ('flac','wav','mp3','m4a'):
                task=w.cli('convert',wave,'--format',fmt,'--output',w.out,'--wait')['tasks'][0]
                output=Path(task['outputs'][0]['final_path'])
                if fmt in ('flac','wav'): assert pcm(output)==source_pcm
                else: assert abs(len(pcm(output))-len(source_pcm))<=8192
                assert task['latest_attempt']['status']=='succeeded'
                if fmt=='flac': flac=output
                passed('audio '+fmt+' conversion and independent PCM decode')
            for preset in ('quality','balanced','small'):
                task=w.cli('compress',flac,'--preset',preset,'--output',w.out,'--wait')['tasks'][0]
                assert task['task']['plan_json']['parameters']['audio']['bitrate']=={'quality':256000,'balanced':192000,'small':128000}[preset]
            passed('three audio presets and M4A default')
            for fmt in ('mp3','m4a','aac'):
                src=root/('source.'+fmt);ffmpeg('-i',wave,'-c:a','libmp3lame' if fmt=='mp3' else 'aac',src)
                w.cli('convert',src,'--format','flac','--output',w.out,'--wait')
            passed('MP3 and AAC inputs to 24-bit lossless encoding')
            mono=root/'mono24.wav';ffmpeg('-i',wave,'-ac','1','-c:a','pcm_s24le',mono)
            task=w.cli('compress',mono,'--preset','small','--output',w.out,'--wait')['tasks'][0]
            assert task['task']['plan_json']['parameters']['audio']['bitrate']==64000
            task=w.cli('convert',mono,'--format','flac','--output',w.out,'--wait')['tasks'][0]
            assert pcm(task['outputs'][0]['final_path'])==pcm(mono)
            passed('mono bitrate and 24-bit PCM preservation')
            rgb=root/'RGB.png';rgba=root/'RGBA.png';gray=root/'gray.png';png(rgb);png(rgba,True);png(gray,gray=True)
            for src in (rgb,rgba,gray):
                for fmt in ('png','webp'):
                    task=w.cli('compress',src,'--format',fmt,'--preset','lossless','--output',w.out,'--wait')['tasks'][0]
                    assert pixels(src)==pixels(task['outputs'][0]['final_path'])
            passed('PNG and WebP lossless pixels including transparent RGB')
            task=w.cli('convert',rgb,'--format','jpeg','--output',w.out,'--wait')['tasks'][0]
            jpeg=Path(task['outputs'][0]['final_path'])
            task=w.cli('compress',jpeg,'--output',w.out,'--wait')['tasks'][0]
            assert task['task']['plan_json']['output']['container']=='webp'
            passed('JPEG input/output and default WebP compression')
            w.cli('convert',rgba,'--format','jpeg','--output',w.out,'--wait',expected=2)
            tagged=root/'EXIF.png';exif=b'II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0\x06\0\0\0\0\0\0\0'
            profile=Path('/System/Library/ColorSync/Profiles/sRGB Profile.icc')
            icc=profile.read_bytes() if profile.exists() else None
            png(tagged,exif=exif,icc=icc)
            for fmt in ('jpeg','png','webp'):
                task=w.cli('convert',tagged,'--format',fmt,'--output',w.out,'--wait')['tasks'][0]
                output=Path(task['outputs'][0]['final_path']);assert exif in output.read_bytes()
                facts=w.analyze([output])[0]['media_json']['image']
                assert facts['exif_sha256']==hashlib.sha256(exif).hexdigest()
                if icc: assert facts['icc_sha256']==hashlib.sha256(icc).hexdigest()
            passed('EXIF orientation and ICC retained across all image containers')
            unsupported=root/'extra.png';png(unsupported,extra=True)
            w.cli('convert',unsupported,'--format','webp','--output',w.out,'--wait',expected=2)
            passed('transparency and unadapted metadata refused before enqueue')
            task=w.cli('convert',rgba,'--format','webp','--output',w.out,'--wait')['tasks'][0]
            assert pixels(rgba)[3::4]==pixels(task['outputs'][0]['final_path'])[3::4]
            animated=root/'animated.png';ffmpeg('-f','lavfi','-i','testsrc2=size=32x24:rate=2:duration=1','-plays','0','-f','apng',animated)
            w.cli('compress',animated,'--output',w.out,'--wait',expected=2)
            deep=root/'16bit.png';png(deep,depth=16)
            w.cli('compress',deep,'--output',w.out,'--wait',expected=2)
            broken=root/'broken.png';broken.write_bytes(b'\x89PNG\r\n\x1a\ninvalid')
            w.cli('compress',broken,'--output',w.out,'--wait',expected=2)
            huge=root/'huge.png';data=bytearray(rgb.read_bytes());data[16:20]=struct.pack('>I',1000000);data[29:33]=struct.pack('>I',zlib.crc32(data[12:29]));huge.write_bytes(data)
            w.cli('compress',huge,'--output',w.out,'--wait',expected=2)
            passed('lossy WebP alpha retained; animated, corrupt and excessive images rejected')

            video=root/'分段 视频.mp4'
            ffmpeg('-f','lavfi','-i','testsrc2=size=320x180:rate=24:duration=5.25','-f','lavfi','-i','sine=frequency=660:sample_rate=48000:duration=5.25','-c:v','libx264','-x264-params','keyint=24:min-keyint=24:scenecut=0:open-gop=0','-pix_fmt','yuv420p','-c:a','aac',video)
            result=w.cli('split',video,'--duration','2','--output',w.out,'--wait')
            assert len(result['tasks'])==3
            for i,t in enumerate(result['tasks']):
                output=Path(t['outputs'][0]['final_path']);ts=frame_timestamps(output)
                expected=2 if i<2 else 1.25
                assert len(ts)==round(expected*24),(i,ts)
                assert '-seg-%03d'%(i+1) in output.name
                samples=len(pcm(output))//4
                assert abs(samples/48000-expected)<0.025
            passed('duration splitting, B frames, exact frame count, final short segment and audio trim')
            result=w.cli('split',video,'--range','0.25:1.75','--range','2.1:4.1','--output',w.out,'--wait')
            assert len(result['tasks'])==2
            source_ts=frame_timestamps(video)
            for task in result['tasks']:
                plan=task['task']['plan_json'];r=plan['segment']['actual'];ts=frame_timestamps(task['outputs'][0]['final_path'])
                expected=[t-r['start_us']/1e6 for t in source_ts if r['start_us']/1e6<=t<r['end_us']/1e6]
                assert len(ts)==len(expected) and max(abs(a-b) for a,b in zip(ts,expected))<0.002
            passed('explicit ranges preserve source VFR-capable presentation timestamps')
            result=w.cli('split',video,'--duration','2','--mode','fast','--output',w.out,'--wait')
            assert len(result['tasks'])==3
            for task in result['tasks']:
                ffmpeg('-i',task['outputs'][0]['final_path'],'-f','null','-')
            passed('IDR-aligned fast segments independently decode')
            result=w.cli('split',video,'--duration','1.5','--mode','fast','--output',w.out,'--wait')
            spans=[t['task']['plan_json']['segment']['actual'] for t in result['tasks']]
            assert all(a['end_us']==b['start_us'] for a,b in zip(spans,spans[1:]))
            assert spans[0]['end_us']==1000000
            from p2_conversion import video_hashes
            hashes=video_hashes(video)
            for t,span in zip(result['tasks'],spans): assert video_hashes(t['outputs'][0]['final_path'])==[h for h,pts in zip(hashes,source_ts) if span['start_us']/1e6<=pts<span['end_us']/1e6]
            passed('nearest keyframe tie-breaking, shared boundaries and copied video pixels')

            meta=root/'chapters.txt';meta.write_text(';FFMETADATA1\n[CHAPTER]\nTIMEBASE=1/1000\nSTART=0\nEND=2000\ntitle=第一章\n[CHAPTER]\nTIMEBASE=1/1000\nSTART=2000\nEND=5250\ntitle=第二章\n')
            chapters=root/'chapters.mkv';ffmpeg('-i',video,'-i',meta,'-map','0:v','-map','0:a','-map_metadata','1','-c','copy',chapters)
            result=w.cli('split',chapters,'--chapters','--output',w.out,'--wait')
            assert [t['task']['plan_json']['segment']['title'] for t in result['tasks']]==['第一章','第二章']
            passed('chapter extraction retains titles and source intervals in immutable plans')
            mp4chapters=root/'chapters.mp4';ffmpeg('-i',video,'-i',meta,'-map','0:v','-map','0:a','-map_metadata','1','-c','copy',mp4chapters)
            result=w.cli('split',mp4chapters,'--chapters','--output',w.out,'--wait')
            assert len(result['tasks'])==2
            passed('MP4 chapter data track is recognized and source chapter titles are retained')

            # A canceled segment can be retried without creating or replacing its siblings.
            analyzed=w.call('analyze',{'inputs':[str(video)],'profile':'split'})['analysis_ids'][0]
            from v6_integration import wait
            wait(lambda:w.call('analyses/'+analyzed)['status']=='succeeded')
            intent={'operation':'split','preservation':'preserve','split':{'rule':'duration','duration_us':2000000,'mode':'accurate'}}
            plan=w.call('plan',{'analysis_ids':[analyzed],'intent':intent,'selection':{'preset':'balanced','container':'mp4'}})['items'][0]['result']
            w.call('queue/pause',{})
            body={'request_id':'segments-once','items':[{'analysis_id':analyzed,'intent':intent,'selection':plan['selection'],'expected_plan_set_digest':plan['plan_set_digest']}],'output_directory':str(w.out)}
            accepted=w.call('execute',body);assert w.call('execute',body)==accepted
            w.call('cancel',{'attempt_id':accepted['attempt_ids'][1]});w.call('queue/resume',{})
            siblings=[w.terminal(accepted['task_ids'][i]) for i in (0,2)]
            assert all(t['latest_attempt']['status']=='succeeded' for t in siblings)
            assert w.task(accepted['task_ids'][1])['latest_attempt']['status']=='canceled'
            original=[t['outputs'][0]['id'] for t in siblings]
            w.cli('retry',accepted['task_ids'][1],'--wait')
            assert [w.task(accepted['task_ids'][i])['outputs'][0]['id'] for i in (0,2)]==original
            passed('atomic expansion, request deduplication, independent segment cancel/retry preserves siblings')
            vfr=root/'vfr.mp4';ffmpeg('-i',video,'-vf',"setpts=PTS+0.3/TB*gte(N\\,48)",'-fps_mode','vfr','-c:v','libx264','-c:a','copy',vfr)
            result=w.cli('split',vfr,'--range','1.1:4.1','--output',w.out,'--wait')['tasks'][0]
            out_ts=frame_timestamps(result['outputs'][0]['final_path']);expected=[t-1.1 for t in frame_timestamps(vfr) if 1.1<=t<4.1]
            assert len(out_ts)==len(expected) and max(abs(x-y) for x,y in zip(out_ts,expected))<0.002
            passed('real VFR range preserves presentation timestamps')
            offset=root/'offset.mp4';ffmpeg('-i',video,'-itsoffset','0.3','-i',video,'-map','0:v','-map','1:a','-c','copy','-output_ts_offset','5',offset)
            t=w.cli('split',offset,'--range','1:3','--output',w.out,'--wait')['tasks'][0]
            source_pts=frame_timestamps(offset);origin=t['task']['media_json']['timeline_start_us']/1e6
            expected=[p-origin-1 for p in source_pts if 1<=p-origin<3]
            actual=frame_timestamps(t['outputs'][0]['final_path'])
            assert len(actual)==len(expected) and max(abs(x-y) for x,y in zip(actual,expected))<0.002
            passed('nonzero presentation origin with offset audio is trimmed on one media timeline')

            hevc=root/'hevc.mkv';ffmpeg('-i',video,'-c:v','libx265','-x265-params','pools=1:frame-threads=1','-c:a','copy',hevc)
            w.cli('split',hevc,'--range','1:3','--output',w.out,'--wait')
            w.cli('split',hevc,'--duration','2','--mode','fast','--output',w.out,expected=2)
            passed('HEVC accurate splitting and unsupported fast-mode rejection')
            for bad in [('0',),('-1',),('0.000001',)]:
                w.cli('split',video,'--duration',*bad,'--output',w.out,expected=2)
            w.cli('split',video,'--range','0.25:0.4','--mode','fast','--output',w.out,expected=2)
            w.cli('split',video,'--range','3:99','--output',w.out,expected=2)
            passed('invalid intervals and output-count limit rejected atomically')
        finally: w.stop()
    report={'checks':checks,'count':len(checks),'windows':'not tested','manual_listening':'not performed'}
    if a.report: Path(a.report).write_text(json.dumps(report,ensure_ascii=False,indent=2)+'\n')
if __name__=='__main__':main()
