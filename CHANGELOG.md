# Changelog

## 0.2.0 (2026-12-13)

### Added

- **About window,** in the new main menu at the top right: version, license and
  links to the website and to report an issue.

### Changed

- **Works on Ubuntu 24.04 LTS.** Pluck now needs libadwaita 1.5 instead of 1.6.
- **Tested automatically** on Ubuntu 24.04, Ubuntu 26.04 and Debian 13 on every
  change: built, packaged, installed and run.
- **Flatpak support tested on a real system:** uninstalling, cleaning up the app's
  data and reinstalling from the history all work.

## 0.1.0 (2026-12-13)

The first release.

- Lists apps from apt, Snap, Flatpak and AppImages, with sizes; search and sort.
- Shows exactly what will be removed first, and refuses removals that would take
  the desktop session, login screen, kernel or bootloader with them.
- Moves leftover settings and caches to the Trash, and offers apt's unused packages.
- Removes several apps at once.
- Keeps a history to reinstall apps or restore AppImages from the Trash.
