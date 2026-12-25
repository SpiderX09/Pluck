# Security

Pluck removes software and asks for your password to do it, so problems with how it
does that matter a lot.

## Reporting a problem

If you find a way to make Pluck remove something it shouldn't, run a command it
shouldn't, misuse the password prompt, or accept an update that isn't signed with its
key, please **report it privately**:
[open a private security advisory](https://github.com/SpiderX09/Pluck/security/advisories/new).
Please don't open a public issue for these.

Only the latest release gets fixes.

## How Pluck limits what can go wrong

- Pluck runs as you. Only the commands that change system software run as root,
  through `pkexec`: `apt-get`, `snap` and, for old snap versions, a fixed shell script
  that gets snap names and revisions as arguments, never as part of the script.
- Package names, app IDs and revisions are checked before they reach any command.
- Every removal is previewed first (apt removals with a dry run), and checked again
  right before it runs. Packages the system needs to start, log in or boot are refused.
- Updates come from an apt source signed with Pluck's own key, which apt trusts for that
  source only. apt refuses it if the signature is wrong.
- Files in your home folder go to the Trash, never deleted.
