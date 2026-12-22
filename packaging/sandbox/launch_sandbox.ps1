param(
    [Parameter(Mandatory = $false)]
    [string]$BinDir = "",
    [Parameter(Mandatory = $false)]
    [string]$IpcDir = "",
    [Parameter(Mandatory = $false)]
    [string]$MountDir = "",
    [switch]$DryRun
)

$ErrorActionPreference = "Stop"

if ([string]::IsNullOrWhiteSpace($BinDir)) {
    $BinDir = (Resolve-Path (Join-Path $PSScriptRoot "..\..\target\release")).Path
}
if (-not (Test-Path (Join-Path $BinDir "winpercept.exe"))) {
    throw "winpercept.exe not found in '$BinDir'. Run 'cargo build --release --locked' first."
}

if ([string]::IsNullOrWhiteSpace($IpcDir)) {
    $IpcDir = Join-Path $env:TEMP ("winpercept-sandbox-ipc-" + [Guid]::NewGuid().ToString("N"))
}
New-Item -ItemType Directory -Path $IpcDir -Force | Out-Null

# Generate a 256-bit random HMAC-SHA256 bridge token.
$rng = [System.Security.Cryptography.RandomNumberGenerator]::Create()
$bytes = New-Object byte[] 32
$rng.GetBytes($bytes)
$token = ($bytes | ForEach-Object { $_.ToString("x2") }) -join ""
Set-Content -Path (Join-Path $IpcDir "bridge.token") -Value $token -NoNewline -Encoding ASCII

$workBlock = ""
if (-not [string]::IsNullOrWhiteSpace($MountDir)) {
    $resolvedWork = (Resolve-Path $MountDir).Path
    $workBlock = @"
    <MappedFolder>
      <HostFolder>$resolvedWork</HostFolder>
      <SandboxFolder>C:\WinPercept\work</SandboxFolder>
      <ReadOnly>false</ReadOnly>
    </MappedFolder>
"@
}

$templatePath = Join-Path $PSScriptRoot "template.wsb"
$wsbContent = Get-Content -Path $templatePath -Raw -Encoding UTF8
$wsbContent = $wsbContent.Replace("__BIN_DIR__", $BinDir).Replace("__IPC_DIR__", $IpcDir).Replace("__WORK_FOLDER_BLOCK__", $workBlock)

$wsbPath = Join-Path $IpcDir "winpercept.wsb"
Set-Content -Path $wsbPath -Value $wsbContent -Encoding UTF8

Write-Output (@{
    ok = $true
    wsb_path = $wsbPath
    ipc_dir = $IpcDir
    token_file = (Join-Path $IpcDir "bridge.token")
    dry_run = [bool]$DryRun
} | ConvertTo-Json -Compress)

if (-not $DryRun) {
    $wsbExe = Get-Command "WindowsSandbox.exe" -ErrorAction SilentlyContinue
    if (-not $wsbExe) {
        throw "WindowsSandbox.exe is not enabled on this Windows installation (enable 'Windows Sandbox' in Optional Features)."
    }
    Start-Process -FilePath $wsbExe.Source -ArgumentList "`"$wsbPath`""
}
