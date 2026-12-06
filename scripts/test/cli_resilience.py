"""Run disk and pause faults only on an isolated Worker and a synthetic clip."""
import argparse
import hashlib
from pathlib import Path
import tempfile
import time

from orientation import audio_packets
from v6_integration import Worker, ffmpeg, frame_timestamps, wait


def recovered(w, tid, attempt, sample):
    args = ('--request-id', 'retry-' + tid, 'retry', tid)
    receipt = w.cli(*args)
    assert receipt['task_ids'] == [tid] and receipt['attempt_ids'] != [attempt]
    assert w.cli(*args) == receipt
    w.cli('queue', 'resume')
    task, = w.cli('watch', tid)['tasks']
    assert task['phase'] == 'succeeded' and task['attempt_count'] == 2
    assert task['current_error'] is None
    artifact, = task['outputs']
    assert artifact['attempt_id'] == receipt['attempt_ids'][0]
    path = Path(artifact['final_path'])
    assert path.stat().st_size == artifact['size_bytes'] <= 800000
    assert hashlib.sha256(path.read_bytes()).hexdigest() == artifact['sha256']
    ffmpeg('-xerror', '-err_detect', 'explode', '-threads', '2', '-i', path, '-f', 'null', '-')
    assert frame_timestamps(path) == frame_timestamps(sample)
    assert audio_packets(path) == audio_packets(sample)
    assert w.cli(*args) == receipt
    assert w.cli('task', tid)['attempt_count'] == 2
    wait(lambda: all(a['cleanup_state'] == 'done' for a in w.task(tid)['attempts']))


def run(w, sample, fault):
    w.start(fault=fault)
    submit = ('--request-id', 'submit', 'compress', sample, '--async', '--target-size',
              '800000B', '--encoder', 'software', '--output', w.out)
    receipt = w.cli(*submit)
    tid, = receipt['task_ids']
    attempt, = receipt['attempt_ids']
    if fault:
        failed, = w.cli('watch', tid, expected=4)['tasks']
        assert failed['phase'] == 'failed'
        error = failed['current_error']
        assert error['code'] == 'disk_space' and error['retryable'] is True
        assert error['stage'] == ('preflight' if fault == 'workspace_full' else 'storage')
        w.stop()
    else:
        def running(previous_phase=None, previous_stamp=None):
            active = w.call('snapshot')['active'] or {}
            e = active.get('event', {})
            phase = e.get('phase')
            stamp = e.get('processed_time_us')
            if (active.get('id') == attempt and e.get('state') == 'running'
                    and phase in ('pass1', 'pass2', 'size_correction') and stamp is not None
                    and (phase != previous_phase or previous_stamp is None or stamp > previous_stamp)):
                return active['host_pid']
        host = wait(running)
        for n in range(2):
            pause = w.cli('pause', tid)
            assert pause['state'] == 'paused' and pause['attempt_id'] == attempt
            stamp = pause['processed_time_us']
            time.sleep(.5)
            active = w.call('snapshot')['active']
            assert active['host_pid'] == host and active['event']['state'] == 'paused'
            # A pass can pause before processing its first frame.
            assert active['event'].get('processed_time_us') == stamp
            if n == 0:
                assert w.cli('resume', tid)['attempt_id'] == attempt
                assert wait(lambda: running(active['event']['phase'], stamp)) == host
        w.kill()
    w.start()
    assert w.cli(*submit) == receipt
    task = w.cli('task', tid)
    assert task['phase'] == ('failed' if fault else 'interrupted')
    assert not task['outputs'] and task['current_error']['retryable']
    if not fault:
        assert task['current_error']['code'] == 'interrupted' and not task['execution_paused']
    wait(lambda: w.task(tid)['latest_attempt']['cleanup_state'] == 'done')
    assert not list(w.out.iterdir()) and not list((w.data/'work').glob('*'))
    recovered(w, tid, attempt, sample)
    assert len(list(w.out.iterdir())) == 1 and not list((w.data/'work').glob('*'))
    print('PASS', fault or 'pause-resume and paused Worker interruption',
          'cleanup, idempotent retry, full decode, exact PTS and AAC', flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser()
    parser.add_argument('--cli', type=Path, required=True)
    cli = parser.parse_args().cli.resolve()
    with tempfile.TemporaryDirectory(prefix='cli-resilience-') as directory:
        root = Path(directory).resolve()
        clip = root/'fixture.mp4'
        ffmpeg('-f', 'lavfi', '-i', 'testsrc2=size=960x540:rate=30:duration=6',
               '-f', 'lavfi', '-i', 'anoisesrc=seed=37:sample_rate=48000:duration=6',
               '-c:v', 'libx264', '-threads', '2', '-preset', 'veryfast', '-c:a', 'aac', clip)
        for fault in ('workspace_full', 'output_full', None):
            w = Worker(root/(fault or 'pause'), str(cli.with_name('framelean-engine')),
                       str(cli.with_name('libframelean_fll.dylib')), str(cli))
            try:
                run(w, clip, fault)
            finally:
                try:
                    w.stop()
                finally:
                    w.kill()
            assert not (w.runtime/'endpoint.json').exists()
