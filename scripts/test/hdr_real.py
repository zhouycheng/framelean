#!/usr/bin/env python3
"""Short silent camera regressions. See the F05 R2 provenance record for stream-copy recipes."""
import argparse
from fractions import Fraction
import json
from pathlib import Path

from hdr import (HLG, PQ, PHONE_ITEMS, PQ_ITEMS, Worker, check_warnings, frame_timestamps,
                 probe, reference, samples, strict_refusal, verify)

LIMIT = 150_000
CASES = [
    ('hdr10-720p.mp4', PQ, -90, 12, PQ_ITEMS | {'HDR10+ Dynamic Metadata (SMPTE 2094-40)'}),
    ('hlg-1080p.mp4', HLG, 0, 12, set()),
    ('dv84.mp4', HLG, -90, 5, PHONE_ITEMS),
    ('train84.mp4', HLG, -90, 17, PHONE_ITEMS),
]


def timeline(path):
    data = probe(path, '-select_streams', 'v:0', '-show_entries',
                 'stream=time_base,duration_ts:frame=pts')
    video, = data['streams']
    tick = Fraction(video['time_base'])
    return [tick * f['pts'] for f in data['frames']], tick * video['duration_ts']


def color(source, output, transfer, mode, size, count):
    width, height = size
    points = [(x, y) for y in range(6, height, 12) for x in range(6, width, 12)]
    original = samples(source, width, height, 10, points, count)
    sdr = mode == 'sdr'
    target = [reference(p, transfer) for p in original] if sdr else original
    actual = samples(output, width, height, 8 if sdr else 10, points, count)
    # Compare both paths in 8-bit code units, including each frame's mean brightness.
    scale = 1 if sdr else 4
    errors = [[(a-b)/scale for a, b in zip(q, p)] for q, p in zip(actual, target)]
    mae = [round(sum(map(abs, channel))/len(errors), 3) for channel in zip(*errors)]
    step = len(points)
    bias = max(abs(sum(p[0] for p in errors[i:i+step])/step) for i in range(0, len(errors), step))
    clipped = sum((q[0] <= 16*scale or q[0] >= 235*scale) and 20*scale < p[0] < 231*scale
                  for q, p in zip(actual, target))
    assert max(mae) < 6 and bias < 3 and clipped/len(errors) < .005, (mae, bias, clipped)
    return {'samples': len(errors), 'mae_y_cb_cr_8bit': mae, 'max_frame_bias_8bit': round(bias, 3),
            'newly_clipped_interior_samples': clipped,
            'luma_range': [min(p[0] for p in actual), max(p[0] for p in actual)]}


def exercise(worker, source, transfer, rotation, count, losses):
    video, = probe(source, '-show_streams')['streams']
    assert video['color_transfer'] == transfer and video['pix_fmt'] == 'yuv420p10le'
    sides = video.get('side_data_list', [])
    assert next((s['rotation'] for s in sides if 'rotation' in s), 0) == rotation
    if losses == PHONE_ITEMS:
        assert any(s.get('dv_profile') == 8 and s.get('dv_bl_signal_compatibility_id') == 4 for s in sides)
    size = (270, 480) if rotation else (852, 480)
    expected = {(0, item) for item in losses}
    before = frame_timestamps(source)
    timing = timeline(source)
    assert len(before) == count and all(a < b for a, b in zip(timing[0], timing[0][1:]))
    for mode in ('preserve', 'sdr'):
        if losses:
            strict_refusal(worker, source, expected, '--hdr', mode)
        options = ['--hdr', 'sdr'] if mode == 'sdr' else []
        task, = worker.cli('compress', source, *options, '--encoder', 'software',
                           '--target-size', f'{LIMIT}B', '--max-height', '480',
                           '-o', worker.out, '--wait')['tasks']
        warnings = check_warnings(task, expected)
        receipt = task['encoding_report']['hdr']
        assert receipt['mode'] == mode and receipt['input_transfer'] == transfer
        assert set(receipt['dropped_side_data']) == losses and not receipt['dropped_tracks']
        assert receipt['dolby_vision'] == ('base_layer_only' if losses == PHONE_ITEMS else 'no_configuration')
        output = Path(task['outputs'][0]['final_path'])
        assert timeline(output) == timing, (source.name, mode, timing, timeline(output))
        metrics = verify(source, output, transfer, mode, False, LIMIT, before, size)
        assert receipt['output_transfer'] == metrics['signal'][2]
        assert receipt['bit_depth'] == (8 if mode == 'sdr' else 10)
        metrics['color'] = color(source, output, transfer, mode, size, count)
        print(source.name, mode, metrics['bytes'], metrics['color'], flush=True)
        yield dict(source=source.name, hdr=receipt, metadata_warnings=warnings, **metrics)


def main():
    parser = argparse.ArgumentParser()
    for flag in ('cli', 'root', 'inputs'):
        parser.add_argument('--'+flag, type=Path, required=True)
    args = parser.parse_args()
    build = args.cli.resolve().parent
    worker = Worker(args.root.resolve(), str(build/'framelean-engine'),
                    str(build/'libframelean_fll.dylib'), str(args.cli.resolve()))
    results = []
    worker.start()
    try:
        for name, *spec in CASES:
            for result in exercise(worker, args.inputs.resolve()/name, *spec):
                results.append(result)
                (worker.root/'measurements.json').write_text(json.dumps(results, indent=2)+'\n')
    finally:
        worker.stop()


if __name__ == '__main__':
    main()
