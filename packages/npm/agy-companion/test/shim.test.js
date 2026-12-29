'use strict';

const assert = require('node:assert/strict');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const test = require('node:test');

const shim = require('../bin/agy-companion.js');

const TARGET = shim.SUPPORTED_TARGETS.get('darwin:arm64');

function silentLog() {
  return { write() {} };
}

function prefixFrom(args) {
  const idx = args.indexOf('--prefix');
  return idx === -1 ? null : args[idx + 1];
}

function writeInstalledBinary(prefix, version) {
  const pkgDir = path.join(prefix, 'node_modules', ...TARGET.pkg.split('/'));
  fs.mkdirSync(path.join(pkgDir, 'bin'), { recursive: true });
  fs.writeFileSync(
    path.join(pkgDir, 'package.json'),
    JSON.stringify({ name: TARGET.pkg, version }),
    'utf8'
  );
  const bin = path.join(pkgDir, 'bin', 'agy-companion');
  fs.writeFileSync(bin, '#!/bin/sh\nexit 0\n', 'utf8');
  fs.chmodSync(bin, 0o755);
  return bin;
}

test('repair installs the platform package into a private prefix and returns its binary', () => {
  let seenCommand = null;
  let seenArgs = null;
  const spawn = (command, args) => {
    seenCommand = command;
    seenArgs = args;
    const prefix = prefixFrom(args);
    assert.ok(prefix, 'repair must pass --prefix');
    // Windows does not model POSIX mode bits, so mkdtemp/chmod cannot enforce 0700 there.
    // The private-prefix security property is asserted on POSIX here and platform-independently
    // by the containment test ("a candidate resolved outside the temp prefix is rejected").
    if (process.platform !== 'win32') {
      assert.equal(fs.statSync(prefix).mode & 0o077, 0, 'prefix must not be group/world accessible');
    } else {
      assert.ok(fs.statSync(prefix).isDirectory(), 'prefix must exist as a directory on Windows');
    }
    writeInstalledBinary(prefix, '1.2.3');
    return { status: 0 };
  };

  const out = shim.repairMissingBinary({
    target: TARGET,
    version: '1.2.3',
    platform: 'darwin',
    arch: 'arm64',
    env: {},
    spawn,
    log: silentLog(),
  });

  assert.equal(out.failure, null);
  assert.ok(out.binaryPath.endsWith(path.join('bin', 'agy-companion')));
  assert.ok(seenCommand, 'must spawn something');
  assert.ok(seenArgs.includes('--ignore-scripts'));
  assert.ok(seenArgs.includes('--fetch-retries=0'));
  assert.ok(out.binaryPath.startsWith(prefixFrom(seenArgs)));
});

test('the spawn never asks for a shell and honours the injected invocation', () => {
  let seen = null;
  const out = shim.repairMissingBinary({
    target: TARGET,
    version: '1.2.3',
    env: {},
    invocation: { command: '/fake/npm', args: ['fake-prefix.js'] },
    spawn: (command, args, options) => {
      seen = { command, args, options };
      writeInstalledBinary(prefixFrom(args), '1.2.3');
      return { status: 0 };
    },
    log: silentLog(),
  });

  assert.equal(out.failure, null);
  assert.equal(seen.command, '/fake/npm');
  assert.equal(seen.args[0], 'fake-prefix.js', 'invocation args must be prepended');
  assert.equal(seen.options.shell, false, 'repair must never request a shell');
  assert.equal(seen.options.timeout, 60000);
});

test('npmInvocation prefers the current node and its own npm CLI', () => {
  const preferred = shim.npmInvocation('linux', {
    existsSync: () => true,
    execPath: path.join('/opt', 'node', 'bin', 'node'),
  });
  assert.equal(preferred.command, path.join('/opt', 'node', 'bin', 'node'));
  assert.deepEqual(preferred.args, [
    path.join('/opt', 'node', 'bin', 'node_modules', 'npm', 'bin', 'npm-cli.js'),
  ]);

  const windowsFallback = shim.npmInvocation('win32', { existsSync: () => false });
  assert.deepEqual(windowsFallback.args, ['/d', '/s', '/c', 'npm.cmd']);
  assert.ok(windowsFallback.command.length > 0);

  const posixFallback = shim.npmInvocation('linux', { existsSync: () => false });
  assert.equal(posixFallback.command, 'npm');
  assert.deepEqual(posixFallback.args, []);
});

test('a non-zero npm exit is reported, not thrown', () => {
  const out = shim.repairMissingBinary({
    target: TARGET,
    version: '1.2.3',
    platform: 'darwin',
    arch: 'arm64',
    env: {},
    spawn: () => ({ status: 1 }),
    log: silentLog(),
  });
  assert.equal(out.binaryPath, null);
  assert.equal(out.failure, 'npm exit 1');
});

test('a spawn error or timeout is reported as a spawn failure', () => {
  const errored = shim.repairMissingBinary({
    target: TARGET,
    version: '1.2.3',
    env: {},
    spawn: () => ({ status: null, error: new Error('ENOENT') }),
    log: silentLog(),
  });
  assert.equal(errored.binaryPath, null);
  assert.equal(errored.failure, 'npm spawn error');

  const threw = shim.repairMissingBinary({
    target: TARGET,
    version: '1.2.3',
    env: {},
    spawn: () => {
      throw new Error('boom');
    },
    log: silentLog(),
  });
  assert.equal(threw.failure, 'npm spawn error');
});

test('a repaired package at the wrong version is rejected', () => {
  const out = shim.repairMissingBinary({
    target: TARGET,
    version: '1.2.3',
    env: {},
    spawn: (_command, args) => {
      writeInstalledBinary(prefixFrom(args), '1.2.2');
      return { status: 0 };
    },
    log: silentLog(),
  });
  assert.equal(out.binaryPath, null);
  assert.equal(out.failure, 'version mismatch');
});

test('opt-out and dev versions skip the repair entirely', () => {
  const calls = [];
  const spawn = () => {
    calls.push('spawned');
    return { status: 0 };
  };

  const optedOut = shim.repairMissingBinary({
    target: TARGET,
    version: '1.2.3',
    env: { AGY_COMPANION_NO_SELF_HEAL: '1' },
    spawn,
    log: silentLog(),
  });
  assert.deepEqual(optedOut, { binaryPath: null, failure: null });

  const dev = shim.repairMissingBinary({
    target: TARGET,
    version: '1.2.3-dev.4',
    env: {},
    spawn,
    log: silentLog(),
  });
  assert.deepEqual(dev, { binaryPath: null, failure: null });
  assert.equal(calls.length, 0, 'no npm invocation when healing is skipped');
});

test('a candidate resolved outside the temp prefix is rejected', () => {
  const evil = path.join(os.tmpdir(), 'node_modules', '@agy-companion', 'darwin-arm64', 'bin', 'agy-companion');
  const out = shim.repairMissingBinary({
    target: TARGET,
    version: '1.2.3',
    env: {},
    spawn: () => ({ status: 0 }),
    resolve: () => evil,
    log: silentLog(),
  });
  assert.equal(out.binaryPath, null);
  assert.equal(out.failure, 'outside prefix');
  assert.ok(!String(out.binaryPath).includes('node_modules'), 'must never return an outside path');
});

test('agyc argv[1] forwards arguments to launch --cli -- without shell', () => {
  for (const argv1 of [
    'agyc',
    '/usr/local/bin/agyc',
    '/Users/demo/.local/bin/AGYC',
    'C:\\Users\\demo\\bin\\agyc.exe',
    'AGYC.EXE',
  ]) {
    assert.equal(shim.isAgycInvocation(argv1), true, `expected ${argv1} to match agyc`);
    assert.deepEqual(
      shim.buildNativeArgs(['--hub', '-p', '--help'], argv1),
      ['launch', '--cli', '--', '--hub', '-p', '--help']
    );
  }

  for (const argv1 of [
    '',
    null,
    undefined,
    '/usr/local/bin/agy-companion',
    'C:\\bin\\agy-companion.exe',
    '/usr/local/bin/agyc-other',
  ]) {
    assert.equal(shim.isAgycInvocation(argv1), false, `expected ${String(argv1)} not to match agyc`);
    assert.deepEqual(shim.buildNativeArgs(['doctor', '--json'], argv1), ['doctor', '--json']);
  }

  const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'agyc-shim-test-'));
  try {
    const fakeBin = path.join(tmp, 'agy-companion');
    fs.writeFileSync(fakeBin, '#!/bin/sh\nexit 0\n', 'utf8');
    fs.chmodSync(fakeBin, 0o755);

    let seenCall = null;
    shim.run(['--help', '--hub'], {
      argv1: '/usr/local/bin/agyc',
      env: { AGY_COMPANION_BIN: fakeBin },
      execFileSync: (bin, args, opts) => {
        seenCall = { bin, args, opts };
      },
    });
    assert.equal(seenCall.bin, fakeBin);
    assert.deepEqual(seenCall.args, ['launch', '--cli', '--', '--help', '--hub']);
    assert.equal(seenCall.opts.shell, false);
    assert.equal(seenCall.opts.stdio, 'inherit');
  } finally {
    fs.rmSync(tmp, { recursive: true, force: true });
  }
});

test('package.json bin entries use distinct files so npx agy-companion never dispatches agyc', () => {
  const pkg = require('../package.json');
  const values = Object.values(pkg.bin || {});
  assert.equal(new Set(values).size, Object.keys(pkg.bin || {}).length);
  assert.equal(pkg.bin['agy-companion'], 'bin/agy-companion.js');
  assert.equal(pkg.bin.agyc, 'bin/agyc.js');

  const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'agyc-bin-entry-'));
  try {
    const fakeBin = path.join(tmp, 'agy-companion');
    fs.writeFileSync(
      fakeBin,
      '#!/usr/bin/env node\nconsole.log(JSON.stringify(process.argv.slice(2)));\n',
      'utf8',
    );
    fs.chmodSync(fakeBin, 0o755);

    const { spawnSync } = require('node:child_process');
    const agycEntry = path.resolve(__dirname, '..', 'bin', 'agyc.js');
    const proc = spawnSync(process.execPath, [agycEntry, '--version'], {
      env: { ...process.env, AGY_COMPANION_BIN: fakeBin },
      encoding: 'utf8',
    });
    assert.equal(proc.status, 0, proc.stderr);
    assert.deepEqual(JSON.parse(proc.stdout.trim()), ['launch', '--cli', '--', '--version']);
  } finally {
    fs.rmSync(tmp, { recursive: true, force: true });
  }
});
