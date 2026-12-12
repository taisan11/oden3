'use strict';

const assert = require('node:assert/strict');
Object.assign(globalThis, {
  test(run, name) {
    try { run(); }
    catch (error) { throw new Error(name + ': ' + error.message, { cause: error }); }
  },
  assert_equals: assert.strictEqual,
  assert_true(value, description) { assert.strictEqual(value, true, description); },
  assert_array_equals(actual, expected, description) {
    assert.deepStrictEqual(Array.from(actual), Array.from(expected), description);
  },
});
require('./' + process.argv[2]);
