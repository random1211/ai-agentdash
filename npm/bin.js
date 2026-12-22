#!/usr/bin/env node
const fs = require('fs');
const os = require('os');
const path = require('path');
const { spawnSync } = require('child_process');
const { version, repository } = require('./package.json');

const targets = {
  'linux-x64': 'x86_64-unknown-linux-musl',
  'darwin-x64': 'x86_64-apple-darwin',
  'darwin-arm64': 'aarch64-apple-darwin',
  'win32-x64': 'x86_64-pc-windows-msvc',
};

async function main() {
  const target = targets[`${process.platform}-${process.arch}`];
  if (!target) throw new Error('no prebuilt binary for this platform, try cargo install');

  const ext = process.platform === 'win32' ? '.exe' : '';
  // not the npx cache, the hooks keep pointing at this file
  const binary = path.join(os.homedir(), '.ai-agentdash', version, `ai-agentdash${ext}`);

  if (!fs.existsSync(binary)) {
    const repo = repository.url.replace(/^git\+|\.git$/g, '');
    const res = await fetch(`${repo}/releases/download/v${version}/ai-agentdash-${target}${ext}`);
    if (!res.ok) throw new Error(`download failed with ${res.status}`);

    fs.mkdirSync(path.dirname(binary), { recursive: true });
    fs.writeFileSync(`${binary}.part`, Buffer.from(await res.arrayBuffer()), { mode: 0o755 });
    fs.renameSync(`${binary}.part`, binary);
  }

  const run = spawnSync(binary, process.argv.slice(2), { stdio: 'inherit' });
  process.exit(run.status ?? 1);
}

main().catch((err) => {
  console.error(`ai-agentdash: ${err.message}`);
  process.exit(1);
});
