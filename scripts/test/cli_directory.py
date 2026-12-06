"""Directory compression acceptance against a packaged CLI and an isolated Worker."""
import argparse
import json
import os
from pathlib import Path
import shutil
import struct
import subprocess
import sys
import tempfile

from v6_integration import ffmpeg, frame_timestamps


def check_mixed_files(root, run):
    source = root / '方向与色彩'
    output = root / 'mixed-output'
    source.mkdir()
    output.mkdir()
    plain = source / '保留原始显示.mp4'
    rotated = source / '带旋转.mp4'
    hdr = source / '带 HDR.mp4'
    stretched = source / '非方形像素.mp4'
    broken = source / '损坏.mp4'
    missing = source / '已移走.mp4'
    ffmpeg('-f', 'lavfi', '-i', 'testsrc2=size=320x180:rate=24', '-t', '1',
           '-vf', 'setsar=0', '-c:v', 'libx264', '-threads', '2', plain)
    ffmpeg('-display_rotation', '45', '-i', plain, '-c', 'copy', rotated)
    ffmpeg('-i', plain, '-c', 'copy', '-bsf:v',
           'h264_metadata=colour_primaries=9:transfer_characteristics=18:matrix_coefficients=9', hdr)
    ffmpeg('-i', plain, '-vf', 'setsar=4/3', '-c:v', 'libx264', '-threads', '2', stretched)
    broken.write_bytes(b'broken media')

    def sar(path):
        value = subprocess.check_output(['ffprobe', '-v', 'error', '-select_streams', 'v:0',
                                         '-show_entries', 'stream=sample_aspect_ratio', '-of', 'json', path])
        return json.loads(value)['streams'][0].get('sample_aspect_ratio')

    assert sar(plain) is None and sar(stretched) == '4:3'
    args = ['--request-id', 'mixed', 'compress', rotated, hdr, stretched, broken, missing, plain,
            '--target-size', '250000B', '--output', output, '--wait']
    mixed = run(*args, expected=4)
    assert mixed['summary']['succeeded'] == mixed['summary']['submitted'] == 1
    assert mixed['summary']['failed'] == 5
    failures = {Path(item['input']): item for item in mixed['failures']}
    for path, code, wording in [(rotated, 'orientation_unavailable', '方向'),
                                (hdr, 'hdr_unavailable', 'HLG HDR'),
                                (stretched, 'aspect_ratio_unavailable', '像素宽高比')]:
        item = failures[path]
        diagnostics = item['error']['details']['items'][0]['result']['diagnostics']
        assert code in {d['code'] for d in diagnostics} and wording in item['reason'], item
    assert failures[broken]['error']['code'] == 'media_unreadable'
    assert failures[missing]['error']['code']
    replay = run(*args, expected=4)
    assert replay['task_ids'] == mixed['task_ids'] and len(list(output.iterdir())) == 1
    artifact = mixed['tasks'][0]['outputs'][0]
    mp4 = Path(artifact['final_path'])
    assert mp4.stat().st_size == artifact['size_bytes'] <= 250_000 and sar(mp4) is None
    mkv = run('compress', plain, '--format', 'mkv', '--output', output, '--wait')['tasks'][0]
    assert sar(Path(mkv['outputs'][0]['final_path'])) is None
    print('PASS mixed explicit files, structured HDR/rotation/SAR errors, unreadable inputs, MP4/MKV geometry and replay')


def check_native_aac(root, run):
    sample = root / 'legacy-aac.mp4'
    ffmpeg('-f', 'lavfi', '-i', 'testsrc2=s=320x180:r=25',
           '-f', 'lavfi', '-i', 'sine=frequency=731:sample_rate=48000', '-t', '3',
           '-c:v', 'libx264', '-threads', '2', '-bf', '0', '-c:a', 'aac',
           '-chunk_duration', '500000', '-use_editlist', '0', sample)
    # Reproduce an older camera file with implicit AAC priming and no roll groups.
    content = sample.read_bytes()
    for marker in (b'sgpd\x01\x00\x00\x00roll', b'sbgp\x00\x00\x00\x00roll'):
        assert content.count(marker) == 1
        content = content.replace(marker, b'free' + marker[4:])
    sample.write_bytes(content)
    compressed = run('compress', sample, '--target-size', '250000B', '--output', root, '--wait')
    result = compressed['tasks'][0]['outputs'][0]
    native_reader = root / 'read-aac'
    subprocess.run(['xcrun', 'swiftc', Path(__file__).with_name('macos_aac_priming.swift'),
                    '-o', native_reader], check=True, timeout=90)
    subprocess.run([native_reader, sample, result['final_path']], check=True, timeout=60)
    print('PASS native macOS AAC priming, full PCM hash and presentation range')


def check_recording_tail(root, run):
    sample = root / '录屏停留.mp4'
    ffmpeg('-f', 'lavfi', '-i', 'testsrc2=s=320x180:r=30', '-t', '2',
           '-vf', "select='if(lt(t,1),1,not(mod(n,3)))'", '-fps_mode', 'vfr',
           '-c:v', 'libx264', '-bf', '0', '-threads', '2', '-an',
           '-movie_timescale', '1000', '-use_editlist', '1', sample)

    # These generated single-track files contain one version-zero box of each type.
    def field_at(data, tag, offset):
        assert data.count(tag) == 1
        base = data.index(tag) + 4
        assert data[base] == 0
        return base + offset

    def value(data, tag, offset):
        return struct.unpack_from('>I', data, field_at(data, tag, offset))[0]

    data = bytearray(sample.read_bytes())
    movie_scale = value(data, b'mvhd', 12)
    hold_end = value(data, b'elst', 8) + movie_scale // 2
    for tag, offset in [(b'elst', 8), (b'tkhd', 20), (b'mvhd', 16)]:
        struct.pack_into('>I', data, field_at(data, tag, offset), hold_end)
    sample.write_bytes(data)
    result = run('compress', sample, '--target-size', '250000B', '--output', root, '--wait')
    output = Path(result['tasks'][0]['outputs'][0]['final_path'])
    encoded = output.read_bytes()
    target_scale = value(encoded, b'mvhd', 12)
    for tag, offset in [(b'elst', 8), (b'tkhd', 20), (b'mvhd', 16)]:
        assert value(encoded, tag, offset) * movie_scale == hold_end * target_scale
    assert value(encoded, b'mdhd', 16) * value(data, b'mdhd', 12) == value(data, b'mdhd', 16) * value(encoded, b'mdhd', 12)
    assert frame_timestamps(sample) == frame_timestamps(output)
    print('PASS VFR samples and the final presentation hold use their original timelines')


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('--cli', type=Path, required=True)
    parser.add_argument('--sample', type=Path, required=True, help='H.264 MP4 with AAC')
    args = parser.parse_args()
    cli = args.cli.resolve()
    with tempfile.TemporaryDirectory(prefix='framelean-directory-') as temporary:
        root = Path(temporary).resolve()
        source = root / '视频 素材'
        nested = source / '相册'
        output = source / '交付'
        nested.mkdir(parents=True)
        output.mkdir()
        first = source / '同名.MP4'
        second = nested / first.name
        shutil.copyfile(args.sample, first)
        ffmpeg('-i', first, '-t', '2', '-c', 'copy', second)
        (source / '说明.txt').write_text('test')
        protected = output / '同名-compressed.mp4'
        protected.write_bytes(b'existing output')

        sizes = subprocess.check_output(['ffprobe', '-v', 'error', '-select_streams', 'a:0',
                                         '-show_entries', 'packet=size', '-of', 'json', first])
        audio = sum(int(p['size']) for p in json.loads(sizes)['packets'])
        assert audio > 0
        large = nested / '预算不足.mp4'
        ffmpeg('-stream_loop', str(5_000_000 // audio), '-i', first, '-c', 'copy', large)
        env = {**os.environ, 'FRAMELEAN_RUNTIME_DIR': str(root/'runtime'),
               'FRAMELEAN_DATA_DIR': str(root/'data')}

        def run(*arguments, expected=0):
            result = subprocess.run([cli, '--json', *arguments], env=env, text=True,
                                    capture_output=True, timeout=180)
            assert result.returncode == expected, (result.returncode, result.stdout, result.stderr)
            return json.loads(result.stdout)

        def process(recursive, *flags, expected=0):
            return run(*flags, 'compress', source, *(['--recursive'] if recursive else []),
                       '--target-size', '5MB', '--output', output, '--wait', expected=expected)

        try:
            shallow = process(False)
            assert shallow['summary']['succeeded'] == shallow['summary']['skipped'] == 1
            assert not shallow['failures']
            batch = process(True, '--request-id', 'recursive', expected=4)
            assert len(batch['failures']) == 1
            assert batch['failures'][0]['input'] == str(large)
            assert '目标大小过小' in batch['failures'][0]['reason']
            paths = [Path(run('task', tid)['outputs'][0]['final_path']) for tid in batch['task_ids']]
            assert len(set(paths)) == 2 and all(p.stat().st_size <= 5_000_000 for p in paths)
            assert protected.read_bytes() == b'existing output'
            saved = first.stat().st_size + second.stat().st_size - sum(p.stat().st_size for p in paths)
            assert batch['summary'] == dict(submitted=2, succeeded=2, failed=1, skipped=1, saved_bytes=saved)
            replay = process(True, '--request-id', 'recursive', expected=4)
            assert replay['task_ids'] == batch['task_ids']
            assert len(list(output.iterdir())) == 4
            queued = run('compress', source, '--output', output)
            assert queued['summary'] == dict(submitted=1, succeeded=None, failed=0,
                                             skipped=1, saved_bytes=None)
            run('watch', *queued['task_ids'])
            run('compress', source, '--output', source, expected=2)
            for path in paths:
                subprocess.run(['ffmpeg', '-nostdin', '-v', 'error', '-xerror', '-i', path,
                                '-map', '0:v', '-map', '0:a', '-f', 'null', '-'], check=True)
            print('PASS shallow, recursive, same names, nested output, per-file failure, decoding, replay:', batch['summary'])
            check_mixed_files(root, run)
            check_recording_tail(root, run)
            if sys.platform == 'darwin':
                check_native_aac(root, run)
        finally:
            run('worker', 'stop')


if __name__ == '__main__':
    main()
