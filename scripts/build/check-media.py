#!/usr/bin/env python3
"""Validate the packaged P2 codecs, not the workstation's executable search path."""
import json
import sys
v = json.load(sys.stdin)
assert v['abi_version'] == 1 and v['json_version'] == 5, 'ABI/JSON mismatch'
c = v['capabilities']
for key, required in {
    'video_decoders': {'h264', 'hevc'},
    'audio_encoders': {'aac', 'libmp3lame', 'flac', 'pcm_s16le', 'pcm_s24le'},
    'audio_decoders': {'aac', 'mp3', 'flac', 'pcm_s16le', 'pcm_s24le'},
    'image_encoders': {'mjpeg', 'png', 'libwebp'},
    'image_decoders': {'mjpeg', 'png', 'webp'},
    'output_containers': {'mp4', 'mkv'},
}.items():
    assert required <= set(c[key]), f'Missing packaged {key}: {required - set(c[key])}'
assert c['h264_encoder'], 'libx264 unavailable'
print(json.dumps(v))
