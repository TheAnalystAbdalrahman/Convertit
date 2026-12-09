#!/usr/bin/env bash
# Build Convertit's FFmpeg engine: a minimal LGPL-2.1-or-later ffmpeg.exe and ffprobe.exe for
# Windows x64, with LAME for MP3, libass for subtitles and no network code. See
# docs/architecture/ffmpeg-packaging.md sections 4 to 7 and docs/architecture/subtitles.md.
# Runs on Ubuntu 24.04 with mingw-w64, nasm, make, meson, ninja, pkg-config, curl, gpg, zip and
# python3.
#
# Usage: scripts/build_ffmpeg.sh OUT_DIR BUILD_NUMBER
#
# OUT_DIR receives:
#   convertit-ffmpeg-<version>-<n>-win64.zip   <name>/bin/ffmpeg.exe and ffprobe.exe, the layout
#                                              scripts/prepare_dev_media_engine.py reads
#   sources/                                   the exact source tarballs, this script and
#                                              ffmpeg_notices.py, the signing key and the build
#                                              record: the source offer
#   licences/                                  the licence texts the installer must ship
#   BUILD-INFO.txt                             configure line, toolchain and file checksums
set -euo pipefail

FFMPEG_VERSION=9.1
FFMPEG_SHA256=1a4d394ae63d190a526cd052eb4415c156b5c5e2df37efab41a7de0b8fde2433
# FFmpeg's release signing key; scripts/ffmpeg-release-key.asc holds it.
FFMPEG_KEY=FCF986EA15E6E293A5644F10B4322F04D67658D8
LAME_VERSION=3.100
LAME_SHA256=ddfe36cab873794038ae2c1210557ad34857a4b6bdc515785d1da9e175b1da1e
# Subtitles (docs/architecture/subtitles.md section 3): libass, and what it draws text with.
FREETYPE_VERSION=2.15.0
FREETYPE_SHA256=93cd47eb719c325107f2d3cf087d06299e944c3b48a40b55537302304dea1dd5
HARFBUZZ_VERSION=15.2.0
HARFBUZZ_SHA256=e2ec49090744383cdbe7df808c1cedaafba06a97be8dc4211fe546ba585f12cb
FRIBIDI_VERSION=1.0.18
FRIBIDI_SHA256=1de5e8073d035388b71d0b2d452b1da1f8caeea8a7702997b401fe1b6250727f
LIBASS_VERSION=0.17.5
LIBASS_SHA256=2dca25c0e0c837ddf00b52011b3f82cac1e4ddd3ad018227806b0c2288864acc
HOST=x86_64-w64-mingw32

out=$(realpath -m "${1:?usage: build_ffmpeg.sh OUT_DIR BUILD_NUMBER}")
build_number=${2:?usage: build_ffmpeg.sh OUT_DIR BUILD_NUMBER}
[[ $build_number =~ ^[1-9][0-9]*$ ]] || { echo "BUILD_NUMBER must be a positive integer" >&2; exit 2; }
name=convertit-ffmpeg-$FFMPEG_VERSION-$build_number-win64
scripts=$(cd "$(dirname "$0")" && pwd)
if [[ -e $out ]]; then
  echo "$out already exists; choose a new folder" >&2
  exit 2
fi
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
prefix=$work/prefix
mkdir -p "$out/sources" "$out/licences" "$prefix"

fetch() { # url file sha256
  curl --proto '=https' --tlsv1.2 -fsSL --retry 3 -o "$out/sources/$2" "$1"
  echo "$3  $out/sources/$2" | sha256sum --check --strict
}
fetch "https://ffmpeg.org/releases/ffmpeg-$FFMPEG_VERSION.tar.xz" "ffmpeg-$FFMPEG_VERSION.tar.xz" "$FFMPEG_SHA256"
curl --proto '=https' --tlsv1.2 -fsSL --retry 3 -o "$out/sources/ffmpeg-$FFMPEG_VERSION.tar.xz.asc" \
  "https://ffmpeg.org/releases/ffmpeg-$FFMPEG_VERSION.tar.xz.asc"
fetch "https://downloads.sourceforge.net/project/lame/lame/$LAME_VERSION/lame-$LAME_VERSION.tar.gz" \
  "lame-$LAME_VERSION.tar.gz" "$LAME_SHA256"
fetch "https://download.savannah.gnu.org/releases/freetype/freetype-$FREETYPE_VERSION.tar.xz" \
  "freetype-$FREETYPE_VERSION.tar.xz" "$FREETYPE_SHA256"
fetch "https://github.com/harfbuzz/harfbuzz/releases/download/$HARFBUZZ_VERSION/harfbuzz-$HARFBUZZ_VERSION.tar.xz" \
  "harfbuzz-$HARFBUZZ_VERSION.tar.xz" "$HARFBUZZ_SHA256"
fetch "https://github.com/fribidi/fribidi/releases/download/v$FRIBIDI_VERSION/fribidi-$FRIBIDI_VERSION.tar.xz" \
  "fribidi-$FRIBIDI_VERSION.tar.xz" "$FRIBIDI_SHA256"
fetch "https://github.com/libass/libass/releases/download/$LIBASS_VERSION/libass-$LIBASS_VERSION.tar.xz" \
  "libass-$LIBASS_VERSION.tar.xz" "$LIBASS_SHA256"

# The tarball's SHA-256 is pinned above; the signature also ties it to FFmpeg's release key.
export GNUPGHOME=$work/gnupg
mkdir -m 700 "$GNUPGHOME"
gpg --batch --quiet --import "$scripts/ffmpeg-release-key.asc"
status=$(gpg --batch --status-fd 1 --verify "$out/sources/ffmpeg-$FFMPEG_VERSION.tar.xz.asc" \
  "$out/sources/ffmpeg-$FFMPEG_VERSION.tar.xz" 2>/dev/null)
grep -q "^\[GNUPG:\] VALIDSIG $FFMPEG_KEY " <<<"$status" || {
  echo "ffmpeg-$FFMPEG_VERSION.tar.xz is not signed by FFmpeg's release key" >&2
  exit 1
}

jobs=$(nproc)
tar -xzf "$out/sources/lame-$LAME_VERSION.tar.gz" -C "$work"
(
  cd "$work/lame-$LAME_VERSION"
  ./configure --host=$HOST --prefix="$prefix" --enable-static --disable-shared \
    --disable-frontend --disable-decoder --disable-gtktest
  make -j"$jobs"
  make install
)

# FreeType draws glyphs; built without the libraries it can use for compressed and colour fonts.
tar -xJf "$out/sources/freetype-$FREETYPE_VERSION.tar.xz" -C "$work"
(
  cd "$work/freetype-$FREETYPE_VERSION"
  PKG_CONFIG_LIBDIR="$prefix/lib/pkgconfig" ./configure --host=$HOST --prefix="$prefix" \
    --enable-static --disable-shared --without-zlib --without-bzip2 --without-png \
    --without-harfbuzz --without-brotli --without-librsvg
  make -j"$jobs"
  make install
)
# HarfBuzz and FriBiDi are built with Meson; this cross file points it at the mingw-w64 tools.
cat > "$work/cross.txt" <<CROSS
[binaries]
c = '$HOST-gcc'
cpp = '$HOST-g++'
ar = '$HOST-ar'
strip = '$HOST-strip'
windres = '$HOST-windres'
pkg-config = 'pkg-config'

[properties]
pkg_config_libdir = '$prefix/lib/pkgconfig'

[host_machine]
system = 'windows'
cpu_family = 'x86_64'
cpu = 'x86_64'
endian = 'little'
CROSS
meson_build() { # source-dir option...
  local src=$1
  shift
  meson setup "$src/build" "$src" --cross-file "$work/cross.txt" --prefix="$prefix" \
    --libdir=lib --buildtype=release --default-library=static --wrap-mode=nodownload "$@"
  meson compile -C "$src/build"
  meson install -C "$src/build"
}
# HarfBuzz shapes text, with FreeType's fonts and nothing else.
tar -xJf "$out/sources/harfbuzz-$HARFBUZZ_VERSION.tar.xz" -C "$work"
meson_build "$work/harfbuzz-$HARFBUZZ_VERSION" -Dfreetype=enabled -Dglib=disabled -Dgobject=disabled \
  -Dcairo=disabled -Dchafa=disabled -Dicu=disabled -Dgraphite2=disabled -Dgdi=disabled \
  -Ddirectwrite=disabled -Dcoretext=disabled -Dtests=disabled -Dintrospection=disabled \
  -Ddocs=disabled -Dutilities=disabled
# FriBiDi orders right-to-left text: the library only.
tar -xJf "$out/sources/fribidi-$FRIBIDI_VERSION.tar.xz" -C "$work"
meson_build "$work/fribidi-$FRIBIDI_VERSION" -Ddocs=false -Dbin=false -Dtests=false
# libass finds fonts through Windows' DirectWrite only: no fontconfig, nothing downloaded.
tar -xJf "$out/sources/libass-$LIBASS_VERSION.tar.xz" -C "$work"
(
  cd "$work/libass-$LIBASS_VERSION"
  PKG_CONFIG_LIBDIR="$prefix/lib/pkgconfig" ./configure --host=$HOST --prefix="$prefix" \
    --enable-static --disable-shared --disable-fontconfig --disable-libunibreak \
    --enable-directwrite --disable-coretext --disable-require-system-font-provider
  make -j"$jobs"
  make install
)

# docs/architecture/ffmpeg-packaging.md section 5. Everything else stays off.
configure=(
  --prefix="$prefix" --target-os=mingw32 --arch=x86_64 --cross-prefix=$HOST-
  --pkg-config=pkg-config --pkg-config-flags=--static
  --enable-static --disable-shared --disable-debug --disable-doc
  --disable-everything --disable-autodetect --disable-network --enable-w32threads
  --disable-ffplay --enable-indev=lavfi
  --enable-ffmpeg --enable-ffprobe --enable-libmp3lame
  # Subtitles (docs/architecture/subtitles.md): Convertit converts text encodings itself.
  --enable-libass --disable-iconv
  # H.264 through Windows' own encoder (docs/architecture/video-encoding.md); mfplat.dll is
  # loaded when the encoder starts, so the programs still run without Media Foundation.
  --enable-mediafoundation
  --extra-cflags="-I$prefix/include" --extra-ldflags="-L$prefix/lib -static"
  --enable-protocol=file,pipe
  --enable-demuxer=mov,wav,mp3,aac,ac3,eac3,concat,flac,matroska
  --enable-demuxer=srt,ass,webvtt
  --enable-muxer=mp4,ipod,mov,mp3,wav,null,pcm_s16le,flac,webm
  --enable-muxer=srt,ass,webvtt,matroska
  --enable-decoder=aac,mp3,mp3float,alac,flac,opus,vorbis,ac3,eac3
  --enable-decoder=h264,hevc,mpeg4,vp8,vp9,wrapped_avframe
  --enable-decoder=pcm_u8,pcm_s16le,pcm_s16be,pcm_s24le,pcm_s24be,pcm_s32le,pcm_s32be
  --enable-decoder=pcm_f32le,pcm_f32be,pcm_f64le,pcm_f64be,pcm_alaw,pcm_mulaw
  --enable-decoder=adpcm_ms,adpcm_ima_wav
  --enable-decoder=ass,ssa,subrip,movtext,webvtt,pgssub,dvdsub,dvbsub
  --enable-parser=aac,ac3,mpegaudio,h264,hevc,mpeg4video,vp9,av1,opus,flac,vorbis
  --enable-bsf=aac_adtstoasc,h264_mp4toannexb,hevc_mp4toannexb,extract_extradata,vp9_superframe
  --enable-encoder=libmp3lame,aac,pcm_s16le,flac,mpeg4,h264_mf
  --enable-encoder=subrip,ass,webvtt,movtext
  --enable-filter=aresample,aformat,anull,null,format,scale
  --enable-filter=atrim,trim,asetpts,setpts
  --enable-filter=subtitles,overlay
  --enable-filter=sine,aevalsrc,anoisesrc,testsrc,testsrc2,color
)
# What configure enables itself because the components above need it (section 5): MPEG-4's
# decoder and encoder are built on H.263's, the VP9 decoder splits superframes, the ffmpeg
# program needs these filters to rotate video and merge alpha planes, and the Matroska muxer
# (for subtitle test fixtures) merges PGS segments.
implied=(
  --enable-decoder=h263 --enable-encoder=h263 --enable-bsf=vp9_superframe_split,pgs_frame_merge
  --enable-filter=alphamerge,crop,hflip,rotate,transpose,vflip
)
# One line per component, as config_components.h names it: CONFIG_<NAME>_<KIND>.
components() {
  local option kind component names
  for option in "$@"; do
    [[ $option =~ ^--enable-(protocol|indev|demuxer|muxer|decoder|encoder|parser|bsf|filter)=(.*)$ ]] || continue
    kind=${BASH_REMATCH[1]^^}
    IFS=, read -ra names <<<"${BASH_REMATCH[2]}"
    for component in "${names[@]}"; do echo "CONFIG_${component^^}_$kind"; done
  done | sort -u
}
tar -xJf "$out/sources/ffmpeg-$FFMPEG_VERSION.tar.xz" -C "$work"
(
  cd "$work/ffmpeg-$FFMPEG_VERSION"
  PKG_CONFIG_PATH="$prefix/lib/pkgconfig" ./configure "${configure[@]}"
  # configure silently drops a name it does not know, and enables what the listed components
  # need, so the enabled components must be exactly the list and the dependencies named above.
  expected=$(components "${configure[@]}" "${implied[@]}")
  enabled=$(sed -nE 's/^#define (CONFIG_[A-Z0-9_]+_(PROTOCOL|INDEV|OUTDEV|DEMUXER|MUXER|DECODER|ENCODER|HWACCEL|PARSER|BSF|FILTER)) 1$/\1/p' \
    config_components.h | sort -u)
  if [[ $enabled != "$expected" ]]; then
    echo "configure's components differ from the list (<: listed but off, >: on but not listed):" >&2
    diff <(echo "$expected") <(echo "$enabled") >&2 || true
    exit 1
  fi
  make -j"$jobs"
  # The notices of compiled code under other terms, such as the IJG's; any GPL code stops here.
  python3 "$scripts/ffmpeg_notices.py" . "$out/licences/FFmpeg-NOTICES.txt"
  mkdir -p "$work/$name/bin"
  for program in ffmpeg ffprobe; do
    $HOST-strip -o "$work/$name/bin/$program.exe" "$program.exe"
  done
  cp COPYING.LGPLv2.1 "$out/licences/FFmpeg-COPYING.LGPLv2.1.txt"
  cp LICENSE.md "$out/licences/FFmpeg-LICENSE.md"
)
cp "$work/lame-$LAME_VERSION/COPYING" "$out/licences/LAME-COPYING.txt"
cp "$work/lame-$LAME_VERSION/README" "$out/licences/LAME-README.txt"
cp "$work/freetype-$FREETYPE_VERSION/docs/FTL.TXT" "$out/licences/FreeType-FTL.txt"
cp "$work/freetype-$FREETYPE_VERSION/LICENSE.TXT" "$out/licences/FreeType-LICENSE.txt"
cp "$work/harfbuzz-$HARFBUZZ_VERSION/COPYING" "$out/licences/HarfBuzz-COPYING.txt"
cp "$work/fribidi-$FRIBIDI_VERSION/COPYING" "$out/licences/FriBiDi-COPYING.txt"
cp "$work/libass-$LIBASS_VERSION/COPYING" "$out/licences/libass-COPYING.txt"
# The MinGW runtime and libgcc are linked in statically; their terms come with the toolchain.
for package in mingw-w64-common gcc-mingw-w64-base; do
  cp "/usr/share/doc/$package/copyright" "$out/licences/$package-copyright.txt"
done

# Only Windows' own DLLs may be imported, so the engine runs from a bare folder. libass's
# DirectWrite font lookup links gdi32.dll, and loads dwrite.dll itself when it starts.
for program in ffmpeg ffprobe; do
  imports=$($HOST-objdump -p "$work/$name/bin/$program.exe" | awk '/DLL Name:/ {print tolower($3)}' | sort -u)
  unexpected=$(grep -vxE 'kernel32\.dll|user32\.dll|gdi32\.dll|advapi32\.dll|bcrypt\.dll|ole32\.dll|shell32\.dll|shlwapi\.dll|msvcrt\.dll|psapi\.dll|ws2_32\.dll|api-ms-win-[a-z0-9-]+\.dll' <<<"$imports" || true)
  if [[ -n $unexpected ]]; then
    echo "$program.exe imports DLLs that do not come with Windows: $unexpected" >&2
    exit 1
  fi
done

(cd "$work" && zip -q -X -r "$out/$name.zip" "$name")
cp "$0" "$out/sources/build_ffmpeg.sh"
cp "$scripts/ffmpeg_notices.py" "$out/sources/"
cp "$scripts/ffmpeg-release-key.asc" "$out/sources/"
{
  echo "Convertit FFmpeg engine $name"
  echo
  echo "FFmpeg $FFMPEG_VERSION  sha256 $FFMPEG_SHA256  signed by $FFMPEG_KEY"
  echo "LAME $LAME_VERSION  sha256 $LAME_SHA256"
  echo "FreeType $FREETYPE_VERSION  sha256 $FREETYPE_SHA256"
  echo "HarfBuzz $HARFBUZZ_VERSION  sha256 $HARFBUZZ_SHA256"
  echo "FriBiDi $FRIBIDI_VERSION  sha256 $FRIBIDI_SHA256"
  echo "libass $LIBASS_VERSION  sha256 $LIBASS_SHA256"
  echo
  echo "Toolchain:"
  $HOST-gcc --version | head -1
  dpkg-query -W -f '${Package} ${Version}\n' mingw-w64 mingw-w64-common gcc-mingw-w64-x86-64-posix \
    gcc-mingw-w64-x86-64-win32 g++-mingw-w64-x86-64-posix g++-mingw-w64-x86-64-win32 nasm meson ninja-build 2>/dev/null || true
  echo
  echo "FFmpeg configure:"
  printf '  %s\n' "${configure[@]}"
  echo
  echo "Files (size, SHA-256):"
  for program in ffmpeg ffprobe; do
    file=$work/$name/bin/$program.exe
    echo "  $program.exe $(stat -c %s "$file") $(sha256sum "$file" | cut -d' ' -f1)"
  done
  echo "  $name.zip $(stat -c %s "$out/$name.zip") $(sha256sum "$out/$name.zip" | cut -d' ' -f1)"
} > "$out/BUILD-INFO.txt"
cp "$out/BUILD-INFO.txt" "$out/sources/"
cat "$out/BUILD-INFO.txt"
