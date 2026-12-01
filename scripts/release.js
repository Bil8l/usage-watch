#!/usr/bin/env node
/**
 * One-command release helper for Usage Watch.
 *
 * Usage:
 *   npm run release -- patch             # bump patch, test, build dist/UsageWatch.exe + dist/app.asar
 *   npm run release -- minor --publish   # bump minor, test, build, tag, push, and publish GitHub Release
 *   npm run release -- 1.2.0 --publish   # explicit semver version
 */

const fs = require('fs');
const path = require('path');
const { execFileSync, execSync } = require('child_process');
const { parseSemver } = require('../src/core/updater');

const ROOT = path.resolve(__dirname, '..');
const PKG_PATH = path.join(ROOT, 'package.json');
const LOCK_PATH = path.join(ROOT, 'package-lock.json');

function bumpVersion(current, spec) {
  const cur = parseSemver(current);
  if (!cur) throw new Error(`Invalid current version in package.json: ${current}`);
  if (spec === 'patch') return `${cur.major}.${cur.minor}.${cur.patch + 1}`;
  if (spec === 'minor') return `${cur.major}.${cur.minor + 1}.0`;
  if (spec === 'major') return `${cur.major + 1}.0.0`;
  const clean = String(spec || '').trim().replace(/^v/i, '');
  if (!parseSemver(clean)) {
    throw new Error(`Invalid version argument "${spec}". Use patch, minor, major, or X.Y.Z.`);
  }
  return clean;
}

function run(cmd, args = [], opts = {}) {
  console.log(`\n> ${cmd} ${args.join(' ')}`);
  execFileSync(cmd, args, { cwd: ROOT, stdio: 'inherit', ...opts });
}

function runShell(command) {
  console.log(`\n> ${command}`);
  execSync(command, { cwd: ROOT, stdio: 'inherit' });
}

function main() {
  const rawArgs = process.argv.slice(2);
  const publish = rawArgs.includes('--publish');
  const skipBuild = rawArgs.includes('--skip-build');
  const versionArg = rawArgs.find((a) => !a.startsWith('-'));

  const pkg = JSON.parse(fs.readFileSync(PKG_PATH, 'utf8'));
  const nextVersion = versionArg ? bumpVersion(pkg.version, versionArg) : pkg.version;
  const tag = `v${nextVersion}`;

  if (nextVersion !== pkg.version) {
    pkg.version = nextVersion;
    fs.writeFileSync(PKG_PATH, JSON.stringify(pkg, null, 2) + '\n', 'utf8');
    if (fs.existsSync(LOCK_PATH)) {
      const lock = JSON.parse(fs.readFileSync(LOCK_PATH, 'utf8'));
      lock.version = nextVersion;
      if (lock.packages && lock.packages['']) {
        lock.packages[''].version = nextVersion;
      }
      fs.writeFileSync(LOCK_PATH, JSON.stringify(lock, null, 2) + '\n', 'utf8');
    }
    console.log(`Updated version -> ${nextVersion}`);
  } else {
    console.log(`Keeping current version: ${nextVersion}`);
  }

  runShell('npm test');

  if (!skipBuild) {
    runShell('npm run build:exe');
  }

  const exePath = path.join(ROOT, 'dist', 'UsageWatch.exe');
  const unpackedAsar = path.join(ROOT, 'dist', 'win-unpacked', 'resources', 'app.asar');
  const stagedAsar = path.join(ROOT, 'dist', 'app.asar');

  if (!fs.existsSync(exePath)) {
    throw new Error(`Expected built executable at ${exePath}`);
  }
  if (fs.existsSync(unpackedAsar)) {
    fs.copyFileSync(unpackedAsar, stagedAsar);
  }

  const assets = [exePath];
  if (fs.existsSync(stagedAsar)) assets.push(stagedAsar);

  if (!publish) {
    console.log(`\nBuild ready for ${tag}:`);
    assets.forEach((a) => console.log(`  - ${path.relative(ROOT, a)}`));
    console.log(`\nTo publish directly to GitHub Releases:\n  npm run release -- ${nextVersion} --publish`);
    console.log(`Or push tag ${tag} to let GitHub Actions build & publish automatically.`);
    return;
  }

  run('git', ['add', 'package.json', ...(fs.existsSync(LOCK_PATH) ? ['package-lock.json'] : [])]);
  try {
    run('git', ['commit', '-m', `chore(release): ${tag}`]);
  } catch {
    console.log('No version file changes to commit; continuing with tag/release.');
  }
  run('git', ['tag', '-f', tag]);
  run('git', ['push', 'origin', 'HEAD']);
  run('git', ['push', 'origin', tag, '--force']);

  run('gh', [
    'release',
    'create',
    tag,
    ...assets,
    '--title',
    `Usage Watch ${tag}`,
    '--generate-notes'
  ]);

  console.log(`\nPublished GitHub Release ${tag}! Users can now 1-click update inside Usage Watch.`);
}

try {
  main();
} catch (err) {
  console.error(`\nRelease failed: ${err.message}`);
  process.exit(1);
}
