#!/bin/sh
# Builds a harmless .deb that only installs a launcher, for testing real uninstalls.
#   sh tests/make-test-deb.sh
#   sudo apt install ./target/uninstaller-test-app_1.0_all.deb
# Then uninstall "Uninstaller Test App" with the app.
set -eu

cd "$(dirname "$0")/.."
root=target/test-deb
rm -rf "$root"
mkdir -p "$root/DEBIAN" "$root/usr/share/applications"

cat > "$root/DEBIAN/control" <<'EOF'
Package: uninstaller-test-app
Version: 1.0
Architecture: all
Maintainer: Uninstaller test <noreply@example.invalid>
Installed-Size: 1
Section: misc
Priority: optional
Description: Harmless test package for the uninstaller
 Installs only a launcher that does nothing. Safe to remove.
EOF

cat > "$root/usr/share/applications/uninstaller-test-app.desktop" <<'EOF'
[Desktop Entry]
Type=Application
Name=Uninstaller Test App
Comment=Harmless test package, safe to remove
Exec=true
Icon=face-smile
Terminal=false
EOF

# Standard permissions whatever the user's umask: dirs 755, files 644.
chmod -R u=rwX,go=rX "$root"
dpkg-deb --root-owner-group --build "$root" target/uninstaller-test-app_1.0_all.deb
