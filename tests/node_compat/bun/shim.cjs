'use strict';

const assert = require('node:assert/strict');
const { AsyncLocalStorage } = require('node:async_hooks');
const { format, inspect } = require('node:util');
const nodeTest = require('node:test');
const Bun = require('./compat.cjs');
const pendingAssertions = new AsyncLocalStorage();

function registerWith(register, wrap) {
  const run = (name, fn, timeout) =>
    register(name, typeof timeout === 'number' ? { timeout } : {}, wrap(fn));
  run.skip = register.skip;
  run.todo = register.todo;
  run.skipIf = condition => condition ? run.skip : run;
  run.todoIf = condition => condition ? run.todo : run;
  run.if = condition => condition ? run : run.skip;
  run.each = rows => (name, fn, timeout) => {
    for (const row of rows) {
      const args = Array.isArray(row) ? row : [row];
      run(format(name.replace(/%p/g, '%o'), ...args), () => fn(...args), timeout);
    }
  };
  return run;
}

function trackAssertion(result) {
  const pending = pendingAssertions.getStore();
  if (pending && typeof result?.then === 'function') {
    result.catch(() => {});
    pending.push(result);
  }
  return result;
}

const test = registerWith(nodeTest.test, fn => fn && (async () => {
  const pending = [];
  await pendingAssertions.run(pending, () => fn.length
    ? new Promise((resolve, reject) => {
        const result = fn(error => error == null ? resolve() : reject(error));
        Promise.resolve(result).catch(reject);
      })
    : fn());
  await Promise.all(pending);
}));
const describe = registerWith(nodeTest.describe, fn => fn && (() => fn()));
const hook = register => (fn, timeout) => register(fn.length
  ? (_context, done) => fn(done)
  : () => fn(), typeof timeout === 'number' ? { timeout } : {});
const beforeAll = hook(nodeTest.before);
const afterAll = hook(nodeTest.after);
const beforeEach = hook(nodeTest.beforeEach);
const afterEach = hook(nodeTest.afterEach);

const matchingObject = Symbol('matchingObject');
const matchingString = Symbol('matchingString');
const matchingType = Symbol('matchingType');
const extensions = new Map();

function inlineSnapshot(snapshot) {
  const lines = snapshot.replace(/\r\n/g, '\n').split('\n');
  if (lines.length === 1) return snapshot;
  const indents = lines.slice(1).filter(line => line.trim()).map(line => line.match(/^\s*/)[0].length);
  const indent = Math.min(...indents);
  return lines.slice(1, -1).map(line => line.slice(indent)).join('\n');
}

function snapshotValue(value, depth = 0) {
  const childIndent = '  '.repeat(depth + 1);
  const indent = '  '.repeat(depth);
  if (typeof value === 'string') return '"' + value.replaceAll('\n', '\n' + indent) + '"';
  if (Array.isArray(value)) {
    const entries = value.map(item => childIndent + snapshotValue(item, depth + 1) + ',');
    return entries.length ? '[\n' + entries.join('\n') + '\n' + indent + ']' : '[]';
  }
  if (value !== null && (Object.getPrototypeOf(value) === Object.prototype ||
      Object.getPrototypeOf(value) === null)) {
    const entries = Object.keys(value).sort().map(key => {
      const item = value[key];
      if (typeof item === 'string' && item.includes('\n')) {
        return childIndent + JSON.stringify(key) + ': \n' +
          indent + snapshotValue(item, depth) + '\n' + indent + ',';
      }
      return childIndent + JSON.stringify(key) + ': ' + snapshotValue(item, depth + 1) + ',';
    });
    return entries.length ? '{\n' + entries.join('\n') + '\n' + indent + '}' : '{}';
  }
  return inspect(value);
}
function matchObject(actual, expected) {
  expected = expected?.[matchingObject] ?? expected;
  if (expected?.[matchingString] !== undefined) {
    assert.strictEqual(typeof actual, 'string');
    assert.ok(actual.includes(expected[matchingString]));
    return;
  }
  if (expected !== null && typeof expected === 'object' &&
      !(expected instanceof RegExp) && !(expected instanceof Date)) {
    assert.ok(actual != null);
    for (const key of Object.keys(expected)) {
      assert.ok(key in Object(actual), 'Missing property ' + key);
      matchObject(actual[key], expected[key]);
    }
  } else {
    assert.deepStrictEqual(actual, expected);
  }
}

function normalizePlainObjects(value, seen = new WeakMap(), actual) {
  if (value?.[matchingType]) {
    const type = value[matchingType];
    const primitives = new Map([[Number, 'number'], [String, 'string'], [Boolean, 'boolean'],
      [BigInt, 'bigint'], [Symbol, 'symbol'], [Function, 'function']]);
    assert.ok(typeof actual === primitives.get(type) || actual instanceof type, 'Expected ' + type.name);
    return normalizePlainObjects(actual);
  }
  if (value === null || typeof value !== 'object') return value;
  if (seen.has(value)) return seen.get(value);
  const prototype = Object.getPrototypeOf(value);
  const array = Array.isArray(value);
  if (!array && prototype !== null && prototype !== Object.prototype) return value;
  const copy = array ? new Array(value.length) : Object.create(null);
  seen.set(value, copy);
  for (const key of Reflect.ownKeys(value)) {
    if (!Object.prototype.propertyIsEnumerable.call(value, key)) continue;
    Object.defineProperty(copy, key, {
      value: normalizePlainObjects(value[key], seen, actual?.[key]), enumerable: true,
    });
  }
  return copy;
}

function expect(actual) {
  const matchers = {
    toBe(expected) { assert.strictEqual(actual, expected); },
    toEqual(expected) {
      assert.deepStrictEqual(normalizePlainObjects(actual), normalizePlainObjects(expected, new WeakMap(), actual));
    },
    toStrictEqual(expected) { assert.deepStrictEqual(actual, expected); },
    toBeTrue() { assert.strictEqual(actual, true); },
    toBeFalse() { assert.strictEqual(actual, false); },
    toBeDefined() { assert.notStrictEqual(actual, undefined); },
    toBeUndefined() { assert.strictEqual(actual, undefined); },
    toBeNull() { assert.strictEqual(actual, null); },
    toBeTruthy() { assert.ok(actual); },
    toBeFalsy() { assert.ok(!actual); },
    toBeTypeOf(expected) { assert.strictEqual(typeof actual, expected); },
    toBeNumber() { assert.strictEqual(typeof actual, 'number'); },
    toBeString() { assert.strictEqual(typeof actual, 'string'); },
    toBeFunction() { assert.strictEqual(typeof actual, 'function'); },
    toBeInstanceOf(expected) { assert.ok(actual instanceof expected); },
    toBeGreaterThan(expected) { assert.ok(actual > expected); },
    toBeGreaterThanOrEqual(expected) { assert.ok(actual >= expected); },
    toBeLessThan(expected) { assert.ok(actual < expected); },
    toBeLessThanOrEqual(expected) { assert.ok(actual <= expected); },
    toBeArrayOfSize(expected) { assert.ok(Array.isArray(actual)); assert.strictEqual(actual.length, expected); },
    toHaveLength(expected) { assert.strictEqual(actual.length, expected); },
    toHaveProperty(key) { assert.ok(Object.hasOwn(actual, key) || key in Object(actual)); },
    toBeWithin(start, end) { assert.ok(actual >= start && actual < end); },
    toStartWith(expected) { assert.ok(actual.startsWith(expected)); },
    toEndWith(expected) { assert.ok(actual.endsWith(expected)); },
    toInclude(expected) { assert.ok(actual.includes(expected)); },
    toContain(expected) { assert.ok(actual.includes(expected)); },
    toMatch(expected) {
      if (expected instanceof RegExp) assert.match(actual, expected);
      else assert.ok(actual.includes(expected));
    },
    toMatchObject(expected) { matchObject(actual, expected); },
    toHaveBeenCalled() { assert.ok(actual.mock.callCount() > 0); },
    toHaveBeenCalledTimes(expected) { assert.strictEqual(actual.mock.callCount(), expected); },
    toThrow(expected) {
      assert.strictEqual(typeof actual, 'function');
      if (typeof expected === 'string') {
        const text = expected;
        expected = error => String(error?.message ?? error).includes(text);
      } else if (expected instanceof RegExp) {
        const pattern = expected;
        expected = error => pattern.test(String(error?.message ?? error));
      } else if (expected?.[matchingObject]) {
        const object = expected[matchingObject];
        expected = error => { matchObject(error, object); return true; };
      }
      let result;
      try { result = actual(); }
      catch (error) { return assert.throws(() => { throw error; }, expected); }
      if (typeof result?.then === 'function') return assert.rejects(result, expected);
      assert.throws(() => {}, expected);
    },
    toThrowWithCode(type, code) {
      if (code === undefined) assert.throws(actual, { code: type });
      else assert.throws(actual, error => error instanceof type && error.code === code);
    },
    toBeOneOf(expected) { assert.ok(expected.some(value => Object.is(value, actual))); },
    toMatchInlineSnapshot(snapshot) {
      assert.strictEqual(snapshotValue(actual), inlineSnapshot(snapshot));
    },
    toThrowErrorMatchingInlineSnapshot(snapshot) {
      assert.throws(actual, error => {
        expect(String(error?.message ?? error)).toMatchInlineSnapshot(snapshot);
        return true;
      });
    },
  };
  for (const [key, match] of extensions) {
    matchers[key] = (...args) => {
      const { pass, message } = match(actual, ...args);
      if (!pass) assert.fail(message());
    };
  }
  matchers.toThrowError = matchers.toThrow;
  matchers.toBeCalled = matchers.toHaveBeenCalled;
  const find = (target, key) => Object.hasOwn(target, key) ? target[key] : undefined;
  matchers.not = new Proxy(matchers, {
    get(target, key) {
      const match = find(target, key);
      if (typeof match !== 'function') return undefined;
      return (...args) => {
        try {
          const result = match(...args);
          if (typeof result?.then === 'function') {
            return trackAssertion(result.then(() => assert.fail('Expected not ' + key), error => {
              if (!(error instanceof assert.AssertionError)) throw error;
            }));
          }
        }
        catch (error) {
          if (error instanceof assert.AssertionError) return;
          throw error;
        }
        assert.fail('Expected not ' + key);
      };
    },
  });
  for (const kind of ['resolves', 'rejects']) {
    matchers[kind] = new Proxy(matchers, {
      get(target, key) {
        if (typeof find(target, key) !== 'function') return undefined;
        return (...args) => trackAssertion(Promise.resolve(actual).then(
          value => {
            assert.strictEqual(kind, 'resolves', 'Expected promise to reject');
            return expect(value)[key](...args);
          },
          error => {
            assert.strictEqual(kind, 'rejects', 'Expected promise to resolve: ' + error);
            const throws = key === 'toThrow' || key === 'toThrowError' || key === 'toThrowWithCode';
            return expect(throws ? () => { throw error; } : error)[key](...args);
          }));
      },
    });
  }
  return new Proxy(matchers, {
    get(target, key) {
      const match = find(target, key);
      return typeof match === 'function' ? (...args) => trackAssertion(match(...args)) : match;
    },
  });
}

expect.unreachable = () => assert.fail('Unreachable');
expect.any = type => ({ [matchingType]: type });
expect.objectContaining = expected => ({ [matchingObject]: expected });
expect.stringContaining = expected => ({ [matchingString]: expected });
expect.extend = matchers => {
  for (const [key, match] of Object.entries(matchers)) extensions.set(key, match);
};

function mock(fn) {
  const wrapped = nodeTest.mock.fn(fn);
  const context = wrapped.mock;
  const { get: calls } = Object.getOwnPropertyDescriptor(context, 'calls') ??
    Object.getOwnPropertyDescriptor(Object.getPrototypeOf(context), 'calls');
  Object.defineProperty(context, 'calls', {
    get() { return calls.call(context).map(call => call.arguments); },
  });
  return wrapped;
}
const jest = { fn: mock };
const spyOn = (object, property) => nodeTest.mock.method(object, property);
module.exports = { describe, test, it: test, expect, beforeAll, afterAll, beforeEach, afterEach, mock, jest, spyOn, Bun };
