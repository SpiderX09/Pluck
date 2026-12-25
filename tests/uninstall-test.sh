#!/bin/sh
# Runs real uninstalls, cleanups and reinstalls with the real apt and dpkg, but on a
# private package database and folder in target/uninstall-test. Nothing on your system
# changes, and it needs no root. Needs dpkg-dev.
#
#   sh tests/uninstall-test.sh
#
# The checks themselves are in src/system_tests.rs.
set -eu

cd "$(dirname "$0")/.."
# Cargo prints "Executable unittests src/main.rs (path)".
mkdir -p target
cargo test --no-run 2>&1 | tee target/uninstall-test.build
binary=$PWD/$(sed -n 's/^ *Executable .*(\(.*\))$/\1/p' target/uninstall-test.build | head -n1)
[ -x "$binary" ] || { echo "The test program wasn't built" >&2; exit 1; }

root=$PWD/target/uninstall-test
rm -rf "$root"
db=$root/var/lib/dpkg
mkdir -p "$db/info" "$db/updates" "$db/triggers" "$root/var/lib/apt/lists/partial" \
    "$root/var/cache/apt/archives/partial" "$root/etc/apt/preferences.d" \
    "$root/etc/apt/apt.conf.d" "$root/repo" "$root/bin" "$root/home" "$root/var/log/apt"
: > "$db/status"
: > "$db/available"
arch=$(dpkg --print-architecture)
other=$([ "$arch" = i386 ] && echo amd64 || echo i386)
printf '%s\n%s\n' "$arch" "$other" > "$db/arch"

pack() { # folder-name, then control lines on stdin
    mkdir -p "$root/build/$1/DEBIAN"
    {
        cat
        echo "Version: 1.0"
        echo "Maintainer: Pluck test <noreply@example.invalid>"
        echo "Installed-Size: 1"
        echo "Description: Test package for Pluck"
    } > "$root/build/$1/DEBIAN/control"
    chmod -R u=rwX,go=rX "$root/build/$1"
    if [ -f "$root/build/$1/DEBIAN/prerm" ]; then chmod 755 "$root/build/$1/DEBIAN/prerm"; fi
    dpkg-deb --root-owner-group --build "$root/build/$1" "$root/repo/$1.deb" > /dev/null
}

# An app with a settings file and a library only it needs.
mkdir -p "$root/build/app/DEBIAN" "$root/build/app/etc"
echo "setting=1" > "$root/build/app/etc/pluck-t-app.conf"
echo /etc/pluck-t-app.conf > "$root/build/app/DEBIAN/conffiles"
printf 'Package: pluck-t-app\nArchitecture: all\nDepends: pluck-t-lib\n' | pack app
printf 'Package: pluck-t-lib\nArchitecture: all\n' | pack lib
# Can't be installed next to the app.
printf 'Package: pluck-t-rival\nArchitecture: all\nConflicts: pluck-t-app\n' | pack rival
# Always refuses to be removed.
mkdir -p "$root/build/stuck/DEBIAN"
printf '#!/bin/sh\necho "stuck on purpose" >&2\nexit 1\n' > "$root/build/stuck/DEBIAN/prerm"
printf 'Package: pluck-t-stuck\nArchitecture: all\n' | pack stuck
# A system package that needs an app: removing the app must be refused.
printf 'Package: pluck-t-base\nArchitecture: all\n' | pack base
printf 'Package: gdm3\nArchitecture: all\nDepends: pluck-t-base\n' | pack gdm3
printf 'Package: pluck-t-core\nArchitecture: all\nEssential: yes\n' | pack core
# The same library for two architectures.
for a in "$arch" "$other"; do
    printf 'Package: pluck-t-dual\nArchitecture: %s\nMulti-Arch: same\n' "$a" | pack "dual-$a"
done

(cd "$root/repo" && dpkg-scanpackages --multiversion . 2> /dev/null > Packages)
echo "deb [trusted=yes] file:$root/repo ./" > "$root/etc/apt/sources.list"
cat > "$root/apt.conf" <<CONF
Dir "$root";
Dir::State "$root/var/lib/apt";
Dir::State::status "$db/status";
Dir::Cache "$root/var/cache/apt";
Dir::Etc "$root/etc/apt";
Dir::Log "$root/var/log/apt";
Dir::Bin::dpkg "/usr/bin/dpkg";
Dir::Bin::methods "/usr/lib/apt/methods";
APT::Architecture "$arch";
APT::Architectures { "$arch"; "$other"; };
APT::Sandbox::User "";
APT::Install-Recommends "false";
Acquire::Languages "none";
Debug::NoLocking "true";
DPkg::Options { "--root=$root"; "--force-not-root"; "--force-script-chrootless"; "--force-bad-path"; "--log=$root/dpkg.log"; };
CONF

# Stand-ins: pkexec without the password, and a flatpak that lists what a file says.
printf '#!/bin/sh\nexec "$@"\n' > "$root/bin/pkexec"
cat > "$root/bin/flatpak" <<'FLATPAK'
#!/bin/sh
case "$*" in
    "list --app --columns=application") cat "$PLUCK_TEST_ROOT/flatpaks" ;;
    "list --app --user --columns=ref") cat "$PLUCK_TEST_ROOT/refs" ;;
    uninstall*) echo "$*" >> "$PLUCK_TEST_ROOT/flatpak-calls" ;;
esac
FLATPAK
printf '#!/bin/sh\nexit 1\n' > "$root/bin/snap"
chmod +x "$root/bin/"*
: > "$root/flatpaks"
: > "$root/flatpak-calls"

export PLUCK_TEST_ROOT="$root" APT_CONFIG="$root/apt.conf" DPKG_ADMINDIR="$db" \
    PLUCK_TEST_ARCH="$other"
apt-get update > "$root/update.log" 2>&1 || { cat "$root/update.log"; exit 1; }

env HOME="$root/home" XDG_DATA_HOME="$root/home/.local/share" \
    XDG_CONFIG_HOME="$root/home/.config" XDG_DATA_DIRS="$root/usr/share" \
    PATH="$root/bin:$PATH" \
    "$binary" --ignored --skip real_flatpak --test-threads=1
