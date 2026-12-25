# Contributing

Thank you for helping with Pluck.

## Reporting problems and ideas

Use [Issues](https://github.com/SpiderX09/Pluck/issues/new/choose) for bugs and ideas,
and [Discussions](https://github.com/SpiderX09/Pluck/discussions) for questions.
Security problems go to a
[private advisory](https://github.com/SpiderX09/Pluck/security/advisories/new), not a
public issue.

## Building

See [Build from source](README.md#build-from-source). Then:

```sh
cargo test
sh tests/uninstall-test.sh
cargo run --release
```

`pluck --list` and `pluck --leftovers` print what Pluck finds without changing
anything, which helps when working on detection.

`tests/uninstall-test.sh` runs real uninstalls on a private package database, without
root and without touching your system. If you change how something is removed, add a
case to `src/system_tests.rs`. To try real uninstalls in the app,
`tests/make-test-deb.sh` builds two harmless packages. For anything else, test on apps
you don't need, or in a virtual machine.

`tests/flatpak-test.sh` does the same with the real flatpak and a tiny app, in private
folders.

`tests/apt-repo-test.sh dist/pluck_*.deb` checks updating through apt, on a private
package database as well.

For README screenshots, start Pluck with `PLUCK_SCREENSHOT_DIR` set to a folder. Each
time a file named `take` appears there, Pluck saves the window at twice its size as
`shot-1.png`, `shot-2.png` and so on. Take them in a test home folder, so your own
apps stay private.

## Safety rules

Pluck removes software, so every change has to keep these true:

- **Preview first.** The user sees exactly what will go before anything happens, and
  it's checked again right before it runs. If the check differs, nothing is removed.
- **Never break the system.** Removals that would take packages the system needs to
  start, log in or boot are refused, not just warned about.
- **Trash, not delete,** for anything in the home folder.
- **Never stop a change halfway.** Commands that only look something up have a time
  limit; commands that install or remove never do.
- **Unsure means unchecked.** Leftovers that only share a name, and anything removed
  for good, start unchecked.
- **Nothing runs as root** except the commands that change system software, through
  `pkexec`, with checked arguments and never through a shell built from strings.

## Accessibility

Everything has to work with the keyboard alone, and new shortcuts go in `SHORTCUTS` in
`src/main.rs`. Give buttons that show only an icon a name with
`name_for_screen_readers`: a tooltip isn't enough.

## Pull requests

Keep them small and focused, and say how you tested. Every pull request is built,
tested, packaged, installed and run on Ubuntu 24.04, Ubuntu 26.04 and Debian 13
automatically. Add a line under "Unreleased" in [CHANGELOG.md](CHANGELOG.md) for
anything users would notice.
