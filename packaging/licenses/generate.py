#!/usr/bin/env python3
"""Regenerate the packaged notices or check the checked-in copy against Cargo."""

import argparse
import json
import re
import subprocess
import tempfile
import tomllib
from pathlib import Path


ROOT = Path(__file__).resolve().parents[2]
CONFIG = ROOT / "packaging/licenses/about.toml"
NOTICES = ROOT / "Resources/THIRD-PARTY-LICENSES.txt"


def cargo(*args):
    return subprocess.check_output(["cargo", "--color", "never", *args], cwd=ROOT, encoding="utf-8")


def check_coverage(text):
    targets = tomllib.loads(CONFIG.read_text(encoding="utf-8"))["targets"]
    workspace = json.loads(cargo("metadata", "--locked", "--no-deps", "--format-version", "1"))
    local = {(p["name"], p["version"]) for p in workspace["packages"]}
    listed = set(re.findall(r"^  ([\w-]+) (\d+\.\d+\.\d+\S*)", text, re.MULTILINE))
    errors = []
    for target in targets:
        tree = cargo("tree", "--locked", "-p", "qso-studio", "--target", target,
                     "--edges", "normal", "--prefix", "none", "--format", "{p}")
        required = set(re.findall(r"^([\w-]+) v(\S+)", tree, re.MULTILINE)) - local
        if not required:
            raise SystemExit(f"{target}: no third-party dependencies found in cargo tree")
        for name, version in sorted(required - listed):
            errors.append(f"{target}: missing notice for {name} {version}")
    if errors:
        raise SystemExit("\n".join(errors))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--check", action="store_true", help="check coverage and whitespace without regenerating")
    args = parser.parse_args()
    if args.check:
        raw = NOTICES.read_text(encoding="utf-8")
    else:
        cargo("fetch", "--locked")
        # cargo-about requires an output file under PowerShell.
        with tempfile.TemporaryDirectory() as folder:
            output = Path(folder) / "notices.txt"
            cargo("about", "generate", "--frozen", "--workspace",
                  "-c", CONFIG, CONFIG.with_suffix(".hbs"), "-o", output)
            raw = output.read_text(encoding="utf-8")
    text = "\n".join(line.rstrip() for line in raw.splitlines()).rstrip() + "\n"
    check_coverage(text)
    if args.check:
        if NOTICES.read_bytes() != text.encode("utf-8"):
            raise SystemExit("Regenerate the notices to normalize whitespace and line endings.")
    else:
        NOTICES.write_text(text, encoding="utf-8", newline="\n")


if __name__ == "__main__":
    main()
