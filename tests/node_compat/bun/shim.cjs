'use strict';

const assert = require('node:assert/strict');
const { spawnSync } = require('node:child_process');

function test(name, fn) {
  try {
    const result = fn();
    if (result && typeof result.then === 'function') {
      throw new Error('Async tests are not supported by this shim');
    }
  } catch (error) {
    throw new Error(name + ': ' + error.message, { cause: error });
  }
}

test.skip = function skip() {};
test.todo = test.skip;
test.skipIf = function skipIf(condition) {
  return condition ? test.skip : test;
};

function describe(name, fn) {
  test(name, fn);
}

describe.skip = test.skip;
describe.todo = test.skip;
describe.skipIf = function skipIf(condition) {
  return condition ? describe.skip : describe;
};

function expect(actual) {
  return {
    toBe(expected) { assert.strictEqual(actual, expected); },
    toEqual(expected) { assert.deepStrictEqual(actual, expected); },
    toStrictEqual(expected) { assert.deepStrictEqual(actual, expected); },
    toBeTrue() { assert.strictEqual(actual, true); },
    toBeFalse() { assert.strictEqual(actual, false); },
    toBeUndefined() { assert.strictEqual(actual, undefined); },
    toBeNumber() { assert.strictEqual(typeof actual, 'number'); },
    toBeGreaterThan(expected) { assert.ok(actual > expected); },
    toBeArrayOfSize(expected) { assert.ok(Array.isArray(actual)); assert.strictEqual(actual.length, expected); },
    toBeWithin(start, end) { assert.ok(actual >= start && actual < end); },
    toStartWith(expected) { assert.ok(actual.startsWith(expected)); },
    toInclude(expected) { assert.ok(actual.includes(expected)); },
    toThrow(expected) {
      if (expected === undefined) return assert.throws(actual);
      assert.throws(actual, (error) => {
        const message = String(error?.message ?? error);
        return typeof expected === 'string' ? message.includes(expected) : expected.test(message);
      });
    },
  };
}

expect.unreachable = () => assert.fail('Unreachable');

const Bun = {
  spawnSync(command) {
    const { cmd, cwd, env, stdio } = Array.isArray(command) ? { cmd: command } : command;
    const [file, ...args] = cmd;
    const result = spawnSync(file, args, { cwd, env, stdio });
    if (result.error) throw result.error;
    return {
      stdout: result.stdout, stderr: result.stderr, exitCode: result.status,
      success: result.status === 0, signalCode: result.signal,
    };
  },
};

module.exports = { describe, test, it: test, expect, Bun };
