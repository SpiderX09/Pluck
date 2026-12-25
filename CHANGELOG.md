# Changelog

## 0.5.2 (2026-12-25)

### Changed

- **Flatpak apps are checked again right before removal,** like all other apps: exactly
  the version you approved is removed, or nothing. If several versions of one app are
  installed, Pluck says so instead of guessing.
- **Pluck tells you when the history can't be saved.** Before, only a terminal showed it.

### Fixed

- **Removing one history entry could remove two,** when apps with the same name were
  uninstalled in the same second.
- **Restoring never picks another copy.** If the file you removed is gone from the Trash,
  Pluck says so instead of restoring an older or newer one with the same name.
- **Files with unusual names can be restored,** such as ones with tabs or line breaks.

## 0.5.1 (2026-12-25)

### Added

- **Updates through apt.** The package adds Pluck's own signed apt source, so new
  versions arrive with your other software updates. Install this version by hand once;
  the ones after it come by themselves. To opt out, delete
  `/etc/apt/sources.list.d/pluck.sources`.

### Changed

- **The README is easier to read,** with the screenshots in two columns.

## 0.5.0 (2026-12-25)

### Added

- **App details.** Click an app to see its version, where it's installed from, its size
  and its files.
- **Apps installed more than once are marked,** such as Firefox from both Snap and
  Flatpak, and each copy says where it comes from.
- **Keyboard shortcuts** for everything: search, details, uninstall, selecting several
  apps, history, leftovers. The main menu lists them.
- **History entries can be removed,** one by one or all at once.

### Changed

- **The list updates itself** when apps are installed or removed outside Pluck, and keeps
  your place while it does. F5 refreshes it by hand.
- **Works better with screen readers.** Buttons with only an icon have names, and
  buttons in lists say which app they are for.

### Fixed

- **Both copies of a Flatpak app are listed** when it's installed for you and for all
  users. Before, the copy for all users was hidden.

## 0.4.0 (2026-12-25)

### Added

- **Cleanups are in the history too,** with a Restore button that moves the files back
  from the Trash, and a record of what was removed for good.
- **See inside each cleanup item:** every package, old snap version and runtime with its
  size, and a button that shows a leftover folder in Files.
- **Live progress.** Pluck shows what is being removed right now, and says so when
  something takes long.

### Changed

- **A package manager that hangs can't freeze Pluck.** Looking things up stops after 30
  seconds. Removals are never cut off, because that could break the system.
- **Restoring takes the right copy** when the Trash holds several of the same file, and
  if only part can be restored, the history keeps the rest.

### Fixed

- **The history file survives crashes and damage.** Lines Pluck can't read are kept
  instead of dropped, and one damaged character no longer hides the whole history.
- **An uninstall that half fails is recorded.** If the app is gone but something went
  wrong, it's in the history and you see the error.

### For contributors

- `tests/uninstall-test.sh` runs real apt uninstalls, cleanups and reinstalls on a
  private package database, without root. Every change is tested with it.

## 0.3.2 (2026-12-25)

### Changed

- **System settings of removed apt packages start unchecked** in the cleanup window,
  like everything else that is removed for good.
- **The cleanup total follows the checkboxes,** and separates space freed now from
  space freed when you empty the Trash.
- **Uninstalling several apps reports each one.** If a command fails partway, Pluck
  checks what is really gone, says so, and records it in the history.

### Fixed

- **Leftovers are checked again right before they go to the Trash.** If the app was
  installed again in the meantime, its files are kept.
- **Reinstalling an apt app never removes other packages.** If something you installed
  since conflicts with it, Pluck names it and changes nothing.
- **Data of a Flatpak app installed twice** (for you and system-wide) is no longer
  offered for cleanup while one of the two is still installed.
- **Packages of another architecture,** such as 32-bit ones, are no longer mixed up
  with the 64-bit package of the same name.

## 0.3.1 (2026-12-13)

### Added

- **`pluck --version`** prints the version, your system and the GTK and libadwaita
  versions, for bug reports.

### Changed

- **Sharper screenshots** in the README and the app info, at twice the resolution.

## 0.3.0 (2026-12-13)

### Added

- **Old snap versions.** Snap keeps the version before each update, often over a
  gigabyte in all. The leftovers window lists them with their size and removes them
  with one password prompt. The versions you use are never touched.
- **Unused Flatpak runtimes.** Shared parts that no installed Flatpak app needs any
  more are listed too, and removed like `flatpak uninstall --unused`. They are also
  offered right after uninstalling a Flatpak app.

Both start unchecked, and each is checked again right before removal: anything that
changed is kept.

### Changed

- **The sort choice is remembered** between launches.

### Fixed

- **Data of an installed snap could be offered as a leftover.** Reading the list of
  installed snaps sometimes dropped one at random, so its folder in `~/snap` looked
  orphaned and was offered, checked, for the Trash.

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
