#!/usr/bin/env python3
"""Headless HDR acceptance. Supply an isolated output root and a macOS CLI build directory."""
import argparse
from array import array
import json
import math
from pathlib import Path
import subprocess

from v6_integration import Worker, frame_timestamps

HLG = 'arib-std-b67'
PQ = 'smpte2084'
WIDTH, HEIGHT = 512, 192
LIMIT = 2_000_000
PQ_ITEMS = {'Mastering display metadata', 'Content light level metadata'}
PRIVATE_SEI = 'H.26[45] User Data Unregistered SEI message'
PHONE_ITEMS = {'DOVI configuration record', 'Dolby Vision RPU Data',
               'Ambient viewing environment', PRIVATE_SEI}


def run(tool, *args, data=None):
    return subprocess.run([tool, '-nostdin', '-v', 'error', '-threads', '2', *map(str, args)],
                          input=data, check=True, stdout=subprocess.PIPE).stdout


def probe(path, *args):
    return json.loads(subprocess.check_output(
        ['ffprobe', '-v', 'error', '-threads', '2', *args, '-of', 'json', str(path)]))


def patches(transfer):
    white = 721 if transfer == HLG else 573
    return [(y, 512, 512) for y in (64, 256, 440, white, 940)] + [
        (470, 476, 604), (470, 424, 444), (470, 624, 488)]


def fixture(root, transfer):
    # Exact Y'CbCr values, one 64-pixel stripe per patch, losslessly encoded.
    path = root / (transfer + '.mp4')
    raw = bytearray()
    for plane, step in enumerate((1, 2, 2)):
        row = array('H')
        for patch in patches(transfer):
            row.extend([patch[plane]] * (64 // step))
        raw.extend(row.tobytes() * (HEIGHT // step))
    params = 'lossless=1:pools=1:frame-threads=1:log-level=error'
    if transfer == PQ:
        params += (':master-display=G(13250,34500)B(7500,3000)R(34000,16000)'
                   'WP(15635,16450)L(10000000,1):max-cll=1000,400')
    run('ffmpeg', '-y', '-f', 'rawvideo', '-pix_fmt', 'yuv420p10le', '-s', f'{WIDTH}x{HEIGHT}',
        '-r', '12', '-i', 'pipe:0', '-vf',
        f'setparams=range=limited:color_primaries=bt2020:color_trc={transfer}:colorspace=bt2020nc',
        '-c:v', 'libx265', '-x265-params', params,
        '-color_range', 'tv', '-colorspace', 'bt2020nc', '-color_primaries', 'bt2020',
        '-color_trc', transfer, '-tag:v', 'hvc1', path, data=bytes(raw) * 12)
    return path


def reference(sample, transfer):
    """Double-precision reference, independent of Rust's sampled transfer tables."""
    y, u, v = sample
    y, u, v = (y - 64) / 876, (u - 512) / 896, (v - 512) / 896
    red, blue = y + 1.4746 * v, y + 1.8814 * u
    green = (y - .2627 * red - .0593 * blue) / .678

    def linear(code):
        code = min(1, max(0, code))
        if transfer == HLG:
            return code ** 2 / 3 if code <= .5 else (math.exp((code - .55991073) / .17883277) + .28466892) / 12
        x = code ** (1 / 78.84375)
        return 10000 * (max(x - .8359375, 0) / (18.8515625 - 18.6875 * x)) ** (1 / .1593017578125)

    rgb = list(map(linear, (red, green, blue)))
    luminance = sum(a*b for a, b in zip(rgb, (.2627, .678, .0593)))
    if transfer == HLG:
        rgb = [c * 1000 * luminance ** .2 for c in rgb]
        luminance = 1000 * luminance ** 1.2

    def sdr(weights):
        c = sum(a*b for a, b in zip(rgb, weights)) / (100 + luminance)
        c = min(1, max(0, c))
        return 4.5*c if c < .018 else 1.099*c**.45 - .099

    r = sdr((1.660491, -.587641, -.072850))
    g = sdr((-.124550, 1.132900, -.008350))
    b = sdr((-.018151, -.100579, 1.118730))
    y = .2126*r + .7152*g + .0722*b
    return [round(16 + 219*y), round(128 + 112*(b-y)/.9278), round(128 + 112*(r-y)/.7874)]


def samples(path, width, height, depth, points, frames=1):
    # FFmpeg applies display rotation before the reference resize.
    raw = run('ffmpeg', '-i', path, '-vf', f'scale={width}:{height}:flags=bicubic',
              '-frames:v', frames, '-fps_mode', 'passthrough',
              '-pix_fmt', 'yuv420p10le' if depth == 10 else 'yuv420p',
              '-f', 'rawvideo', 'pipe:1')
    values = array('H' if depth == 10 else 'B', raw)
    size = width * height
    stride = size * 3 // 2
    assert len(values) == stride * frames
    return [[values[i+y*width+x], values[i+size+(y//2)*(width//2)+x//2],
             values[i+size*5//4+(y//2)*(width//2)+x//2]]
            for i in range(0, len(values), stride) for x, y in points]


def compare(source, output, transfer, mode, width, height, phone):
    if phone:
        points = [(x, y) for y in range(8, height, 12) for x in range(8, width, 12)]
    else:
        points = [(32 + 64*i, HEIGHT//2) for i in range(8)]
    before = samples(source, width, height, 10, points)
    if not phone:
        assert before == [list(p) for p in patches(transfer)], before
    expected = [reference(p, transfer) for p in before] if mode == 'sdr' else before
    actual = samples(output, width, height, 8 if mode == 'sdr' else 10, points)
    errors = [[abs(a-b) for a, b in zip(measured, target)] for measured, target in zip(actual, expected)]
    means = [round(sum(channel)/len(errors), 3) for channel in zip(*errors)]
    if phone:
        assert max(means) < (10 if mode == 'sdr' else 40), means
        return {'samples': len(points), 'mean_absolute_error': means}
    maximum = max(map(max, errors))
    assert maximum <= (3 if mode == 'sdr' else 8), (actual, expected)
    assert all(a[0] < b[0] for a, b in zip(actual[:4], actual[1:5]))
    return {'expected': expected, 'decoded': actual, 'max_error': maximum}


def audio_packets(path):
    return probe(path, '-select_streams', 'a:0', '-show_packets', '-show_data_hash', 'sha256',
                 '-show_entries', 'packet=pts_time,duration_time,data_hash')['packets']


def bitstream(path):
    # Extract the SPS without MP4's colr box so container tags cannot mask bad VUI.
    raw = run('ffmpeg', '-i', path, '-map', '0:v:0', '-frames:v', '1', '-c', 'copy',
              '-bsf:v', 'h264_mp4toannexb', '-f', 'h264', 'pipe:1')
    return json.loads(subprocess.check_output([
        'ffprobe', '-v', 'error', '-f', 'h264', '-show_entries',
        'stream=profile,pix_fmt,color_range,color_space,color_transfer,color_primaries',
        '-of', 'json', 'pipe:0'], input=raw))['streams'][0]


def verify(source, output, transfer, mode, phone, limit, before, real_size=None):
    size = output.stat().st_size
    assert 0 < size <= limit
    run('ffmpeg', '-xerror', '-err_detect', 'explode', '-i', output, '-f', 'null', '-')
    streams = probe(output, '-show_streams')['streams']
    video = streams[0]
    assert [s['codec_type'] for s in streams] == (['video', 'audio'] if phone else ['video'])
    assert video['codec_name'] == 'h264' and video['color_range'] == 'tv'
    assert video['tags']['encoder'] == 'libx264'
    fields = ['pix_fmt', 'color_primaries', 'color_transfer', 'color_space']
    signal = [video[k] for k in fields]
    assert signal == (['yuv420p', 'bt709', 'bt709', 'bt709'] if mode == 'sdr'
                      else ['yuv420p10le', 'bt2020', transfer, 'bt2020nc']), signal
    vui = bitstream(output)
    assert [vui[k] for k in fields] == signal and vui['color_range'] == 'tv'
    if mode == 'preserve':
        assert vui['profile'] == 'High 10'
    width, height = video['width'], video['height']
    assert (width, height) == (real_size or ((270, 480) if phone else (WIDTH, HEIGHT))), (width, height)
    decoded = probe(output, '-select_streams', 'v:0', '-show_frames', '-show_entries',
                    'frame=best_effort_timestamp_time,pix_fmt,color_primaries,color_transfer,color_space,color_range:frame_side_data=side_data_type')['frames']
    side = {item['side_data_type'] for frame in [video, *decoded] for item in frame.get('side_data_list', [])}
    assert not any(any(k in name.lower() for k in ('dovi', 'dolby', 'light level', 'mastering', 'ambient', 'matrix', 'hdr')) for name in side), side
    assert all([f[k] for k in fields] == signal and f['color_range'] == 'tv' for f in decoded)
    after = [float(f['best_effort_timestamp_time']) for f in decoded]
    assert len(before) == len(after) > 0
    delta = round(max(abs(a-b) for a, b in zip(before, after))*1e6)
    src = probe(source, '-select_streams', 'v:0', '-show_streams')['streams'][0]
    end_delta = round(abs(float(video['duration']) - float(src['duration']))*1e6)
    assert delta <= 100 and end_delta <= 100, (delta, end_delta)
    if phone:
        audio = audio_packets(source)
        assert audio and audio == audio_packets(output)
    return {'file': output.name, 'bytes': size, 'frames': len(after), 'max_pts_delta_us': delta,
            'duration_delta_us': end_delta, 'signal': signal, 'vui': vui, 'side_data': sorted(side),
            'stream_encoder_tag': video['tags']['encoder'],
            'aac_packets': len(audio) if phone else 0,
            'color': None if real_size else compare(source, output, transfer, mode, width, height, phone)}


def strict_refusal(worker, source, expected, *mode):
    before = set(worker.out.iterdir())
    failure = worker.cli('compress', source, '--metadata', 'strict', *mode,
                         '--output', worker.out, '--wait', expected=2)
    assert set(worker.out.iterdir()) == before
    diagnostics = failure['error']['details']['items'][0]['result']['diagnostics']
    messages = [d['message'] for d in diagnostics if d['code'] == 'metadata_loss_required']
    for index, item in expected:
        assert any(f'#{index}' in m and item in m and 'compatible' in m for m in messages), messages
    return messages


def check_warnings(task, expected):
    warnings = task['metadata_warnings']
    assert task['metadata_pending'] is False
    assert task['task']['plan_json'].get('metadata_warnings', []) == warnings
    assert task['encoding_report']['metadata_warnings'] == warnings
    assert len(warnings) == len(expected)
    assert {(w['track_index'], w['item']) for w in warnings} == expected, warnings
    for warning in warnings:
        assert warning['code'] == 'metadata_loss'
        assert warning['item'] in warning['message'] and f"#{warning['track_index']}" in warning['message']
    return warnings


def check_guards(worker, inputs):
    source = inputs[1][0]
    failure = worker.cli('compress', source, '--target-size', '1B', '--output', worker.out, '--wait', expected=2)
    diagnostics = failure['error']['details']['items'][0]['result']['diagnostics']
    assert 'size_budget_insufficient' in {d['code'] for d in diagnostics}
    strict_refusal(worker, source, {(0, item) for item in PQ_ITEMS}, '--hdr', 'preserve')
    clean = worker.cli('compress', inputs[0][0], '--metadata', 'strict', '--hdr', 'preserve',
                       '--encoder', 'software', '--output', worker.out, '--wait')['tasks'][0]
    check_warnings(clean, set())
    assert clean['encoding_report']['hdr']['bit_depth'] == 10
    ordinary = worker.root / 'ordinary.mp4'
    run('ffmpeg', '-y', '-f', 'lavfi', '-i', 'testsrc2=s=320x180:r=12:d=1',
        '-c:v', 'libx264', '-threads', '2', '-color_primaries', 'bt709',
        '-color_trc', 'bt709', '-colorspace', 'bt709', '-color_range', 'tv', ordinary)
    baseline = None
    for options in ([], ['--hdr', 'sdr'], ['--hdr', 'preserve']):
        task = worker.cli('compress', ordinary, *options, '--encoder', 'software',
                          '--output', worker.out, '--wait')['tasks'][0]
        check_warnings(task, set())
        assert not task['encoding_report'].get('hdr')
        data = Path(task['outputs'][0]['final_path']).read_bytes()
        if baseline is None:
            baseline = data
        assert data == baseline
    private = worker.root / 'private-sei.mp4'
    run('ffmpeg', '-y', '-i', ordinary, '-c', 'copy', '-bsf:v',
        'h264_metadata=sei_user_data=9f46af45-29c7-4e2c-98ec-56986cf4bced+camera', private)
    strict_refusal(worker, private, {(0, PRIVATE_SEI)})
    task = worker.cli('compress', private, '--encoder', 'software', '--output', worker.out,
                      '--wait')['tasks'][0]
    check_warnings(task, {(0, PRIVATE_SEI)})


def phone_losses(worker, source):
    streams = probe(source, '-show_streams')['streams']
    sides = streams[0]['side_data_list']
    assert any(s.get('rotation') == -90 for s in sides)
    assert any(s.get('dv_profile') == 8 and s.get('dv_bl_signal_compatibility_id') == 4 for s in sides)
    tracks = [(s['index'], s['codec_tag_string']) for s in streams if s['codec_type'] == 'data']
    assert tracks == [(2, 'mebx'), (3, 'mebx'), (4, 'mebx')], tracks
    expected = set(tracks) | {(0, item) for item in PHONE_ITEMS}
    messages = strict_refusal(worker, source, expected)
    (worker.root / 'strict.json').write_text(json.dumps(messages, ensure_ascii=False, indent=2) + '\n')
    # Isolate video metadata from timed metadata tracks in a short stream copy.
    short = worker.root / 'dv-only.mp4'
    run('ffmpeg', '-y', '-i', source, '-map', '0:v:0', '-t', '0.20', '-c', 'copy',
        '-strict', 'unofficial', short)
    strict_refusal(worker, short, {(0, item) for item in PHONE_ITEMS}, '--hdr', 'sdr')
    return expected


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('build', type=Path)
    parser.add_argument('root', type=Path)
    parser.add_argument('--phone', type=Path, help='Rotated 03-phone-hdr.mov')
    args = parser.parse_args()
    root, build = args.root.resolve(), args.build.resolve()
    root.mkdir(parents=True, exist_ok=True)
    worker = Worker(root, *[str(build / name) for name in
                            ('framelean-engine', 'libframelean_fll.dylib', 'framelean')])
    if not args.phone:
        inputs = [(fixture(root, t), t) for t in (HLG, PQ)]
        pq_frame = probe(inputs[1][0], '-read_intervals', '%+#1', '-show_frames')['frames'][0]
        assert {'Mastering display metadata', 'Content light level metadata'} <= {
            s['side_data_type'] for s in pq_frame['side_data_list']}
    results = []
    worker.start()
    try:
        if args.phone:
            inputs = [(args.phone.resolve(), HLG)]
            expected_phone = phone_losses(worker, inputs[0][0])
        else:
            check_guards(worker, inputs)
        timestamps = {source: frame_timestamps(source) for source, _ in inputs}
        for mode in ('sdr', 'preserve'):
            for source, transfer in inputs:
                limit = LIMIT if args.phone else 150000
                options = ['--metadata', 'compatible', '--hdr', 'sdr'] if mode == 'sdr' else []
                result = worker.cli('compress', source, *options, '--encoder', 'software',
                                    '--target-size', f'{limit}B', '--max-height', '480',
                                    '--output', worker.out, '--wait')
                task = result['tasks'][0]
                output = next(Path(o['final_path']) for o in task['outputs']
                              if o['attempt_id'] == task['latest_attempt']['id'] and o['status'] == 'succeeded')
                receipt = task['encoding_report']['hdr']
                assert receipt['mode'] == mode and receipt['input_transfer'] == transfer
                if args.phone:
                    assert receipt['dolby_vision'] == 'base_layer_only'
                    assert receipt['dropped_tracks'] == [2, 3, 4]
                    expected = expected_phone
                else:
                    expected = {(0, item) for item in PQ_ITEMS} if transfer == PQ else set()
                warnings = check_warnings(task, expected)
                assert set(receipt['dropped_side_data']) == {item for index, item in expected if index == 0}
                metrics = verify(source, output, transfer, mode, bool(args.phone), limit, timestamps[source])
                assert receipt['output_transfer'] == metrics['signal'][2]
                assert receipt['bit_depth'] == (8 if mode == 'sdr' else 10)
                results.append({'hdr': receipt, 'metadata_warnings': warnings, **metrics})
                (root / 'measurements.json').write_text(json.dumps(results, indent=2) + '\n')
                print(mode, transfer, metrics['bytes'], metrics['frames'], metrics['color'], flush=True)
    finally:
        worker.stop()


if __name__ == '__main__':
    main()
