#!/usr/bin/env bash
# Build the pinned cyanrip for Linux and lay it out for the installers
# (decision 0009):
#
#   <out>/tools/cyanrip        the program; finds its libraries in tools/lib
#   <out>/tools/lib/*.so*      FFmpeg (a small LGPL build) and the libraries
#                              cyanrip links to that a distro may not have
#   <out>/licences/...         where each bundled library comes from
#
#   scripts/build-cyanrip-linux.sh [out]     (default: tools/bin/linux-x64)
#
# Versions and checksums come from tools/versions.toml. CI runs this on
# Ubuntu 22.04 (old glibc, so the result runs on newer distros) after
# installing: build-essential meson ninja-build nasm pkg-config
# libcdio-dev libcdio-paranoia-dev libmusicbrainz5-dev libcurl4-openssl-dev.
# Without nasm FFmpeg is built without assembly (slower, still correct).
set -euo pipefail

root=$(cd "$(dirname "$0")/.." && pwd)
out=$(realpath -m "${1:-$root/tools/bin/linux-x64}")
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

pin() { # pin <section> <key>
    python3 -c 'import sys, tomllib
d = tomllib.load(open(sys.argv[1], "rb"))
print(d[sys.argv[2]][sys.argv[3]])' "$root/tools/versions.toml" "$1" "$2"
}

fetch() { # fetch <url> <sha256> <file>
    curl -fsSL -A sloppy-build -o "$3" "$1"
    echo "$2  $3" | sha256sum -c --quiet
    echo "fetched $(basename "$3") (SHA-256 ok)"
}

jobs=$(nproc)
prefix="$work/prefix"

# FFmpeg: shared libraries with only what cyanrip uses for FLAC rips. Each
# finds the others in its own folder ($ORIGIN), as the AppImage tool checks.
fetch "$(pin ffmpeg source_url)" "$(pin ffmpeg source_sha256)" "$work/ffmpeg.tar.xz"
mkdir "$work/ffmpeg" && tar xJf "$work/ffmpeg.tar.xz" -C "$work/ffmpeg" --strip-components=1
asm=()
command -v nasm >/dev/null || asm=(--disable-x86asm)
(
    cd "$work/ffmpeg"
    ./configure --prefix="$prefix" --enable-shared --disable-static \
        --disable-programs --disable-doc --disable-network --disable-autodetect \
        --disable-everything --disable-avdevice --disable-swscale \
        --enable-avcodec --enable-avformat --enable-avfilter --enable-swresample \
        --enable-encoder=flac,pcm_s16le,pcm_s16be,pcm_s32le,pcm_s32be,pcm_f64le,pcm_f64be \
        --enable-muxer=flac,wav \
        --enable-protocol=file \
        --enable-filter=abuffer,abuffersink,aformat,anull,anullsink,aresample,aemphasis,ebur128,hdcd \
        "${asm[@]}" >/dev/null
    # configure evaluates its arguments, so $ORIGIN goes into the makefile
    # afterwards. FFmpeg's makefiles expand it twice ($$$$ -> $$ -> $);
    # the quotes keep the shell off it.
    echo "LDSOFLAGS += '-Wl,--disable-new-dtags,-rpath,\$\$\$\$ORIGIN'" >>ffbuild/config.mak
    make -s -j"$jobs" >/dev/null 2>"$work/ffmpeg.log" || { tail -40 "$work/ffmpeg.log"; exit 1; }
    make -s install >/dev/null 2>>"$work/ffmpeg.log"
)
echo "built FFmpeg $(pin ffmpeg version)"

# cyanrip, linked so that it looks for libraries in tools/lib first. The
# old-style RPATH (not RUNPATH) also covers the libraries' own dependencies.
fetch "$(pin cyanrip source_url)" "$(pin cyanrip source_sha256)" "$work/cyanrip.tar.gz"
mkdir "$work/cyanrip" && tar xzf "$work/cyanrip.tar.gz" -C "$work/cyanrip"
src=$(dirname "$(find "$work/cyanrip" -name meson.build -path '*/meson.build' | sort | head -1)")
PKG_CONFIG_PATH="$prefix/lib/pkgconfig" meson setup "$work/build" "$src" \
    --buildtype=release \
    -Dc_link_args="-Wl,--disable-new-dtags,-rpath,\$ORIGIN/lib" >/dev/null
ninja -C "$work/build" >/dev/null
# Installing drops the build folder from its library path.
DESTDIR="$work/staged" meson install -C "$work/build" --quiet >/dev/null
echo "built cyanrip $(pin cyanrip version)"

# Lay out, with every library a distro may lack. Left out: glibc and the
# compiler runtime, which every distro has in a newer, compatible version.
rm -rf "$out/tools/cyanrip" "$out/tools/lib"
mkdir -p "$out/tools/lib" "$out/licences"
find "$work/staged" -type f -name cyanrip -exec cp {} "$out/tools/cyanrip" \;
system='^(libc|libm|libdl|librt|libpthread|libresolv|ld-linux.*|libstdc\+\+|libgcc_s)\.so'
LD_LIBRARY_PATH="$prefix/lib" ldd "$out/tools/cyanrip" | awk '/=> \// {print $1, $3}' |
    while read -r name path; do
        name=$(basename "$name")
        [[ $name =~ $system ]] && continue
        cp -L "$path" "$out/tools/lib/$name"
    done
chmod 755 "$out/tools/cyanrip"
strip --strip-unneeded "$out/tools/cyanrip" "$out"/tools/lib/* 2>/dev/null || true

# Where the bundled libraries come from, for the licences folder.
{
    echo "cyanrip $(pin cyanrip version) ($(pin cyanrip licence)), built from $(pin cyanrip source_url)"
    echo "with FFmpeg $(pin ffmpeg version) ($(pin ffmpeg licence)), built from $(pin ffmpeg source_url)"
    echo "(configured without GPL or non-free parts)."
    echo
    echo "Libraries in tools/lib, with the distribution package each came from:"
    for f in "$out"/tools/lib/*; do
        name=$(basename "$f")
        pkg=$(dpkg -S "$name" 2>/dev/null | head -1 | cut -d: -f1 || true)
        case $name in libav* | libsw*) pkg="FFmpeg, built above" ;; esac
        echo "  $name  ${pkg:-from the build system}"
    done
    echo
    echo "libcdio and libcdio-paranoia are GPL-3.0-or-later; libmusicbrainz5 is"
    echo "LGPL-2.1-or-later. The source of every Ubuntu package is at"
    echo "https://launchpad.net/ubuntu/+source/<package>."
} >"$out/licences/cyanrip-libraries.txt"

# It must start with no help from the build environment.
env -u LD_LIBRARY_PATH "$out/tools/cyanrip" -V | head -1
missing=$(env -u LD_LIBRARY_PATH ldd "$out/tools/cyanrip" | grep 'not found' || true)
[[ -z $missing ]] || { echo "missing libraries: $missing" >&2; exit 1; }
du -sh "$out/tools/cyanrip" "$out/tools/lib"
