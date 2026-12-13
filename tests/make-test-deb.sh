#!/bin/sh
# Builds two harmless .debs for testing real uninstalls:
#   pluck-test-app  installs only a launcher that does nothing, and depends on
#   pluck-test-lib  installs nothing at all.
# After removing the app, the lib is an "unused package" for the autoremove cleanup.
#
#   sh tests/make-test-deb.sh
#   cd target && sudo apt install ./pluck-test-lib_1.0_all.deb ./pluck-test-app_1.1_all.deb
#   sudo apt-mark auto pluck-test-lib
# Then uninstall "Pluck Test App" with the app.
set -eu

cd "$(dirname "$0")/.."

build() { # name version depends
    root=target/test-deb-$1
    rm -rf "$root"
    mkdir -p "$root/DEBIAN"
    {
        echo "Package: $1"
        echo "Version: $2"
        echo "Architecture: all"
        echo "Maintainer: Pluck test <noreply@example.invalid>"
        echo "Installed-Size: 1"
        echo "Section: misc"
        echo "Priority: optional"
        [ -n "$3" ] && echo "Depends: $3"
        echo "Description: Harmless test package for Pluck"
        echo " Safe to remove. Installs at most a launcher that does nothing."
    } > "$root/DEBIAN/control"
}

build pluck-test-lib 1.0 ""
build pluck-test-app 1.1 "pluck-test-lib"

mkdir -p target/test-deb-pluck-test-app/usr/share/applications
cat > target/test-deb-pluck-test-app/usr/share/applications/pluck-test-app.desktop <<'EOF'
[Desktop Entry]
Type=Application
Name=Pluck Test App
Comment=Harmless test package, safe to remove
Exec=true
Icon=face-smile
Terminal=false
EOF

for pkg in pluck-test-lib_1.0 pluck-test-app_1.1; do
    name=${pkg%_*}
    # Standard permissions whatever the user's umask: dirs 755, files 644.
    chmod -R u=rwX,go=rX "target/test-deb-$name"
    dpkg-deb --root-owner-group --build "target/test-deb-$name" "target/${pkg}_all.deb"
done
