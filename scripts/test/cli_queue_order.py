"""Exercise queue editing with the real CLI, Worker and published media."""
import argparse
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
import tempfile

from v6_integration import Worker, ffmpeg, wait


def main():
    parser = argparse.ArgumentParser()
    for key in ('cli', 'engine', 'library', 'sample'):
        parser.add_argument('--' + key, required=True, type=Path)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix='framelean-order-') as tmp:
        root = Path(tmp).resolve()
        clip = root / 'order.mp4'
        ffmpeg('-i', args.sample, '-t', '2', '-c', 'copy', clip)
        w = Worker(root / 'worker', str(args.engine.resolve()), str(args.library.resolve()), str(args.cli.resolve()))

        def queue(*args, **kwargs):
            return w.cli('queue', *args, **kwargs)

        def read():
            result = queue('list')
            return [row['task_id'] for row in result['items']], result['queue_revision']

        def move(task, *position):
            return queue('move', task, *position)

        try:
            w.start()
            aid = w.analyze([clip])[0]['id']
            queue('pause')
            def enqueue():
                return w.enqueue(aid)['task_ids'][0]
            a = enqueue()
            analysis = w.call('analyze', {'inputs': [str(clip)]})['analysis_ids'][0]
            b, c, d = [enqueue() for _ in range(3)]
            removed=enqueue()
            previous=read()[1]
            w.cli('cancel','--attempt-id',w.task(removed)['latest_attempt']['id'])
            queue('top',a,'--revision',previous,expected=2)
            w.cli('retry',removed)
            assert read()[0]==[a,b,c,d,removed]
            w.cli('cancel','--attempt-id',w.task(removed)['latest_attempt']['id'])
            move(a,'--up')
            move(b,'--up')
            move(b,'--down')
            move(d,'--down')
            original, old = read()
            assert original == [a,b,c,d]
            move(d,'--before',b)
            assert read()[0] == [a,d,b,c]
            assert queue('reorder','--revision',old,d,c,b,a,expected=2)['error']['code']=='queue_changed'
            move(a,'--after',b)
            move(b,'--last')
            assert read()[0]==[d,a,c,b]
            move(c,'--first')
            move(b,'--at',2)
            order, rev = read()
            assert order == [c,b,d,a]
            for flag, value in [('--before', b), ('--after','missing'), ('--at',0), ('--at',5)]:
                queue('move', b, flag, value, expected=2)
            for invalid in [[a,b,c,c],[a,b,c],[a,b,c,'missing']]:
                queue('reorder','--revision',rev,*invalid,expected=2)
            assert read()==(order,rev)
            # Both clients edit the same snapshot. Exactly one may commit.
            from v6_integration import APIError
            def race(ids):
                try:
                    w.call('queue/reorder',{'revision':rev,'task_ids':ids})
                    return 'ok'
                except APIError as err:
                    return err.value['error']['code']
            with ThreadPoolExecutor(2) as pool:
                assert sorted(pool.map(race, [[a,b,c,d],[d,c,b,a]])) == ['ok','queue_changed']
            queue('top',d)
            _, rev = read()
            final_order = [b,a,d,c]
            replay = ['--request-id','reorder-replay','queue','reorder','--revision',rev,*final_order]
            response = w.cli(*replay)
            assert w.cli(*replay)==response
            before_restart=read()
            w.kill()
            w.start(pause='publish_verify')
            assert read()==before_restart and before_restart[0]==final_order
            assert queue('status')['paused']
            queue('resume')
            wait(lambda:(w.runtime/'publish_verify.ready').exists())
            # First execution is already publishing. An insertion cannot displace it.
            assert read()[0]==[a,d,c]
            assert w.call('analyses/'+analysis)['status']=='queued'
            queue('move',b,'--last',expected=2)
            extra=enqueue()
            move(extra,'--after',a)
            assert read()[0]==[a,extra,d,c]
            (w.runtime/'publish_verify.go').write_text('resume')
            for n, task in enumerate([b,a,extra,d,c]):
                result = w.terminal(task)
                assert result['latest_attempt']['status']=='succeeded', result['latest_attempt']
                suffix='' if n==0 else f'-{n}'
                assert Path(result['outputs'][0]['final_path']).name==f'order-compressed{suffix}.mp4'
            assert read()[0]==[] and w.call('analyses/'+analysis)['status']=='succeeded'
            print('PASS relative and absolute moves, atomic reorder, concurrent conflict, idempotent replay, restart and actual dispatch order')
        finally:
            (w.runtime/'publish_verify.go').touch()
            w.stop()


if __name__ == '__main__':
    main()
