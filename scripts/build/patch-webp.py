#!/usr/bin/env python3
"""Keep invisible RGB samples in the project's FFmpeg/libwebp lossless encoder."""
from pathlib import Path
import sys
p=Path(sys.argv[1])/'libavcodec/libwebpenc_common.c'
s=p.read_text()
if 's->config.exact = 1;' not in s:
    before='s->config.lossless = s->lossless;'
    assert before in s, 'FFmpeg WebP initialization changed; review the patch'
    p.write_text(s.replace(before,before+'\n        s->config.exact = 1;'))
