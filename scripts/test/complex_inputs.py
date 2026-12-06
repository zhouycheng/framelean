"""Verify short real VFR derivatives, complex track guards and mixed CLI queue isolation."""
import argparse
import json
from pathlib import Path
import shutil

from hdr import PRIVATE_SEI

from orientation import probe, verify
from v6_integration import Worker, ffmpeg, frame_timestamps

INPUTS = Path(__file__).resolve().parents[2] / 'outputs/macos-cli-real-media-20261201/inputs'
RECORDING = INPUTS / '04-mac-vfr.mov'


def fixtures(root):
    plain = root / 'recording.mp4'
    ffmpeg('-threads', '1', '-i', RECORDING, '-f', 'lavfi', '-i',
           'anoisesrc=seed=18:duration=2.5:sample_rate=48000', '-t', '2.5',
           '-map', '0:v', '-map', '1:a', '-map_metadata', '-1', '-vf', 'scale=320:240,setsar=1',
           '-fps_mode', 'passthrough', '-enc_time_base:v', '1:600', '-video_track_timescale', '600',
           '-threads', '1', '-c:v', 'libx264', '-c:a', 'aac', plain)
    pts = frame_timestamps(plain)
    assert len(pts) > 15 and len({round(b-a, 4) for a, b in zip(pts, pts[1:])}) > 4
    # The first complete GOP retains the recording's original video packets and Apple SEI.
    native = root / 'native.mp4'
    ffmpeg('-i', RECORDING, '-map', '0:v', '-frames:v', '57', '-c', 'copy', '-map_metadata', '-1', native)
    assert pts == frame_timestamps(native)[:len(pts)]
    subtitle = root / 'caption.srt'
    subtitle.write_text('1\n00:00:00,000 --> 00:00:01,000\nTest\n')

    def mux(name, *args, rotation=0):
        ffmpeg('-display_rotation', rotation, '-i', plain, '-c', 'copy', *args, root / (name+'.mp4'))

    for name, delay_video, angle in [('audio-late', False, 90), ('video-late', True, 270)]:
        ffmpeg('-display_rotation', angle, '-i', plain, '-itsoffset', '0.3', '-display_rotation',
               angle, '-i', plain, '-map', '1:v' if delay_video else '0:v',
               '-map', '0:a' if delay_video else '1:a', '-c', 'copy', root / (name+'.mp4'))
    mux('multi-audio', '-map', '0', '-map', '0:a')
    mux('multi-video', '-map', '0', '-map', '0:v')
    mux('timecode', '-timecode', '00:00:00:00')
    mux('oblique', rotation=45)
    ffmpeg('-display_hflip', '-i', plain, '-c', 'copy', root / 'mirror.mp4')
    ffmpeg('-i', plain, '-i', subtitle, '-map', '0', '-map', '1', '-map', '1', '-c', 'copy',
           '-c:s', 'mov_text', root / 'caption.mp4')
    for kind, selector in [('video', 'v'), ('audio', 'a')]:
        damaged = root / f'late-{kind}.mp4'
        shutil.copyfile(plain, damaged)
        packets = probe(plain, '-select_streams', selector, '-show_packets',
                        '-show_entries', 'packet=pos,size')['packets']
        pkt = packets[3*len(packets)//4]
        with damaged.open('r+b') as file:
            file.seek(int(pkt['pos']))
            file.write(bytes(int(pkt['size'])))


def exercise(w):
    fixtures(w.root)
    tracks = {
        'multi-audio': ['#1 audio (aac)', '#2 audio (aac)'],
        'multi-video': ['#0 video (h264)', '#2 video (h264)'],
        'caption': ['#2 subtitle (mov_text)', '#3 subtitle (mov_text)'],
        'timecode': ['#2 data (tmcd)'],
    }
    damaged = {'late-video': '#0', 'late-audio': '#1'}
    refused = [*tracks, 'oblique', 'mirror']
    names = ['audio-late', *refused, *damaged, 'video-late', 'recording']
    paths = [w.root / (name + '.mp4') for name in names]
    run = w.cli('compress', '--async', *paths, '--metadata', 'strict', '--output', w.out,
                '--wait', expected=4)
    assert len(run['tasks']) == len(paths)
    rows = []
    for path, task in zip(paths, run['tasks']):
        name = path.stem
        assert Path(task['task']['input']) == path and not task['metadata_warnings']
        error = task['current_error']
        if name in refused:
            assert error['code'] == 'no_viable_plan' and not task['outputs'], name
            code = 'track_mapping_unavailable' if name in tracks else 'orientation_unavailable'
            assert code in {d['code'] for d in error['details']['diagnostics']}
            assert all(tag in error['message'] for tag in tracks.get(name, [])), error
        elif name in damaged:
            assert error['code'] == 'processing_failed' and error['stage'] == 'execute', error
            assert damaged[name] in error['message'] and not task['outputs']
        else:
            assert task['phase'] == 'succeeded', error
            output, = task['outputs']
            verify(path, output, (320, 240) if name == 'recording' else (240, 320))
            if name != 'recording':
                streams = probe(path, '-show_entries', 'stream=start_time')['streams']
                offset = float(streams[1]['start_time']) - float(streams[0]['start_time'])
                assert (offset if name == 'audio-late' else -offset) > .25
        rows.append({'name': name, 'status': task['phase'], 'error': error and error['code']})

    # Compatible mode must not bypass unknown tracks, unsupported transforms or damaged audio.
    options = w.call('options', {'analysis_ids': run['analysis_ids'][1:1+len(refused)],
                                 'intent': {'operation': 'compress', 'preservation': 'compatible'}})
    assert len(options['items']) == len(refused)
    assert all(not item['result']['available_choices'] for item in options['items'])
    audio = w.root / 'late-audio.mp4'
    for command in [('convert', '--format', 'mp4'), ('compress', '--target-size', '200000B')]:
        failure, = w.cli(*command, audio, '-o', w.out, '--wait', expected=4)['tasks']
        assert not failure['outputs'] and failure['current_error']['code'] == 'processing_failed'
        assert '#1' in failure['current_error']['message']

    native = w.root / 'native.mp4'
    task, = w.cli('compress', native, '--max-height', '480', '-o', w.out, '--wait')['tasks']
    assert [(v['track_index'], v['item']) for v in task['metadata_warnings']] == [(0, PRIVATE_SEI)]
    output = Path(task['outputs'][0]['final_path'])
    pts = frame_timestamps(native)
    assert len(pts) == 57 and pts == frame_timestamps(output)
    ffmpeg('-xerror', '-threads', '1', '-i', output, '-f', 'null', '-')
    # MOV's millisecond edit ends six media ticks before the last sample ends.
    rounded = w.root / 'rounded.mp4'
    ffmpeg('-i', INPUTS / '03-phone-hdr.mov', '-map', '0:v:0', '-t', '0.20', '-c', 'copy',
           '-strict', 'unofficial', '-movie_timescale', '1000', rounded)
    task, = w.cli('compress', rounded, '--max-height', '480', '-o', w.out, '--wait')['tasks']
    output = Path(task['outputs'][0]['final_path'])
    assert frame_timestamps(rounded) == frame_timestamps(output)
    for path in (rounded, output):
        video, = probe(path, '-select_streams', 'v:0', '-show_entries',
                       'stream=duration_ts,time_base,nb_frames')['streams']
        assert (video['duration_ts'], video['time_base'], video['nb_frames']) == (5434, '1/19200', '17')
    assert len(list(w.out.iterdir())) == 5
    report = {'strict_queue': rows, 'compatible_blocked': refused, 'native_vfr_frames': len(pts),
              'late_aac_blocked': ['compress', 'convert', 'target_size'], 'outputs': 5,
              'rounded_edit_ticks': video['duration_ts']}
    (w.root / 'checks.json').write_text(json.dumps(report, indent=2) + '\n')
    print('PASS VFR, offsets, rotation, multiple tracks, transforms, late corruption and queue isolation')


if __name__ == '__main__':
    p = argparse.ArgumentParser()
    p.add_argument('--cli', required=True, type=Path)
    p.add_argument('--root', required=True, type=Path)
    args = p.parse_args()
    cli, root = args.cli.resolve(), args.root.resolve()
    root.mkdir(parents=True)
    worker = Worker(root, str(cli.with_name('framelean-engine')),
                    str(cli.with_name('libframelean_fll.dylib')), str(cli))
    try:
        worker.start()
        exercise(worker)
    finally:
        worker.stop()
