#!/usr/bin/env bash
# Builds the Linux package, `package/out/Thalvi-in-Blood_VERSION_linux-x86_64.tar.gz`. See "Packages" in the README.
#
# Needs what both programs need to build (README), Rust, `patchelf`, and
#   BLOOD_SOURCE  Blood's source at the pinned commit, where the settings window is built as a member of its workspace
#   WGPU          the unpacked wgpu-native release
# or THALVI_SETTINGS, the path of a settings window that is already built, with WGPU for its library.
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
blood=$(dirname "$here")
out=$here/out
stage=$out/linux/thalvi-blood
: "${WGPU:?WGPU names the unpacked wgpu-native release}"

version=$(sed -nE 's/.*const VERSION: str = "([^"]+)".*/\1/p' "$blood/start.blood")
[[ $version =~ ^[0-9]+\.[0-9]+\.[0-9]+(-dev\.[0-9]+)?$ ]] || { echo "start.blood names no version such as 1.2.3 or 1.2.3-dev.4" >&2; exit 1; }
command -v patchelf >/dev/null || { echo "patchelf is missing" >&2; exit 1; }

rm -rf "$out/linux"
mkdir -p "$stage/lib" "$stage/licenses"
(cd "$blood" && blood build thalvi.main --release -o "$stage/thalvi")
# TinyASR, which `thalvi` loads from beside itself. Cargo.lock pins its commit.
cargo build --release --locked --manifest-path "$blood/tinyasr/Cargo.toml" --target-dir "$out/tinyasr"
cp "$out/tinyasr/release/libtinyasr.so" "$stage/"

if [[ -z ${THALVI_SETTINGS:-} ]]; then
    : "${BLOOD_SOURCE:?BLOOD_SOURCE names the source of Blood, or THALVI_SETTINGS a settings window that is already built}"
    # Blood refuses headers outside a package it fetched, and `ui` needs those of the unpacked wgpu-native.
    member=$BLOOD_SOURCE/pkg/thalvi_settings
    rm -rf "$member"
    cp -r "$blood/settings" "$member"
    cp -r "$WGPU/include/webgpu" "$BLOOD_SOURCE/pkg/ui/linux/"
    rm -f "$member/package.lock"
    sed -E -i 's/, source: \.Git \{[^}]*\}//; s/, allow_callbacks: \[[^]]*\]//' "$member/package.blood"
    (cd "$member" && LIBRARY_PATH=$WGPU/lib blood build thalvi_settings.main --release -o "$stage/thalvi-settings")
else
    cp "$THALVI_SETTINGS" "$stage/thalvi-settings"
fi

# Every desktop has these, and they belong to its kernel, graphics driver, sound server or session, so a copy could do harm.
host='^(ld-linux.*|lib(c|m|dl|rt|pthread|resolv|atomic|gcc_s|stdc\+\+|asound|systemd|cap|gcrypt|gpg-error|lz4|lzma|zstd|z|wayland-client|ffi|vulkan|freetype|harfbuzz|graphite2|glib-2\.0|pcre2-8|fontconfig|expat|png16|bz2|brotlidec|brotlicommon|xkbcommon|xkbcommon-x11|xcb.*|Xau|Xdmcp|X11.*|bsd|md))\.so.*$'
missing=0
while read -r soname _ path _; do
    [[ $soname =~ $host || $soname == linux-vdso* || $soname == /* ]] && continue
    if [[ $path != /* ]]; then echo "$soname was not found" >&2; missing=1; continue; fi
    cp -L "$path" "$stage/lib/$soname"
done < <(LD_LIBRARY_PATH=$WGPU/lib ldd "$stage/thalvi" "$stage/thalvi-settings" | sed -n 's/^\t//p' | sort -u)
((missing == 0)) || exit 1
# Found beside the programs, without a variable that every program they start would inherit.
# shellcheck disable=SC2016 # the loader expands $ORIGIN
patchelf --set-rpath '$ORIGIN/lib' "$stage/thalvi" "$stage/thalvi-settings"

cp "$here/linux/install" "$here/linux/uninstall" "$here/linux/switch" "$stage/"
chmod 755 "$stage/install" "$stage/uninstall" "$stage/switch"
cp "$blood/../crates/thalvi-app/icons/icon.png" "$stage/thalvi-blood.png"
cp "$blood/../LICENSE" "$stage/licenses/thalvi.txt"
cp "$blood/LICENSE-webrtc" "$stage/licenses/webrtc.txt"
cp "$blood/tinyasr/LICENSE" "$stage/licenses/tinyasr.txt"
for license in "$WGPU"/LICENSE*; do [[ -f $license ]] && cp "$license" "$stage/licenses/wgpu-native-$(basename "$license").txt"; done
compgen -G "$stage/licenses/wgpu-native-*" >/dev/null || echo "warning: $WGPU has no LICENSE files, which wgpu-native's release leaves out: add them from its repository before publishing" >&2
if [[ -n ${BLOOD_SOURCE:-} ]]; then cp "$BLOOD_SOURCE/LICENSE" "$stage/licenses/blood.txt"; fi

package=$out/Thalvi-in-Blood_${version}_linux-x86_64.tar.gz
# Modes that do not depend on the umask here.
tar -C "$out/linux" --owner=0 --group=0 --mode=u=rwX,go=rX -czf "$package" thalvi-blood
echo "$package: $(stat -c %s "$package") bytes"
