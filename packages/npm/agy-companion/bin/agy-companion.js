#!/usr/bin/env node
'use strict';

const { execFileSync, spawnSync } = require('node:child_process');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');

const PACKAGE_VERSION = (() => {
  try {
    return require('../package.json').version;
  } catch {
    return 'unknown';
  }
})();

const SUPPORTED_TARGETS = new Map([
  [
    'darwin:arm64',
    Object.freeze({
      pkg: '@agy-companion/darwin-arm64',
      specifier: '@agy-companion/darwin-arm64/bin/agy-companion',
    }),
  ],
  [
    'darwin:x64',
    Object.freeze({
      pkg: '@agy-companion/darwin-x64',
      specifier: '@agy-companion/darwin-x64/bin/agy-companion',
    }),
  ],
  [
    'linux:x64',
    Object.freeze({
      pkg: '@agy-companion/linux-x64',
      specifier: '@agy-companion/linux-x64/bin/agy-companion',
    }),
  ],
  [
    'linux:arm64',
    Object.freeze({
      pkg: '@agy-companion/linux-arm64',
      specifier: '@agy-companion/linux-arm64/bin/agy-companion',
    }),
  ],
  [
    'win32:x64',
    Object.freeze({
      pkg: '@agy-companion/win32-x64',
      specifier: '@agy-companion/win32-x64/bin/agy-companion.exe',
    }),
  ],
]);

const SUPPORTED_LIST = 'darwin-arm64, darwin-x64, linux-x64, linux-arm64, win32-x64';

function resolveTarget(platform = process.platform, arch = process.arch) {
  if (typeof platform !== 'string' || typeof arch !== 'string') {
    return null;
  }
  return SUPPORTED_TARGETS.get(`${platform}:${arch}`) || null;
}

function targetKey(platform = process.platform, arch = process.arch) {
  return `${platform}-${arch}`;
}

function binaryName(platform = process.platform) {
  return platform === 'win32' ? 'agy-companion.exe' : 'agy-companion';
}

function isExecutableFile(candidate) {
  if (typeof candidate !== 'string' || candidate.length === 0) {
    return false;
  }
  try {
    const stats = fs.statSync(candidate);
    if (!stats || !stats.isFile()) {
      return false;
    }
    if (process.platform !== 'win32') {
      fs.accessSync(candidate, fs.constants.X_OK);
    }
    return true;
  } catch {
    return false;
  }
}

// An explicit AGY_COMPANION_BIN always wins: it is the same override the Rust launcher
// (plugin/scripts/run-companion.sh) honours, so users have one escape hatch on both paths.
function overrideBinary(env = process.env) {
  const candidate = env && env.AGY_COMPANION_BIN;
  if (!candidate) {
    return null;
  }
  return isExecutableFile(candidate) ? candidate : null;
}

function resolveBinaryPath({
  platform = process.platform,
  arch = process.arch,
  resolve = require.resolve,
  statSync = fs.statSync,
  env = process.env,
} = {}) {
  const override = overrideBinary(env);
  if (override) {
    return override;
  }

  const target = resolveTarget(platform, arch);
  if (!target) {
    const err = new Error(
      `Unsupported platform/architecture: ${String(platform)}-${String(arch)}. ` +
        `Supported targets: ${SUPPORTED_LIST}.`
    );
    err.code = 'UNSUPPORTED_PLATFORM';
    throw err;
  }

  let binaryPath;
  try {
    binaryPath = resolve(target.specifier);
    const stats = statSync(binaryPath);
    if (!stats || !stats.isFile()) {
      throw new Error(`Resolved path is not a regular file: ${binaryPath}`);
    }
  } catch (cause) {
    const key = targetKey(platform, arch);
    const err = new Error(
      [
        `agy-companion ${PACKAGE_VERSION} cannot find its platform binary for ${key}.`,
        '',
        'npm installs optional dependencies best-effort and stays silent when one is',
        'missing, so this is usually a partial install or a registry/mirror that did not',
        `have ${target.pkg}@${PACKAGE_VERSION} yet.`,
        '',
        'Try one of:',
        `  npm install ${target.pkg}@${PACKAGE_VERSION}`,
        `  npm install agy-companion@${PACKAGE_VERSION} --include=optional`,
        '',
        'Or use a binary you already have:',
        '  AGY_COMPANION_BIN=/path/to/agy-companion agy-companion --version',
      ].join('\n')
    );
    err.code = 'MISSING_BINARY';
    err.target = target;
    err.cause = cause;
    throw err;
  }

  return binaryPath;
}

// Install the missing platform package into a throwaway prefix and use that binary once.
// Best-effort by design: any failure returns null, and the caller prints the error above.
function repairMissingBinary({
  target,
  version = PACKAGE_VERSION,
  platform = process.platform,
  arch = process.arch,
  env = process.env,
  spawn = spawnSync,
  log = process.stderr,
} = {}) {
  if (!target || !version || version === 'unknown' || version.includes('-')) {
    return null;
  }
  if (env && env.AGY_COMPANION_NO_SELF_HEAL === '1') {
    return null;
  }

  const key = targetKey(platform, arch);
  let prefix = path.join(os.tmpdir(), 'agy-companion-npm', version, key);
  try {
    fs.mkdirSync(prefix, { recursive: true });
  } catch {
    prefix = os.tmpdir();
  }

  log.write(
    `agy-companion: fetching missing platform package ${target.pkg}@${version} (one-time)…\n`
  );

  let result;
  try {
    result = spawn(
      'npm',
      [
        'install',
        `${target.pkg}@${version}`,
        '--no-save',
        '--no-audit',
        '--no-fund',
        '--loglevel=error',
        '--prefix',
        prefix,
      ],
      { stdio: 'ignore', shell: false, timeout: 120000 }
    );
  } catch {
    return null;
  }
  if (!result || result.status !== 0) {
    return null;
  }

  try {
    const resolved = require.resolve(target.specifier, { paths: [prefix] });
    if (isExecutableFile(resolved)) {
      return resolved;
    }
  } catch {
    // Fall through to the explicit path check below.
  }

  const directPath = path.join(
    prefix,
    'node_modules',
    ...target.pkg.split('/'),
    'bin',
    binaryName(platform)
  );
  return isExecutableFile(directPath) ? directPath : null;
}

function isNpxInvocation(env = process.env, dir = __dirname) {
  if (env && env.npm_command === 'exec') {
    return true;
  }
  if (typeof dir === 'string' && dir.split(/[\\/]+/).includes('_npx')) {
    return true;
  }
  return false;
}

function buildChildEnv(env = process.env, dir = __dirname) {
  if (env && !env.AGY_COMPANION_INSTALL_CHANNEL && isNpxInvocation(env, dir)) {
    return { ...env, AGY_COMPANION_INSTALL_CHANNEL: 'npx' };
  }
  return env;
}

function run(argv = process.argv.slice(2), deps = {}) {
  const platform = deps.platform || process.platform;
  const arch = deps.arch || process.arch;
  const env = deps.env || process.env;

  let binaryPath;
  try {
    binaryPath = resolveBinaryPath({ ...deps, platform, arch, env });
  } catch (err) {
    if (err && err.code === 'MISSING_BINARY') {
      const repaired = repairMissingBinary({ ...deps, target: err.target, platform, arch, env });
      if (repaired) {
        binaryPath = repaired;
      } else {
        process.stderr.write(`agy-companion: ${err.message}\n`);
        process.exit(1);
      }
    } else {
      process.stderr.write(`agy-companion: ${err.message}\n`);
      process.exit(1);
    }
  }

  try {
    execFileSync(binaryPath, argv, {
      stdio: 'inherit',
      shell: false,
      env: buildChildEnv(env),
    });
  } catch (err) {
    if (err && typeof err.status === 'number') {
      process.exit(err.status);
    }
    if (err && typeof err.signal === 'string') {
      const sigNum =
        os.constants && os.constants.signals ? os.constants.signals[err.signal] : undefined;
      try {
        process.kill(process.pid, err.signal);
      } catch (_) {
        // Fall through to deterministic non-zero exit code below.
      }
      process.exit(typeof sigNum === 'number' ? 128 + sigNum : 1);
    }
    const detail = err && err.message ? err.message : String(err);
    process.stderr.write(`agy-companion: failed to launch native binary: ${detail}\n`);
    process.exit(1);
  }
}

if (require.main === module) {
  run();
}

module.exports = {
  PACKAGE_VERSION,
  SUPPORTED_TARGETS,
  resolveTarget,
  resolveBinaryPath,
  repairMissingBinary,
  isNpxInvocation,
  buildChildEnv,
  run,
};
