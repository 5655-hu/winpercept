"""Audit all resolved Cargo.lock dependencies for V3 permissive license compliance."""

from __future__ import annotations

import json
from pathlib import Path
import re
import subprocess
import sys

REPO_ROOT = Path(__file__).resolve().parents[2]
AUDIT_OUT = REPO_ROOT / "packaging" / "release" / "LICENSE_AUDIT_v1.0.0.md"

ALLOWED_LICENSES = frozenset(
    {
        "Apache-2.0",
        "MIT",
        "BSD-2-Clause",
        "BSD-3-Clause",
        "0BSD",
        "ISC",
        "Unlicense",
        "Zlib",
        "Unicode-3.0",
    }
)

FORBIDDEN_PATTERN = re.compile(r"\b(AGPL|GPL|LGPL)(?:-[0-9.]+)?(?:-only|-or-later)?\b", re.IGNORECASE)


def _strip_parens(expr: str) -> str:
    expr = expr.strip()
    while expr.startswith("(") and expr.endswith(")"):
        depth = 0
        balanced = True
        for idx, ch in enumerate(expr):
            if ch == "(":
                depth += 1
            elif ch == ")":
                depth -= 1
                if depth == 0 and idx < len(expr) - 1:
                    balanced = False
                    break
        if balanced and depth == 0:
            expr = expr[1:-1].strip()
        else:
            break
    return expr


def _split_top_level(expr: str, sep_regex: str) -> list[str]:
    parts: list[str] = []
    depth = 0
    last = 0
    i = 0
    pattern = re.compile(sep_regex)
    while i < len(expr):
        if expr[i] == "(":
            depth += 1
            i += 1
        elif expr[i] == ")":
            depth -= 1
            i += 1
        elif depth == 0:
            m = pattern.match(expr, i)
            if m:
                parts.append(expr[last:i].strip())
                i = m.end()
                last = i
                continue
            i += 1
        else:
            i += 1
    parts.append(expr[last:].strip())
    return [p for p in parts if p]


def is_permissive_spdx(raw_license: str | None) -> tuple[bool, bool, str]:
    """Return (compliant, is_gpl_or_agpl_only, reason)."""
    if not raw_license or not raw_license.strip():
        return False, False, "missing SPDX license"
    expr = _strip_parens(raw_license)

    # Top-level OR (or '/') means any compliant branch satisfies the package license.
    or_branches = _split_top_level(expr, r"\s+OR\s+|/")
    if len(or_branches) > 1:
        branch_results = [is_permissive_spdx(b) for b in or_branches]
        if any(ok for ok, _, _ in branch_results):
            return True, False, "OR-branch permissive"
        has_gpl = all(gpl for _, gpl, _ in branch_results)
        return False, has_gpl, f"no compliant OR branch in '{raw_license}'"

    # Top-level AND means all conjuncts must be compliant.
    and_parts = _split_top_level(expr, r"\s+AND\s+")
    if len(and_parts) > 1:
        part_results = [is_permissive_spdx(p) for p in and_parts]
        all_ok = all(ok for ok, _, _ in part_results)
        any_gpl = any(gpl for _, gpl, _ in part_results)
        reason = "AND-all permissive" if all_ok else f"non-compliant AND clause in '{raw_license}'"
        return all_ok, any_gpl, reason

    token = _strip_parens(expr)
    if FORBIDDEN_PATTERN.search(token):
        return False, True, f"forbidden copyleft license '{token}'"
    if token in ALLOWED_LICENSES:
        return True, False, "allowed permissive SPDX"
    return False, False, f"unapproved license '{token}'"


def main() -> int:
    proc = subprocess.run(
        ["cargo", "metadata", "--format-version", "1", "--locked"],
        cwd=REPO_ROOT,
        capture_output=True,
        text=True,
        encoding="utf-8",
    )
    if proc.returncode != 0:
        sys.stderr.write(proc.stderr or "cargo metadata failed\n")
        return proc.returncode or 1

    metadata = json.loads(proc.stdout)
    packages_by_id = {pkg["id"]: pkg for pkg in metadata["packages"]}
    resolve_nodes = metadata.get("resolve", {}).get("nodes", [])
    resolved_ids = sorted({node["id"] for node in resolve_nodes}, key=lambda pid: (packages_by_id[pid]["name"], packages_by_id[pid]["version"]))

    rows: list[tuple[str, str, str, bool, bool, str]] = []
    license_counts: dict[str, int] = {}
    violations: list[str] = []
    gpl_violations: list[str] = []

    for pkg_id in resolved_ids:
        pkg = packages_by_id[pkg_id]
        name = pkg["name"]
        version = pkg["version"]
        lic = pkg.get("license")
        lic_label = lic if lic else f"(license_file={pkg.get('license_file') or 'NONE'})"
        ok, is_gpl, reason = is_permissive_spdx(lic)
        rows.append((name, version, lic_label, ok, is_gpl, reason))
        license_counts[lic_label] = license_counts.get(lic_label, 0) + 1
        if not ok:
            violations.append(f"{name} {version}: {lic_label} ({reason})")
        if is_gpl:
            gpl_violations.append(f"{name} {version}: {lic_label}")

    status = "PASS" if (not violations and not gpl_violations) else "FAIL"
    lines: list[str] = [
        "# WinPercept v1.0.0 License Audit (`Cargo.lock`)",
        "",
        f"- **Audit Status**: `{status}` (`V3` 100% Permissive OSI Compliance)",
        f"- **Resolved Packages Checked**: `{len(rows)}`",
        f"- **GPL-only / AGPL Crates**: `{len(gpl_violations)}`",
        f"- **Non-Permissive / Unapproved Crates**: `{len(violations)}`",
        f"- **Allowed SPDX Identifiers**: `{', '.join(sorted(ALLOWED_LICENSES))}` (plus `OR` expressions containing a compliant permissive license)",
        "",
        "## License Breakdown",
        "",
        "| SPDX License Expression | Package Count |",
        "| :--- | ---: |",
    ]
    for lic_expr, count in sorted(license_counts.items(), key=lambda kv: (-kv[1], kv[0])):
        lines.append(f"| `{lic_expr}` | {count} |")

    if violations:
        lines.extend(["", "## Violations", ""])
        for v in violations:
            lines.append(f"- `{v}`")

    lines.extend(
        [
            "",
            "## Resolved Package Inventory",
            "",
            "| Crate | Version | License | Status |",
            "| :--- | :--- | :--- | :--- |",
        ]
    )
    for name, version, lic_label, ok, _, _ in rows:
        lines.append(f"| `{name}` | `{version}` | `{lic_label}` | `{'PASS' if ok else 'FAIL'}` |")

    AUDIT_OUT.parent.mkdir(parents=True, exist_ok=True)
    AUDIT_OUT.write_text("\n".join(lines) + "\n", encoding="utf-8")

    print(
        f"License audit {status}: {len(rows)} resolved packages checked, "
        f"{len(gpl_violations)} GPL/AGPL, {len(violations)} violations -> {AUDIT_OUT}"
    )
    if violations or gpl_violations:
        for v in violations:
            sys.stderr.write(f"VIOLATION: {v}\n")
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
