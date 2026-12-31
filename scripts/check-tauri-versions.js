#!/usr/bin/env node

/**
 * 校验 Cargo.lock 中的 tauri / tauri-plugin-* 与 web 已安装 @tauri-apps/*
 * 的主次版本（major.minor）是否一致。不编译 Rust，不依赖 tauri-cli。
 */

const fs = require('fs');
const path = require('path');

const repoRoot = path.join(__dirname, '..');
const cargoTomlPath = path.join(repoRoot, 'Cargo.toml');
const cargoLockPath = path.join(repoRoot, 'Cargo.lock');
const webDir = path.join(repoRoot, 'web');

/** @type {Record<string, string>} */
const RUST_TO_NPM = {
  tauri: '@tauri-apps/api',
  'tauri-plugin-dialog': '@tauri-apps/plugin-dialog',
  'tauri-plugin-process': '@tauri-apps/plugin-process',
  'tauri-plugin-shell': '@tauri-apps/plugin-shell',
  'tauri-plugin-updater': '@tauri-apps/plugin-updater',
};

function majorMinor(version) {
  const parts = String(version).trim().split('.');
  if (parts.length < 2 || parts[0] === '' || parts[1] === '') {
    return null;
  }
  return `${parts[0]}.${parts[1]}`;
}

/**
 * @param {string} lockText
 * @returns {Record<string, string>}
 */
function parseCargoLockVersions(lockText) {
  /** @type {Record<string, string>} */
  const versions = {};
  const normalized = lockText.replace(/\r\n/g, '\n').replace(/\r/g, '\n');
  const blocks = normalized.split(/\n\[\[package\]\]\n/);
  for (const block of blocks) {
    const nameMatch = block.match(/^name = "([^"]+)"/m);
    const versionMatch = block.match(/^version = "([^"]+)"/m);
    if (!nameMatch || !versionMatch) continue;
    versions[nameMatch[1]] = versionMatch[1];
  }
  return versions;
}

/**
 * @param {string} cargoToml
 * @returns {string[]}
 */
function listRustTauriCratesFromManifest(cargoToml) {
  /** @type {string[]} */
  const crates = ['tauri'];
  const depBlock = cargoToml.match(/^\[dependencies\][\s\S]*?(?=^\[|\Z)/m);
  if (!depBlock) return crates;

  for (const rustName of Object.keys(RUST_TO_NPM)) {
    if (rustName === 'tauri') continue;
    const pattern = new RegExp(`^${rustName.replace(/-/g, '\\-')}\\s*=`, 'm');
    if (pattern.test(depBlock[0])) {
      crates.push(rustName);
    }
  }
  return crates;
}

/**
 * @param {string} npmPackage
 * @returns {string}
 */
function readInstalledNpmVersion(npmPackage) {
  const pkgJsonPath = path.join(webDir, 'node_modules', npmPackage, 'package.json');
  if (!fs.existsSync(pkgJsonPath)) {
    throw new Error(
      `未找到 ${pkgJsonPath}。请先在 web/ 目录执行 pnpm install。`,
    );
  }
  const pkg = JSON.parse(fs.readFileSync(pkgJsonPath, 'utf-8'));
  if (!pkg.version) {
    throw new Error(`${npmPackage} 的 package.json 缺少 version 字段`);
  }
  return pkg.version;
}

function main() {
  if (!fs.existsSync(cargoLockPath)) {
    console.error('❌ 找不到 Cargo.lock');
    process.exit(1);
  }
  if (!fs.existsSync(cargoTomlPath)) {
    console.error('❌ 找不到 Cargo.toml');
    process.exit(1);
  }

  const cargoToml = fs.readFileSync(cargoTomlPath, 'utf-8');
  const lockVersions = parseCargoLockVersions(fs.readFileSync(cargoLockPath, 'utf-8'));
  const rustCrates = listRustTauriCratesFromManifest(cargoToml);

  /** @type {{ rust: string, npm: string, rustVer: string, npmVer: string, rustMm: string, npmMm: string }[]} */
  const mismatches = [];

  for (const rustName of rustCrates) {
    const npmName = RUST_TO_NPM[rustName];
    if (!npmName) {
      console.error(`❌ 未配置 ${rustName} 对应的前端包名`);
      process.exit(1);
    }

    const rustVer = lockVersions[rustName];
    if (!rustVer) {
      console.error(`❌ Cargo.lock 中未找到 crate「${rustName}」`);
      process.exit(1);
    }

    let npmVer;
    try {
      npmVer = readInstalledNpmVersion(npmName);
    } catch (err) {
      console.error(`❌ ${err.message}`);
      process.exit(1);
    }

    const rustMm = majorMinor(rustVer);
    const npmMm = majorMinor(npmVer);
    if (!rustMm || !npmMm) {
      console.error(`❌ 无法解析主次版本：${rustName}@${rustVer} ↔ ${npmName}@${npmVer}`);
      process.exit(1);
    }

    if (rustMm !== npmMm) {
      mismatches.push({ rust: rustName, npm: npmName, rustVer, npmVer, rustMm, npmMm });
    }
  }

  if (mismatches.length > 0) {
    console.error('❌ Tauri Rust 与前端 @tauri-apps/* 主次版本不一致：\n');
    for (const m of mismatches) {
      console.error(
        `  • ${m.rust} (Cargo.lock ${m.rustVer} → ${m.rustMm})` +
          ` ↔ ${m.npm} (已安装 ${m.npmVer} → ${m.npmMm})`,
      );
    }
    console.error(
      '\n请对齐 web/package.json 中的 @tauri-apps/* 与 Cargo.lock，然后重新 pnpm install。',
    );
    process.exit(1);
  }

  console.log('✅ Tauri Rust 与前端 @tauri-apps/* 主次版本一致');
  for (const rustName of rustCrates) {
    const npmName = RUST_TO_NPM[rustName];
    const rustVer = lockVersions[rustName];
    const npmVer = readInstalledNpmVersion(npmName);
    console.log(`   ${rustName} ${majorMinor(rustVer)} ↔ ${npmName} ${majorMinor(npmVer)}`);
  }
}

main();