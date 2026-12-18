# winpercept (npm / npx launcher)

Zero-dependency Windows x64 launcher for the **WinPercept v1.0.0** AI perception runtime (`Apache-2.0`).

## Usage

```powershell
# Run CLI commands directly via npx
npx winpercept desktop-list --json
npx winpercept --help

# Start the 8-tool MCP stdio server (launcher logs strictly to stderr)
npx winpercept mcp
```

## Binary Resolution Order

1. `WINPERCEPT_BIN` environment variable (explicit binary override)
2. Local workspace build (`target/release/winpercept.exe`) when running inside a source checkout
3. Cached release binary at `%LOCALAPPDATA%\WinPercept\bin\1.0.0\winpercept.exe`

On a cache miss, the launcher downloads `winpercept-v1.0.0-x86_64-pc-windows-msvc.zip` from GitHub Releases, verifies the archive `SHA-256` **before extraction** (fail-closed on mismatch), and extracts `winpercept.exe` and `config/*.toml` into `%LOCALAPPDATA%\WinPercept\bin\1.0.0\`.

## SHA-256 Verification

- Release zip (`winpercept-v1.0.0-x86_64-pc-windows-msvc.zip`):
  `b2f17c1717077b1c440127110f71c07ed56df3aaf76b2ee17002edd2edde746f`

Run the offline launcher self-check:

```powershell
node bin/winpercept.js --launcher-check
```
