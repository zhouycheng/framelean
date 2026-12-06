"""macOS H.264 execution control acceptance with the real CLI, Worker and AVPlayer."""
import argparse
import subprocess
import tempfile
import time
from pathlib import Path

from v6_integration import Worker, frame_timestamps, wait


def playback(path):
    subprocess.run(['ffmpeg', '-nostdin', '-v', 'error', '-xerror', '-i', path,
                    '-map', '0:v', '-map', '0:a', '-f', 'null', '-'], check=True)
    subprocess.run(['swift', '-', str(path)], input='''
import AVFoundation
import Foundation
let player = AVPlayer(url: URL(fileURLWithPath: CommandLine.arguments[1]))
let video = AVPlayerItemVideoOutput(pixelBufferAttributes: nil)
player.currentItem!.add(video)
player.isMuted = true
player.play()
let deadline = Date().addingTimeInterval(12)
var samples = [Double]()
while Date() < deadline && (samples.last ?? 0) < 2 {
    RunLoop.current.run(until: Date().addingTimeInterval(0.12))
    let time = player.currentTime()
    if video.hasNewPixelBuffer(forItemTime: time),
       video.copyPixelBuffer(forItemTime: time, itemTimeForDisplay: nil) != nil {
        samples.append(time.seconds)
    }
}
print("AVPlayer:", samples.count, "frames sampled through", samples.last ?? 0, "seconds")
exit(samples.count >= 5 && (samples.last ?? 0) >= 2 ? 0 : 1)
''', text=True, check=True, timeout=60)


def main():
    parser = argparse.ArgumentParser()
    for key in ('cli', 'engine', 'library', 'sample'):
        parser.add_argument('--' + key, type=Path, required=True)
    args = parser.parse_args()
    source = args.sample.resolve()
    with tempfile.TemporaryDirectory(prefix='framelean-execution-pause-') as tmp:
        worker = Worker(Path(tmp)/'worker', str(args.engine.resolve()),
                        str(args.library.resolve()), str(args.cli.resolve()))
        def submit(*flags):
            r = worker.cli('compress', source, '--output', worker.out, '--next', *flags)
            return r['task_ids'][0], r['attempt_ids'][0]

        def position(eid, phase, after):
            active = worker.call('snapshot')['active'] or {}
            e = active.get('event', {})
            if (active.get('id') == eid and e.get('phase') == phase and
                    (e.get('processed_time_us') or 0) > after):
                return active

        def pause(task, eid, phase):
            active = wait(lambda: position(eid, phase, 8_000_000))
            response = worker.cli('pause', task)
            assert response['state'] == 'paused' and response['attempt_id'] == eid
            detail = worker.cli('task', task)
            assert detail['execution_paused']
            current = detail['latest_attempt']
            partial = Path(current['temp_path'])
            workspace = Path(current['workspace_path'])
            def files():
                return [(p.name,p.stat().st_size) for p in [partial,*sorted(workspace.iterdir())]]
            before = files()
            for _ in range(8):
                time.sleep(.3)
                snap = worker.call('snapshot')['active']
                assert snap['event']['state']=='paused' and snap['host_pid']==active['host_pid']
                assert snap['event']['processed_time_us']==response['processed_time_us']
                assert files()==before
            print('Paused for >=2.4s at', response['processed_time_us'], 'us;', before,flush=True)
            return response['processed_time_us'], active['host_pid'], partial, workspace

        try:
            worker.start()
            t,e = submit('--target-size','5MB')
            stamp, pid, _, _ = pause(t,e,'pass2')
            assert worker.cli('resume',t)['attempt_id']==e
            advanced = wait(lambda: position(e,'pass2',stamp))
            assert advanced['host_pid']==pid
            result = worker.terminal(t)
            assert result['attempt_count']==1 and result['latest_attempt']['status']=='succeeded'
            path = Path(result['outputs'][0]['final_path'])
            assert path.stat().st_size <= 5_000_000
            frames = frame_timestamps(path)
            assert frames == frame_timestamps(source)
            print('Continued at', advanced['event']['processed_time_us'], 'us;',len(frames),
                  'video frames;', path.stat().st_size,'bytes',flush=True)
            playback(path)
            worker.cli('queue','pause')
            successor,_ = submit()
            canceled,e = submit('--target-size','5MB')
            worker.cli('pause',successor,expected=2)
            worker.cli('queue','resume')
            _, _, partial, workspace = pause(canceled,e,'pass2')
            assert worker.task(successor)['latest_attempt']['status']=='queued'
            worker.cli('cancel','--attempt-id',e)
            result = worker.terminal(canceled)
            assert result['latest_attempt']['status']=='canceled' and not result['outputs']
            wait(lambda: worker.task(canceled)['latest_attempt']['cleanup_state']=='done')
            assert not partial.exists() and not workspace.exists()
            assert worker.terminal(successor)['latest_attempt']['status']=='succeeded'
            print('PASS canceled while paused, removed partial output and workspace, next task succeeded',flush=True)
            crf,e = submit('--preset','balanced')
            stamp,pid,_,_=pause(crf,e,None)
            worker.cli('resume',crf)
            assert wait(lambda: position(e,None,stamp))['host_pid']==pid
            assert worker.terminal(crf)['latest_attempt']['status']=='succeeded'
            print('PASS single-pass CRF pause and resume')
        finally:
            worker.stop()


if __name__ == '__main__':
    main()
