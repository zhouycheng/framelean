"""Headless VideoToolbox acceptance on a Mac with the FrameLean real-media fixtures."""
import argparse
import json
import os
from pathlib import Path
import re
import subprocess
import time

from hdr import HLG, PHONE_ITEMS, bitstream, check_warnings, fixture, verify as verify_hdr
from orientation import audio_packets, probe, verify as verify_rotation
from v6_integration import ffmpeg, frame_timestamps, wait
from video_encoder_tag import video_tag


def inspect(source, output):
    before = frame_timestamps(source)
    after = frame_timestamps(output)
    assert before and len(before) == len(after)
    def dimensions(path):
        return probe(path, '-select_streams', 'v:0', '-show_entries', 'stream=width,height')['streams'][0]

    shape = dimensions(source)
    assert shape == dimensions(output)
    drift = max(abs(a - b) for a, b in zip(before, after))
    assert drift < .0001, drift
    audio = audio_packets(source)
    assert audio == audio_packets(output)

    def duration(path):
        return float(probe(path, '-show_entries', 'format=duration')['format']['duration'])

    tail = abs(duration(output) - duration(source))
    assert tail < .002, tail
    # Equal frame indices avoid framesync duplicating the final sample on VFR inputs.
    score = subprocess.run([
        'ffmpeg', '-nostdin', '-xerror', '-threads', '2', '-i', source,
        '-threads', '2', '-i', output, '-filter_complex_threads', '2',
        '-filter_complex', '[0:v]settb=1/30,setpts=N[a];[1:v]settb=1/30,setpts=N[b];[a][b]ssim=stats_file=-',
        '-map', '1:a?', '-f', 'null', '-'],
        capture_output=True, text=True, timeout=120, check=True)
    ssim = float(re.findall(r'All:([0-9.]+)', score.stderr)[-1])
    scores = sorted(float(v) for v in re.findall(r'All:([0-9.]+)', score.stdout))
    assert len(scores) == len(after) and 0 < ssim <= 1
    assert abs(sum(scores) / len(scores) - ssim) < .000002
    return dict(frames=len(after), aac_packets=len(audio), max_pts_delta=drift,
                duration_delta=tail, dimensions=shape, ssim=ssim,
                ssim_p05=scores[(len(scores)-1)//20], ssim_min=scores[0])


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('--cli', type=Path, required=True)
    parser.add_argument('--inputs', type=Path, required=True)
    parser.add_argument('--run-dir', type=Path, required=True, help='New private run directory')
    parser.add_argument('--quality-only', action='store_true',
                        help='Run edge checks and compare balanced and capped hardware on four scenes')
    args = parser.parse_args()
    root = args.run_dir.resolve()
    root.mkdir()
    output = root / 'out'
    output.mkdir()
    env = dict(os.environ, FRAMELEAN_RUNTIME_DIR=str(root / 'runtime'),
               FRAMELEAN_DATA_DIR=str(root / 'data'))
    results = []

    def run(*arguments, expected=0):
        process = subprocess.run([args.cli.resolve(), '--json', *arguments], env=env,
                                 capture_output=True, text=True, timeout=180)
        receipt = json.loads(process.stdout)
        assert process.returncode == expected, (process.returncode, receipt.get('error'),
                                                 receipt.get('failures'), process.stderr[-500:])
        return receipt

    def compress(source, encoder, *options, failure=None, measure=False):
        started = time.monotonic()
        receipt = run('compress', source, '--encoder', encoder, *options,
                      '--output', output, '--wait', expected=4 if failure else 0)
        elapsed = round(time.monotonic() - started, 3)
        task, = receipt['tasks']
        attempt = task['latest_attempt']
        for key in ['workspace_path', 'temp_path']:
            wait(lambda: not Path(attempt[key]).exists(), seconds=10)
        row = dict(source=source.name, requested=encoder, options=list(options), seconds=elapsed)
        if failure:
            assert task['current_error']['code'] == failure, task['current_error']
            assert not any(o['status'] == 'succeeded' for o in task['outputs'])
            row['error'] = task['current_error']
        else:
            assert attempt['validation_json']['passed']
            artifact, = [o for o in task['outputs']
                         if o['attempt_id'] == attempt['id'] and o['status'] == 'succeeded']
            path = Path(artifact['final_path'])
            report = task['encoding_report']
            assert report['requested_encoder'] == encoder
            assert task['metadata_pending'] is False
            assert task['metadata_warnings'] == report['metadata_warnings']
            assert task['metadata_warnings'] == task['task']['plan_json'].get('metadata_warnings', [])
            if path.suffix == '.mp4':
                assert video_tag(path) == ('h264', report['encoder'])
            if encoder == 'videotoolbox':
                assert report['encoder'] == 'h264_videotoolbox' and report['hardware_accelerated']
                assert report['allow_sw'] is False and report['require_sw'] is False
                assert report['fallback_reason'] is None
            else:
                assert report['encoder'] == 'libx264' and not report['hardware_accelerated']
                assert bool(report['fallback_reason']) == (encoder == 'auto')
            size = path.stat().st_size
            if '--target-size' in options:
                limit = int(options[options.index('--target-size') + 1].removesuffix('B'))
                assert size <= limit == report['target_bytes']
                assert report['outputs'][-1]['size'] == size
            row.update(file=path.name, bytes=size, report=report)
            if source.name == '02-rotation.mp4':
                check_warnings(task, {(0, 'mett')})
                verify_rotation(source, artifact, (270, 480), limit)
                vui = bitstream(path)
                assert vui['pix_fmt'] == 'yuvj420p' and vui['color_range'] == 'pc', vui
                assert all(vui[k] == 'bt709' for k in ('color_space', 'color_transfer', 'color_primaries'))
                row.update(vui=vui, frames=len(frame_timestamps(path)), aac_packets=len(audio_packets(path)))
            elif source.name == '03-phone-hdr.mov':
                check_warnings(task, {(i, 'mebx') for i in (2, 3, 4)} | {(0, item) for item in PHONE_ITEMS})
                assert report['fallback_reason'] == 'unsupported_output_format'
                row.update(verify_hdr(source, path, HLG, 'preserve', True, limit, frame_timestamps(source)))
            elif measure:
                expected = {(0, 'H.26[45] User Data Unregistered SEI message')} if source.name == '04-mac-vfr.mov' else set()
                check_warnings(task, expected)
                row.update(inspect(source, path))
            else:
                ffmpeg('-xerror', '-threads', '2', '-i', path, '-map', '0:v', '-map', '0:a?', '-f', 'null', '-')
        results.append(row)
        (root / 'results.json').write_text(json.dumps(results, ensure_ascii=False, indent=2) + '\n')
        print(json.dumps(row, ensure_ascii=False), flush=True)
        return row

    try:
        caps = run('worker', 'start')['health']['capabilities']
        assert caps['backend_versions']['videotoolbox'] is True
        hdr = fixture(root, HLG)
        rejected = run('compress', hdr, '--encoder', 'videotoolbox', '--hdr', 'preserve',
                       '--output', output, '--wait', expected=2)
        diagnostics = rejected['error']['details']['items'][0]['result']['diagnostics']
        assert 'hardware_unavailable' in {d['code'] for d in diagnostics}
        assert not list(output.iterdir())
        results.append(dict(source=hdr.name, requested='videotoolbox', error='hardware_unavailable'))
        preserved = compress(hdr, 'auto', '--hdr', 'preserve')
        assert preserved['report']['fallback_reason'] == 'unsupported_output_format'
        stream = probe(output / preserved['file'], '-show_streams')['streams'][0]
        assert stream['pix_fmt'] == 'yuv420p10le' and stream['color_transfer'] == HLG
        wide = root / 'wide.mp4'
        ffmpeg('-f', 'lavfi', '-i', 'testsrc2=size=8192x64:rate=24', '-frames:v', '8',
               '-threads', '2', '-c:v', 'libx264', wide)
        compress(wide, 'videotoolbox', '--preset', 'balanced', failure='hardware_unavailable')
        compress(wide, 'auto', '--preset', 'balanced')
        compress(wide, 'auto', '--target-size', '200000B')
        heavy = root / 'metadata.mkv'
        ffmpeg('-f', 'lavfi', '-i', 'testsrc2=size=640x360:rate=24', '-t', '3',
               '-threads', '2', '-c:v', 'libx264', '-metadata', 'title=' + 'a' * 150000, heavy)
        compress(heavy, 'videotoolbox', '--target-size', '100000B', '--format', 'mkv',
                 failure='target_size_unreachable')
        corrected = compress(heavy, 'videotoolbox', '--target-size', '300000B', '--format', 'mkv')
        assert corrected['report']['passes'] == 2
        if args.quality_only:
            motion = root / 'motion.mp4'
            ffmpeg('-f', 'lavfi', '-i', 'testsrc2=size=1280x720:rate=30', '-frames:v', '120',
                   '-threads', '2', '-c:v', 'libx264', '-crf', '12', motion)
            for source in [args.inputs / '01-galaxy-s7.mp4', args.inputs / '04-mac-vfr.mov',
                           args.inputs / '06-upright-portrait.mp4', motion]:
                cap = '400000B' if source == motion else '2000000B'
                compress(source, 'videotoolbox', '--target-size', cap, measure=True)
                compress(source, 'videotoolbox', '--preset', 'balanced', measure=True)
            assert {p.name for p in output.iterdir()} == {r['file'] for r in results if 'file' in r}
            return
        phone = args.inputs / '01-galaxy-s7.mp4'
        for options in [('--preset', 'balanced', '--metadata', 'strict'), ('--target-size', '2000000B')]:
            for encoder in ['videotoolbox', 'software']:
                compress(phone, encoder, *options, measure=True)
        for name in ['04-mac-vfr.mov', '05-xcode-narrated.mp4', '06-upright-portrait.mp4']:
            compress(args.inputs / name, 'videotoolbox', '--target-size', '2000000B', measure=True)
        rotated = args.inputs / '02-rotation.mp4'
        phone_hdr = args.inputs / '03-phone-hdr.mov'
        for source, encoder, options, code in [
            (rotated, 'videotoolbox', ['--metadata', 'strict'], 'metadata_loss_required'),
            (args.inputs / '04-mac-vfr.mov', 'videotoolbox', ['--metadata', 'strict'], 'metadata_loss_required'),
            (phone_hdr, 'auto', ['--metadata', 'strict', '--hdr', 'preserve'], 'metadata_loss_required'),
            (phone_hdr, 'videotoolbox', ['--metadata', 'compatible'], 'hardware_unavailable'),
        ]:
            before = set(output.iterdir())
            rejected = run('compress', source, '--encoder', encoder, *options,
                           '--output', output, '--wait', expected=2)
            assert set(output.iterdir()) == before
            diagnostics = rejected['error']['details']['items'][0]['result']['diagnostics']
            messages = [d['message'] for d in diagnostics if d['code'] == code]
            assert messages and all(messages), diagnostics
            if code == 'metadata_loss_required':
                assert all('compatible' in message and '#' in message for message in messages)
            results.append(dict(source=source.name, requested=encoder, options=options,
                                error=code, messages=messages))
        compress(rotated, 'videotoolbox', '--target-size', '2000000B', '--max-height', '480')
        compress(phone_hdr, 'auto', '--target-size', '2000000B', '--max-height', '480')
        broken = args.inputs / '03a-truncated.mp4'
        rejected = run('compress', broken, '--async', '--encoder', 'videotoolbox',
                       '--output', output, '--wait', expected=4)
        task, = rejected['tasks']
        assert task['current_error']['code'] == 'media_unreadable' and not task['outputs']
        results.append(dict(source=broken.name, error='media_unreadable'))
        assert sorted(p.name for p in output.iterdir()) == sorted(r['file'] for r in results if 'file' in r)
        (root / 'results.json').write_text(json.dumps(results, ensure_ascii=False, indent=2) + '\n')
    finally:
        run('worker', 'stop')
        wait(lambda: not (root / 'runtime' / 'endpoint.json').exists(), seconds=10)
        assert not list((root / 'data' / 'work').glob('*'))


if __name__ == '__main__':
    main()
