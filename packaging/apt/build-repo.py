#!/usr/bin/env python3
"""Build a signed apt repository from .deb files, all in one folder.

    build-repo.py OUTPUT_DIR KEY_FINGERPRINT PACKAGE.deb...

One folder, because it is published as a GitHub release, which has no folders. apt
reads it with "Suites: ./". Needs only Python, dpkg-deb and gpg.
"""
import email.utils
import gzip
import hashlib
import subprocess
import sys
from pathlib import Path


def build(output, key, debs):
    output.mkdir(parents=True)  # Fails if it exists: never mix two builds.
    stanzas = []
    for deb in sorted(debs):
        control = subprocess.run(["dpkg-deb", "-f", str(deb)], check=True,
                                 capture_output=True, text=True).stdout.rstrip("\n")
        data = deb.read_bytes()
        (output / deb.name).write_bytes(data)
        stanzas.append(f"{control}\nFilename: {deb.name}\nSize: {len(data)}\n"
                       f"SHA256: {hashlib.sha256(data).hexdigest()}\n")
    packages = "\n".join(stanzas).encode()
    indexes = {"Packages": packages, "Packages.gz": gzip.compress(packages, mtime=0)}

    lines = ["Origin: Pluck", "Label: Pluck", f"Date: {email.utils.formatdate(usegmt=True)}",
             "Description: Pluck for Ubuntu and Debian", "SHA256:"]
    for name, data in indexes.items():
        (output / name).write_bytes(data)
        lines.append(f" {hashlib.sha256(data).hexdigest()} {len(data):>8} {name}")
    release = output / "Release"
    release.write_text("\n".join(lines) + "\n")

    gpg = ["gpg", "--batch", "--yes", "--local-user", key, "--digest-algo", "SHA512"]
    subprocess.run([*gpg, "--clearsign", "-o", str(output / "InRelease"), str(release)],
                   check=True)
    subprocess.run([*gpg, "--armor", "--detach-sign", "-o", str(output / "Release.gpg"),
                    str(release)], check=True)


if __name__ == "__main__":
    if len(sys.argv) < 4:
        sys.exit(__doc__)
    build(Path(sys.argv[1]), sys.argv[2], [Path(deb) for deb in sys.argv[3:]])
    print(f"Built {sys.argv[1]}")
