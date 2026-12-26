# Code Signing & Checksum Verification (`SignPath.io` OSS)

WinPercept distributes a single unsigned Windows binary (`winpercept.exe`) and portable archive (`winpercept-v2.1.0-x86_64-pc-windows-msvc.zip`) under `Apache-2.0` until `SignPath.io` Open Source Foundation signing is activated on the public GitHub repository.

## 1. End-User Verification (`SHA-256` & SmartScreen)

Before running any downloaded release binary, verify its `SHA-256` checksum against `packaging/release/SHA256SUMS.v2.1.0.txt` (or `SHA256SUMS.txt` attached to the GitHub Release):

```powershell
# Verify the downloaded release archive
Get-FileHash -Path .\winpercept-v2.1.0-x86_64-pc-windows-msvc.zip -Algorithm SHA256

# Extract and verify winpercept.exe
Expand-Archive -Path .\winpercept-v2.1.0-x86_64-pc-windows-msvc.zip -DestinationPath .\winpercept
Get-FileHash -Path .\winpercept\winpercept.exe -Algorithm SHA256

# Compare against published checksums
Get-Content .\SHA256SUMS.txt
```

### Windows SmartScreen Note

Until `SignPath.io` Authenticode signatures build Microsoft SmartScreen reputation, Windows may display *"Windows protected your PC"* on first launch of a downloaded executable:

1. Confirm both `Get-FileHash -Algorithm SHA256` outputs match `SHA256SUMS.txt` (or `SHA256SUMS.v2.1.0.txt`) exactly.
2. If you prefer not to bypass SmartScreen, build directly from source with `cargo build --release --locked --workspace`.
3. Otherwise, select **More info** -> **Run anyway** after checksum verification.

Once `SignPath.io` signing is enabled, users can also verify the Authenticode signature:

```powershell
Get-AuthenticodeSignature -FilePath .\winpercept\winpercept.exe | Format-List Status, SignerCertificate
```

## 2. `SignPath.io` Open Source Foundation Onboarding

WinPercept meets the [SignPath Foundation](https://signpath.org/terms) eligibility criteria (`Apache-2.0` OSI-approved license, public GitHub repository, reproducible CI build):

1. **Apply for an OSS Signing Project**: Submit the public GitHub repository URL and `Apache-2.0` license link through the SignPath.io Open Source application.
2. **Configure Organization & Signing Policy**:
   - Create a dedicated `winpercept-release` project in SignPath.
   - Bind the **Trusted Build Configuration** strictly to the repository's release GitHub Actions workflow (e.g., `.github/workflows/release.yml`) triggered only on protected `v*` tags.
   - Require maintainer approval (`Submit -> Review -> Sign`) before signing release artifacts.
3. **Artifact Policy**:
   - Sign only `winpercept.exe` inside the release staging pipeline before packaging `winpercept-v<version>-x86_64-pc-windows-msvc.zip`.
   - Recompute `SHA256SUMS.txt` **after** `SignPath.io` returns the signed `winpercept.exe` so archive and binary hashes reflect the final signed executable.

## 3. GitHub Release Signing Workflow (Zero Repo Secrets)

Never commit signing certificates, `.pfx` files, API tokens, or passwords to the repository.

- **Workflow template**: See `.github/workflows/release.yml` (triggered on `v*` tag push or manual `workflow_dispatch`). Configure repository variables `SIGNPATH_ORGANIZATION_ID`, `SIGNPATH_PROJECT_SLUG`, and `SIGNPATH_SIGNING_POLICY_SLUG`, plus repository secret `SIGNPATH_API_TOKEN` after SignPath Foundation approves the project.
- **Authentication**: Uses repository secret `SIGNPATH_API_TOKEN` (never committed) with `signpath/github-action-submit-signing-request@v3` and `github-artifact-id` so the CI runner never handles raw private keys. If those settings are absent, the workflow safely packages an unsigned release archive with `SHA256SUMS.txt`.
- **Pipeline Steps**:
  1. Checkout tag `v*` and run `cargo test --workspace` + `python packaging/release/audit_licenses.py`.
  2. Build unsigned `target/release/winpercept.exe` via `cargo build --release --locked --workspace` and upload it as an intermediate workflow artifact.
  3. Trigger `signpath/github-action-submit-signing-request@v3` (referencing `SIGNPATH_API_TOKEN`, `SIGNPATH_ORGANIZATION_ID`, `SIGNPATH_PROJECT_SLUG`, and `SIGNPATH_SIGNING_POLICY_SLUG`—zero private key material in repo).
  4. Verify `Get-AuthenticodeSignature` status is `Valid`, repackage the flat-root zip (`winpercept.exe`, `config/*.toml`, `LICENSE`), compute final `SHA256SUMS.txt`, and create a draft GitHub Release (`gh release create --draft`) without overwriting existing releases.
