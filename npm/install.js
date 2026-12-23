#!/usr/bin/env node
'use strict';

const https = require('https');
const http = require('http');
const crypto = require('crypto');
const fs = require('fs');
const path = require('path');
const os = require('os');
const { execFileSync } = require('child_process');

const pkg = require('./package.json');
const VERSION = pkg.version;
const REPO = 'mattcmaddox/Clawde';
const BASE_URL = `https://github.com/${REPO}/releases/download/v${VERSION}`;
const NATIVE_DIR = path.join(__dirname, 'native');

function getPlatform() {
  const platform = process.platform;
  const arch = process.arch;

  // Only the two Linux legs are built and published. Windows and macOS are
  // unsupported (see docs/decisions/drop-windows-support.md) and fall through
  // to the error below rather than downloading an archive that does not exist.
  if (platform === 'linux' && arch === 'x64') {
    return { artifact: 'clawde-linux-x86_64' };
  }
  if (platform === 'linux' && arch === 'arm64') {
    return { artifact: 'clawde-linux-aarch64' };
  }
  throw new Error(
    `Unsupported platform: ${platform}/${arch}.\n` +
    `Build from source: https://github.com/${REPO}#build-from-source`
  );
}

function download(url, dest) {
  return new Promise((resolve, reject) => {
    const file = fs.createWriteStream(dest);
    const get = url.startsWith('https') ? https : http;
    get.get(url, (res) => {
      if (res.statusCode === 301 || res.statusCode === 302) {
        file.close();
        try { fs.unlinkSync(dest); } catch (_) {}
        download(res.headers.location, dest).then(resolve).catch(reject);
        return;
      }
      if (res.statusCode !== 200) {
        file.close();
        try { fs.unlinkSync(dest); } catch (_) {}
        reject(new Error(`HTTP ${res.statusCode} downloading ${url}`));
        return;
      }
      res.pipe(file);
      file.on('finish', () => file.close(resolve));
      file.on('error', (err) => {
        try { fs.unlinkSync(dest); } catch (_) {}
        reject(err);
      });
    }).on('error', (err) => {
      try { fs.unlinkSync(dest); } catch (_) {}
      reject(err);
    });
  });
}

function sha256File(filePath) {
  return crypto.createHash('sha256').update(fs.readFileSync(filePath)).digest('hex');
}

async function verifyChecksum(archivePath, archiveName, pidPrefix) {
  const sumsPath = path.join(os.tmpdir(), `${pidPrefix}.SHA256SUMS`);
  const sumsUrl = `${BASE_URL}/SHA256SUMS`;
  await download(sumsUrl, sumsPath);
  let lines;
  try {
    lines = fs.readFileSync(sumsPath, 'utf8').split(/\r?\n/);
  } finally {
    try { fs.unlinkSync(sumsPath); } catch (_) {}
  }

  let expected = null;
  for (const line of lines) {
    const parts = line.trim().split(/\s+/);
    if (parts.length >= 2 && parts[1] === archiveName) {
      expected = parts[0];
      break;
    }
  }
  if (!expected) {
    throw new Error(`SHA256SUMS has no checksum for ${archiveName}`);
  }

  const actual = sha256File(archivePath);
  if (actual !== expected) {
    throw new Error(
      `checksum mismatch for ${archiveName}: expected ${expected}, got ${actual}`
    );
  }
  console.log('clawde: checksum verified.');
}

async function main() {
  const { artifact } = getPlatform();
  const archive = '.tar.gz';
  const archiveName = `${artifact}${archive}`;
  const url = `${BASE_URL}/${archiveName}`;
  const tmpPrefix = `clawde-install-${process.pid}`;
  const tmpPath = path.join(os.tmpdir(), `${tmpPrefix}${archive}`);
  const binaryDest = path.join(NATIVE_DIR, 'clawde');

  if (fs.existsSync(binaryDest)) {
    console.log('clawde: native binary already present, skipping download.');
    return;
  }

  fs.mkdirSync(NATIVE_DIR, { recursive: true });

  console.log(`clawde: downloading v${VERSION} for ${process.platform}/${process.arch}`);
  console.log(`         ${url}`);
  await download(url, tmpPath);

  try {
    await verifyChecksum(tmpPath, archiveName, tmpPrefix);
  } catch (err) {
    try { fs.unlinkSync(tmpPath); } catch (_) {}
    throw err;
  }

  console.log('clawde: extracting...');
  execFileSync('tar', ['-xzf', tmpPath, '-C', NATIVE_DIR]);

  try { fs.unlinkSync(tmpPath); } catch (_) {}

  if (!fs.existsSync(binaryDest)) {
    throw new Error(`Extraction succeeded but binary not found at ${binaryDest}`);
  }

  fs.chmodSync(binaryDest, 0o755);

  console.log(`clawde: ready — run \`clawde\` to start.`);
}

main().catch((err) => {
  console.error(`\nclawde install failed: ${err.message}`);
  console.error(`Manual install: https://github.com/${REPO}/releases/tag/v${VERSION}\n`);
  process.exit(1);
});
