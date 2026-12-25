#!/usr/bin/env bash
# Makes the key that signs Pluck's apt repository. For the owner of the repository, once.
#   bash packaging/apt/make-key.sh
#
# - The public half goes into packaging/apt/, and from there into the package.
# - The secret half goes to GitHub as the secret APT_SIGNING_KEY, for the release workflow,
#   and into one backup file in your home folder. GitHub never shows it again, so keep the
#   backup somewhere safe, such as a password manager.
set -euo pipefail
umask 077

REPO=SpiderX09/Pluck
public="$(cd "$(dirname "$0")" && pwd)/pluck-archive-keyring.asc"
backup="$HOME/pluck-apt-signing-key.asc"
for file in "$public" "$backup"; do
    if [ -e "$file" ]; then
        echo "$file already exists. Nothing was changed." >&2
        echo "With a new key, installed copies of Pluck would stop getting updates." >&2
        exit 1
    fi
done
gh auth status >/dev/null || { echo "Sign in first: gh auth login" >&2; exit 1; }

GNUPGHOME="$(mktemp -d)"
export GNUPGHOME
trap 'gpgconf --kill all 2>/dev/null; rm -rf "$GNUPGHOME"' EXIT
gpg --batch --quiet --passphrase '' --quick-generate-key \
    "Pluck apt repository <229535700+SpiderX09@users.noreply.github.com>" ed25519 sign never
key="$(gpg --list-keys --with-colons | awk -F: '/^fpr/ {print $10; exit}')"

gpg --batch --armor --export-secret-keys "$key" > "$backup"
gh secret set APT_SIGNING_KEY --repo "$REPO" < "$backup"
gpg --armor --export "$key" > "$public"
chmod 644 "$public"

echo
echo "Done. Key $key"
echo "Public half: $public"
echo "Backup of the secret half: $backup"
echo "Move the backup somewhere safe. Never commit or share it."
