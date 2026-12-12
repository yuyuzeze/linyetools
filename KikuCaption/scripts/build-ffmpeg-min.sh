#!/usr/bin/env bash
# Builds a minimal, statically linked ffmpeg.exe + ffprobe.exe containing ONLY what KikuCaption uses,
# and installs them into tools/ffmpeg (which publish-rust.ps1 bundles).
#
# Run inside an MSYS2 **UCRT64** shell:
#   pacman -S --needed make nasm diffutils mingw-w64-ucrt-x86_64-gcc mingw-w64-ucrt-x86_64-pkgconf \
#                      mingw-w64-ucrt-x86_64-x264 mingw-w64-ucrt-x86_64-libvpl
#   ./scripts/build-ffmpeg-min.sh [path/to/ffmpeg-X.Y.tar.xz]
#
# What the app needs (keep in sync with these call sites):
#   Recording   FFmpegArgumentBuilder  gdigrab (BMP frames) + s16le PCM from a named pipe
#                                      -> h264_qsv | libx264, aac -> mp4 (+faststart)
#   QSV probe   FFmpegCapabilityProbe  -f lavfi color=... -> h264_qsv -> -f null
#   Correction  PostMeetingCorrection  mp4 (mov demuxer, aac decoder) -> 16 kHz mono pcm_s16le wav
#   Validation  FFprobe                -print_format json -show_format -show_streams on the mp4
#   Tests       RealRecordingIntegrationTests  -af silencedetect (A/V drift check, KIKU_FFMPEG=1)
# Static libvpl is C++ but its .pc omits libstdc++, hence --extra-libs=-lstdc++.
# Anything not listed below is intentionally left out. libx264 makes the binaries GPL (as before).
set -euo pipefail

# Stay on 8.x: FFmpeg 9.0 made -thread_queue_size output-only, but FFmpegArgumentBuilder passes it
# as an INPUT option (before -f gdigrab / -f s16le), which 9.x rejects.
FFMPEG_VERSION="${FFMPEG_VERSION:-8.1.4}"
here="$(cd "$(dirname "$0")" && pwd)"
repo="$(cd "$here/.." && pwd)"
out="$repo/tools/ffmpeg"
work="${WORK_DIR:-$(mktemp -d)}"
tarball="${1:-}"

if [[ "${MSYSTEM:-}" != "UCRT64" ]]; then
  echo "Run this from an MSYS2 UCRT64 shell (MSYSTEM=UCRT64)." >&2
  exit 1
fi

if [[ -z "$tarball" ]]; then
  tarball="$work/ffmpeg-$FFMPEG_VERSION.tar.xz"
  curl -fsSL "https://ffmpeg.org/releases/ffmpeg-$FFMPEG_VERSION.tar.xz" -o "$tarball"
  echo "Downloaded $tarball — verify it against ffmpeg-$FFMPEG_VERSION.tar.xz.asc before shipping."
fi

src="$work/src"
rm -rf "$src" && mkdir -p "$src"
tar -xf "$tarball" -C "$src" --strip-components=1
cd "$src"

./configure \
  --prefix="$work/prefix" \
  --arch=x86_64 --target-os=mingw32 \
  --pkg-config-flags=--static \
  --extra-ldflags=-static \
  --extra-libs=-lstdc++ \
  --enable-static --disable-shared \
  --enable-gpl --enable-libx264 --enable-libvpl \
  --disable-autodetect --enable-w32threads --enable-d3d11va --enable-dxva2 \
  --disable-debug --disable-doc --disable-network --disable-ffplay \
  --enable-ffmpeg --enable-ffprobe \
  --disable-everything \
  --enable-protocol=file,pipe \
  --enable-indev=gdigrab,lavfi \
  --enable-demuxer=pcm_s16le,mov \
  --enable-decoder=bmp,rawvideo,wrapped_avframe,h264,aac,pcm_s16le \
  --enable-encoder=libx264,h264_qsv,aac,pcm_s16le,wrapped_avframe \
  --enable-muxer=mp4,mov,wav,null \
  --enable-parser=h264,aac \
  --enable-filter=buffer,abuffer,buffersink,abuffersink,scale,format,aformat,aresample,null,anull,color,fps,setpts,asetpts,trim,atrim,hwupload,silencedetect \
  --enable-swscale --enable-swresample --enable-avfilter --enable-avdevice

make -j"$(nproc)"
strip ffmpeg.exe ffprobe.exe

mkdir -p "$out"
cp -f ffmpeg.exe ffprobe.exe "$out/"
ls -l "$out"/ffmpeg.exe "$out"/ffprobe.exe
"$out/ffmpeg.exe" -hide_banner -version | head -1
