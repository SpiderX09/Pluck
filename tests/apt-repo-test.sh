#!/usr/bin/env bash
# Upgrades Pluck from an apt repository, refuses a tampered one, and opts out, with the
# real apt and dpkg but on a private package database in target/apt-repo-test. Nothing on
# your system changes, and it needs no root. Needs gpg and python3.
#
#   bash tests/apt-repo-test.sh dist/pluck_X.Y.Z_amd64.deb
set -euo pipefail

deb="$(realpath "$1")"
cd "$(dirname "$0")/.."
root="$PWD/target/apt-repo-test"
rm -rf "$root"
db="$root/var/lib/dpkg"
mkdir -p "$db"/{info,updates,triggers} "$root"/etc/apt/{apt.conf.d,preferences.d,sources.list.d} \
    "$root/var/lib/apt/lists/partial" "$root/var/cache/apt/archives/partial" "$root/var/log/apt"
: > "$db/status"; : > "$db/available"
arch="$(dpkg --print-architecture)"

GNUPGHOME="$(mktemp -d)"   # Short: gpg's socket path has a length limit.
export GNUPGHOME
server=
trap '[ -z "$server" ] || kill "$server"; gpgconf --kill all; rm -rf "$GNUPGHOME"' EXIT
gpg --batch --quiet --passphrase '' --quick-generate-key "Test <test@example.invalid>" ed25519 sign never
key="$(gpg --list-keys --with-colons | awk -F: '/^fpr/ {print $10; exit}')"

# The package as built, but with the test key, and without dependencies, because the
# private database has no other packages. And a newer one.
version="$(dpkg-deb -f "$deb" Version)"
newer="$version+test1"
for v in "$version" "$newer"; do
    dpkg-deb -R "$deb" "$root/pkg"
    sed -i "/^Depends:/d; /^Suggests:/d; s/^Version: .*/Version: $v/" "$root/pkg/DEBIAN/control"
    gpg --armor --export "$key" > "$root/pkg/usr/share/keyrings/pluck-archive-keyring.asc"
    dpkg-deb --root-owner-group --build "$root/pkg" "$root/pluck_$v.deb" > /dev/null
    rm -rf "$root/pkg"
done
old="$root/pluck_$version.deb"

python3 packaging/apt/build-repo.py "$root/site" "$key" "$root/pluck_$newer.deb" > /dev/null
python3 -u -m http.server 0 --bind 127.0.0.1 --directory "$root/site" > "$root/server.log" 2>&1 &
server=$!
for _ in $(seq 50); do grep -q port "$root/server.log" && break; sleep 0.1; done
port="$(sed -n 's/.* port \([0-9]*\).*/\1/p' "$root/server.log" | head -n1)"

cat > "$root/apt.conf" <<CONF
Dir "$root";
Dir::State::status "$db/status";
Dir::Bin::dpkg "/usr/bin/dpkg";
Dir::Bin::methods "/usr/lib/apt/methods";
APT::Architecture "$arch";
APT::Architectures { "$arch"; };
APT::Sandbox::User "";
Acquire::Languages "none";
Acquire::http::Proxy "DIRECT";
Debug::NoLocking "true";
DPkg::Options { "--root=$root"; "--force-not-root"; "--force-script-chrootless"; "--force-bad-path"; "--log=$root/dpkg.log"; };
CONF
export APT_CONFIG="$root/apt.conf" LC_ALL=C
dpkg_here() {
    dpkg --root="$root" --force-not-root --force-script-chrootless --force-bad-path \
        --log="$root/dpkg.log" "$@" > /dev/null
}
installed() { dpkg-query --admindir="$db" -W -f '${Version}' pluck; }
fail() { echo "FAILED: $*" >&2; exit 1; }

sources="$root/etc/apt/sources.list.d/pluck.sources"
keyring="$root/usr/share/keyrings/pluck-archive-keyring.asc"
url=https://github.com/SpiderX09/Pluck/releases/download/apt/

# 1. Installing the package adds the source and its key.
dpkg_here --install "$old"
grep -qxF "URIs: $url" "$sources" || fail "the source is missing"
[ -s "$keyring" ] || fail "the key is missing"

# Point it at the local copy.
sed -i "s#$url#http://127.0.0.1:$port/#; s#/usr/share/keyrings#$root&#" "$sources"

# 2. A normal update finds the newer version and upgrades to it.
apt-get update > "$root/update.log" 2>&1 || { cat "$root/update.log"; fail "apt update"; }
if grep -E '^(W|E):' "$root/update.log"; then fail "apt update complained"; fi
apt-get upgrade -y > "$root/upgrade.log" 2>&1 || { cat "$root/upgrade.log"; fail "apt upgrade"; }
[ "$(installed)" = "$newer" ] || fail "not upgraded: $(installed)"
grep -q "127.0.0.1:$port" "$sources" || fail "the upgrade replaced an edited source"

# 3. A tampered repository is refused.
sed -i 's/^Label: Pluck/Label: Tampered/' "$root/site/InRelease"
touch -d "+1 minute" "$root/site/InRelease"
rm -rf "$root"/var/lib/apt/lists/127.0.0.1*
apt-get update > "$root/tampered.log" 2>&1 || true
grep -qE "BADSIG|[Bb]ad signature|not signed|invalid" "$root/tampered.log" \
    || { cat "$root/tampered.log"; fail "a tampered repository was accepted"; }
[ -z "$(ls "$root"/var/lib/apt/lists/*InRelease 2>/dev/null)" ] || fail "the tampered index was kept"

# 4. Removing Pluck leaves no source without its key, and reinstalling brings it back
#    with local changes.
cp "$sources" "$root/edited.sources"
dpkg_here --remove pluck
[ ! -e "$sources" ] || fail "the source stayed without its key"
apt-get update > "$root/removed.log" 2>&1 || fail "apt update after removing"
dpkg_here --install "$old"
cmp "$sources" "$root/edited.sources" || fail "local changes were lost"

# 5. Deleting the source stops updates, also after upgrades and reinstalls.
rm "$sources"
dpkg_here --install "$root/pluck_$newer.deb"
[ ! -e "$sources" ] || fail "an upgrade brought the deleted source back"
dpkg_here --remove pluck
dpkg_here --install "$old"
[ ! -e "$sources" ] || fail "a reinstall brought the deleted source back"

# 6. After a purge, everything is gone, and a fresh install starts over.
dpkg_here --purge pluck
[ -z "$(ls -A "$root/etc/apt/sources.list.d" 2>/dev/null)" ] || fail "purge left files"
dpkg_here --install "$old"
cmp "$sources" packaging/apt/pluck.sources || fail "a fresh install has no default source"

echo "apt repository test passed"
