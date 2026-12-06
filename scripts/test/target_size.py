#!/usr/bin/env python3
"""Target-size/resize contract and real media acceptance with isolated Worker state."""
import argparse, json, os, signal, sqlite3, tempfile, time, subprocess, sys
from pathlib import Path
from v6_integration import Worker, ffmpeg, frame_timestamps, wait

def main():
 p=argparse.ArgumentParser()
 for key in ('engine','library','cli','sample'):p.add_argument('--'+key,required=True)
 p.add_argument('--report');a=p.parse_args()
 engine,library,cli,sample=[str(Path(getattr(a,k)).resolve()) for k in ('engine','library','cli','sample')]
 checks=[];measurements=[]
 def passed(name):checks.append(name);print('PASS '+name,flush=True)
 with tempfile.TemporaryDirectory(prefix='framelean-size-') as tmp:
  root=Path(tmp);normal=root/'中文 空格.mp4';silent=root/'silent.mkv';portrait=root/'portrait.mp4'
  ffmpeg('-i',sample,'-t','3','-vf','scale=1600:1200,setsar=1','-c:v','libx264','-c:a','copy',normal)
  ffmpeg('-i',normal,'-c','copy','-an',silent)
  ffmpeg('-i',normal,'-t','1','-vf','scale=600:1200,setsar=1','-c:v','libx264','-an',portrait)
  w=Worker(root/'worker',engine,library,cli)
  try:
   w.start()
   for source in (normal,silent):
    for fmt in ('mp4','mkv'):
     started=time.monotonic()
     task=w.cli('compress',source,'--target-size','400000B','--max-height','720','--format',fmt,'--output',w.out,'--wait')['tasks'][0]
     output=Path(task['outputs'][0]['final_path']);plan=task['task']['plan_json'];before,after=frame_timestamps(source),frame_timestamps(output)
     assert output.stat().st_size<=400000 and len(before)==len(after)
     assert max(abs(x-y) for x,y in zip(before,after))<.002
     assert plan['parameters']['video']['width']==960 and plan['parameters']['video']['height']==720
     assert task['latest_attempt']['validation_json']['passed']
     display=[c for c in task['latest_attempt']['validation_json']['checks'] if c['rule']=='display_size'][0]
     assert display['expected']==display['actual']
     assert plan['parameters']['video']['rate_control']=='two_pass' and 'crf' not in plan['parameters']['video']
     wait(lambda:not Path(task['latest_attempt']['workspace_path']).exists())
     measurements.append({'container':fmt,'audio':source==normal,'bytes':output.stat().st_size,'seconds':round(time.monotonic()-started,3)})
   passed('two-pass H264 AAC/silent MP4/MKV outputs satisfy byte limits and preserve frames/PTS')
   for height in (480,720,1080):
    task=w.cli('compress',portrait,'--preset','balanced','--max-height',height,'--output',w.out,'--wait')['tasks'][0]
    video=task['task']['plan_json']['parameters']['video'];assert video['height']==height and video['width']==height//2
   passed('portrait CRF scaling at 480/720/1080 preserves aspect ratio')
   vfr=root/'vfr.mp4';offset=root/'offset.mp4'
   ffmpeg('-i',sample,'-t','4','-vf',"select='if(lt(t,2),1,not(mod(n,2)))'",'-fps_mode','vfr','-c:v','libx264','-an',vfr)
   ffmpeg('-i',sample,'-itsoffset','0.3','-i',sample,'-t','4','-map','0:v:0','-map','1:a:0','-c','copy',offset)
   for source in (vfr,offset):
    task=w.cli('compress',source,'--target-size','400000B','--output',w.out,'--wait')['tasks'][0]
    before,after=frame_timestamps(source),frame_timestamps(task['outputs'][0]['final_path'])
    assert len(before)==len(after) and max(abs(x-y) for x,y in zip(before,after))<.002
   passed('target-size mode preserves VFR and nonzero audio/video offset')

   basic=w.analyze([sample])[0]
   task=w.cli('compress','--analysis-id',basic['id'],'--target-size','1MB','--max-height','1080','--output',w.out,'--wait')['tasks'][0]
   assert task['task']['analysis_id']!=basic['id']
   assert task['task']['plan_json']['parameters']['video']['height']==180
   passed('basic analysis gets immutable budget analysis; small source is never enlarged')
   count=len(w.call('tasks')['items'])
   for args in [('--target-size','1B'),('--target-size','1MB','--preset','quality'),('--max-height','481'),('--target-size','0MB')]:
    failure=w.cli('compress',sample,*args,'--output',w.out,expected=2)
    if args==('--target-size','1B'):assert '目标大小过小' in failure['error']['message']
   assert len(w.call('tasks')['items'])==count
   passed('insufficient audio/container budget, conflicting flags, invalid height and zero rejected before enqueue')
   heavy=root/'metadata.mkv';ffmpeg('-i',silent,'-c','copy','-metadata','title='+'a'*100000,heavy)
   task=w.cli('compress',heavy,'--target-size','220000B','--max-height','480','--format','mkv','--output',w.out,'--wait')['tasks'][0]
   report=[c['actual'] for c in task['latest_attempt']['validation_json']['checks'] if c['rule']=='encoding_report'][0]
   assert Path(task['outputs'][0]['final_path']).stat().st_size<=220000
   measurements.append({'metadata_correction_passes':report['passes']})
   assert report['passes']==3,report
   passed('large preserved metadata triggers one bounded correction and still satisfies limit')
   impossible=root/'impossible.mkv';ffmpeg('-i',silent,'-c','copy','-metadata','title='+'a'*150000,impossible)
   task=w.cli('compress',impossible,'--target-size','100000B','--format','mkv','--output',w.out,'--wait',expected=4)
   assert not list(w.out.glob('impossible-compressed*'))
   passed('unreachable metadata overhead fails without formal publication')
   # Stop during pass1/pass2 using a larger real sample, then verify cleanup and retry history.
   long=root/'long.mp4';ffmpeg('-stream_loop','10','-i',normal,'-c','copy',long)
   for phase in ('pass1','pass2','size_correction'):
    accepted=w.cli('compress',heavy if phase=='size_correction' else long,'--target-size','220000B' if phase=='size_correction' else '1MB','--max-height','480' if phase=='size_correction' else '1080','--format','mkv' if phase=='size_correction' else 'mp4','--output',w.out)
    tid=accepted['task_ids'][0];eid=accepted['attempt_ids'][0]
    def at_phase():
     active=w.call('snapshot')['active'];return active if active and active.get('event',{}).get('phase')==phase else None
    active=wait(at_phase)
    if phase=='pass1':w.cli('cancel','--attempt-id',eid)
    else:os.kill(active['host_pid'],signal.SIGTERM if os.name=='nt' else signal.SIGKILL)
    task=w.terminal(tid);assert task['latest_attempt']['status'] in ('failed','canceled')
    path=Path(task['latest_attempt']['workspace_path']);wait(lambda:not path.exists())
    assert not task['outputs']
   passed('cancel pass1 and crash Host in pass2/correction clean statistics and keep Worker usable')
   accepted=w.cli('compress',long,'--target-size','1MB','--output',w.out)
   tid=accepted['task_ids'][0];eid=accepted['attempt_ids'][0]
   wait(lambda:(w.call('snapshot').get('active') or {}).get('event',{}).get('phase')=='pass1')
   w.kill();w.start()
   task=w.task(tid);assert task['latest_attempt']['status']=='interrupted'
   wait(lambda:not Path(task['latest_attempt']['workspace_path']).exists())
   w.call('queue/resume',{})
   passed('Worker abort in two-pass execution restarts interrupted and cleans statistics')
   hevc=root/'hevc.mkv';ffmpeg('-i',normal,'-t','1','-c:v','libx265','-x265-params','pools=1:frame-threads=1','-c:a','copy',hevc)
   task=w.cli('compress',hevc,'--target-size','20MB','--max-height','480','--output',w.out,'--wait')['tasks'][0]
   assert Path(task['outputs'][0]['final_path']).stat().st_size<=20_000_000
   passed('HEVC target mode with generous budget still generates valid H264 output')
   w.stop();w.start(pause='publish_verify');w.call('queue/resume',{})
   accepted=w.cli('compress',sample,'--target-size','1MB','--output',w.out)
   tid=accepted['task_ids'][0]
   wait(lambda:(w.runtime/'publish_verify.ready').exists())
   task=w.task(tid);temporary=Path(task['latest_attempt']['temp_path'])
   with temporary.open('ab') as f:f.write(b'\0'*1_000_001)
   (w.runtime/'publish_verify.go').write_text('resume')
   task=w.terminal(tid)
   assert task['latest_attempt']['status']=='failed' and not task['outputs']
   assert task['latest_attempt']['error_json']['stage']=='publishing'
   passed('temporary size change after validation cannot publish an oversized result')
   w.stop();w.start();w.call('queue/resume',{})

   if os.name=='posix':
    scan=root/'scan.mkv';ffmpeg('-stream_loop','300','-i',normal,'-c','copy',scan)
    probe=r'''
import ctypes,json,sys,time
lib=ctypes.CDLL(sys.argv[1]);lib.fll_start.argtypes=[ctypes.c_char_p];lib.fll_start.restype=ctypes.c_void_p
lib.fll_poll.argtypes=[ctypes.c_void_p];lib.fll_poll.restype=ctypes.c_void_p
lib.fll_free.argtypes=[ctypes.c_void_p];lib.fll_cancel.argtypes=[ctypes.c_void_p];lib.fll_release.argtypes=[ctypes.c_void_p]
h=lib.fll_start(json.dumps({'schema_version':5,'operation_id':'scan-cancel','operation':{'kind':'analyze','input':sys.argv[2],'profile':'size_budget'}}).encode())
seen=False;deadline=time.monotonic()+20
try:
 while time.monotonic()<deadline:
  p=lib.fll_poll(h);event=json.loads(ctypes.string_at(p));lib.fll_free(p)
  if event['state']=='scanning' and not seen:lib.fll_cancel(h);seen=True
  if event['state'] in ('succeeded','failed','canceled'):
   assert seen and event['state']=='canceled',event
   break
  time.sleep(.001)
 else:raise AssertionError('scan cancel timeout')
finally:lib.fll_release(h)
'''
    subprocess.run([sys.executable,'-c',probe,library,str(scan)],check=True,capture_output=True,text=True)
    passed('isolated FLL ABI cancellation interrupts a full packet scan')

  finally:w.stop()
 report={'suite':'target-size','passed':len(checks),'checks':checks,'measurements':measurements}
 if a.report:Path(a.report).write_text(json.dumps(report,indent=2)+'\n')
 print(json.dumps(report,indent=2))
if __name__=='__main__':main()
