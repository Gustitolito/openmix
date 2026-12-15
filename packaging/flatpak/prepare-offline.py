"""Prepare the offline Flatpak manifest from a pinned source tree and vendored inputs."""

import argparse
import json
from pathlib import Path
import re
import shutil
import subprocess

import yaml


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("cargo_sources", type=Path)
    parser.add_argument("output", type=Path)
    args = parser.parse_args()
    base = Path(__file__).resolve().parent
    root = base.parent.parent
    revision = subprocess.check_output(
        ["git", "rev-parse", "HEAD"], cwd=root, text=True
    ).strip()
    if not re.fullmatch("[0-9a-f]{40}", revision):
        parser.error("Invalid git revision")
    subprocess.run(["git", "diff", "--quiet", "HEAD", "--", "Cargo.lock"],
                   cwd=root, check=True)
    filename = "io.github.gustitolito.OpenMix.yml"
    manifest = yaml.safe_load((base / filename).read_text(encoding="utf-8"))
    ffmpeg, studio = manifest["modules"]
    ffmpeg["sources"][-1]["path"] = "LGPL-NOTICE.txt"
    studio.pop("build-options")
    studio["build-commands"][0] = studio["build-commands"][0].replace(
        "cargo build ", "cargo build --offline "
    )
    studio["sources"] = [
        {"type": "git", "url": "https://github.com/Gustitolito/openmix.git",
         "commit": revision},
        "cargo-sources.json",
    ]
    sources = json.loads(args.cargo_sources.read_text(encoding="utf-8"))
    if not any(item.get("dest-filename") in ("config", "config.toml") for item in sources):
        parser.error("Missing Cargo vendor configuration")
    for item in sources:
        if item["type"] == "shell":
            # flatpak-cargo-generator can be run on a Windows build host.
            item["commands"] = [
                line.replace("\\", "/") if "flatpak-cargo/git" in line else line
                for line in item["commands"]
            ]
        if item["type"] == "archive" and not item.get("sha256"):
            parser.error("Unpinned archive")
        if item["type"] == "git" and not item.get("commit"):
            parser.error("Unpinned repository")
    args.output.mkdir(parents=True, exist_ok=True)
    shutil.copyfile(base.parent / "ffmpeg/LGPL-NOTICE.txt", args.output / "LGPL-NOTICE.txt")
    (args.output / filename).write_text(
        yaml.safe_dump(manifest, sort_keys=False), encoding="utf-8", newline="\n"
    )
    (args.output / "cargo-sources.json").write_text(
        json.dumps(sources, indent=2) + "\n", encoding="utf-8", newline="\n"
    )


if __name__ == "__main__":
    main()
