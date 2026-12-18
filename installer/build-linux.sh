#!/usr/bin/env bash
# Build the Linux release binary and package it (run on Linux):
#   dist/fieldlink_<version>_<arch>.deb            Debian / Ubuntu / Raspberry Pi OS
#   dist/fieldlink-<version>-linux-<arch>.tar.gz   any distribution (contains install.sh)
# Needs Rust and, for the .deb, dpkg-deb. Set TARGET to cross-build (e.g.
# aarch64-unknown-linux-gnu); the default is the host.
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
cd "$root"

version="$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n1)"
target="${TARGET:-}"
if [ -n "$target" ]; then
    cargo build --release --locked -p fieldlink-ide --target "$target"
    out="target/$target/release"
else
    cargo build --release --locked -p fieldlink-ide
    out="target/release"
fi
case "${target:-$(uname -m)}" in
    x86_64*) deb_arch=amd64; tar_arch=x86_64 ;;
    aarch64*) deb_arch=arm64; tar_arch=aarch64 ;;
    armv7*|arm*) deb_arch=armhf; tar_arch=armv7 ;;
    *) echo "unknown architecture ${target:-$(uname -m)}" >&2; exit 1 ;;
esac

# PNG icons written by crates/ide/build.rs: the newest build-script output folder
# holding them (build/fieldlink-ide/<hash>/out, or build/fieldlink-ide-<hash>/out
# with older Cargo).
icon="$(find "$out/build" -name fieldlink-256.png -path "*fieldlink-ide*" -printf "%T@ %p\n" 2>/dev/null \
    | sort -rn | head -n1 | cut -d" " -f2-)" || true
icons="$(dirname "${icon:-.}")"
[ -n "$icon" ] || icons=""
[ -n "$icons" ] || { echo "icons not found under $out/build" >&2; exit 1; }

mkdir -p dist
stage="$(mktemp -d)"
trap 'rm -rf "$stage"' EXIT

# Lay out the files under a prefix (/usr for the .deb, ~/.local for install.sh).
install_tree() {
    local dest="$1"
    install -Dm755 "$out/fieldlink" "$dest/bin/fieldlink"
    install -Dm644 installer/linux/fieldlink.desktop "$dest/share/applications/fieldlink.desktop"
    install -Dm644 installer/linux/fieldlink-mime.xml "$dest/share/mime/packages/fieldlink.xml"
    for s in 16 24 32 48 64 128 256; do
        install -Dm644 "$icons/fieldlink-$s.png" "$dest/share/icons/hicolor/${s}x${s}/apps/fieldlink.png"
    done
    install -Dm644 README.md "$dest/share/doc/fieldlink/README.md"
}

# ---- .deb -------------------------------------------------------------------
if command -v dpkg-deb >/dev/null; then
    pkg="$stage/deb"
    install_tree "$pkg/usr"
    mkdir -p "$pkg/DEBIAN"
    size="$(du -sk "$pkg/usr" | cut -f1)"
    cat > "$pkg/DEBIAN/control" <<EOF
Package: fieldlink
Version: $version
Architecture: $deb_arch
Maintainer: FieldLink <noreply@users.noreply.github.com>
Installed-Size: $size
Depends: libc6, libgcc-s1, libcap2-bin
Recommends: libxkbcommon0, libvulkan1, mesa-vulkan-drivers | libegl1, xdg-desktop-portal
Suggests: xdg-desktop-portal-gtk | xdg-desktop-portal-kde
Section: electronics
Priority: optional
Homepage: https://github.com/gbilodeau007/fieldlink
Description: Industrial Ethernet IO controller and IDE
 Loads GSDML device descriptions, configures IO devices and drives, connects
 to them over raw Ethernet, shows input data and sends test output values.
 The package grants /usr/bin/fieldlink the CAP_NET_RAW capability so it can
 use raw Ethernet without running as root.
EOF
    cat > "$pkg/DEBIAN/postinst" <<'EOF'
#!/bin/sh
set -e
if [ "$1" = "configure" ]; then
    # Raw Ethernet (AF_PACKET) without root.
    setcap cap_net_raw+ep /usr/bin/fieldlink || \
        echo "fieldlink: could not set CAP_NET_RAW; run: sudo setcap cap_net_raw+ep /usr/bin/fieldlink" >&2
fi
exit 0
EOF
    chmod 755 "$pkg/DEBIAN/postinst"
    deb="dist/fieldlink_${version}_${deb_arch}.deb"
    dpkg-deb --root-owner-group --build "$pkg" "$deb" >/dev/null
    echo "Debian package: $root/$deb ($(du -h "$deb" | cut -f1))"
else
    echo "dpkg-deb not found: skipping the .deb"
fi

# ---- tarball ----------------------------------------------------------------
name="fieldlink-$version-linux-$tar_arch"
tdir="$stage/$name"
install_tree "$tdir/files"
cat > "$tdir/install.sh" <<'EOF'
#!/usr/bin/env bash
# Install FieldLink for the current user (~/.local), or system-wide with --system
# (/usr/local, needs sudo). Then grant raw Ethernet access (asks for sudo).
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
if [ "${1:-}" = "--system" ]; then prefix=/usr/local; sudo=sudo; else prefix="$HOME/.local"; sudo=; fi
$sudo mkdir -p "$prefix"
$sudo cp -r "$here/files/." "$prefix/"
command -v update-mime-database >/dev/null && $sudo update-mime-database "$prefix/share/mime" || true
command -v update-desktop-database >/dev/null && $sudo update-desktop-database -q "$prefix/share/applications" || true
echo "Installed $prefix/bin/fieldlink"
echo "Granting raw Ethernet access (CAP_NET_RAW):"
sudo setcap cap_net_raw+ep "$prefix/bin/fieldlink" || \
    echo "Could not set CAP_NET_RAW; FieldLink's simulation works, real devices need it."
case ":$PATH:" in *":$prefix/bin:"*) ;; *) echo "Note: $prefix/bin is not on your PATH." ;; esac
EOF
chmod 755 "$tdir/install.sh"
cp README.md "$tdir/README.md"
tarball="dist/$name.tar.gz"
tar -C "$stage" -czf "$tarball" "$name"
echo "Tarball: $root/$tarball ($(du -h "$tarball" | cut -f1))"
