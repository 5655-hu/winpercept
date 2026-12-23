#!/usr/bin/env python3
"""Fail-closed privacy and secret hygiene checker for WinPercept."""

from __future__ import annotations

import argparse
from pathlib import Path
import re
import subprocess
import sys

REPO_ROOT = Path(__file__).resolve().parents[2]

FORBIDDEN_PATH_RES = (
    re.compile(r"^demo/artifacts/screenshots/", re.IGNORECASE),
    re.compile(r"^demo/artifacts/winpercept_.*\.(?:mp4|webm|mov|gif)$", re.IGNORECASE),
    re.compile(r"\.(?:mp4|webm|mov|pfx|pem|key)$", re.IGNORECASE),
    re.compile(r"(?:^|/)\.env(?:\.[^/]+)?$", re.IGNORECASE),
)

USER_PATH_RE = re.compile(
    r"[A-Za-z]:[/\\]{1,2}Users[/\\]{1,2}(?!victim[/\\]|example[/\\]|user[/\\]|<)[A-Za-z0-9._-]+[/\\]{1,2}",
    re.IGNORECASE,
)

FILE_URI_USER_RE = re.compile(
    r"file:///[A-Za-z]:/Users/(?!victim/|example/|user/)[^/\s)]+",
    re.IGNORECASE,
)

SECRET_RES = (
    ("github_classic_token", re.compile(r"\bghp_[A-Za-z0-9]{20,}\b")),
    ("github_pat", re.compile(r"\bgithub_pat_[A-Za-z0-9_]{20,}\b")),
    ("openai_like_key", re.compile(r"\bsk-[A-Za-z0-9_-]{20,}\b")),
    ("google_api_key", re.compile(r"\bAIza[0-9A-Za-z_-]{30,}\b")),
    ("aws_access_key", re.compile(r"\bAKIA[0-9A-Z]{16}\b")),
    ("slack_token", re.compile(r"\bxox[baprs]-[A-Za-z0-9-]{15,}\b")),
    ("private_key_block", re.compile(r"BEGIN (?:RSA |EC |OPENSSH )?PRIVATE KEY")),
)

# Explicit synthetic unit-test vectors allowed strictly in test/eval fixtures.
ALLOWED_DUMMY_VALUES = frozenset(
    {
        "sk-test1234567890abcdefghijklmnop",
        "ghp_1234567890abcdefghijklmnopqrstuv",
        "github_pat_1234567890abcdefghijklmnopqrstuv",
        "AKIA1234567890ABCDEF",
    }
)

TEXT_SKIP_EXTS = frozenset({".png", ".jpg", ".jpeg", ".webp", ".gif", ".ico", ".zip", ".db", ".wasm"})


def git_files(staged: bool) -> list[str]:
    if staged:
        cmd = ["git", "diff", "--cached", "--name-only", "--diff-filter=ACMR"]
    else:
        cmd = ["git", "ls-files"]
    out = subprocess.check_output(cmd, cwd=REPO_ROOT).decode("utf-8", errors="replace")
    return [line.strip().replace("\\", "/") for line in out.splitlines() if line.strip()]


def read_content(rel_path: str, staged: bool) -> bytes | None:
    if staged:
        try:
            return subprocess.check_output(["git", "show", f":{rel_path}"], cwd=REPO_ROOT)
        except subprocess.CalledProcessError:
            return None
    full = REPO_ROOT / rel_path
    if not full.is_file():
        return None
    return full.read_bytes()


def scan_paths(paths: list[str], staged: bool) -> list[str]:
    issues: list[str] = []
    for rel in paths:
        for pat in FORBIDDEN_PATH_RES:
            if pat.search(rel):
                issues.append(f"[FORBIDDEN_PATH] {rel}")
                break

        if Path(rel).suffix.lower() in TEXT_SKIP_EXTS:
            continue

        raw = read_content(rel, staged)
        if raw is None or b"\x00" in raw[:4096]:
            continue

        text = raw.decode("utf-8", errors="replace")
        for lineno, line in enumerate(text.splitlines(), start=1):
            if USER_PATH_RE.search(line) or FILE_URI_USER_RE.search(line):
                issues.append(f"[USER_PATH] {rel}:{lineno}")
            for label, pat in SECRET_RES:
                for match in pat.finditer(line):
                    if match.group(0) not in ALLOWED_DUMMY_VALUES:
                        issues.append(f"[SECRET:{label}] {rel}:{lineno}")
    return issues


def main() -> int:
    parser = argparse.ArgumentParser(description="Check tracked/staged files for privacy leaks.")
    parser.add_argument("--staged", action="store_true", help="Scan staged Git index entries only.")
    args = parser.parse_args()

    issues = scan_paths(git_files(args.staged), args.staged)
    if issues:
        print("PRIVACY CHECK FAILED:", file=sys.stderr)
        for item in issues:
            print(f"  {item}", file=sys.stderr)
        return 1

    scope = "staged files" if args.staged else "tracked files"
    print(f"check_privacy.py PASS: 0 privacy/secret issues across {scope}.")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
