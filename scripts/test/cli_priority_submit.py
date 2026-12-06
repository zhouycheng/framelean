"""Verify analysis-to-publication scheduling on an isolated real Worker."""
import argparse
from pathlib import Path
import sqlite3
import tempfile

from v6_integration import Worker, ffmpeg


def main():
    parser = argparse.ArgumentParser()
    for key in ('cli', 'engine', 'library', 'sample'):
        parser.add_argument('--' + key, type=Path, required=True)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix='framelean-priority-') as tmp:
        root = Path(tmp)
        sample = args.sample.resolve()
        short = root / '短片.mp4'
        ffmpeg('-i', sample, '-t', '2', '-c', 'copy', short)
        broken = root / 'broken.mp4'
        broken.write_bytes(b'invalid mp4')
        w = Worker(root / 'worker', str(args.engine.resolve()), str(args.library.resolve()), str(args.cli.resolve()))

        def submit(path, *flags, expected=0):
            return w.cli('compress', path, '--output', w.out, *flags, expected=expected)

        try:
            w.start()
            source = w.analyze([sample])[0]['id']
            w.cli('queue', 'pause')
            a = w.enqueue(source)
            ordinary = w.call('analyze', {'inputs':[str(sample)]})['analysis_ids'][0]
            b, c = w.enqueue(source), w.enqueue(source)
            # Capture short-lived transitions (including a failed probe) between polling intervals.
            dbpath = w.data/'framelean-v2.sqlite3'
            with sqlite3.connect(dbpath) as db:
                db.executescript("""
                    CREATE TABLE test_dispatch(kind TEXT,id TEXT,status TEXT);
                    CREATE TRIGGER test_analysis AFTER UPDATE OF status ON analysis
                    BEGIN INSERT INTO test_dispatch VALUES('analysis',NEW.id,NEW.status); END;
                    CREATE TRIGGER test_attempt AFTER UPDATE OF status ON execution_attempt
                    BEGIN INSERT INTO test_dispatch VALUES('attempt',NEW.id,NEW.status); END;
                """)
            w.cli('queue','resume')
            active = w.active(a['attempt_ids'][0])
            urgent = submit(sample,'--next','--target-size','5MB')
            invalid = submit(broken,'--before',b['task_ids'][0])
            inserted = submit(short,'--before',b['task_ids'][0])
            budget = submit(sample,'--before',c['task_ids'][0],'--target-size','1B')
            current = w.call('snapshot')['active']
            assert current['id']==a['attempt_ids'][0] and active['host_pid']==current['host_pid']
            for req in (urgent, invalid, inserted, budget):
                assert w.call('analyses/'+req['analysis_ids'][0])['status']=='queued'
            err=submit(sample,'--before',a['task_ids'][0],expected=2)
            assert err['error']['code']=='task_not_queued'
            w.terminal(c['task_ids'][0])
            with sqlite3.connect(dbpath) as db:
                events = db.execute('SELECT kind,id,status FROM test_dispatch ORDER BY rowid').fetchall()
                db.executescript('DROP TRIGGER test_analysis; DROP TRIGGER test_attempt; DROP TABLE test_dispatch;')
            def event(req, state, kind='attempt'):
                return events.index((kind,req[kind+'_ids'][0],state))
            assert event(a,'running') < event(a,'succeeded') < event(urgent,'running')
            assert event(a,'succeeded') < event(urgent,'running','analysis') < event(urgent,'succeeded','analysis') < event(urgent,'succeeded')
            assert event(urgent,'succeeded') < events.index(('analysis',ordinary,'running')) < event(invalid,'running','analysis')
            assert event(invalid,'failed','analysis') < event(invalid,'failed') < event(inserted,'running','analysis') < event(inserted,'succeeded') < event(b,'running')
            assert event(b,'succeeded') < event(budget,'running','analysis') < event(budget,'failed') < event(c,'running')
            assert event(c,'succeeded') > event(c,'running')
            assert '目标大小过小' in w.task(budget['task_ids'][0])['latest_attempt']['error_json']['message']
            result=w.task(urgent['task_ids'][0])
            path=Path(result['outputs'][0]['final_path'])
            assert path.stat().st_size<=5_000_000
            print('PASS active Host PID and attempt unchanged; actual order A, --next, ordinary analysis, bad input, second insertion, B, impossible budget, C. Output bytes:',path.stat().st_size,flush=True)
            w.cli('queue','pause')
            queued=submit(sample,'--next')
            replay = w.cli('--request-id','same-urgent','compress',sample,'--next','--output',w.out)
            assert replay==w.cli('--request-id','same-urgent','compress',sample,'--next','--output',w.out)
            w.cli('cancel','--analysis-id',replay['analysis_ids'][0])
            assert w.task(replay['task_ids'][0])['latest_attempt']['status']=='canceled'
            retried=w.cli('retry',replay['task_ids'][0])
            assert w.call('analyses/'+retried['analysis_ids'][0])['status']=='queued'
            w.kill();w.start()
            assert w.task(queued['task_ids'][0])['latest_attempt']['status']=='queued'
            w.cli('queue','resume')
            assert w.terminal(queued['task_ids'][0])['latest_attempt']['status']=='succeeded'
            assert w.terminal(replay['task_ids'][0])['latest_attempt']['status']=='succeeded'
            print('PASS pending urgent submission survives Worker restart')
        finally:
            w.stop()


if __name__=='__main__':
    main()
