#!/usr/bin/env bash
# Builds dist/pluck_<version>_<arch>.deb from a release build.
#   bash packaging/build-deb.sh [dest-dir]
set -euo pipefail

PROJECT_DIR="$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)"
DEST_DIR="${1:-$PROJECT_DIR/dist}"
APP_ID=io.github.SpiderX09.Pluck
VERSION="$(sed -n 's/^version = "\(.*\)"/\1/p' "$PROJECT_DIR/Cargo.toml" | head -n1)"
ARCH="$(dpkg --print-architecture)"

for tool in cargo dpkg-deb dpkg-shlibdeps; do
    command -v "$tool" >/dev/null 2>&1 || { echo "$tool is required" >&2; exit 1; }
done

# The key that signs the apt repository. The tests use one of their own.
KEYRING="${PLUCK_KEYRING:-$PROJECT_DIR/packaging/apt/pluck-archive-keyring.asc}"
[ -s "$KEYRING" ] || { echo "$KEYRING is missing: see packaging/apt/make-key.sh" >&2; exit 1; }

cd "$PROJECT_DIR"
# Rust keeps source paths for error messages; keep the builder's home folder out of them.
CARGO_HOME_DIR="${CARGO_HOME:-$HOME/.cargo}"
export RUSTFLAGS="${RUSTFLAGS:-} --remap-path-prefix=$CARGO_HOME_DIR=/cargo --remap-path-prefix=$PROJECT_DIR=/pluck"
cargo build --release --locked
cargo test --release --locked --quiet

BUILD="$(mktemp -d "$PROJECT_DIR/target/deb-build.XXXXXX")"
trap 'rm -rf "$BUILD"' EXIT
ROOT="$BUILD/root"

install -D -m 0755 -s target/release/pluck "$ROOT/usr/bin/pluck"
install -D -m 0644 "packaging/$APP_ID.desktop" "$ROOT/usr/share/applications/$APP_ID.desktop"
install -D -m 0644 "packaging/$APP_ID.metainfo.xml" "$ROOT/usr/share/metainfo/$APP_ID.metainfo.xml"
install -D -m 0644 "packaging/$APP_ID.svg" "$ROOT/usr/share/icons/hicolor/scalable/apps/$APP_ID.svg"
install -D -m 0644 LICENSE "$ROOT/usr/share/doc/pluck/copyright"
# Updates through apt. The source is a conffile, so deleting it to stop updates lasts.
install -D -m 0644 packaging/apt/pluck.sources "$ROOT/etc/apt/sources.list.d/pluck.sources"
install -D -m 0644 "$KEYRING" "$ROOT/usr/share/keyrings/pluck-archive-keyring.asc"

# Library dependencies, worked out from the binary itself.
mkdir -p "$BUILD/debian"
printf 'Source: pluck\n' > "$BUILD/debian/control"
SHLIBS="$(cd "$BUILD" && dpkg-shlibdeps -O "root/usr/bin/pluck" 2>/dev/null \
    | sed -n 's/^shlibs:Depends=//p')"

mkdir -p "$ROOT/DEBIAN"
cat > "$ROOT/DEBIAN/control" <<CONTROL
Package: pluck
Version: $VERSION
Section: admin
Priority: optional
Architecture: $ARCH
Maintainer: SpiderX09 <229535700+SpiderX09@users.noreply.github.com>
Installed-Size: $(du -sk --exclude=DEBIAN "$ROOT" | cut -f1)
Depends: $SHLIBS, pkexec, apt, dpkg
Suggests: flatpak, snapd
Homepage: https://github.com/SpiderX09/Pluck
Description: Uninstall apps and clean up what they leave behind
 Pluck lists the apps on your computer, whether they came from apt, Snap,
 Flatpak or an AppImage, and removes them with one click.
 .
 It shows what will be removed before anything happens, refuses removals
 that would take the desktop, login or boot with them, and moves leftover
 settings and caches to the Trash. Uninstalled apps can be reinstalled
 from the history.
CONTROL

echo /etc/apt/sources.list.d/pluck.sources > "$ROOT/DEBIAN/conffiles"

chmod -R u=rwX,go=rX "$ROOT"
install -m 0755 packaging/debian/postinst packaging/debian/postrm "$ROOT/DEBIAN/"
mkdir -p "$DEST_DIR"
OUT="$DEST_DIR/pluck_${VERSION}_${ARCH}.deb"
dpkg-deb --root-owner-group --build "$ROOT" "$OUT"
echo "Built $OUT"
