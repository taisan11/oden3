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

function describe(name, fn) {
  test(name, fn);
}

function expect(actual) {
  return {
    toThrow(expected) {
      assert.throws(actual, (error) => {
        const message = String(error?.message ?? error);
        return typeof expected === 'string' ? message.includes(expected) : expected.test(message);
      });
    },
  };
}

module.exports = { describe, test, expect };
