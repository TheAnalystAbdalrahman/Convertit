#!/usr/bin/env bash
# Build Convertit's HEIC and AVIF helper, convertit-heif.exe, for Windows x64: libheif with
# dav1d for AV1 and FFmpeg's HEVC decoder, linked statically into engines/heif/convertit_heif.c.
# See docs/architecture/heif-avif-decoding.md. Runs on Ubuntu 24.04 with mingw-w64 (the posix
# thread variant, which libheif's C++ threads need), cmake, ninja, meson, nasm, pkg-config,
# curl, gpg, python3, zip and xz.
#
# Usage: scripts/build_heif.sh OUT_DIR BUILD_NUMBER
# With CONVERTIT_SOURCE_CACHE set, tarballs already in that folder are used instead of
# downloaded; their SHA-256 is checked all the same.
#
# OUT_DIR receives:
#   convertit-heif-<version>-<n>-win64.zip   <name>/bin/convertit-heif.exe
#   sources/                                 the exact source tarballs, the helper's source, this
#                                            script, ffmpeg_notices.py, the signing key and the
#                                            build record: the source offer
#   licences/                                the licence texts and notices the installer must ship,
#                                            including FFmpeg-NOTICES.txt for the FFmpeg code it
#                                            compiles under other terms
#   BUILD-INFO.txt                           versions, options, toolchain and file checksums
set -euo pipefail

LIBHEIF_VERSION=1.23.7
LIBHEIF_SHA256=f7483e818503ea6224c8863e4a56ac02c7089021a98472c811c12aa19faf2475
DAV1D_VERSION=1.5.5
DAV1D_SHA256=ca96b1d0ba3f01f55de7231d775892b64994ba061aaeeaaa4f662a390b3abf9e
FFMPEG_VERSION=9.1
FFMPEG_SHA256=1a4d394ae63d190a526cd052eb4415c156b5c5e2df37efab41a7de0b8fde2433
# FFmpeg's release signing key; scripts/ffmpeg-release-key.asc holds it.
FFMPEG_KEY=FCF986EA15E6E293A5644F10B4322F04D67658D8
HOST=x86_64-w64-mingw32
CC=$HOST-gcc-posix
CXX=$HOST-g++-posix

out=$(realpath -m "${1:?usage: build_heif.sh OUT_DIR BUILD_NUMBER}")
build_number=${2:?usage: build_heif.sh OUT_DIR BUILD_NUMBER}
[[ $build_number =~ ^[1-9][0-9]*$ ]] || { echo "BUILD_NUMBER must be a positive integer" >&2; exit 2; }
name=convertit-heif-$LIBHEIF_VERSION-$build_number-win64
scripts=$(cd "$(dirname "$0")" && pwd)
helper=$scripts/../engines/heif/convertit_heif.c
if [[ -e $out ]]; then
  echo "$out already exists; choose a new folder" >&2
  exit 2
fi
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
prefix=$work/prefix
mkdir -p "$out/sources" "$out/licences" "$prefix"

fetch() { # url file sha256
  if [[ -n ${CONVERTIT_SOURCE_CACHE:-} && -f $CONVERTIT_SOURCE_CACHE/$2 ]]; then
    cp "$CONVERTIT_SOURCE_CACHE/$2" "$out/sources/$2"
  else
    curl --proto '=https' --tlsv1.2 -fsSL --retry 3 -o "$out/sources/$2" "$1"
  fi
  echo "$3  $out/sources/$2" | sha256sum --check --strict
}
fetch "https://github.com/strukturag/libheif/releases/download/v$LIBHEIF_VERSION/libheif-$LIBHEIF_VERSION.tar.gz" \
  "libheif-$LIBHEIF_VERSION.tar.gz" "$LIBHEIF_SHA256"
fetch "https://downloads.videolan.org/pub/videolan/dav1d/$DAV1D_VERSION/dav1d-$DAV1D_VERSION.tar.xz" \
  "dav1d-$DAV1D_VERSION.tar.xz" "$DAV1D_SHA256"
fetch "https://ffmpeg.org/releases/ffmpeg-$FFMPEG_VERSION.tar.xz" "ffmpeg-$FFMPEG_VERSION.tar.xz" "$FFMPEG_SHA256"
# The signature is not pinned: it is checked against FFmpeg's key below.
if [[ -n ${CONVERTIT_SOURCE_CACHE:-} && -f $CONVERTIT_SOURCE_CACHE/ffmpeg-$FFMPEG_VERSION.tar.xz.asc ]]; then
  cp "$CONVERTIT_SOURCE_CACHE/ffmpeg-$FFMPEG_VERSION.tar.xz.asc" "$out/sources/"
else
  curl --proto '=https' --tlsv1.2 -fsSL --retry 3 -o "$out/sources/ffmpeg-$FFMPEG_VERSION.tar.xz.asc" \
    "https://ffmpeg.org/releases/ffmpeg-$FFMPEG_VERSION.tar.xz.asc"
fi

# The FFmpeg tarball's SHA-256 is pinned above; the signature also ties it to FFmpeg's key.
export GNUPGHOME=$work/gnupg
mkdir -m 700 "$GNUPGHOME"
gpg --batch --quiet --import "$scripts/ffmpeg-release-key.asc"
status=$(gpg --batch --status-fd 1 --verify "$out/sources/ffmpeg-$FFMPEG_VERSION.tar.xz.asc" \
  "$out/sources/ffmpeg-$FFMPEG_VERSION.tar.xz" 2>/dev/null || true)
grep -q "^\[GNUPG:\] VALIDSIG $FFMPEG_KEY " <<<"$status" || {
  echo "ffmpeg-$FFMPEG_VERSION.tar.xz is not signed by FFmpeg's release key" >&2
  exit 1
}

jobs=$(nproc)
export PKG_CONFIG_PATH=$prefix/lib/pkgconfig PKG_CONFIG_LIBDIR=$prefix/lib/pkgconfig

# dav1d: AV1, 8 and 10/12-bit, static, no tools.
tar -xJf "$out/sources/dav1d-$DAV1D_VERSION.tar.xz" -C "$work"
cat > "$work/cross.meson" <<EOF
[binaries]
c = '$CC'
ar = '$HOST-ar'
strip = '$HOST-strip'
windres = '$HOST-windres'
[host_machine]
system = 'windows'
cpu_family = 'x86_64'
cpu = 'x86_64'
endian = 'little'
EOF
meson setup "$work/dav1d-build" "$work/dav1d-$DAV1D_VERSION" --cross-file "$work/cross.meson" \
  --prefix "$prefix" --libdir lib --buildtype release --default-library static \
  -Denable_tools=false -Denable_examples=false -Denable_tests=false -Denable_docs=false \
  -Dbitdepths=8,16 -Denable_asm=true -Dlogging=false
ninja -C "$work/dav1d-build" -j "$jobs" install

# FFmpeg: libavcodec and libavutil with the HEVC decoder only.
ffmpeg_configure=(
  --prefix="$prefix" --target-os=mingw32 --arch=x86_64 --cross-prefix=$HOST-
  --cc="$CC" --cxx="$CXX"
  --enable-static --disable-shared --disable-debug --disable-doc --disable-programs
  --disable-everything --disable-autodetect --disable-network --enable-w32threads
  --disable-avdevice --disable-avformat --disable-avfilter --disable-swscale --disable-swresample
  --enable-decoder=hevc
)
tar -xJf "$out/sources/ffmpeg-$FFMPEG_VERSION.tar.xz" -C "$work"
(
  cd "$work/ffmpeg-$FFMPEG_VERSION"
  ./configure "${ffmpeg_configure[@]}"
  # configure adds what a component needs; the HEVC decoder needs nothing else.
  enabled=$(sed -nE 's/^#define (CONFIG_[A-Z0-9_]+_(PROTOCOL|INDEV|OUTDEV|DEMUXER|MUXER|DECODER|ENCODER|HWACCEL|PARSER|BSF|FILTER)) 1$/\1/p' \
    config_components.h | sort -u)
  if [[ $enabled != CONFIG_HEVC_DECODER ]]; then
    echo "FFmpeg enables more than the HEVC decoder:" >&2
    echo "$enabled" >&2
    exit 1
  fi
  make -j"$jobs"
  # The notices of compiled code under other terms, such as the IJG's; any GPL code stops here.
  python3 "$scripts/ffmpeg_notices.py" . "$out/licences/FFmpeg-NOTICES.txt" convertit-heif.exe
  make install
)

# libheif: decoders only, linked into the helper, no plugin loading.
libheif_options=(
  -DCMAKE_BUILD_TYPE=Release -DCMAKE_INSTALL_PREFIX="$prefix"
  -DCMAKE_SYSTEM_NAME=Windows -DCMAKE_SYSTEM_PROCESSOR=x86_64
  -DCMAKE_C_COMPILER="$CC" -DCMAKE_CXX_COMPILER="$CXX" -DCMAKE_RC_COMPILER=$HOST-windres
  -DCMAKE_FIND_ROOT_PATH="$prefix" -DCMAKE_FIND_ROOT_PATH_MODE_PROGRAM=NEVER
  -DCMAKE_FIND_ROOT_PATH_MODE_LIBRARY=ONLY -DCMAKE_FIND_ROOT_PATH_MODE_INCLUDE=ONLY
  -DCMAKE_FIND_ROOT_PATH_MODE_PACKAGE=ONLY
  -DBUILD_SHARED_LIBS=OFF -DENABLE_PLUGIN_LOADING=OFF
  -DWITH_DAV1D=ON -DWITH_DAV1D_PLUGIN=OFF
  -DWITH_FFMPEG_DECODER=ON -DWITH_FFMPEG_DECODER_PLUGIN=OFF -DFFMPEG_ROOT="$prefix"
  -DWITH_LIBDE265=OFF -DWITH_X265=OFF -DWITH_KVAZAAR=OFF -DWITH_UVG266=OFF -DWITH_VVDEC=OFF
  -DWITH_VVENC=OFF -DWITH_X264=OFF -DWITH_OpenH264_DECODER=OFF -DWITH_AOM_DECODER=OFF
  -DWITH_AOM_ENCODER=OFF -DWITH_SvtEnc=OFF -DWITH_RAV1E=OFF -DWITH_JPEG_DECODER=OFF
  -DWITH_JPEG_ENCODER=OFF -DWITH_OpenJPEG_DECODER=OFF -DWITH_OpenJPEG_ENCODER=OFF
  -DWITH_OPENJPH_ENCODER=OFF -DWITH_UNCOMPRESSED_CODEC=OFF -DWITH_WEBCODECS=OFF
  -DWITH_LIBSHARPYUV=OFF -DWITH_HEADER_COMPRESSION=OFF
  -DWITH_EXAMPLES=OFF -DWITH_GDK_PIXBUF=OFF -DBUILD_TESTING=OFF -DBUILD_DOCUMENTATION=OFF
  -DWITH_FUZZERS=OFF
)
tar -xzf "$out/sources/libheif-$LIBHEIF_VERSION.tar.gz" -C "$work"
cmake -S "$work/libheif-$LIBHEIF_VERSION" -B "$work/libheif-build" -G Ninja "${libheif_options[@]}" 2>&1 \
  | tee "$work/libheif-configure.log"
# libheif names the codecs it found; exactly dav1d and FFmpeg must be among the decoders.
grep -Eq '^Dav1d AV1 decoder +: \+ built-in$' "$work/libheif-configure.log" &&
  grep -Eq '^FFMPEG HEVC decoder .*: \+ built-in$' "$work/libheif-configure.log" || {
  echo "libheif did not find dav1d and FFmpeg" >&2
  exit 1
}
ninja -C "$work/libheif-build" -j "$jobs" install

# The helper, linked statically: libheif, then its decoders, then the C++ and C runtimes.
mkdir -p "$work/$name/bin"
$CC -O2 -Wall -Wextra -Werror -municode -DLIBHEIF_STATIC_BUILD -I"$prefix/include" \
  "$helper" -o "$work/convertit-heif.exe" \
  -L"$prefix/lib" -lheif -ldav1d -lavcodec -lavutil \
  -static -static-libgcc -lstdc++ -lbcrypt -lole32 -luser32
$HOST-strip -o "$work/$name/bin/convertit-heif.exe" "$work/convertit-heif.exe"

# Only Windows' own DLLs may be imported, so the helper runs from a bare folder.
imports=$($HOST-objdump -p "$work/$name/bin/convertit-heif.exe" | awk '/DLL Name:/ {print tolower($3)}' | sort -u)
unexpected=$(grep -vxE 'kernel32\.dll|user32\.dll|advapi32\.dll|bcrypt\.dll|ole32\.dll|msvcrt\.dll|api-ms-win-[a-z0-9-]+\.dll' <<<"$imports" || true)
if [[ -n $unexpected ]]; then
  echo "convertit-heif.exe imports DLLs that do not come with Windows: $unexpected" >&2
  exit 1
fi

cp "$work/libheif-$LIBHEIF_VERSION/COPYING" "$out/licences/libheif-COPYING.txt"
cp "$work/dav1d-$DAV1D_VERSION/COPYING" "$out/licences/dav1d-COPYING.txt"
cp "$work/ffmpeg-$FFMPEG_VERSION/COPYING.LGPLv2.1" "$out/licences/FFmpeg-COPYING.LGPLv2.1.txt"
cp "$work/ffmpeg-$FFMPEG_VERSION/LICENSE.md" "$out/licences/FFmpeg-LICENSE.md"
cp "$scripts/../LICENSE" "$out/licences/convertit-heif-LICENSE.txt"
# The MinGW runtime, winpthreads and libgcc are linked in statically; their terms come with
# the toolchain.
for package in mingw-w64-common gcc-mingw-w64-base; do
  cp "${CONVERTIT_DOC_ROOT:-/usr/share/doc}/$package/copyright" "$out/licences/$package-copyright.txt"
done

(cd "$work" && zip -q -X -r "$out/$name.zip" "$name")
cp "$0" "$out/sources/build_heif.sh"
cp "$helper" "$out/sources/"
cp "$scripts/ffmpeg-release-key.asc" "$scripts/ffmpeg_notices.py" "$out/sources/"
{
  echo "Convertit HEIC and AVIF helper $name"
  echo
  echo "libheif $LIBHEIF_VERSION  sha256 $LIBHEIF_SHA256"
  echo "dav1d $DAV1D_VERSION  sha256 $DAV1D_SHA256"
  echo "FFmpeg $FFMPEG_VERSION  sha256 $FFMPEG_SHA256  signed by $FFMPEG_KEY"
  echo
  echo "Toolchain:"
  $CC --version | head -1
  dpkg-query -W -f '${Package} ${Version}\n' mingw-w64 mingw-w64-common gcc-mingw-w64-x86-64-posix \
    g++-mingw-w64-x86-64-posix nasm meson cmake ninja-build 2>/dev/null || true
  echo
  echo "FFmpeg configure:"
  printf '  %s\n' "${ffmpeg_configure[@]}"
  echo "dav1d meson: --default-library static -Dbitdepths=8,16 -Denable_asm=true, no tools"
  echo "libheif cmake:"
  printf '  %s\n' "${libheif_options[@]}"
  echo
  echo "Files (size, SHA-256):"
  file=$work/$name/bin/convertit-heif.exe
  echo "  convertit-heif.exe $(stat -c %s "$file") $(sha256sum "$file" | cut -d' ' -f1)"
  echo "  $name.zip $(stat -c %s "$out/$name.zip") $(sha256sum "$out/$name.zip" | cut -d' ' -f1)"
} > "$out/BUILD-INFO.txt"
cp "$out/BUILD-INFO.txt" "$out/sources/"
cat "$out/BUILD-INFO.txt"
