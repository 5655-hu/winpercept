# WinPercept Browser Bridge (MV3 Extension)

Minimal, zero-dependency Manifest V3 extension that connects everyday Microsoft Edge / Chrome tabs to WinPercept **without** `--remote-debugging-port`.

## Security Model
- Permissions are strictly limited to `activeTab`, `scripting`, and `nativeMessaging`.
- No `<all_urls>`, `cookies`, or `webRequest` permissions.
- Disabled by default in WinPercept (`[channels.browser_ext].enabled = false`).
- You must click the extension toolbar icon on each tab to attach it (badge shows `WP`); click again or close the tab to revoke immediately.
- Password inputs are redacted inside the page before returning bytes to the host.

## Setup
1. Open `edge://extensions` or `chrome://extensions`, enable **Developer mode**, and click **Load unpacked** pointing at this directory.
2. Copy the assigned Extension ID and run:
   ```powershell
   winpercept browser-ext install --browser edge --extension-id <EXT_ID>
   ```
3. Enable `[channels.browser_ext].enabled = true` in `config/policy.standard.toml`.
4. To remove the registry registration:
   ```powershell
   winpercept browser-ext uninstall --browser edge
   ```
