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
// Like the launcher, a set-but-unusable value is an error rather than a silent fallback.
function overrideBinary(env = process.env) {
  const candidate = env && env.AGY_COMPANION_BIN;
  if (!candidate) {
    return null;
  }
  if (!isExecutableFile(candidate)) {
    const err = new Error(
      `AGY_COMPANION_BIN is set to ${candidate}, which is not an executable file.`
    );
    err.code = 'INVALID_BINARY_OVERRIDE';
    throw err;
  }
  return candidate;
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

// npm.cmd cannot be launched with shell:false on Windows (Node refuses .cmd since 18.20.2),
// so run npm's JS entry through the current node binary, and only fall back to the shell
// shim when that file is not present.
function npmInvocation(
  platform = process.platform,
  { existsSync = fs.existsSync, execPath = process.execPath } = {}
) {
  const npmCli = path.join(path.dirname(execPath), 'node_modules', 'npm', 'bin', 'npm-cli.js');
  if (existsSync(npmCli)) {
    return { command: execPath, args: [npmCli] };
  }
  if (platform === 'win32') {
    return { command: process.env.ComSpec || 'cmd.exe', args: ['/d', '/s', '/c', 'npm.cmd'] };
  }
  return { command: 'npm', args: [] };
}

function installedVersion(prefix, target) {
  try {
    const manifest = path.join(prefix, 'node_modules', ...target.pkg.split('/'), 'package.json');
    return JSON.parse(fs.readFileSync(manifest, 'utf8')).version || null;
  } catch {
    return null;
  }
}

// Install the missing platform package into a private temporary prefix and use that binary
// once. Best-effort by design: returns { binaryPath, failure } and never throws.
function repairMissingBinary({
  target,
  version = PACKAGE_VERSION,
  platform = process.platform,
  arch = process.arch,
  env = process.env,
  spawn = spawnSync,
  log = process.stderr,
  invocation = npmInvocation(platform),
  resolve = require.resolve,
} = {}) {
  if (!target || !version || version === 'unknown' || version.includes('-')) {
    return { binaryPath: null, failure: null };
  }
  if (env && env.AGY_COMPANION_NO_SELF_HEAL === '1') {
    return { binaryPath: null, failure: null };
  }

  // mkdtemp gives a 0700 directory that cannot be guessed or pre-created by another user.
  // Never fall back to bare os.tmpdir(): require.resolve would then trust /tmp/node_modules.
  let prefix;
  try {
    prefix = fs.mkdtempSync(path.join(os.tmpdir(), 'agy-companion-npm-'));
  } catch {
    return { binaryPath: null, failure: 'temp directory' };
  }

  log.write(
    `agy-companion: fetching missing platform package ${target.pkg}@${version} (one-time)…\n`
  );

  let result;
  try {
    result = spawn(
      invocation.command,
      [
        ...invocation.args,
        'install',
        `${target.pkg}@${version}`,
        '--no-save',
        '--no-audit',
        '--no-fund',
        '--ignore-scripts',
        '--loglevel=error',
        '--fetch-retries=0',
        '--fetch-timeout=10000',
        '--fetch-retry-maxtimeout=5000',
        '--prefix',
        prefix,
      ],
      { stdio: 'ignore', shell: false, timeout: 60000 }
    );
  } catch {
    return { binaryPath: null, failure: 'npm spawn error' };
  }
  if (!result || result.error) {
    return { binaryPath: null, failure: 'npm spawn error' };
  }
  if (result.status !== 0) {
    return { binaryPath: null, failure: `npm exit ${result.status === null ? 'timeout' : result.status}` };
  }

  // require.resolve walks up from the prefix, so a pre-existing $TMPDIR/node_modules entry
  // must never be executed: only accept a candidate that lives inside our private prefix.
  const prefixRoot = prefix + path.sep;
  let candidate = null;
  let outsidePrefix = false;
  try {
    const resolved = resolve(target.specifier, { paths: [prefix] });
    if (!resolved.startsWith(prefixRoot)) {
      outsidePrefix = true;
    } else if (isExecutableFile(resolved)) {
      candidate = resolved;
    }
  } catch {
    // Fall through to the explicit path check below.
  }
  if (!candidate) {
    const directPath = path.join(
      prefix,
      'node_modules',
      ...target.pkg.split('/'),
      'bin',
      binaryName(platform)
    );
    if (isExecutableFile(directPath)) {
      candidate = directPath;
    }
  }
  if (!candidate) {
    return { binaryPath: null, failure: outsidePrefix ? 'outside prefix' : 'binary not found' };
  }
  if (!candidate.startsWith(prefixRoot)) {
    return { binaryPath: null, failure: 'outside prefix' };
  }
  // Guard against a stale hoisted copy left behind by an earlier partial upgrade.
  if (installedVersion(prefix, target) !== version) {
    return { binaryPath: null, failure: 'version mismatch' };
  }
  return { binaryPath: candidate, failure: null };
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

function isAgycInvocation(argv1 = process.argv[1]) {
  if (typeof argv1 !== 'string' || argv1.length === 0) {
    return false;
  }
  const base = path.basename(argv1.replace(/\\/g, '/'));
  return /^agyc(?:\.exe)?$/i.test(base);
}

function buildNativeArgs(argv = [], argv1 = process.argv[1]) {
  if (isAgycInvocation(argv1)) {
    return ['launch', '--cli', '--', ...argv];
  }
  return argv;
}

function run(argv = process.argv.slice(2), deps = {}) {
  const platform = deps.platform || process.platform;
  const arch = deps.arch || process.arch;
  const env = deps.env || process.env;
  const argv1 = Object.prototype.hasOwnProperty.call(deps, 'argv1')
    ? deps.argv1
    : process.argv[1];
  const execFile = deps.execFileSync || execFileSync;

  let binaryPath;
  try {
    binaryPath = resolveBinaryPath({ ...deps, platform, arch, env });
  } catch (err) {
    if (err && err.code === 'MISSING_BINARY') {
      const repair = repairMissingBinary({ ...deps, target: err.target, platform, arch, env });
      if (repair && repair.binaryPath) {
        binaryPath = repair.binaryPath;
      } else {
        const note = repair && repair.failure ? `\n(self-heal failed: ${repair.failure})` : '';
        process.stderr.write(`agy-companion: ${err.message}${note}\n`);
        process.exit(1);
      }
    } else {
      process.stderr.write(`agy-companion: ${err.message}\n`);
      process.exit(1);
    }
  }

  try {
    execFile(binaryPath, buildNativeArgs(argv, argv1), {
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
  npmInvocation,
  isNpxInvocation,
  buildChildEnv,
  isAgycInvocation,
  buildNativeArgs,
  run,
};
