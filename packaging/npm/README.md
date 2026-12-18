# winpercept (npm / npx launcher)

Zero-dependency Windows x64 launcher for the **WinPercept v1.1.0** AI perception runtime (`Apache-2.0`).

## Status

> **Note**: This package is currently an **in-repo launcher** (`packaging/npm/`) and has **not yet been published** to the public `npm` registry (`registry.npmjs.org`). Run it directly from a checkout or local path as shown below until `npm publish` is completed.

## Usage

```powershell
# Run CLI commands directly from a WinPercept checkout
node ./packaging/npm/bin/winpercept.js desktop-list --json
npx --yes ./packaging/npm --help

# Start the 8-tool MCP stdio server (launcher logs strictly to stderr)
node ./packaging/npm/bin/winpercept.js mcp
```

## Binary Resolution Order

1. `WINPERCEPT_BIN` environment variable (explicit binary override)
2. Local workspace build (`target/release/winpercept.exe`) when running inside a source checkout
3. Cached release binary at `%LOCALAPPDATA%\WinPercept\bin\1.1.0\winpercept.exe`

On a cache miss, the launcher downloads `winpercept-v1.1.0-x86_64-pc-windows-msvc.zip` from GitHub Releases, verifies the archive `SHA-256` **before extraction** (fail-closed on mismatch), and extracts `winpercept.exe` and `config/*.toml` into `%LOCALAPPDATA%\WinPercept\bin\1.1.0\`.

## SHA-256 Verification

- Release zip (`winpercept-v1.1.0-x86_64-pc-windows-msvc.zip`):
  `c398e2d910f534b5e2f201e700b4db130a5ef605713694291f98d92d28fd8dbc`

Run the offline launcher self-check:

```powershell
node bin/winpercept.js --launcher-check
```
