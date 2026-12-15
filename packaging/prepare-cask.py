"""Generate a Homebrew tap entry from a published arm64 DMG and SHA256SUMS.txt."""

import argparse
import hashlib
from pathlib import Path
import re

parser = argparse.ArgumentParser()
parser.add_argument("version", help="Stable tag, e.g. v1.1.0")
parser.add_argument("release", type=Path, help="Directory containing DMG and SHA256SUMS.txt")
parser.add_argument("tap", type=Path, help="Destination tap root")
args = parser.parse_args()
version = args.version.removeprefix("v")
if not re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+", version):
    parser.error("Only stable releases are supported")
name = f"openmix-v{version}-aarch64-apple-darwin.dmg"
checksums = (args.release / "SHA256SUMS.txt").read_text("ascii").splitlines()
with (args.release / name).open("rb") as installer:
    sha = hashlib.file_digest(installer, "sha256").hexdigest()
if [line for line in checksums if line.endswith("  " + name)] != [f"{sha}  {name}"]:
    parser.error("Release checksum missing, duplicated or inconsistent with the DMG")
cask = f'''cask "openmix" do
  version "{version}"
  sha256 "{sha}"

  url "https://github.com/Gustitolito/openmix/releases/download/v#{{version}}/openmix-v#{{version}}-aarch64-apple-darwin.dmg"
  name "OpenMix Studio"
  desc "Live video production switcher, audio mixer and streaming studio"
  homepage "https://github.com/Gustitolito/openmix"

  depends_on arch: :arm64
  depends_on macos: ">= :ventura"

  app "OpenMix.app"
end
'''
target = args.tap / "Casks" / "openmix.rb"
target.parent.mkdir(parents=True, exist_ok=True)
target.write_text(cask, encoding="utf-8", newline="\n")
print(target)
