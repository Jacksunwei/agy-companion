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
    assert.equal(fs.statSync(prefix).mode & 0o077, 0, 'prefix must not be group/world accessible');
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
  assert.ok(!seenArgs.some((a) => a === '--shell' || a === 'true'), 'no shell argument');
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

test('npmInvocation never asks for a shell and always names a command', () => {
  const posix = shim.npmInvocation('linux');
  assert.equal(typeof posix.command, 'string');
  assert.ok(posix.command.length > 0);
  assert.ok(Array.isArray(posix.args));

  const win = shim.npmInvocation('win32');
  assert.equal(typeof win.command, 'string');
  assert.ok(win.command.length > 0);
  assert.ok(Array.isArray(win.args));
});
