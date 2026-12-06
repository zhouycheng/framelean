"""macOS real Host preemption, resume, failure and ordering acceptance."""
import argparse
import os
from pathlib import Path
import tempfile
import time

from v6_integration import Worker, ffmpeg, frame_timestamps, wait


def main():
    parser = argparse.ArgumentParser()
    for key in ('engine', 'cli', 'library', 'sample'):
        parser.add_argument('--' + key, type=Path, required=True)
    args = parser.parse_args()
    source = args.sample.resolve()
    with tempfile.TemporaryDirectory(prefix='framelean-preempt-') as tmp:
        root = Path(tmp)
        short = root / 'tail.mp4'
        ffmpeg('-i', source, '-t', '2', '-c', 'copy', short)
        w = Worker(root/'worker', str(args.engine.resolve()), str(args.library.resolve()), str(args.cli.resolve()))

        def active_after(eid, stamp):
            active = w.call('snapshot')['active'] or {}
            event = active.get('event', {})
            if (active.get('id') == eid and event.get('state')=='running' and
                    event.get('phase')=='pass2' and (event.get('processed_time_us') or 0)>stamp):
                return active

        def submit(flag):
            result = w.cli('compress', source, flag, '--target-size', '5MB', '--output', w.out)
            return result['task_ids'][0], result['attempt_ids'][0]

        def canceled(task):
            result = w.terminal(task)
            assert result['latest_attempt']['status'] == 'canceled' and not result['outputs']
            wait(lambda: w.task(task)['latest_attempt']['cleanup_state'] == 'done')
            for field in ('temp_path', 'workspace_path'):
                path = result['latest_attempt'][field]
                assert not path or not Path(path).exists()

        try:
            w.start()
            tail = w.analyze([short])[0]['id']
            for case, target in [('success','5MB'), ('failure','1B')]:
                w.case_output(case)
                w.cli('queue','pause')
                original=w.cli('compress',source,'--next','--target-size','5MB','--output',w.out)
                task,eid=original['task_ids'][0],original['attempt_ids'][0]
                b,c=[w.enqueue(tail)['task_ids'][0] for _ in range(2)]
                w.cli('queue','resume')
                before=wait(lambda:active_after(eid,8_000_000))
                urgent=w.cli('compress',source,'--preempt','--target-size',target,'--output',w.out)
                tid=urgent['task_ids'][0]
                held=wait(lambda:w.call('snapshot')['suspended'])
                stamp=held['event']['processed_time_us']
                assert held['id']==eid and held['host_pid']==before['host_pid'] and held['event']['state']=='paused'
                assert w.cli('task',task)['execution_preempted']
                assert [i['task_id'] for i in w.cli('queue','list')['items']]==[b,c]
                if case=='success':
                    wait(lambda:active_after(urgent['attempt_ids'][0],1_000_000))
                    attempt = w.task(task)['latest_attempt']
                    partial, workspace = Path(attempt['temp_path']), Path(attempt['workspace_path'])
                    def sizes():
                        return [(p.name, p.stat().st_size) for p in [partial, *sorted(workspace.iterdir())]]
                    frozen = sizes()
                    for _ in range(4):
                        snap=w.call('snapshot')
                        assert snap['suspended']['event']['processed_time_us']==stamp
                        assert snap['active']['id']==urgent['attempt_ids'][0]
                        assert sizes() == frozen
                        time.sleep(.1)
                outcome=w.terminal(tid)
                assert outcome['latest_attempt']['status']==('succeeded' if case=='success' else 'failed')
                if case=='failure':
                    assert '目标大小过小' in outcome['latest_attempt']['error_json']['message']
                    assert not outcome['outputs']
                continued=wait(lambda:active_after(eid,stamp))
                assert continued['host_pid']==before['host_pid']
                assert [i['task_id'] for i in w.cli('queue','list')['items']]==[b,c]
                result=w.terminal(task)
                assert result['attempt_count']==1 and result['latest_attempt']['id']==eid
                assert result['latest_attempt']['status']=='succeeded'
                video=Path(result['outputs'][0]['final_path'])
                assert frame_timestamps(video)==frame_timestamps(source) and video.stat().st_size<=5_000_000
                ffmpeg('-xerror', '-i', video, '-map', '0:v:0', '-map', '0:a:0?', '-f', 'null', '-')
                for n, tail_task in enumerate([b,c]):
                    r=w.terminal(tail_task)
                    assert r['latest_attempt']['status']=='succeeded'
                    suffix='' if n==0 else '-1'
                    assert Path(r['outputs'][0]['final_path']).name==f'tail-compressed{suffix}.mp4'
                print(f'PASS {case}: same Host and attempt, paused at {stamp} us, resumed at {continued["event"]["processed_time_us"]} us, output {video.stat().st_size} bytes, B then C',flush=True)
            w.case_output('controls')
            task, eid = submit('--next')
            wait(lambda: active_after(eid, 3_000_000))
            paused = w.cli('pause', task)
            urgent, uid = submit('--preempt')
            wait(lambda: active_after(uid, 1_000_000))
            assert w.call('snapshot')['suspended']['id'] == eid
            w.cli('cancel', '--attempt-id', uid)
            canceled(urgent)
            def original_paused():
                snap = w.call('snapshot')
                active = snap['active'] or {}
                return (not snap['suspended'] and active.get('id') == eid and
                        active['event']['state'] == 'paused' and
                        active['event']['processed_time_us'] == paused['processed_time_us'])
            wait(original_paused)
            time.sleep(.4)
            assert original_paused()
            urgent, uid = submit('--preempt')
            wait(lambda: active_after(uid, 1_000_000))
            w.cli('cancel', '--attempt-id', eid)
            canceled(task)
            assert w.terminal(urgent)['latest_attempt']['status'] == 'succeeded'
            print('PASS manual pause preserved after urgent cancellation; suspended original canceled independently', flush=True)

            task, eid = submit('--next')
            wait(lambda: active_after(eid, 1_000_000))
            urgent, uid = submit('--preempt')
            wait(lambda: active_after(uid, 1_000_000))
            assert w.call('snapshot')['suspended']['id'] == eid
            w.stop()
            w.start()
            canceled(task)
            canceled(urgent)
            print('PASS graceful shutdown cleaned both encoding contexts', flush=True)

            w.case_output('worker-crash')
            w.cli('queue', 'resume')
            original_task, original_attempt = submit('--next')
            wait(lambda: active_after(original_attempt, 1_000_000))
            queued_task = w.enqueue(tail)['task_ids'][0]
            urgent_task, urgent_attempt = submit('--preempt')
            wait(lambda: active_after(urgent_attempt, 1_000_000))
            snapshot = w.call('snapshot')
            assert snapshot['suspended']['id'] == original_attempt
            assert snapshot['active']['id'] == urgent_attempt
            host_pids = [snapshot[slot]['host_pid'] for slot in ('suspended', 'active')]
            assert len(set(host_pids)) == 2

            def host_exited(pid):
                try:
                    os.kill(pid, 0)
                except ProcessLookupError:
                    return True
                return False

            w.kill()
            wait(lambda: all(host_exited(pid) for pid in host_pids), seconds=10)
            w.start()
            assert w.call('snapshot')['paused']
            assert [row['task_id'] for row in w.cli('queue', 'list')['items']] == [queued_task]
            for task_id in (original_task, urgent_task):
                detail = w.task(task_id)
                attempt = detail['latest_attempt']
                assert attempt['status'] == 'interrupted' and not detail['outputs']
                wait(lambda: w.task(task_id)['latest_attempt']['cleanup_state'] == 'done')
                assert not Path(attempt['temp_path']).exists()
                assert not Path(attempt['workspace_path']).exists()
                w.cli('retry', task_id)
            assert not any(w.out.iterdir())

            w.cli('queue', 'resume')
            assert w.terminal(queued_task)['latest_attempt']['status'] == 'succeeded'
            for task_id in (original_task, urgent_task):
                detail = w.terminal(task_id)
                assert detail['attempt_count'] == 2 and detail['latest_attempt']['status'] == 'succeeded'
                assert len(detail['outputs']) == 1
                path = Path(detail['outputs'][0]['final_path'])
                assert path.stat().st_size <= 5_000_000
                assert frame_timestamps(path) == frame_timestamps(source)
                ffmpeg('-xerror', '-i', path, '-map', '0:v:0', '-map', '0:a:0?', '-f', 'null', '-')
            print('PASS abrupt Worker loss stopped both Hosts, cleaned both attempts, preserved the queue and allowed both retries', flush=True)
        finally:
            w.stop()


if __name__=='__main__':
    main()
