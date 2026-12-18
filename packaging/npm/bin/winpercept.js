#!/usr/bin/env node
"use strict";

const crypto = require("node:crypto");
const fs = require("node:fs");
const http = require("node:http");
const https = require("node:https");
const os = require("node:os");
const path = require("node:path");
const { spawn, spawnSync } = require("node:child_process");

const VERSION = "1.0.0";
const RELEASE_ZIP_NAME = `winpercept-v${VERSION}-x86_64-pc-windows-msvc.zip`;
const RELEASE_URL = `https://github.com/winpercept/winpercept/releases/download/v${VERSION}/${RELEASE_ZIP_NAME}`;
const EXPECTED_ZIP_SHA256 =
  "b2f17c1717077b1c440127110f71c07ed56df3aaf76b2ee17002edd2edde746f";

function logErr(message) {
  process.stderr.write(`[winpercept-launcher] ${message}\n`);
}

function getLocalAppDataDir() {
  if (process.env.LOCALAPPDATA && process.env.LOCALAPPDATA.trim() !== "") {
    return process.env.LOCALAPPDATA;
  }
  return path.join(os.homedir(), "AppData", "Local");
}

function getCacheBinDir() {
  return path.join(getLocalAppDataDir(), "WinPercept", "bin", VERSION);
}

function getCachedExePath() {
  return path.join(getCacheBinDir(), "winpercept.exe");
}

function getLocalRepoExePath() {
  return path.resolve(__dirname, "..", "..", "..", "target", "release", "winpercept.exe");
}

function resolveBinaryCandidate() {
  const envBin = process.env.WINPERCEPT_BIN;
  if (envBin && envBin.trim() !== "") {
    const resolvedEnv = path.resolve(envBin.trim());
    return {
      source: "env",
      path: resolvedEnv,
      exists: fs.existsSync(resolvedEnv),
    };
  }

  const localRepoExe = getLocalRepoExePath();
  if (fs.existsSync(localRepoExe)) {
    return {
      source: "local_repo",
      path: localRepoExe,
      exists: true,
    };
  }

  const cachedExe = getCachedExePath();
  return {
    source: "cache",
    path: cachedExe,
    exists: fs.existsSync(cachedExe),
  };
}

function downloadFile(url, destPath, redirectsRemaining = 8) {
  return new Promise((resolve, reject) => {
    const client = url.startsWith("https:") ? https : http;
    const req = client.get(
      url,
      {
        headers: {
          "User-Agent": `winpercept-npm-launcher/${VERSION}`,
          Accept: "application/octet-stream",
        },
      },
      (res) => {
        const status = res.statusCode || 0;
        if ([301, 302, 303, 307, 308].includes(status) && res.headers.location) {
          res.resume();
          if (redirectsRemaining <= 0) {
            reject(new Error("Too many HTTP redirects while downloading WinPercept"));
            return;
          }
          const nextUrl = new URL(res.headers.location, url).toString();
          downloadFile(nextUrl, destPath, redirectsRemaining - 1).then(resolve, reject);
          return;
        }

        if (status !== 200) {
          res.resume();
          reject(new Error(`HTTP ${status} downloading ${url}`));
          return;
        }

        const out = fs.createWriteStream(destPath);
        res.pipe(out);
        out.on("finish", () => {
          out.close((err) => {
            if (err) reject(err);
            else resolve();
          });
        });
        out.on("error", (err) => {
          out.destroy();
          reject(err);
        });
        res.on("error", (err) => {
          out.destroy();
          reject(err);
        });
      }
    );

    req.on("error", reject);
    req.setTimeout(120000, () => {
      req.destroy(new Error("Timed out downloading WinPercept release archive"));
    });
  });
}

function computeFileSha256(filePath) {
  return new Promise((resolve, reject) => {
    const hash = crypto.createHash("sha256");
    const stream = fs.createReadStream(filePath);
    stream.on("data", (chunk) => hash.update(chunk));
    stream.on("end", () => resolve(hash.digest("hex").toLowerCase()));
    stream.on("error", reject);
  });
}

function extractArchiveToCache(zipPath, cacheBinDir) {
  const stageDir = fs.mkdtempSync(path.join(os.tmpdir(), "winpercept-extract-"));
  try {
    const psScript = [
      "$ErrorActionPreference = 'Stop'",
      `Expand-Archive -LiteralPath '${zipPath.replace(/'/g, "''")}' -DestinationPath '${stageDir.replace(/'/g, "''")}' -Force`,
    ].join("; ");

    const psResult = spawnSync(
      "powershell.exe",
      ["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-Command", psScript],
      {
        stdio: ["ignore", "pipe", "pipe"],
        encoding: "utf8",
      }
    );

    if (psResult.stdout && psResult.stdout.trim() !== "") {
      logErr(psResult.stdout.trim());
    }
    if (psResult.stderr && psResult.stderr.trim() !== "") {
      logErr(psResult.stderr.trim());
    }
    if (psResult.status !== 0) {
      throw new Error(`Expand-Archive failed with exit code ${psResult.status}`);
    }

    const stagedExe = path.join(stageDir, "winpercept.exe");
    if (!fs.existsSync(stagedExe)) {
      throw new Error("Release archive is missing winpercept.exe at zip root");
    }

    fs.mkdirSync(cacheBinDir, { recursive: true });
    const targetExe = path.join(cacheBinDir, "winpercept.exe");
    fs.copyFileSync(stagedExe, targetExe);

    const stagedLicense = path.join(stageDir, "LICENSE");
    if (fs.existsSync(stagedLicense)) {
      fs.copyFileSync(stagedLicense, path.join(cacheBinDir, "LICENSE"));
    }

    const stagedConfigDir = path.join(stageDir, "config");
    if (fs.existsSync(stagedConfigDir)) {
      const targetConfigDir = path.join(cacheBinDir, "config");
      fs.mkdirSync(targetConfigDir, { recursive: true });
      for (const entry of fs.readdirSync(stagedConfigDir, { withFileTypes: true })) {
        if (entry.isFile() && entry.name.endsWith(".toml")) {
          fs.copyFileSync(
            path.join(stagedConfigDir, entry.name),
            path.join(targetConfigDir, entry.name)
          );
        }
      }
    }
  } finally {
    fs.rmSync(stageDir, { recursive: true, force: true });
  }
}

async function ensureBinary() {
  const candidate = resolveBinaryCandidate();
  if (candidate.source === "env") {
    if (!candidate.exists) {
      throw new Error(`WINPERCEPT_BIN points to a missing file: ${candidate.path}`);
    }
    return candidate.path;
  }

  if (candidate.exists) {
    return candidate.path;
  }

  const cacheBinDir = getCacheBinDir();
  const cachedExe = getCachedExePath();
  const tempZipDir = fs.mkdtempSync(path.join(os.tmpdir(), "winpercept-dl-"));
  const tempZipPath = path.join(tempZipDir, RELEASE_ZIP_NAME);

  try {
    logErr(`Downloading ${RELEASE_URL} ...`);
    await downloadFile(RELEASE_URL, tempZipPath);

    logErr("Verifying SHA-256 checksum before extraction...");
    const actualSha256 = await computeFileSha256(tempZipPath);
    if (actualSha256 !== EXPECTED_ZIP_SHA256.toLowerCase()) {
      throw new Error(
        `SHA-256 mismatch for ${RELEASE_ZIP_NAME}: expected ${EXPECTED_ZIP_SHA256}, got ${actualSha256}`
      );
    }

    logErr(`Extracting winpercept.exe and config/*.toml to ${cacheBinDir}...`);
    extractArchiveToCache(tempZipPath, cacheBinDir);

    if (!fs.existsSync(cachedExe)) {
      throw new Error(`Extraction succeeded but ${cachedExe} is missing`);
    }
    return cachedExe;
  } finally {
    fs.rmSync(tempZipDir, { recursive: true, force: true });
  }
}

function runLauncherCheck() {
  const candidate = resolveBinaryCandidate();
  const shaValid = /^[0-9a-f]{64}$/.test(EXPECTED_ZIP_SHA256);
  const report = {
    ok: VERSION === "1.0.0" && shaValid && process.platform === "win32" && process.arch === "x64",
    version: VERSION,
    platform: process.platform,
    arch: process.arch,
    expectedZipSha256: EXPECTED_ZIP_SHA256,
    releaseUrl: RELEASE_URL,
    cacheDir: getCacheBinDir(),
    resolvedSource: candidate.source,
    resolvedBinaryPath: candidate.path,
    resolvedBinaryExists: candidate.exists,
  };
  process.stdout.write(`${JSON.stringify(report, null, 2)}\n`);
  process.exit(report.ok ? 0 : 1);
}

async function main() {
  const args = process.argv.slice(2);
  if (args.includes("--launcher-check")) {
    runLauncherCheck();
    return;
  }

  if (process.platform !== "win32" || process.arch !== "x64") {
    logErr(`WinPercept requires Windows x64 (detected ${process.platform}/${process.arch}).`);
    process.exit(1);
  }

  const exePath = await ensureBinary();
  const child = spawn(exePath, args, {
    stdio: "inherit",
    windowsHide: false,
  });

  child.on("error", (err) => {
    logErr(`Failed to launch ${exePath}: ${err.message}`);
    process.exit(1);
  });

  child.on("exit", (code, signal) => {
    if (signal) {
      process.exit(1);
    }
    process.exit(code === null ? 1 : code);
  });
}

main().catch((err) => {
  logErr(err && err.stack ? err.message : String(err));
  process.exit(1);
});
