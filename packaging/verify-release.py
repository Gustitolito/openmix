"""Validate the exact release inventory and hashes before publishing."""

import hashlib
from pathlib import Path
import re
import sys


def artifacts(tag):
    if not re.fullmatch(r"v\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?", tag):
        raise ValueError("Invalid release tag")
    deb = tag[1:].replace("-", "~", 1)
    return sorted([
        f"openmix-{tag}-x86_64.msi",
        f"openmix-{tag}-x86_64-pc-windows-msvc.zip",
        f"openmix-{tag}-x86_64-unknown-linux-gnu.tar.gz",
        f"openmix-{tag}-x86_64.AppImage",
        f"openmix_{deb}_amd64.deb",
        f"openmix-{tag}-aarch64-apple-darwin.dmg",
        f"openmix-{tag}-aarch64-apple-darwin.tar.gz",
    ])


def verify(tag, folder):
    names = artifacts(tag)
    expected = set(names) | {name + ".sha256" for name in names}
    actual = {entry.name for entry in folder.iterdir()}
    if actual != expected:
        raise ValueError(f"Unexpected {actual - expected}, missing {expected - actual}")
    lines = []
    for name in names:
        binary = folder / name
        checksum = folder / (name + ".sha256")
        if binary.is_symlink() or checksum.is_symlink() or not binary.stat().st_size:
            raise ValueError(f"Invalid release artifact {name}")
        digest = hashlib.sha256()
        with binary.open("rb") as stream:
            for block in iter(lambda: stream.read(1024 * 1024), b""):
                digest.update(block)
        line = f"{digest.hexdigest()}  {name}"
        if checksum.read_text(encoding="ascii").rstrip("\n") != line:
            raise ValueError(f"Invalid checksum for {name}")
        lines.append(line)
    (folder / "SHA256SUMS.txt").write_bytes(("\n".join(lines) + "\n").encode("ascii"))


if __name__ == "__main__":
    verify(sys.argv[1], Path(sys.argv[2]))
