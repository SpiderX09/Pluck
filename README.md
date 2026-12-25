<p align="center">
  <img src="packaging/io.github.SpiderX09.Pluck.svg" width="128" alt="">
</p>

<h1 align="center">Pluck</h1>

<p align="center">Uninstall apps on Linux without the terminal, and clean up what they leave behind.</p>

<p align="center">
  <a href="https://github.com/SpiderX09/Pluck/actions/workflows/ci.yml"><img src="https://github.com/SpiderX09/Pluck/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  <a href="https://github.com/SpiderX09/Pluck/releases/latest"><img src="https://img.shields.io/github/v/release/SpiderX09/Pluck" alt="Latest release"></a>
</p>

<p align="center">
  <img src="docs/images/list.png" width="700" alt="Pluck's list of installed apps, with their sizes and a trash button on each">
</p>

Pluck lists the apps on your computer, whether they came from **apt**, **Snap**,
**Flatpak** or an **AppImage**, and removes them with one click. No commands to look up.

## At a glance

<table>
  <tr>
    <td width="50%" valign="top">
      <a href="docs/images/preview.png"><img src="docs/images/preview.png" width="100%" alt="Uninstall Calculator? The dialog lists the package gnome-calculator and the 3.5 MB it frees"></a>
      <br><b>See everything first</b><br>Exactly what will go, before anything happens.
    </td>
    <td width="50%" valign="top">
      <a href="docs/images/blocked.png"><img src="docs/images/blocked.png" width="100%" alt="Can't Uninstall Files: removing it would also remove ubuntu-session and xdg-desktop-portal-gnome. Nothing was removed."></a>
      <br><b>Your system stays safe</b><br>Removals that would break it are refused.
    </td>
  </tr>
  <tr>
    <td width="50%" valign="top">
      <a href="docs/images/cleanup.png"><img src="docs/images/cleanup.png" width="100%" alt="Clean Up After These Apps? Four settings and cache folders, each with its size, checked to move to the Trash"></a>
      <br><b>Clean up what stays behind</b><br>Settings and caches go to the Trash.
    </td>
    <td width="50%" valign="top">
      <a href="docs/images/space.png"><img src="docs/images/space.png" width="100%" alt="Leftovers of Removed Apps: an old Flatpak data folder, 4 old snap versions using 1.0 GB and 3 unused Flatpak runtimes using 1.6 GB"></a>
      <br><b>Free up space</b><br>Old snap versions and unused Flatpak runtimes.
    </td>
  </tr>
  <tr>
    <td width="50%" valign="top">
      <a href="docs/images/details.png"><img src="docs/images/details.png" width="100%" alt="Details of Firefox: its version, that it comes from Snap and is also installed from Flatpak, its size and its launcher"></a>
      <br><b>Know your apps</b><br>Version, source, size and files.
    </td>
    <td width="50%" valign="top">
      <a href="docs/images/history.png"><img src="docs/images/history.png" width="100%" alt="History with a cleanup and two AppImages, each with a Restore button"></a>
      <br><b>Change your mind</b><br>Reinstall apps and restore files.
    </td>
  </tr>
</table>

Click an image to see it larger.

## Safe by design

Uninstalling on Linux can go wrong in ways that are hard to notice until you restart.
Pluck is built so that it can't.

- **You see everything first.** Before anything is removed, Pluck does a dry run and
  lists every package that will go, with the space you'll get back. It checks again
  right before removing, in case something changed.
- **It refuses removals that would break your system.** If removing an app would also
  take a package your system needs to start, log in or boot, Pluck stops and removes
  nothing. That covers essential packages, the login screen and desktop session,
  display servers, kernels, the bootloader, and the snaps Snap itself runs on.
- **Your files go to the Trash.** AppImages and the leftover settings and caches in your
  home folder are moved to the Trash, never deleted, so you can get them back. System
  settings of removed apt packages can't go to the Trash: apt deletes those, so the
  cleanup list names them separately and leaves them unchecked.
- **Your password is asked only when needed.** Pluck runs as you. Only changes to
  apt packages, snaps and system-wide Flatpaks ask for your password, through the
  system's usual prompt.

## Features

**Finding apps**

- **Everything in one list:** apt packages, snaps, Flatpaks (for you or for all users)
  and AppImages in `~/Applications`, `~/Downloads`, `/opt` and other usual places.
- **Search, and sort** by name or size.
- **Details** of each app. Apps installed more than once, such as from both Snap and
  Flatpak, are marked.

**Removing them**

- **Several at once,** with one combined preview, and your password at most once for apt
  apps and once for snaps.
- **Leftover cleanup** after an uninstall. Only folders whose name matches the app
  exactly are suggested, never ones that other apps share.
- **Older leftovers too:** a button finds what earlier uninstalls left behind.

**Afterwards**

- **Free up space** taken by packages apt no longer needs, old snap versions and unused
  Flatpak runtimes. They start unchecked, and are checked again right before removal.
- **History** of every uninstall and cleanup. Reinstall apps, or bring AppImages and
  cleaned-up files back from the Trash. If reinstalling an apt app would remove
  something else, Pluck stops and tells you.

Everything works from the keyboard (press Ctrl+? for the shortcuts) and with screen
readers.

## Good to know

- **Snaps:** removing a snap also deletes its data in `~/snap`. Snap saves a copy
  first; `snap saved` lists the copies and `snap restore` brings one back.
- **Old snap versions:** once removed, `snap revert` can't go back to them. The versions
  you use are never touched.
- **Apps installed from a .deb file** can be reinstalled from the history only if
  a software source also offers them. If none does, Pluck tells you so; install the .deb
  file again.

## Install

Download `pluck_<version>_amd64.deb` from the
[latest release](https://github.com/SpiderX09/Pluck/releases/latest), then install it:

```sh
sudo apt install ./pluck_*_amd64.deb
```

Pluck then appears in your app grid. It works on **Ubuntu 24.04 or later** and
**Debian 13 or later**, and on other systems with GTK 4.12 and libadwaita 1.5 or newer.
Every change is built, installed and run on Ubuntu 24.04, Ubuntu 26.04 and Debian 13.

### Updates

From version 0.5.1 on, Pluck updates with the rest of your system, through your software
updater or:

```sh
sudo apt update && sudo apt upgrade
```

The package adds Pluck's own signed apt source for this. To update by hand instead,
delete `/etc/apt/sources.list.d/pluck.sources`; upgrades won't bring it back.

### Remove

To remove Pluck itself:

```sh
sudo apt remove pluck
```

## Build from source

You need Rust 1.92 or newer ([rustup](https://rustup.rs)) and the GTK development files:

```sh
sudo apt install build-essential pkg-config libgtk-4-dev libadwaita-1-dev
```

Then run it:

```sh
cargo run --release
```

To build the .deb into `dist/`:

```sh
bash packaging/build-deb.sh
```

`pluck --list` prints the apps Pluck finds, and `pluck --leftovers` prints the
leftovers it finds. Neither changes anything. `pluck --version` prints the version and
your system, for bug reports.

### Testing real uninstalls

`sh tests/uninstall-test.sh` uninstalls, cleans up and reinstalls test packages with the
real apt and dpkg, on a private package database. Your system isn't touched, and it
needs no root, only `dpkg-dev`. `sh tests/flatpak-test.sh` does the same with Flatpak.

To try it in the app itself, `tests/make-test-deb.sh` builds two harmless packages
that install nothing but a launcher. The script explains how to install them.

## Help and feedback

- **Something wrong?** [Report a problem](https://github.com/SpiderX09/Pluck/issues/new/choose).
- **Questions or ideas?** Ask in [Discussions](https://github.com/SpiderX09/Pluck/discussions).
- **Security problem?** Please [report it privately](SECURITY.md).
- **Want to help?** See [CONTRIBUTING.md](CONTRIBUTING.md).

## Privacy

Pluck has no accounts or tracking, and makes no network connections of its own;
reinstalling from the history downloads through apt, Snap or Flatpak as usual. It keeps
two small files: the history, in `~/.local/share/pluck/history.tsv`, and your sort choice,
in `~/.config/pluck/settings.ini`.

## License

[MIT](LICENSE)
