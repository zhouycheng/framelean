#!/bin/bash
set -euo pipefail
cd "$(dirname "$0")/../.."
sdk=.workspace/p2-sdk
mkdir -p "$sdk"
if [[ ! -f "$sdk/ffmpeg.tar.xz" ]]; then
  curl -fL --retry 2 https://ffmpeg.org/releases/ffmpeg-9.0.2.tar.xz -o "$sdk/ffmpeg.tar.xz"
fi
python3 - "$sdk/ffmpeg.tar.xz" <<'PY'
import hashlib, pathlib, sys
assert hashlib.sha256(pathlib.Path(sys.argv[1]).read_bytes()).hexdigest() == '8c3850283eb25fa026482078a04051e0be17347b09ef81a0849bec15a96e002e'
PY
if [[ ! -d "$sdk/ffmpeg-9.0.2" ]]; then tar -xf "$sdk/ffmpeg.tar.xz" -C "$sdk"; fi
python3 scripts/build/patch-webp.py "$sdk/ffmpeg-9.0.2"
brew_prefix=$(brew --prefix)
cd "$sdk/ffmpeg-9.0.2"
./configure --prefix="$PWD/../runtime" --enable-shared --disable-static --disable-programs --disable-doc --enable-gpl --enable-libx264 --enable-libmp3lame --enable-libwebp --extra-cflags="-I$brew_prefix/include" --extra-ldflags="-L$brew_prefix/lib"
make -j8
make install
