"""Exercise the video metadata boundary with small, isolated macOS CLI fixtures."""
import argparse
from pathlib import Path
import tempfile

from hdr import HLG, PRIVATE_SEI, check_warnings, fixture, strict_refusal
from orientation import probe, verify
from v6_integration import Worker, ffmpeg


def auxiliary(w):
    tc = w.root / 'timecode.mp4'
    ffmpeg('-f', 'lavfi', '-i', 'testsrc2=size=320x180:rate=24:duration=0.5',
           '-f', 'lavfi', '-i', 'anoisesrc=seed=7:duration=0.5:sample_rate=48000',
           '-metadata', 'com.test.camera=retained', '-metadata', 'creation_time=2020-01-02T03:04:05Z',
           '-movflags', '+use_metadata_tags',
           '-c:v', 'libx264', '-threads', '1', '-c:a', 'aac', '-timecode', '00:00:00:00', tc)
    # Exercise the data-track allowlist independently of real camera payloads.
    for tag in ('mett', 'mebx'):
        src = w.root / f'{tag}.mp4'
        src.write_bytes(tc.read_bytes().replace(b'tmcd', tag.encode()))
        tracks = probe(src, '-show_entries', 'stream=codec_type,codec_tag_string')['streams']
        assert tracks[2] == {'codec_type': 'data', 'codec_tag_string': tag}
        strict_refusal(w, src, {(2, tag)})
        task, = w.cli('compress', src, '-o', w.out, '--wait')['tasks']
        check_warnings(task, {(2, tag)})
        output = verify(src, task['outputs'][0], (320, 180))
        info = probe(output, '-show_entries', 'stream=codec_type:stream_tags=creation_time:format_tags')
        assert [s['codec_type'] for s in info['streams']] == ['video', 'audio']
        assert info['format']['tags']['com.test.camera'] == 'retained'
        for item in [info['format'], *info['streams']]:
            assert item['tags']['creation_time'] == '2020-01-02T03:04:05.000000Z'
    result = w.cli('compress', tc, '-o', w.out, '--wait', expected=2)
    diagnostics = result['error']['details']['items'][0]['result']['diagnostics']
    assert any(d['code'] == 'track_mapping_unavailable' for d in diagnostics)
    print('PASS auxiliary allowlist, strict refusal, AAC, camera tags and unknown data guard')


def late_sei(w):
    clean, private, late = (w.root / f'{name}.mp4' for name in ('clean', 'private', 'late'))
    ffmpeg('-f', 'lavfi', '-i', 'testsrc2=size=160x96:rate=24:duration=0.5',
           '-c:v', 'libx264', '-threads', '1', clean)
    ffmpeg('-i', clean, '-c', 'copy', '-bsf:v',
           'h264_metadata=sei_user_data=9f46af45-29c7-4e2c-98ec-56986cf4bced+late', private)
    playlist = w.root / 'concat.txt'
    playlist.write_text("file 'clean.mp4'\nfile 'private.mp4'\n")
    ffmpeg('-f', 'concat', '-i', playlist, '-c', 'copy', late)
    for mode in ('compatible', 'strict'):
        task, = w.cli('compress', late, '--metadata', mode, '-o', w.out, '--wait',
                      expected=4)['tasks']
        assert not task['outputs'] and not task['metadata_warnings']
        error = task['current_error']
        assert error['code'] == 'metadata_loss_required' and PRIVATE_SEI in error['message'], error
    print('PASS unplanned private SEI on second GOP blocked under both policies')


def hdr_diagnostics(w):
    source = fixture(w.root, HLG)
    for action, args in [('convert', ['--format', 'mp4']), ('split', ['--duration', '0.5'])]:
        result = w.cli(action, source, *args, '-o', w.out, '--wait', expected=2)
        diagnostics = result['error']['details']['items'][0]['result']['diagnostics']
        message = next(d['message'] for d in diagnostics if d['code'] == 'hdr_unavailable')
        assert 'compress' in message and f'{action} --hdr' not in message, message
    print('PASS split and convert direct HDR users to compression')


if __name__ == '__main__':
    parser = argparse.ArgumentParser()
    parser.add_argument('--cli', required=True, type=Path)
    cli = parser.parse_args().cli.resolve()
    with tempfile.TemporaryDirectory(prefix='metadata-policy-') as directory:
        root = Path(directory).resolve()
        worker = Worker(root, str(cli.with_name('framelean-engine')),
                        str(cli.with_name('libframelean_fll.dylib')), str(cli))
        try:
            worker.start()
            auxiliary(worker)
            late_sei(worker)
            hdr_diagnostics(worker)
            assert len(list(worker.out.iterdir())) == 2
        finally:
            worker.stop()
