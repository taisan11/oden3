'use strict';

const assert = require('node:assert/strict');
const { inspect } = require('node:util');
const path = require('node:path');
const calls = [];

function mustCall(fn = () => {}, expected = 1) {
  if (typeof fn === 'number') [fn, expected] = [() => {}, fn];
  const entry = { actual: 0, expected, name: fn.name || '<anonymous>' };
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
  if (typeof value === 'object') return ' Received an instance of ' + value.constructor.name;
  return ' Received type ' + typeof value + ' (' + inspect(value) + ')';
}

function verifyCalls() {
  for (const { actual, expected, name } of calls) {
    assert.strictEqual(actual, expected, name + ' called ' + actual + ' times; expected ' + expected);
  }
}

function skip(reason) { throw new Error('Upstream skipped: ' + reason); }

const tmpdir = path.resolve(process.cwd(), 'tmp');
module.exports = {
  mustCall, mustNotCall, mustSucceed, expectsError, invalidArgTypeHelper, verifyCalls, skip, tmpdir,
  skipIf32Bits() {
    if (process.arch === 'ia32' || process.arch === 'arm') skip('32-bit platform');
  },
  isWindows: process.platform === 'win32',
  isLinux: process.platform === 'linux',
  isMacOS: process.platform === 'darwin',
  hasCrypto: false,
  hasIntl: typeof Intl === 'object',
};
