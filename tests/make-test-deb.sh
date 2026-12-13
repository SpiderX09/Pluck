#!/bin/sh
# Builds two harmless .debs for testing real uninstalls:
#   uninstaller-test-app  installs only a launcher that does nothing, and depends on
#   uninstaller-test-lib  installs nothing at all.
# After removing the app, the lib is an "unused package" for the autoremove cleanup.
#
#   sh tests/make-test-deb.sh
#   sudo apt install ./target/uninstaller-test-lib_1.0_all.deb ./target/uninstaller-test-app_1.1_all.deb
#   sudo apt-mark auto uninstaller-test-lib
# Then uninstall "Uninstaller Test App" with the app.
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
        echo "Maintainer: Uninstaller test <noreply@example.invalid>"
        echo "Installed-Size: 1"
        echo "Section: misc"
        echo "Priority: optional"
        [ -n "$3" ] && echo "Depends: $3"
        echo "Description: Harmless test package for the uninstaller"
        echo " Safe to remove. Installs at most a launcher that does nothing."
    } > "$root/DEBIAN/control"
}

build uninstaller-test-lib 1.0 ""
build uninstaller-test-app 1.1 "uninstaller-test-lib"

mkdir -p target/test-deb-uninstaller-test-app/usr/share/applications
cat > target/test-deb-uninstaller-test-app/usr/share/applications/uninstaller-test-app.desktop <<'EOF'
[Desktop Entry]
Type=Application
Name=Uninstaller Test App
Comment=Harmless test package, safe to remove
Exec=true
Icon=face-smile
Terminal=false
EOF

for pkg in uninstaller-test-lib_1.0 uninstaller-test-app_1.1; do
    name=${pkg%_*}
    # Standard permissions whatever the user's umask: dirs 755, files 644.
    chmod -R u=rwX,go=rX "target/test-deb-$name"
    dpkg-deb --root-owner-group --build "target/test-deb-$name" "target/${pkg}_all.deb"
done
