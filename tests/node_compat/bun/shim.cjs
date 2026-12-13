'use strict';

const assert = require('node:assert/strict');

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
    toBeTrue() { assert.strictEqual(actual, true); },
    toBeFalse() { assert.strictEqual(actual, false); },
    toBeUndefined() { assert.strictEqual(actual, undefined); },
    toThrow(expected) {
      if (expected === undefined) return assert.throws(actual);
      assert.throws(actual, (error) => {
        const message = String(error?.message ?? error);
        return typeof expected === 'string' ? message.includes(expected) : expected.test(message);
      });
    },
  };
}

module.exports = { describe, test, it: test, expect };
