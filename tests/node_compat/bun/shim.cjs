'use strict';

const assert = require('node:assert/strict');
const { AsyncLocalStorage } = require('node:async_hooks');
const { spawnSync } = require('node:child_process');
const { readFile } = require('node:fs/promises');
const { setTimeout: sleep } = require('node:timers/promises');
const { fileURLToPath, pathToFileURL } = require('node:url');
const { format, inspect } = require('node:util');
const nodeTest = require('node:test');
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

function normalizePlainObjects(value, seen = new WeakMap()) {
  if (value === null || typeof value !== 'object') return value;
  if (seen.has(value)) return seen.get(value);
  const prototype = Object.getPrototypeOf(value);
  const array = Array.isArray(value);
  if (!array && prototype !== null && prototype !== Object.prototype) return value;
  const copy = array ? new Array(value.length) : Object.create(null);
  seen.set(value, copy);
  for (const key of Reflect.ownKeys(value)) {
    if (!Object.prototype.propertyIsEnumerable.call(value, key)) continue;
    Object.defineProperty(copy, key, { value: normalizePlainObjects(value[key], seen), enumerable: true });
  }
  return copy;
}

function expect(actual) {
  const matchers = {
    toBe(expected) { assert.strictEqual(actual, expected); },
    toEqual(expected) { assert.deepStrictEqual(normalizePlainObjects(actual), normalizePlainObjects(expected)); },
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
    toThrowWithCode(code) { assert.throws(actual, { code }); },
  };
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
expect.objectContaining = expected => ({ [matchingObject]: expected });
expect.stringContaining = expected => ({ [matchingString]: expected });

const Bun = {
  sleep,
  inspect,
  gc: globalThis.gc,
  fileURLToPath,
  pathToFileURL,
  file(path) {
    return { text: () => readFile(path, 'utf8') };
  },
  spawnSync(command) {
    const { cmd, cwd, env, stdin = 'ignore', stdout = 'pipe', stderr = 'pipe', stdio = [stdin, stdout, stderr] } =
      Array.isArray(command) ? { cmd: command } : command;
    const [file, ...args] = cmd;
    const result = spawnSync(file, args, { cwd, env, stdio });
    if (result.error) throw result.error;
    return {
      stdout: result.stdout, stderr: result.stderr, exitCode: result.status,
      success: result.status === 0, signalCode: result.signal,
    };
  },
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
