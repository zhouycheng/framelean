"""Exercise the desktop CLI contract on a private Worker and a silent video."""
import argparse
import json
from pathlib import Path
import subprocess
import tempfile

from v6_integration import Worker, ffmpeg, wait


def verify(w, sample, broken):
    cli = w.cli
    cli('queue', 'pause')
    args = ('--request-id', 'mixed', 'compress', '--async', broken, sample, '--output', w.out,
            '--target-size', '500000B')
    receipt = cli(*args)
    assert receipt == cli(*args)
    assert receipt == cli(*args, '--metadata', 'compatible')
    assert receipt['metadata_pending'] and all(v['metadata_pending'] for v in receipt['metadata'])
    assert cli(*args, '--metadata', 'strict', expected=2)['error']['code'] == 'request_conflict'
    assert cli(*args, '--max-height', '480', expected=2)['error']['code'] == 'request_conflict'
    for key in ('task_ids', 'attempt_ids', 'analysis_ids'):
        assert len(set(receipt[key])) == 2
    bad, good = receipt['task_ids']
    queued = cli('task', good)
    assert queued['phase'] == 'queued' and queued['progress'] is None
    assert cli('analysis', receipt['analysis_ids'][0])['status'] == 'queued'
    extra = cli('compress', '--async', sample, '--output', w.out)
    assert [t['task_id'] for t in cli('queue', 'list')['items']] == [bad, good, *extra['task_ids']]
    cli('cancel', '--attempt-id', *extra['attempt_ids'])
    canceled = cli('watch', *extra['task_ids'], expected=5)['tasks'][0]
    assert not canceled['metadata_pending'] and not canceled['metadata_warnings']
    assert canceled['phase'] == 'canceled' and not canceled['outputs']
    retry = cli('--request-id', 'retry', 'retry', *extra['task_ids'])
    assert retry == cli('--request-id', 'retry', 'retry', *extra['task_ids'])
    assert retry['task_ids'] == extra['task_ids'] and retry['attempt_ids'] != extra['attempt_ids']
    cli('worker', 'stop')
    w.proc.wait(timeout=20)
    w.stop()
    assert not (w.runtime/'endpoint.json').exists()
    w.start()
    assert cli('queue', 'status')['paused'] and cli(*args) == receipt
    cli('queue', 'resume')
    failed, success = cli('watch', bad, good, expected=4)['tasks']
    assert failed['current_error']['code'] == 'media_unreadable' and not failed['outputs']
    assert not success['metadata_pending'] and not success['metadata_warnings']
    assert success['task']['intent_json']['preservation']=='compatible'
    assert success['phase'] == 'succeeded' and success['encoding_report']
    assert success['latest_attempt']['id'] == receipt['attempt_ids'][1]
    output, = success['outputs']
    assert output['attempt_id'] == receipt['attempt_ids'][1]
    assert Path(output['final_path']).stat().st_size == output['size_bytes'] <= 500000
    retried, = cli('watch', *retry['task_ids'])['tasks']
    assert retried['attempt_count'] == 2 and retried['outputs'][0]['attempt_id'] == retry['attempt_ids'][0]
    assert retried['current_error'] is None
    page = cli('analyses', '--limit', 1)
    assert cli('analyses', '--cursor', page['next_cursor'])['items']
    aid = receipt['analysis_ids'][1]
    plan = cli('plan', aid)['items'][0]['result']
    item = dict(analysis_id=aid, intent=plan['intent'], selection=plan['selection'],
                expected_plan_set_digest=plan['plan_set_digest'])

    def execute(body, code):
        r = subprocess.run([w.cli_path, '--json', '--request-id', 'review', 'execute', '--stdin'],
                           env=w.env, input=json.dumps(body), text=True, capture_output=True, timeout=30)
        assert r.returncode == code, r.stdout
        return json.loads(r.stdout)

    assert execute([], 2)['error']['code'] == 'invalid_arguments'
    body = dict(items=[item], output_directory=str(w.out))
    wrong = {**body, 'items': [{**item, 'expected_plan_set_digest': 'stale'}]}
    assert execute(wrong, 2)['error']['details']['items'][0]['error']['code'] == 'plan_stale'
    accepted = execute(body, 0)
    assert execute(body, 0) == accepted
    cli('watch', *accepted['task_ids'])
    assert len(list(w.out.iterdir())) == 3
    live = cli('compress', '--async', sample, '--target-size', '500000B', '--output', w.out)
    tid, = live['task_ids']
    def encoding():
        task = w.task(tid)
        assert task['phase'] not in ('failed', 'succeeded', 'canceled'), task['latest_attempt']['status']
        if task['phase'] in ('pass1', 'pass2') and task['progress'] is not None:
            assert 0 <= task['progress'] <= 1
            return task
        assert task['latest_attempt']['status'] in ('queued', 'running'), task['phase']
    wait(encoding)
    w.kill()
    w.start()
    interrupted, = cli('watch', tid, expected=4)['tasks']
    assert interrupted['phase'] == 'interrupted' and not interrupted['outputs']
    wait(lambda: len(list(w.out.iterdir())) == 3 and not list((w.data/'work').glob('*')))
    cli('retry', tid)
    cli('queue', 'resume')
    resumed, = cli('watch', tid)['tasks']
    assert resumed['phase'] == 'succeeded' and len(resumed['outputs']) == 1
    assert resumed['outputs'][0]['attempt_id'] == resumed['latest_attempt']['id']
    print('PASS encoding progress, interrupted Worker, private scratch cleanup and retry', flush=True)
    print('PASS paused FIFO, exact replay/conflict, mixed results, cancel/retry, shutdown/reconnect, '
          'analysis pagination and reviewed plan submission', flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser()
    parser.add_argument('--cli', type=Path, required=True)
    cli = parser.parse_args().cli.resolve()
    with tempfile.TemporaryDirectory(prefix='cli-async-') as tmp:
        root = Path(tmp).resolve()
        sample, broken = root/'sample.mp4', root/'broken.mp4'
        ffmpeg('-f', 'lavfi', '-i', 'testsrc2=size=640x360:rate=24', '-t', '3',
               '-c:v', 'libx264', '-threads', '2', sample)
        broken.write_bytes(b'broken')
        worker = Worker(root/'w', str(cli.with_name('framelean-engine')),
                        str(cli.with_name('libframelean_fll.dylib')), str(cli))
        try:
            worker.start()
            verify(worker, sample, broken)
        finally:
            worker.stop()
