#!/usr/bin/env node
// Renames the project everywhere: node scripts/rename.js new-name [npm-scope]
const fs = require('fs');
const path = require('path');

const [name, scope] = process.argv.slice(2);
if (!name || !/^[a-z][a-z0-9-]*$/.test(name)) {
  console.error('usage: node scripts/rename.js new-name [npm-scope]\nThe name may use lowercase letters, digits and dashes.');
  process.exit(1);
}

const old = 'ai-agentdash';
const oldDir = '.agentdash';
const root = path.join(__dirname, '..');
const skip = new Set(['target', 'node_modules', '.git']);
const textual = /\.(rs|toml|md|yml|json|js|html|svg|sh)$/;
let changed = 0;

function walk(dir) {
  for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
    if (skip.has(entry.name)) continue;
    const full = path.join(dir, entry.name);
    if (entry.isDirectory()) walk(full);
    else if (textual.test(entry.name) || ['.gitignore', 'LICENSE'].includes(entry.name)) rewrite(full);
  }
}

function rewrite(file) {
  const before = fs.readFileSync(file, 'utf8');
  let after = before.split(oldDir).join('.' + name).split(old).join(name);
  // what is left is the bare word, in temp folder names and the git author email
  if (!name.includes('agentdash')) after = after.split('agentdash').join(name);
  // the Rust code also keeps the old project name for hooks written before a rename
  if (file.endsWith('init.rs')) after = after.replace(/c\.contains\("[^"]*"\) \|\| c\.contains\("agent-blackbox"\)/, `c.contains("${name}") || c.contains("agent-blackbox") || c.contains("${old}")`);
  if (scope) after = after.split('@random1211/').join('@' + scope + '/');
  if (after !== before) { fs.writeFileSync(file, after); changed++; }
}

walk(root);
console.log(`Renamed to ${name} in ${changed} files.`);
console.log('Next: rename the GitHub repo, check the name is free on npm, then commit.');
