param(
    [string]$Version = ""
)

$ErrorActionPreference = "Stop"

$RepoRoot = (Resolve-Path (Join-Path $PSScriptRoot "..\..")).Path
if ([string]::IsNullOrWhiteSpace($Version)) {
    $CargoTomlPath = Join-Path $RepoRoot "Cargo.toml"
    $CargoText = Get-Content -Path $CargoTomlPath -Raw
    if ($CargoText -match '(?ms)^\[workspace\.package\].*?^\s*version\s*=\s*"([^"]+)"') {
        $Version = $Matches[1]
    } else {
        throw "Could not determine workspace version from $CargoTomlPath"
    }
}
$Tag = "v$Version"
$ZipName = "winpercept-$Tag-x86_64-pc-windows-msvc.zip"
$DistDir = Join-Path $RepoRoot "dist\$Tag"
$StageDir = Join-Path $DistDir "_stage"
$ZipPath = Join-Path $DistDir $ZipName
$DistExePath = Join-Path $DistDir "winpercept.exe"
$DistSumsPath = Join-Path $DistDir "SHA256SUMS.txt"
$TrackedSumsPath = Join-Path $RepoRoot "packaging\release\SHA256SUMS.$Tag.txt"

Push-Location $RepoRoot
try {
    Write-Host "[1/5] Building release binary (cargo build --release --locked --workspace)..."
    cargo build --release --locked --workspace
    if ($LASTEXITCODE -ne 0) {
        throw "cargo build --release --locked --workspace failed with exit code $LASTEXITCODE"
    }

    $TargetExe = Join-Path $RepoRoot "target\release\winpercept.exe"
    if (-not (Test-Path $TargetExe)) {
        throw "Expected release binary not found: $TargetExe"
    }

    Write-Host "[2/5] Staging flat release layout into $StageDir..."
    if (Test-Path $StageDir) {
        Remove-Item -Path $StageDir -Recurse -Force
    }
    New-Item -ItemType Directory -Path $DistDir -Force | Out-Null
    New-Item -ItemType Directory -Path (Join-Path $StageDir "config") -Force | Out-Null

    Copy-Item -Path $TargetExe -Destination (Join-Path $StageDir "winpercept.exe") -Force
    Copy-Item -Path $TargetExe -Destination $DistExePath -Force
    Copy-Item -Path (Join-Path $RepoRoot "LICENSE") -Destination (Join-Path $StageDir "LICENSE") -Force

    $ConfigFiles = Get-ChildItem -Path (Join-Path $RepoRoot "config") -Filter "*.toml" -File
    if ($ConfigFiles.Count -eq 0) {
        throw "No config/*.toml files found to package"
    }
    foreach ($cfg in $ConfigFiles) {
        Copy-Item -Path $cfg.FullName -Destination (Join-Path $StageDir "config\$($cfg.Name)") -Force
    }

    Write-Host "[3/5] Creating flat-root archive $ZipPath..."
    if (Test-Path $ZipPath) {
        Remove-Item -Path $ZipPath -Force
    }
    Compress-Archive -Path "$StageDir\*" -DestinationPath $ZipPath -Force

    # Verify flat-root zip entries (no outer wrapper directory)
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    $ZipArchive = [System.IO.Compression.ZipFile]::OpenRead($ZipPath)
    try {
        $EntryNames = @($ZipArchive.Entries | ForEach-Object { $_.FullName -replace '\\', '/' })
    } finally {
        $ZipArchive.Dispose()
    }
    foreach ($required in @("winpercept.exe", "LICENSE", "config/budget.default.toml", "config/policy.standard.toml")) {
        if ($EntryNames -notcontains $required) {
            throw "Missing required flat-root zip entry: $required (got: $($EntryNames -join ', '))"
        }
    }

    Remove-Item -Path $StageDir -Recurse -Force

    Write-Host "[4/5] Computing SHA-256 checksums..."
    $ExeHash = (Get-FileHash -Path $TargetExe -Algorithm SHA256).Hash.ToLowerInvariant()
    $ZipHash = (Get-FileHash -Path $ZipPath -Algorithm SHA256).Hash.ToLowerInvariant()

    $SumsContent = @(
        "$ExeHash  winpercept.exe"
        "$ZipHash  $ZipName"
    ) -join "`n"
    $SumsContent += "`n"

    $Utf8NoBom = New-Object System.Text.UTF8Encoding($false)
    [System.IO.File]::WriteAllText($DistSumsPath, $SumsContent, $Utf8NoBom)
    [System.IO.File]::WriteAllText($TrackedSumsPath, $SumsContent, $Utf8NoBom)

    Write-Host "[5/5] Verifying written checksums..."
    $VerifyExeTarget = (Get-FileHash -Path $TargetExe -Algorithm SHA256).Hash.ToLowerInvariant()
    $VerifyExeDist = (Get-FileHash -Path $DistExePath -Algorithm SHA256).Hash.ToLowerInvariant()
    $VerifyZip = (Get-FileHash -Path $ZipPath -Algorithm SHA256).Hash.ToLowerInvariant()

    if ($VerifyExeTarget -ne $ExeHash -or $VerifyExeDist -ne $ExeHash) {
        throw "SHA-256 mismatch for winpercept.exe"
    }
    if ($VerifyZip -ne $ZipHash) {
        throw "SHA-256 mismatch for $ZipName"
    }

    $ParsedDist = Get-Content -Path $DistSumsPath -Raw
    $ParsedTracked = Get-Content -Path $TrackedSumsPath -Raw
    if ($ParsedDist -ne $SumsContent -or $ParsedTracked -ne $SumsContent) {
        throw "Checksum file content verification failed"
    }

    Write-Host "Release build and checksum verification succeeded:"
    Write-Host "  winpercept.exe : $ExeHash"
    Write-Host "  $ZipName : $ZipHash"
    Write-Host "  Dist sums      : $DistSumsPath"
    Write-Host "  Tracked sums   : $TrackedSumsPath"
} finally {
    Pop-Location
}
