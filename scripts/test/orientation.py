"""Check display geometry, pixels, timing and AAC through an isolated CLI Worker."""
import argparse
import json
import os
from pathlib import Path
import subprocess
import tempfile
from fractions import Fraction

from v6_integration import ffmpeg, frame_timestamps


def probe(path, *args):
    return json.loads(subprocess.check_output([
        'ffprobe', '-v', 'error', *args, '-of', 'json', path,
    ]))


def audio_packets(path):
    return probe(path, '-select_streams', 'a:0', '-show_packets', '-show_data_hash', 'sha256',
                 '-show_entries', 'packet=pts_time,duration_time,data_hash')['packets']


def pixels(path, raw=False):
    return subprocess.check_output([
        'ffmpeg', '-v', 'error', '-xerror', '-threads', '2', *(['-noautorotate'] if raw else []),
        '-i', path, '-map', '0:v:0', '-vf', 'extractplanes=y,scale=48:48:flags=area', '-fps_mode', 'passthrough',
        '-pix_fmt', 'gray', '-f', 'rawvideo', '-',
    ])


def verify(source, result, dimensions, limit=None):
    output = Path(result['final_path'])
    size = output.stat().st_size
    assert size == result['size_bytes'] and (limit is None or size <= limit)
    stream = probe(output, '-select_streams', 'v:0', '-show_streams')['streams'][0]
    original = probe(source, '-select_streams', 'v:0', '-show_streams')['streams'][0]
    tick = max(Fraction(s['time_base']) for s in (original, stream))
    assert abs(Fraction(stream['duration']) - Fraction(original['duration'])) <= tick
    assert (stream['width'], stream['height']) == dimensions, stream
    assert 'rotate' not in stream.get('tags', {})
    assert all(s['side_data_type'] != 'Display Matrix' for s in stream.get('side_data_list', []))
    ffmpeg('-xerror', '-threads', '2', '-i', output, '-map', '0', '-f', 'null', '-')
    pts = frame_timestamps(source)
    assert pts and pts == frame_timestamps(output)
    packets = audio_packets(source)
    assert packets and packets == audio_packets(output)
    reference, actual = pixels(source), pixels(output, raw=True)
    assert len(reference) == len(actual) == len(pts) * 48 * 48
    block = 48 * 48
    errors = [sum(abs(a - b) for a, b in zip(reference[i:i+block], actual[i:i+block])) / block
              for i in range(0, len(reference), block)]
    assert max(errors) < 8, max(errors)
    print(source.name, dimensions, size, 'bytes', len(pts), 'frames', len(packets),
          'AAC packets', 'max frame luma MAE', round(max(errors), 3), flush=True)
    return output


def exercise(root, cli):
    env = dict(os.environ, FRAMELEAN_RUNTIME_DIR=str(root / 'runtime'),
               FRAMELEAN_DATA_DIR=str(root / 'data'))
    output = root / 'out'
    output.mkdir()

    def compress(source, *args, expected=0):
        run = subprocess.run([cli, '--json', 'compress', source, *args, '--output', output, '--wait'],
                             env=env, capture_output=True, timeout=120)
        assert run.returncode == expected, (run.stderr, run.stdout[:800])
        receipt = json.loads(run.stdout)
        if expected:
            return receipt['error']['details']['items'][0]['result']['diagnostics']
        return receipt['tasks'][0]['outputs'][0]

    plain = root / 'upright.mp4'
    ffmpeg('-f', 'lavfi', '-i', 'testsrc2=size=640x360:rate=24:duration=1.5',
           '-f', 'lavfi', '-i', 'anoisesrc=seed=42:duration=1.5:sample_rate=48000',
           '-vf', "select='not(eq(mod(n,5),2))'", '-fps_mode', 'vfr', '-threads', 2,
           '-c:v', 'libx264', '-c:a', 'aac', plain)
    try:
        for angle in (0, 90, 180, 270):
            source = root / f'{angle}.mp4'
            ffmpeg('-display_rotation', angle, '-i', plain, '-c', 'copy', source)
            dimensions = (360, 640) if angle % 180 else (640, 360)
            result = compress(source, '--target-size', '250000B')
            normalized = verify(source, result, dimensions, 250000)
            if angle == 90:
                verify(normalized, compress(normalized, '--preset', 'balanced'), dimensions)
                verify(source, compress(source, '--max-height', '480'), (270, 480))
        for option in (['-display_rotation', '45'], ['-display_hflip']):
            source = root / 'unsupported.mp4'
            ffmpeg(*option, '-i', plain, '-c', 'copy', source)
            diagnostics = compress(source, expected=2)
            assert any(d['code'] == 'orientation_unavailable' for d in diagnostics), diagnostics
        subtitle = root / 'caption.srt'
        subtitle.write_text('1\n00:00:00,000 --> 00:00:01,000\nTest\n', encoding='utf-8')
        extra = root / 'extra.mp4'
        ffmpeg('-i', root / '90.mp4', '-i', subtitle, '-map', '0', '-map', '1',
               '-c', 'copy', '-c:s', 'mov_text', extra)
        diagnostics = compress(extra, expected=2)
        assert [d['code'] for d in diagnostics] == ['track_mapping_unavailable'], diagnostics
        assert len(list(output.iterdir())) == 6
        print('PASS unsupported angle, reflection and subtitle track rejected before publication')
    finally:
        subprocess.run([cli, 'worker', 'stop'], env=env, stdout=subprocess.DEVNULL,
                       timeout=30, check=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser()
    parser.add_argument('cli', type=Path)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as directory:
        exercise(Path(directory), args.cli.resolve())
