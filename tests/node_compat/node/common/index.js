'use strict';

const assert = require('node:assert/strict');
const { inspect } = require('node:util');
const path = require('node:path');
const calls = [];
const immutableChecks = [];
const globals = new Map(Object.keys(globalThis).map((key) => [key, globalThis[key]]));
const allowedGlobals = new Set();

function mustNotMutateObjectDeep(original) {
  if (original === null || (typeof original !== 'object' && typeof original !== 'function')) {
    return original;
  }
  const seen = new Map();
  function snapshot(value) {
    if (value === null || (typeof value !== 'object' && typeof value !== 'function') || seen.has(value)) {
      return;
    }
    const descriptors = Object.getOwnPropertyDescriptors(value);
    seen.set(value, descriptors);
    for (const key of Reflect.ownKeys(descriptors)) {
      const desc = descriptors[key];
      if ('value' in desc) snapshot(desc.value);
    }
  }
  snapshot(original);
  immutableChecks.push(() => {
    for (const [value, descriptors] of seen) {
      assert.deepStrictEqual(Object.getOwnPropertyDescriptors(value), descriptors);
    }
  });
  return original;
}

function escapePOSIXShell(cmd, ...args) {
  const env = { ...process.env };
  let result = cmd[0];
  for (let i = 0; i < args.length; i++) {
    const key = `ODEN_POSIX_SHELL_ARG_${i}`;
    env[key] = String(args[i]);
    result += `$${key}` + cmd[i + 1];
  }
  return [result, { env }];
}

function mustCall(fn = () => {}, expected = 1) {
  if (typeof fn === 'number') [fn, expected] = [() => {}, fn];
  const entry = { actual: 0, expected, name: fn.name || '<anonymous>' };
  calls.push(entry);
  return function (...args) {
    entry.actual++;
    return Reflect.apply(fn, this, args);
  };
}

function mustCallAtLeast(fn = () => {}, minimum = 1) {
  if (typeof fn === 'number') [fn, minimum] = [() => {}, fn];
  const entry = { actual: 0, minimum, name: fn.name || '<anonymous>' };
  calls.push(entry);
  return function (...args) {
    entry.actual++;
    return Reflect.apply(fn, this, args);
  };
}

function mustNotCall(message = 'Unexpected callback') {
  return function mustNotCall() { assert.fail(message); };
}

function mustSucceed(fn = () => {}, expected) {
  return mustCall(function (err, ...args) {
    assert.ifError(err);
    return Reflect.apply(fn, this, args);
  }, expected);
}

function expectsError(validator, expected) {
  return mustCall((...args) => {
    assert.strictEqual(args.length, 1);
    const [error] = args;
    assert.strictEqual(Object.prototype.propertyIsEnumerable.call(error, 'message'), false);
    assert.throws(() => { throw error; }, validator);
    return true;
  }, expected);
}

function invalidArgTypeHelper(value) {
  if (value == null) return ' Received ' + String(value);
  if (typeof value === 'object') {
    if (value.constructor) return ' Received an instance of ' + value.constructor.name;
    return ' Received ' + inspect(value);
  }
  return ' Received type ' + typeof value + ' (' + inspect(value) + ')';
}

function verifyCalls() {
  for (let i = 0; i < immutableChecks.length; i++) immutableChecks[i]();
  for (let i = 0; i < calls.length; i++) {
    const { actual, expected, minimum, name } = calls[i];
    if (minimum !== undefined) {
      assert(actual >= minimum, name + ' called ' + actual + ' times; expected at least ' + minimum);
      continue;
    }
    assert.strictEqual(actual, expected, name + ' called ' + actual + ' times; expected ' + expected);
  }
  if (allowedGlobals.size) {
    for (const key of Object.keys(globalThis)) {
      const value = globalThis[key];
      assert(globals.get(key) === value || allowedGlobals.has(value), 'Unexpected global: ' + key);
    }
  }
}

let warningHandlers;
function expectWarning(nameOrMap, expected, code) {
  if (!warningHandlers) {
    warningHandlers = new Map();
    process.on('warning', (warning) => {
      const handler = warningHandlers.get(warning.name);
      assert.ok(handler, 'Unexpected warning: ' + inspect(warning));
      handler(warning);
    });
  }
  const entries = typeof nameOrMap === 'string' ? [[nameOrMap, expected]] : Object.entries(nameOrMap);
  for (const [name, warnings] of entries) {
    const pairs = Array.isArray(warnings)
      ? warnings.length && !Array.isArray(warnings[0]) ? [warnings] : warnings.slice()
      : warnings && typeof warnings === 'object' && !(warnings instanceof RegExp)
        ? Object.entries(warnings).map(([code, message]) => [message, code]) : [[warnings, code]];
    warningHandlers.set(name, mustCall((warning) => {
      const [message, code] = pairs.shift() ?? [];
      if (message instanceof RegExp) assert.match(warning.message, message);
      else assert.strictEqual(warning.message, message);
      assert.strictEqual(warning.code, code);
    }, pairs.length));
  }
}

function canCreateSymLink() {
  if (process.platform !== 'win32') return true;
  try {
    const output = require('node:child_process').execFileSync(
      path.join(process.env.SystemRoot, 'System32', 'whoami.exe'), ['/priv'], { timeout: 1000 }
    );
    return output.includes('SeCreateSymbolicLinkPrivilege');
  } catch {
    return false;
  }
}

function skip(reason) { throw new Error('Upstream skipped: ' + reason); }

function platformTimeout(ms) { return ms; }

function spawnPromisified(...args) {
  const child = require('node:child_process').spawn(...args);
  let stdout = '', stderr = '';
  child.stdout.setEncoding('utf8').on('data', (data) => { stdout += data; });
  child.stderr.setEncoding('utf8').on('data', (data) => { stderr += data; });
  return new Promise((resolve, reject) => {
    child.on('error', reject);
    child.on('close', (code, signal) => resolve({ code, signal, stdout, stderr }));
  });
}

const tmpdir = path.resolve(process.cwd(), 'tmp', String(process.pid));
module.exports = {
  mustCall, mustCallAtLeast, mustNotCall, mustSucceed, expectsError, expectWarning, invalidArgTypeHelper, verifyCalls, skip, tmpdir,
  mustNotMutateObjectDeep, escapePOSIXShell, platformTimeout, canCreateSymLink,
  printSkipMessage(reason) { console.log('Skipping: ' + reason); },
  spawnPromisified,
  allowGlobals(...values) { for (const value of values) allowedGlobals.add(value); },
  skipIf32Bits() {
    if (process.arch === 'ia32' || process.arch === 'arm') skip('32-bit platform');
  },
  isWindows: process.platform === 'win32',
  isLinux: process.platform === 'linux',
  isMacOS: process.platform === 'darwin',
  hasCrypto: false,
  hasIntl: typeof Intl === 'object',
};
