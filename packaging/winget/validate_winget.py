#!/usr/bin/env python3
"""Validate WinPercept winget manifests against SHA256SUMS.v1.0.0.txt and winget CLI."""

from __future__ import annotations

import re
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

ZIP_NAME = "winpercept-v1.1.1-x86_64-pc-windows-msvc.zip"
REQUIRED_FILES = (
    "WinPercept.WinPercept.yaml",
    "WinPercept.WinPercept.installer.yaml",
    "WinPercept.WinPercept.locale.en-US.yaml",
)


def parse_expected_zip_sha256(sums_path: Path) -> str:
    if not sums_path.is_file():
        raise FileNotFoundError(f"Missing checksum file: {sums_path}")
    for line in sums_path.read_text(encoding="utf-8").splitlines():
        line = line.strip()
        if not line:
            continue
        parts = line.split()
        if len(parts) >= 2 and parts[1] == ZIP_NAME:
            return parts[0].lower()
    raise ValueError(f"Could not find {ZIP_NAME} in {sums_path}")


def extract_installer_sha256(installer_yaml: Path) -> str:
    text = installer_yaml.read_text(encoding="utf-8")
    match = re.search(r"^\s*InstallerSha256:\s*([0-9A-Fa-f]{64})\s*$", text, re.MULTILINE)
    if not match:
        raise ValueError(f"Missing valid 64-hex InstallerSha256 in {installer_yaml}")
    return match.group(1).lower()


def main() -> int:
    winget_dir = Path(__file__).resolve().parent
    repo_root = winget_dir.parent.parent
    sums_path = repo_root / "packaging" / "release" / "SHA256SUMS.v1.1.1.txt"

    for fname in REQUIRED_FILES:
        fpath = winget_dir / fname
        if not fpath.is_file():
            print(f"ERROR: Missing winget manifest file: {fpath}", file=sys.stderr)
            return 1

    expected_sha = parse_expected_zip_sha256(sums_path)
    actual_sha = extract_installer_sha256(winget_dir / "WinPercept.WinPercept.installer.yaml")
    if actual_sha != expected_sha:
        print(
            f"ERROR: InstallerSha256 mismatch: manifest={actual_sha} expected={expected_sha}",
            file=sys.stderr,
        )
        return 1

    with tempfile.TemporaryDirectory(prefix="winpercept-winget-") as temp_dir:
        temp_manifest_dir = Path(temp_dir)
        for fname in REQUIRED_FILES:
            shutil.copy2(winget_dir / fname, temp_manifest_dir / fname)

        cmd = [
            "winget",
            "validate",
            "--manifest",
            str(temp_manifest_dir),
            "--disable-interactivity",
        ]
        proc = subprocess.run(cmd, capture_output=True, text=True, check=False)
        if proc.stdout:
            print(proc.stdout.strip())
        if proc.stderr:
            print(proc.stderr.strip(), file=sys.stderr)
        if proc.returncode != 0:
            print(f"ERROR: winget validate failed with exit code {proc.returncode}", file=sys.stderr)
            return proc.returncode

    print(f"validate_winget.py PASS: SHA256={actual_sha} and winget validate succeeded.")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
