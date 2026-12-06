"""Check that HEVC input metadata is replaced by the encoder used for each H.264 output."""
import argparse
import json
import os
from pathlib import Path
import subprocess
import tempfile

from hdr import HLG, fixture, probe
from v6_integration import ffmpeg


def video_tag(path):
    stream = probe(path, '-select_streams', 'v:0', '-show_entries',
                   'stream=codec_name:stream_tags=encoder')['streams'][0]
    return stream['codec_name'], stream['tags']['encoder']


def exercise(root, cli, encoder):
    env = dict(os.environ, FRAMELEAN_RUNTIME_DIR=str(root / 'runtime'),
               FRAMELEAN_DATA_DIR=str(root / 'data'))
    source = root / 'source.mp4'
    ffmpeg('-i', fixture(root, HLG), '-c', 'copy', '-metadata:s:v:0', 'encoder=HEVC', source)
    assert video_tag(source) == ('hevc', 'HEVC')
    try:
        for mode in (['sdr', 'preserve'] if encoder == 'software' else ['sdr']):
            result = subprocess.run([
                cli, '--json', 'compress', source, '--hdr', mode, '--encoder', encoder,
                '--output', root, '--wait',
            ], env=env, capture_output=True, check=True, timeout=60)
            task = json.loads(result.stdout)['tasks'][0]
            actual = video_tag(task['outputs'][0]['final_path'])
            expected = ('h264', task['encoding_report']['encoder'])
            assert actual == expected, (mode, actual, expected)
            print(mode, *actual)
    finally:
        subprocess.run([cli, 'worker', 'stop'], env=env, check=True,
                       stdout=subprocess.DEVNULL, timeout=30)


if __name__ == '__main__':
    parser = argparse.ArgumentParser()
    parser.add_argument('cli', type=Path)
    parser.add_argument('--encoder', choices=['software', 'videotoolbox'], default='software')
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as directory:
        exercise(Path(directory), args.cli.resolve(), args.encoder)
