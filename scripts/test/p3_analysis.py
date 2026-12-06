#!/usr/bin/env python3
"""Headless macOS CLI acceptance for traditional and local Vision advice."""
import argparse
import hashlib
import json
from pathlib import Path
import tempfile

from hdr import PHONE_ITEMS
from v6_integration import Worker, ffmpeg, frame_timestamps

PROJECT = Path(__file__).resolve().parents[2]
INPUTS = PROJECT / 'outputs/macos-cli-real-media-20261201/inputs'


def annotated_video(root):
    # Four still shots at 12 fps. The exposure edit at 2s retains the waterfall
    # topic. At 4s the picture changes to a software demo, at 6s to a city view.
    sources = json.loads((PROJECT / 'docs/develop/macos-cli-real-media-results.json').read_text())
    stills = []
    for name in ('02-rotation.mp4', '05-xcode-narrated.mp4', '06-upright-portrait.mp4'):
        source = INPUTS / name
        assert hashlib.sha256(source.read_bytes()).hexdigest() == sources['fixture_sources'][name]['sha256']
        image = root / (source.stem + '.png')
        ffmpeg('-threads', 1, '-ss', 1, '-i', source, '-an', '-frames:v', 1,
               '-vf', 'scale=360:360,setsar=1', image)
        stills.append(image)
    clips = []
    for image in [stills[0], *stills]:
        clips.extend(['-loop', 1, '-framerate', 12, '-t', 2, '-i', image])
    target = root / 'topics.mp4'
    ffmpeg(*clips, '-filter_complex', '[1:v]eq=brightness=-0.18[dark];'
           '[0:v][dark][2:v][3:v]concat=n=4:v=1:a=0,format=yuv420p',
           '-threads', 1, '-c:v', 'libx264', target)
    return target


def parameter_checks(worker, root):
    # The gradient translates smoothly, while the checkerboard stays stationary.
    patterns = [
        ('flat', 'color=c=gray:s=320x180:r=12:d=2', 'small', 'low_detail_and_motion'),
        ('texture', "nullsrc=s=320x180:r=12:d=2,geq=lum='255*mod(floor(X/10)+floor(Y/10),2)':cb=128:cr=128",
         'quality', 'high_spatial_detail'),
        ('motion', "nullsrc=s=320x180:r=12:d=2,geq=lum='100+60*sin(X/35+N*0.5)':cb=128:cr=128",
         'quality', 'high_motion'),
    ]
    results = {}
    for name, pattern, preset, reason in patterns:
        path = root / (name + '.mp4')
        ffmpeg('-f', 'lavfi', '-i', pattern, '-threads', 1, '-c:v', 'libx264', path)
        item = worker.cli('analyze', path, '--advice', '--wait')['items'][0]
        advice = item['media_json']['advice']
        assert len(advice['shots']) == 1 and advice['frames'] == 24
        assert (advice['preset'], advice['rationale']) == (preset, reason), advice
        results[name] = advice
    return results


def spans(seconds):
    return [{'start_us': a * 1_000_000, 'end_us': b * 1_000_000}
            for a, b in zip(seconds, seconds[1:])]


def real_clip_checks(worker, root):
    # Each excerpt is continuous. The terminal clears while switching to a new prompt
    # in screen2, but the subject stays the same. Only the edited reel has cuts.
    excerpts = {
        'street': ('01-galaxy-s7.mp4', 2, 4),
        'water': ('02-rotation.mp4', 1, 6),
        'screen': ('04-mac-vfr.mov', 23, 12),
        'screen2': ('04-mac-vfr.mov', 40, 10),
        'code': ('05-xcode-narrated.mp4', 6, 4),
        'tower': ('06-upright-portrait.mp4', 3, 4),
    }
    clips = {}
    for name, (source, start, duration) in excerpts.items():
        clips[name] = root / (name + '.mp4')
        ffmpeg('-ss', start, '-threads', 1, '-i', INPUTS / source, '-t', duration,
               '-an', '-map', '0:v:0', '-vf', 'fps=12,scale=512:288,setsar=1,format=yuv420p',
               '-c:v', 'libx264', '-crf', 16, '-threads', 1, clips[name])
    clips['flash'] = root / 'flash.mp4'
    ffmpeg('-i', clips['street'], '-vf', "drawbox=color=white:t=fill:enable='eq(n,12)+eq(n,30)'",
           '-threads', 1, '-c:v', 'libx264', clips['flash'])
    clips['edits'] = root / 'edits.mp4'
    reel = []
    for name in ('street', 'code', 'water', 'tower'):
        reel.extend(['-t', 2, '-i', clips[name]])
    ffmpeg(*reel, '-filter_complex', 'concat=n=4:v=1:a=0', '-threads', 1,
           '-c:v', 'libx264', clips['edits'])

    # A seek inside a VFR hold can leave a leading gap before the first frame.
    counts = {name: len(frame_timestamps(path)) for name, path in clips.items()}
    observations = {}
    for mode, flags in [('traditional', []), ('vision', ['--ai'])]:
        response = worker.cli('analyze', *clips.values(), '--advice', *flags, '--wait')
        assert not worker.call('tasks')['items'] and not list(worker.out.iterdir())
        assert len(response['items']) == len(clips)
        for result in response['items']:
            name = Path(result['input']).stem
            advice = result['media_json']['advice']
            assert advice['frames'] == counts[name] > 0, (name, advice)
            expected = [{'start_us': 0, 'end_us': round(counts[name] * 1_000_000 / 12)}]
            if name == 'edits':
                expected = spans([0, 2, 4, 6, 8])
            assert advice['ranges'] == expected, (name, mode, advice)
            assert [s['start_us'] for s in advice['shots']] == [s['start_us'] for s in expected]
            if name in ('screen', 'screen2', 'code'):
                assert advice['preset'] == 'quality' and advice['rationale'] == 'edges_on_flat_background'
            else:
                assert advice['preset'] == 'balanced', (name, advice)
            if mode == 'vision':
                assert advice['model']['inferences'] > 0
                assert advice['shots'] == observations[name]['traditional']['shots']
                if name == 'edits':
                    assert [t['label'] for t in advice['topics']] == ['outdoor', 'document', 'land', 'outdoor']
            observations.setdefault(name, {})[mode] = advice
    assert abs(observations['flash']['traditional']['motion'] - observations['street']['traditional']['motion']) <= 2
    return observations


def metadata_checks(worker, video):
    # Synthetic sample-entry tags exercise track selection on the bounded fixture.
    # The original phone files cover the payloads in the full media regression.
    source = video.with_name('timecode.mp4')
    ffmpeg('-i', video, '-c', 'copy', '-timecode', '00:00:00:00', source)
    data = source.read_bytes()
    tag = data.rindex(b'stsd') + 16
    assert data[tag:tag + 4] == b'tmcd'
    results = {}
    # Isolate video-side losses using a short stream copy with the original DV configuration.
    phone = video.with_name('phone-av.mp4')
    ffmpeg('-i', INPUTS / '03-phone-hdr.mov', '-map', '0:v:0', '-map', '0:a:0',
           '-t', '0.18', '-c', 'copy', '-strict', 'unofficial', phone)
    for item in ('mett', 'mebx', 'tmcd', 'DOVI configuration record'):
        path = phone
        if item != 'DOVI configuration record':
            path = video.with_name(item + '.mp4')
            path.write_bytes(data[:tag] + item.encode() + data[tag + 4:])
        command = ['--request-id', 'p3-' + path.stem, 'analyze', path, '--advice']
        if item == 'mebx' or path == phone:
            command.append('--ai')
        preview = worker.cli(*command, '--wait')
        media = preview['items'][0]['media_json']
        assert media['advice']['ranges']
        if '--ai' in command:
            assert media['advice']['model']['inferences'] > 0
        assert 'task_ids' not in preview and not worker.call('tasks')['items']
        rejected = worker.cli(*command, '--auto', '--output', worker.out, expected=2)
        diagnostics = rejected['error']['details']['items'][0]['result']['diagnostics']
        assert not worker.call('tasks')['items'] and not list(worker.out.iterdir())
        results[item] = {'split_diagnostics': diagnostics, 'model': media['advice'].get('model')}
        analysis_id = preview['analysis_ids'][0]
        if item == 'tmcd':
            assert any(d['code'] == 'track_mapping_unavailable' for d in diagnostics)
            worker.cli('plan', analysis_id, '--format', 'mp4', expected=2)
            continue
        if path == phone:
            assert item in media['tracks'][0]['side_data']
            assert any(d['code'] == 'hdr_unavailable' for d in diagnostics)
        else:
            assert media['tracks'][1]['codec']['value'] == item
            assert any(d['code'] == 'track_mapping_unavailable' and item in d['message']
                       and '#1' in d['message'] for d in diagnostics), diagnostics
        # The same analysis can be reviewed for compression without submitting any jobs.
        planned = worker.cli('plan', analysis_id, '--format', 'mp4')['items'][0]['result']
        assert planned['intent']['preservation'] == 'compatible'
        [plan] = planned['plans']
        if path == phone:
            assert 'preserve_hdr_base_layer' in plan['steps'] and 'tone_map_to_sdr' not in plan['steps']
        warnings = plan['metadata_warnings']
        expected = {(0, name) for name in PHONE_ITEMS} if path == phone else {(1, item)}
        assert len(warnings) == len(expected)
        assert {(w['track_index'], w['item']) for w in warnings} == expected
        assert all(w['code'] == 'metadata_loss' and w['item'] in w['message'] for w in warnings)
        results[item]['compression_warnings'] = warnings
        results[item]['compression_steps'] = plan['steps']
        strict = worker.cli('plan', analysis_id, '--format', 'mp4', '--metadata', 'strict', expected=2)
        reasons = strict['error']['details']['items'][0]['result']['diagnostics']
        for index, name in expected:
            assert any(d['code'] == 'metadata_loss_required' and name in d['message']
                       and f'#{index}' in d['message'] for d in reasons)
        results[item]['strict_diagnostics'] = reasons
    assert not worker.call('tasks')['items'] and not list(worker.out.iterdir())
    return results


def check_queue(worker, command, advice):
    # Reuse the completed analysis request so the queue can stay paused through submission.
    worker.cli('queue', 'pause')
    before = len(worker.call('tasks')['items'])
    submit = [*command, '--auto', '--output', worker.out]
    accepted = worker.cli(*submit)
    replay = worker.cli(*submit)
    ids = accepted['task_ids']
    attempts = accepted['attempt_ids']
    assert replay['task_ids'] == ids and replay['attempt_ids'] == attempts
    assert len(ids) == len(set(ids)) == len(attempts) == len(advice['ranges'])
    assert len(worker.call('tasks')['items']) == before + len(ids)
    for task_id, attempt, interval in zip(ids, attempts, advice['ranges']):
        task = worker.task(task_id)
        plan = task['task']['plan_json']
        assert plan['intent']['operation'] == 'split' and plan['intent']['preservation'] == 'preserve'
        assert not plan.get('metadata_warnings') and not task.get('metadata_warnings')
        assert plan['segment']['actual'] == plan['segment']['requested'] == interval
        assert plan['parameters']['video']['crf'] == {'small': 28, 'balanced': 23, 'quality': 18}[advice['preset']]
        assert task['latest_attempt']['id'] == attempt
        worker.cli('cancel', '--attempt-id', attempt)
    worker.cli('queue', 'resume')

    def snapshot():
        items = [worker.task(tid) for tid in ids]
        return [(t['latest_attempt']['id'], t['latest_attempt']['status'],
                 [o['id'] for o in t['outputs']]) for t in items]

    state = snapshot()
    assert all(status == 'canceled' for _, status, _ in state)
    frames = []
    for i, task_id in enumerate(ids):
        worker.cli('retry', task_id, '--wait')
        current = snapshot()
        assert current[:i] + current[i+1:] == state[:i] + state[i+1:]
        assert current[i][0] != attempts[i] and current[i][1] == 'succeeded'
        state = current
        task = worker.task(task_id)
        assert len(task['attempts']) == 2
        assert task['task']['plan_json']['intent']['preservation'] == 'preserve'
        assert not task.get('metadata_warnings') and not task['encoding_report'].get('metadata_warnings')
        [output] = [o for o in task['outputs'] if o['attempt_id'] == current[i][0]]
        count = len(frame_timestamps(output['final_path']))
        span = advice['ranges'][i]
        assert count * 1_000_000 == (span['end_us'] - span['start_us']) * 12
        frames.append(count)
    assert len(worker.call('tasks')['items']) == before + len(ids)
    return {'task_ids': ids, 'replay_task_ids': replay['task_ids'],
            'canceled_attempts': attempts, 'retry_attempts': [t[0] for t in state],
            'decoded_frames': frames}


def verify(worker, root):
    video = annotated_video(root)
    report = {'parameters': parameter_checks(worker, root)}
    basic = worker.cli('analyze', video, '--wait')['items'][0]['media_json']
    assert 'advice' not in basic
    worker.cli('analyze', video, '--advice', '--output', worker.out, expected=2)
    commands = {}
    for mode in ('traditional', 'vision'):
        command = ['--request-id', 'p3-' + mode, 'analyze', video, '--advice']
        if mode == 'vision':
            command.append('--ai')
        commands[mode] = command
        result = worker.cli(*command, '--wait')
        advice = result['items'][0]['media_json']['advice']
        assert 'task_ids' not in result and not worker.call('tasks')['items']
        assert not list(worker.out.iterdir())
        assert advice['frames'] == 96 and advice['motion'] == 0
        assert advice['preset'] == 'balanced' and advice['rationale'] == 'moderate_detail_or_motion'
        assert [(s['start_us'], s['end_us']) for s in advice['shots']] == [
            (i * 2_000_000, (i+1) * 2_000_000) for i in range(4)]
        if mode == 'traditional':
            assert advice['ranges'] == spans([0, 2, 4, 6, 8])
            assert 'model' not in advice and 'topics' not in advice
        else:
            assert advice['shots'] == report['traditional']['shots']
            assert advice['model']['name'] == 'VNClassifyImageRequest'
            assert advice['model']['revision'] > 0 and advice['model']['inferences'] == 4
            assert advice['ranges'] == spans([0, 4, 6, 8]), advice
            assert [t['label'] for t in advice['topics']] == ['land', 'consumer_electronics', 'outdoor'], advice
            assert all(450 <= t['confidence_milli'] <= 1000 for t in advice['topics'])
        report[mode] = advice
    report['real_clips'] = real_clip_checks(worker, root)
    report['metadata'] = metadata_checks(worker, video)
    report['advice_task_count'] = len(worker.call('tasks')['items'])
    for mode, command in commands.items():
        report[mode + '_queue'] = check_queue(worker, command, report[mode])
    # Exercise a fresh automatic request and verify a non-default CRF survives planning.
    command = ['--request-id', 'p3-fresh', 'analyze', root / 'motion.mp4',
               '--advice', '--auto', '--output', worker.out, '--wait']
    result = worker.cli(*command)
    [task] = result['tasks']
    assert task['latest_attempt']['status'] == 'succeeded'
    assert task['task']['plan_json']['parameters']['video']['crf'] == 18
    assert worker.cli(*command)['task_ids'] == result['task_ids']
    assert len(worker.call('tasks')['items']) == 8
    report['fresh_auto'] = {'task_ids': result['task_ids'], 'crf': 18}
    return report


def main():
    parser = argparse.ArgumentParser()
    for key in ('engine', 'library', 'cli', 'scratch', 'report'):
        parser.add_argument('--' + key, type=Path, required=True)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(dir=args.scratch.resolve()) as tmp:
        root = Path(tmp)
        binaries = [str(p.resolve()) for p in (args.engine, args.library, args.cli)]
        worker = Worker(root / 'worker', *binaries)
        try:
            worker.start()
            report = verify(worker, root)
        finally:
            worker.stop()
    args.report.write_text(json.dumps(report, indent=2) + '\n')
    print('PASS annotated shots, real clips, flash rejection, presets, Vision, metadata guards, advice isolation, replay and independent retries')


if __name__ == '__main__':
    main()
