#!/bin/sh
# Uninstalls and reinstalls a tiny app with the real flatpak, in private folders in
# target/flatpak-test. Nothing on your system changes, nothing is downloaded, and it needs
# no root. Needs flatpak.
#
#   sh tests/flatpak-test.sh
#
# The checks themselves are in src/system_tests.rs.
set -eu

cd "$(dirname "$0")/.."
mkdir -p target
cargo test --no-run 2>&1 | tee target/flatpak-test.build
binary=$PWD/$(sed -n 's/^ *Executable .*(\(.*\))$/\1/p' target/flatpak-test.build | head -n1)
[ -x "$binary" ] || { echo "The test program wasn't built" >&2; exit 1; }

root=$PWD/target/flatpak-test
rm -rf "$root"
mkdir -p "$root/home/.local/share" "$root/bin"
export PLUCK_TEST_ROOT="$root" HOME="$root/home" XDG_DATA_HOME="$root/home/.local/share" \
    XDG_CONFIG_HOME="$root/home/.config" XDG_CACHE_HOME="$root/home/.cache" \
    FLATPAK_USER_DIR="$root/home/.local/share/flatpak" FLATPAK_SYSTEM_DIR="$root/system"
arch=$(flatpak --default-arch)
id=org.example.PluckTiny

app=$root/app
mkdir -p "$app/files" "$app/export/share/applications"
printf '[Application]\nname=%s\nruntime=org.example.None/%s/1\ncommand=true\n' "$id" "$arch" \
    > "$app/metadata"
printf '[Desktop Entry]\nType=Application\nName=Pluck Tiny\nExec=true\n' \
    > "$app/export/share/applications/$id.desktop"
flatpak build-export "$root/repo" "$app" stable > /dev/null
flatpak build-export "$root/repo" "$app" beta > /dev/null
flatpak --user remote-add --no-gpg-verify tiny "$root/repo"
# --no-deps: the runtime doesn't exist, and nothing is ever started.
flatpak --user install --no-deps --noninteractive -y tiny "$id//stable" > /dev/null
# The same app for all users: a copy, because installing that needs root.
cp -r "$FLATPAK_USER_DIR" "$FLATPAK_SYSTEM_DIR"

printf '#!/bin/sh\nexit 1\n' > "$root/bin/snap"
chmod +x "$root/bin/snap"
XDG_DATA_DIRS="$FLATPAK_USER_DIR/exports/share" PATH="$root/bin:$PATH" \
    "$binary" real_flatpak --ignored --test-threads=1
