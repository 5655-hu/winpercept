#!/usr/bin/env node

import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const EXPECTED_ZIP_SHA256 =
  "de9a943e74548122b0b337faaa787899c5dd4704c89bec22f0d16134e97e00ec";

function main() {
  const npmDir = path.dirname(fileURLToPath(import.meta.url));
  const pkgPath = path.join(npmDir, "package.json");
  const binPath = path.join(npmDir, "bin", "winpercept.js");
  const readmePath = path.join(npmDir, "README.md");
  const releaseExePath = path.resolve(
    npmDir,
    "..",
    "..",
    "target",
    "release",
    "winpercept.exe"
  );

  assert.ok(fs.existsSync(pkgPath), `Missing ${pkgPath}`);
  assert.ok(fs.existsSync(binPath), `Missing ${binPath}`);
  assert.ok(fs.existsSync(readmePath), `Missing ${readmePath}`);
  assert.ok(fs.existsSync(releaseExePath), `Missing release binary ${releaseExePath}`);

  const pkg = JSON.parse(fs.readFileSync(pkgPath, "utf8"));
  assert.equal(pkg.name, "winpercept", "package.json name must be winpercept");
  assert.equal(pkg.version, "1.1.1", "package.json version must be 1.1.1");
  assert.equal(pkg.license, "Apache-2.0", "package.json license must be Apache-2.0");
  assert.deepEqual(pkg.os, ["win32"], "package.json os must be ['win32']");
  assert.deepEqual(pkg.cpu, ["x64"], "package.json cpu must be ['x64']");
  assert.deepEqual(pkg.dependencies, {}, "package.json dependencies must be {}");
  assert.deepEqual(
    pkg.bin,
    { winpercept: "bin/winpercept.js" },
    "package.json bin must map winpercept -> bin/winpercept.js"
  );
  assert.ok(pkg.engines && pkg.engines.node, "package.json engines.node must be set");

  const cleanEnv = { ...process.env };
  delete cleanEnv.WINPERCEPT_BIN;

  const syntaxCheck = spawnSync(process.execPath, ["--check", binPath], {
    cwd: npmDir,
    env: cleanEnv,
    encoding: "utf8",
  });
  assert.equal(
    syntaxCheck.status,
    0,
    `node --check failed: ${syntaxCheck.stderr || syntaxCheck.stdout}`
  );

  const launcherCheck = spawnSync(process.execPath, [binPath, "--launcher-check"], {
    cwd: npmDir,
    env: cleanEnv,
    encoding: "utf8",
  });
  assert.equal(
    launcherCheck.status,
    0,
    `--launcher-check failed (${launcherCheck.status}): ${launcherCheck.stderr}`
  );
  const checkJson = JSON.parse(launcherCheck.stdout);
  assert.equal(checkJson.ok, true, "--launcher-check ok must be true");
  assert.equal(checkJson.version, "1.1.1", "--launcher-check version must be 1.1.1");
  assert.equal(
    checkJson.expectedZipSha256,
    EXPECTED_ZIP_SHA256,
    "--launcher-check SHA-256 mismatch"
  );
  assert.equal(
    path.resolve(checkJson.resolvedBinaryPath),
    releaseExePath,
    "--launcher-check must resolve local target/release/winpercept.exe"
  );
  assert.equal(checkJson.resolvedBinaryExists, true);

  const helpRun = spawnSync(process.execPath, [binPath, "--help"], {
    cwd: npmDir,
    env: cleanEnv,
    encoding: "utf8",
  });
  assert.equal(
    helpRun.status,
    0,
    `winpercept.js --help failed (${helpRun.status}): ${helpRun.stderr}`
  );
  assert.ok(
    /^winpercept v(?:1|2)\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?/m.test(helpRun.stdout),
    `Expected 'winpercept v1.x.y' or 'winpercept v2.x.y(-pre)' in --help stdout, got:\n${helpRun.stdout}`
  );
  assert.equal(
    helpRun.stderr.trim(),
    "",
    `Expected clean stderr on --help pass-through, got: ${helpRun.stderr}`
  );

  process.stdout.write(
    `validate_npm.mjs PASS: package.json + syntax + --launcher-check + --help (${releaseExePath})\n`
  );
}

main();
