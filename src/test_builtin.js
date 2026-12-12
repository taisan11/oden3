(function (process, timers) {
  'use strict';

  let queue = Promise.resolve();
  let suite;
  let pending = 0;

  function parse(name, options, fn) {
    if (typeof name === 'function' || (name !== null && typeof name === 'object')) {
      [name, options, fn] = [undefined, name, options];
    }
    if (typeof options === 'function') [options, fn] = [undefined, options];
    options ??= {};
    if (typeof options !== 'object') throw new TypeError('options must be an object');
    if (fn !== undefined && typeof fn !== 'function') throw new TypeError('fn must be a function');
    if (name !== undefined && typeof name !== 'string') throw new TypeError('name must be a string');
    return { name: name || fn?.name || '<anonymous>', options, fn };
  }

  function fail(name, error) {
    process.exitCode = 1;
    process.stderr.write('not ok - ' + name + '\n' + (error?.stack || String(error)) + '\n');
  }

  function callback(fn, context) {
    if (fn.length < 2) return fn(context);
    return new Promise((resolve, reject) => {
      const returned = fn(context, (error) => error == null ? resolve() : reject(error));
      if (returned?.then) {
        reject(new Error('Test cannot use both a callback and a promise'));
        Promise.resolve(returned).catch(() => {});
      }
    });
  }

  async function execute(entry, prefix = '') {
    const name = prefix + entry.name;
    if (entry.options.skip || !entry.fn) return;
    if (entry.tests) {
      if (entry.error && !entry.options.todo) fail(name, entry.error.value);
      for (const child of entry.tests) {
        await execute(entry.options.todo ? { ...child, options: { ...child.options, todo: true } } : child, name + ' > ');
      }
      return;
    }
    let children = Promise.resolve();
    let skipped = false;
    let todo = entry.options.todo;
    const context = {
      name: entry.name,
      skip() { skipped = true; },
      todo() { todo = true; },
      test(...args) {
        const child = parse(...args);
        children = children.then(() => execute(todo ? { ...child, options: { ...child.options, todo: true } } : child, name + ' > '));
        return children;
      },
    };
    let timer;
    try {
      const work = async () => {
        await callback(entry.fn, context);
        await children;
      };
      if (entry.options.timeout === undefined) await work();
      else await Promise.race([work(), new Promise((_, reject) => {
        timer = timers.setTimeout(() => reject(new Error('Test timed out')), entry.options.timeout);
      })]);
    } catch (error) {
      if (!todo && !skipped) fail(name, error);
    } finally {
      if (timer !== undefined) timers.clearTimeout(timer);
    }
  }

  function register(entry) {
    if (suite) {
      suite.tests.push(entry);
      return Promise.resolve();
    }
    pending++;
    queue = queue.then(async () => {
      try { await execute(entry); }
      finally { pending--; }
    });
    return queue;
  }

  function test(...args) {
    return register(parse(...args));
  }

  function describe(...args) {
    const entry = { ...parse(...args), tests: [] };
    const previous = suite;
    suite = entry;
    try {
      if (!entry.options.skip && entry.fn) {
        const result = entry.fn();
        if (result?.then) {
          Promise.resolve(result).catch(() => {});
          throw new TypeError('Suite registration must be synchronous');
        }
      }
    } catch (value) { entry.error = { value }; }
    finally { suite = previous; }
    return register(entry);
  }

  function withOption(register, option) {
    return (...args) => {
      const { name, options, fn } = parse(...args);
      return register(name, { ...options, [option]: true }, fn);
    };
  }
  for (const register of [test, describe]) {
    register.skip = withOption(register, 'skip');
    register.todo = withOption(register, 'todo');
  }
  Object.assign(test, { test, it: test, describe, suite: describe });
  return { test, check() {
    if (pending) fail('node:test', new Error('Test did not finish before the event loop became idle'));
  } };
})
