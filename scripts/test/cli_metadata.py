"""Check warning lifetime, reviewed plans and recovery through the macOS CLI."""
import argparse
import json
from pathlib import Path
import sqlite3
import subprocess
import tempfile

from hdr import PQ, PQ_ITEMS, PRIVATE_SEI, check_warnings, fixture, strict_refusal
from v6_integration import Worker, ffmpeg, frame_timestamps, wait


def verify(w, path):
    def run(*args, expected=0, machine=True):
        command = [w.cli_path, *(['--json'] if machine else []), *map(str, args)]
        result = subprocess.run(command, env=w.env, capture_output=True, text=True, timeout=60)
        assert result.returncode == expected, (command, result.stdout, result.stderr)
        if machine:
            assert len(result.stdout.splitlines()) == 1
            return json.loads(result.stdout), result.stderr
        return result.stdout, result.stderr

    w.start(pause='validating')
    analysis = w.cli('analyze', path, '--wait')['analysis_ids'][0]
    options = w.cli('options', analysis)['items'][0]
    warnings = options['result']['metadata_warnings']
    assert {v['item'] for v in warnings} == PQ_ITEMS
    assert all(v['track_index'] == 0 and v['code'] == 'metadata_loss' for v in warnings)
    plan = w.cli('plan', analysis)['items'][0]['result']['plans'][0]
    assert plan['metadata_warnings'] == warnings and plan['intent']['preservation'] == 'compatible'
    strict = w.cli('options', analysis, '--metadata', 'strict')['items'][0]['result']
    assert not strict['available_choices']
    assert any(d['code'] == 'metadata_loss_required' for d in strict['diagnostics'])
    w.cli('queue', 'pause')
    args = ('--request-id', 'pq', 'compress', '--async', path, '-o', w.out)
    pending, stderr = run(*args)
    tid, = pending['task_ids']
    assert pending['metadata_pending'] and tid in stderr and path.name in stderr
    assert w.cli(*args, '--metadata', 'compatible') == pending
    assert w.cli(*args, '--metadata', 'strict', expected=2)['error']['code'] == 'request_conflict'
    assert w.cli('task', tid)['metadata_pending']
    # Capture the persisted plan at the first temp-file registration, before FLL execution.
    with sqlite3.connect(w.data/'framelean-v2.sqlite3') as db:
        db.executescript("""
            CREATE TABLE observed(warnings TEXT);
            CREATE TRIGGER before_encoding BEFORE UPDATE OF temp_identity_json ON execution_attempt
            BEGIN INSERT INTO observed SELECT json_extract(plan_json,'$.metadata_warnings')
              FROM processing_task WHERE id=NEW.task_id; END;
        """)
    w.cli('queue', 'resume')
    wait(lambda: (w.runtime/'validating.ready').exists())
    with sqlite3.connect(w.data/'framelean-v2.sqlite3') as db:
        assert json.loads(db.execute('SELECT warnings FROM observed').fetchone()[0]) == warnings
        db.executescript('DROP TRIGGER before_encoding; DROP TABLE observed;')
    w.kill()
    w.start()
    interrupted = w.cli('task', tid)
    assert interrupted['phase'] == 'interrupted' and not interrupted['outputs']
    assert interrupted['metadata_warnings'] == warnings
    retry = w.cli('--request-id', 'again', 'retry', tid)
    assert retry['metadata'][0]['metadata_warnings'] == warnings
    assert not retry['metadata_pending'] and retry['task_ids'] == [tid]
    w.cli('queue', 'resume')
    watched, stderr = run('watch', tid)
    result, = watched['tasks']
    assert not result['metadata_pending'] and result['metadata_warnings'] == warnings
    assert result['encoding_report']['metadata_warnings'] == warnings
    assert all(v['message'] in stderr for v in warnings)
    assert w.cli('tasks')['items'][0]['metadata_warnings'] == warnings
    assert len(result['outputs']) == 1 and result['outputs'][0]['attempt_id'] == retry['attempt_ids'][0]
    blocked = w.cli('compress', '--async', path, '--metadata', 'strict', '-o', w.out, '--wait', expected=4)
    failure, = blocked['tasks']
    assert not failure['outputs'] and not failure['metadata_pending']
    assert 'metadata_loss_required' in {d['code'] for d in failure['current_error']['details']['diagnostics']}
    assert len(list(w.out.iterdir())) == 1
    stdout, stderr = run('compress', path, '-o', w.out, '--wait', machine=False)
    assert '成品' in stdout and path.name in stderr and all(v['message'] in stderr for v in warnings)
    print('PASS preview, pending, persisted loss details before encoding, interruption, retry, '
          'watch, history, human messages, strict refusal and zero extra outputs')


def verify_hardware_input(w):
    source = w.root/'clean.mp4'
    ffmpeg('-f', 'lavfi', '-i', 'testsrc2=size=640x360:rate=24:duration=1',
           '-c:v', 'libx264', '-threads', '2', source)
    task, = w.cli('compress', source, '--encoder', 'videotoolbox', '--metadata', 'strict',
                  '-o', w.out, '--wait')['tasks']
    assert task['encoding_report']['hardware_accelerated'] and not task['metadata_warnings']
    generated = Path(task['outputs'][0]['final_path'])
    # Reopening a published file must use ordinary source inspection.
    expected = {(0, PRIVATE_SEI)}
    strict_refusal(w, generated, expected)
    result, = w.cli('compress', generated, '--encoder', 'software', '-o', w.out, '--wait')['tasks']
    check_warnings(result, expected)
    output = Path(result['outputs'][0]['final_path'])
    ffmpeg('-xerror', '-i', output, '-f', 'null', '-')
    assert frame_timestamps(source) == frame_timestamps(generated) == frame_timestamps(output)
    print('PASS VideoToolbox output reopens with source metadata checks in both policies')


if __name__ == '__main__':
    parser = argparse.ArgumentParser()
    parser.add_argument('--cli', type=Path, required=True)
    parser.add_argument('--videotoolbox', action='store_true')
    args = parser.parse_args()
    cli = args.cli.resolve()
    with tempfile.TemporaryDirectory(prefix='cli-metadata-') as tmp:
        root = Path(tmp).resolve()
        worker = Worker(root/'w', str(cli.with_name('framelean-engine')),
                        str(cli.with_name('libframelean_fll.dylib')), str(cli))
        try:
            verify(worker, fixture(root, PQ))
            if args.videotoolbox:
                verify_hardware_input(worker)
        finally:
            try:
                worker.stop()
            finally:
                worker.kill()
