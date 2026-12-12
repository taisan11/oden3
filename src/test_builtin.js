(function (process, timers, builtins, invalidArgumentValue) {
  'use strict';

  const { assert } = builtins;
  let queue = Promise.resolve();
  let suite;
  let pending = 0;
  const hookNames = ['before', 'after', 'beforeEach', 'afterEach'];
  const root = { name: '<root>', fullName: '<root>', options: {}, hooks: Object.create(null) };
  const customAssertions = new Map();
  const mockFunctions = new WeakMap();
  let rootBefore;
  let rootAfter;
  let nextId = 1;
  const eventToken = process.env.ODEN3_TEST_EVENTS;
  delete process.env.ODEN3_TEST_EVENTS;
  const onlyTests = process.env.ODEN3_TEST_ONLY === '1';
  delete process.env.ODEN3_TEST_ONLY;

  function eventPrefix(token) { return '\x1eoden3:test:' + token + ':'; }

  function checkType(value, name, type) {
    if (typeof value !== type || value === null) {
      throw invalidArgumentValue(name, 'of type ' + type, value);
    }
  }

  function outOfRange(name, range, value) {
    return Object.assign(new RangeError('The value of "' + name + '" is out of range. It must be ' +
      range + '. Received ' + String(value)), { code: 'ERR_OUT_OF_RANGE' });
  }

  function checkTimeout(value, name) {
    checkType(value, name, 'number');
    if (value !== Infinity && !(value >= 0 && value <= 2 ** 31 - 1)) {
      throw outOfRange(name, '>= 0 and <= 2147483647', value);
    }
  }

  function invalidValue(message) {
    return Object.assign(new TypeError(message), { code: 'ERR_INVALID_ARG_VALUE' });
  }

  function checkIndex(value, name, min) {
    if (typeof value !== 'number') {
      const error = invalidArgumentValue(name, 'of type number', value);
      if (name.startsWith('options.')) error.message = error.message.replace(' argument ', ' property ');
      throw error;
    }
    if (!Number.isSafeInteger(value) || value < min) throw outOfRange(name, '>= ' + min, value);
  }

  function createMockTracker() {
    let restorers = [];
    function spy(original, implementation, { times = Infinity } = {}, restoreDescriptor) {
      if (times !== Infinity) checkIndex(times, 'options.times', 1);
      if (implementation === undefined) implementation = original;
      checkType(original, 'original', 'function');
      checkType(implementation, 'implementation', 'function');
      let calls = [];
      const once = new Map();
      const context = {
        get calls() { return calls.slice(); },
        callCount() { return calls.length; },
        resetCalls() { calls = []; },
        restore() {
          implementation = original;
          once.clear();
          if (restoreDescriptor) {
            restoreDescriptor();
            restoreDescriptor = undefined;
          }
        },
        mockImplementation(fn) {
          checkType(fn, 'implementation', 'function');
          implementation = fn;
        },
        mockImplementationOnce(fn, onCall = calls.length) {
          checkType(fn, 'implementation', 'function');
          checkIndex(onCall, 'onCall', calls.length);
          once.set(onCall, fn);
        },
        mockReturnValue(value) { implementation = () => value; },
        mockResolvedValue(value) { implementation = () => Promise.resolve(value); },
        mockRejectedValue(value) { implementation = () => Promise.reject(value); },
        mockThrownValue(value) { implementation = () => { throw value; }; },
      };
      function invoke(receiver, args, target) {
        const index = calls.length;
        const fn = once.get(index) ?? implementation;
        once.delete(index);
        if (index + 1 === times) context.restore();
        const call = { arguments: args, error: undefined, result: undefined, target, this: receiver };
        try {
          call.result = target ? Reflect.construct(fn, args, target) : Reflect.apply(fn, receiver, args);
          if (target) call.this = call.result;
          return call.result;
        } catch (error) {
          call.error = error;
          throw error;
        } finally { calls.push(call); }
      }
      const proxy = new Proxy(original, {
        apply(_, receiver, args) { return invoke(receiver, args); },
        construct(_, args, target) { return invoke(undefined, args, target === proxy ? original : target); },
        get(target, key, receiver) { return key === 'mock' ? context : Reflect.get(target, key, receiver); },
      });
      mockFunctions.set(proxy, context);
      restorers.push(context.restore);
      return proxy;
    }

    function descriptorFor(object, key, argument) {
      if (object === null || (typeof object !== 'object' && typeof object !== 'function')) {
        throw invalidArgumentValue('object', 'of type object', object);
      }
      if (typeof key !== 'string' && typeof key !== 'symbol') {
        throw invalidArgumentValue(argument, 'one of type string or symbol', key);
      }
      for (let owner = object; owner !== null; owner = Object.getPrototypeOf(owner)) {
        const descriptor = Object.getOwnPropertyDescriptor(owner, key);
        if (descriptor) return { descriptor, own: owner === object };
      }
      return {};
    }

    function defineMethod(object, key, implementation, options, kind) {
      if (implementation && typeof implementation === 'object') [implementation, options] = [undefined, implementation];
      options ??= {};
      checkType(options, 'options', 'object');
      if (kind === 'get' && options.getter === false) throw invalidValue("The property 'options.getter' cannot be false");
      if (kind === 'set' && options.setter === false) throw invalidValue("The property 'options.setter' cannot be false");
      const getter = kind === 'get' ? options.getter ?? true : options.getter;
      const setter = kind === 'set' ? options.setter ?? true : options.setter;
      if (getter && setter) throw invalidValue("The property 'options.setter' cannot be used with 'options.getter'");
      const field = getter ? 'get' : setter ? 'set' : 'value';
      const { descriptor, own } = descriptorFor(object, key, 'methodName');
      const original = descriptor?.[field];
      if (typeof original !== 'function') {
        throw invalidValue("The argument 'methodName' must be a " +
          (field === 'get' ? 'getter' : field === 'set' ? 'setter' : 'method'));
      }
      let installed = false;
      const proxy = spy(original, implementation, options, () => {
        if (!installed) return;
        Object.defineProperty(object, key, { ...descriptor, configurable: !own || descriptor.configurable });
      });
      Object.defineProperty(object, key, { ...descriptor, configurable: !own || descriptor.configurable, [field]: proxy });
      installed = true;
      return proxy;
    }

    const tracker = {
      fn(original, implementation, options) {
        if (original && typeof original === 'object') {
          [original, implementation, options] = [undefined, undefined, original];
        } else if (implementation && typeof implementation === 'object') {
          [implementation, options] = [undefined, implementation];
        }
        return spy(original === undefined ? function () {} : original, implementation, options);
      },
      method(object, key, implementation, options) { return defineMethod(object, key, implementation, options); },
      getter(object, key, implementation, options) { return defineMethod(object, key, implementation, options, 'get'); },
      setter(object, key, implementation, options) { return defineMethod(object, key, implementation, options, 'set'); },
      property(object, key, ...values) {
        const { descriptor, own } = descriptorFor(object, key, 'propertyName');
        if (!descriptor || !Object.hasOwn(descriptor, 'value')) {
          throw invalidValue("The argument 'propertyName' must be a data property");
        }
        let current = values.length ? values[0] : descriptor.value;
        let accesses = [];
        let restored = false;
        const once = new Map();
        const context = {
          get accesses() { return accesses.slice(); },
          accessCount() { return accesses.length; },
          resetAccesses() { accesses = []; },
          mockImplementation(value) { setValue(value); },
          mockImplementationOnce(value, onAccess = accesses.length) {
            checkIndex(onAccess, 'onAccess', accesses.length);
            once.set(onAccess, value);
          },
          restore() {
            if (restored) return;
            if (own) Object.defineProperty(object, key, descriptor);
            else delete object[key];
            restored = true;
          },
        };
        Object.defineProperty(object, key, {
          configurable: true,
          enumerable: descriptor.enumerable,
          get() {
            const index = accesses.length;
            const value = once.has(index) ? once.get(index) : current;
            once.delete(index);
            accesses.push({ type: 'get', value });
            return value;
          },
          set(value) {
            if (!descriptor.writable) throw invalidValue('Cannot set a non-writable mocked property');
            setValue(value);
          },
        });
        function setValue(value) {
          once.delete(accesses.length);
          accesses.push({ type: 'set', value });
          current = value;
        }
        restorers.push(context.restore);
        return { mock: context };
      },
      restoreAll() { for (const restore of restorers.slice().reverse()) restore(); },
      reset() {
        tracker.restoreAll();
        restorers = [];
      },
    };
    return tracker;
  }

  function getMock(fn) {
    const context = mockFunctions.get(fn);
    if (!context) throw invalidArgumentValue('fn', 'a mock function', fn);
    return context;
  }

  const mockAssertions = {
    called(fn) {
      if (!getMock(fn).callCount()) assert.fail('Expected mock function to have been called');
    },
    callCount(fn, expected) {
      checkIndex(expected, 'count', 0);
      const count = getMock(fn).callCount();
      assert.strictEqual(count, expected,
        'Expected mock function to have been called ' + expected + ' times, but it was called ' + count + ' times');
    },
    lastCalledWith(fn, ...args) {
      const count = getMock(fn).callCount();
      mockAssertions.called(fn);
      mockAssertions.nthCalledWith(fn, count, ...args);
    },
    nthCalledWith(fn, index, ...args) {
      checkIndex(index, 'index', 1);
      const calls = getMock(fn).calls;
      if (calls.length < index) assert.fail('Expected mock function to have been called at least ' +
        index + ' times, but it was called ' + calls.length + ' times');
      assert.deepStrictEqual(calls[index - 1].arguments, args,
        'Expected call ' + index + ' of mock function to have been called with:');
    },
  };

  function parse(name, options, fn) {
    if (typeof name === 'function' || (name !== null && typeof name === 'object')) {
      [name, options, fn] = [undefined, name, options];
    }
    if (typeof options === 'function') [options, fn] = [undefined, options];
    options ??= {};
    checkType(options, 'options', 'object');
    ({ name = name, fn = fn } = options);
    if (fn !== undefined) checkType(fn, 'fn', 'function');
    if (name != null) checkType(name, 'name', 'string');
    if (options.timeout != null) checkTimeout(options.timeout, 'options.timeout');
    const concurrency = options.concurrency;
    if (concurrency != null && typeof concurrency !== 'boolean') {
      checkType(concurrency, 'options.concurrency', 'number');
      if (!Number.isInteger(concurrency) || concurrency < 1 || concurrency > 2 ** 31) {
        throw outOfRange('options.concurrency', 'an integer >= 1 and <= 2147483648', concurrency);
      }
    }
    return { name: name || fn?.name || '<anonymous>', options, fn };
  }

  function initialize(entry, parent) {
    entry.parent = parent;
    entry.fullName = parent === root ? entry.name : parent.fullName + ' > ' + entry.name;
    entry.hooks = Object.create(null);
    entry.id = nextId++;
    entry.nesting = (parent.nesting ?? -1) + 1;
    return entry;
  }

  function registerHook(entry, name, fn, options = {}) {
    checkType(fn, 'fn', 'function');
    checkType(options, 'options', 'object');
    if (options.timeout != null) checkTimeout(options.timeout, 'options.timeout');
    (entry.hooks[name] ??= []).push({ fn, options });
  }

  function fail(name, error) {
    process.exitCode = 1;
    if (!eventToken) process.stderr.write('not ok - ' + name + '\n' + (error?.stack || String(error)) + '\n');
  }

  function testError(message, failureType, cause) {
    return Object.assign(new Error(message, { cause }), { code: 'ERR_TEST_FAILURE', failureType });
  }

  function errorData(error) {
    return { message: error?.message ?? String(error), name: error?.name, stack: error?.stack,
      code: error?.code, failureType: error?.failureType };
  }

  function report(type, entry, extra = {}) {
    if (!eventToken) return;
    const data = { name: entry.name, nesting: entry.nesting, testId: entry.id, file: process.argv[1], ...extra };
    process.stdout.write(eventPrefix(eventToken) + JSON.stringify({ type: 'test:' + type, data }) + '\n');
  }

  function reportResult(entry, failure, started) {
    if (!eventToken) return;
    const details = { duration_ms: Date.now() - started, type: entry.tests ? 'suite' : 'test' };
    if (failure) details.error = errorData(failure.error);
    const skip = entry.skip || undefined;
    const result = { details, skip, todo: skip ? undefined : entry.todo, expectFailure: entry.expectedFailure };
    report('complete', entry, { ...result, passed: !failure });
    report(failure ? 'fail' : 'pass', entry, result);
    for (const message of entry.diagnostics ?? []) report('diagnostic', entry, { message });
  }

  function expectedFailure(entry, failure) {
    const option = entry.options.expectFailure;
    if (option == null || option === false || entry.skip || entry.todo) return failure;
    if (!failure) return { error: testError('test was expected to fail but passed', 'expectedFailure') };
    let match = option;
    if (typeof option === 'boolean' || typeof option === 'string') match = undefined;
    else if (typeof option === 'object' && ('match' in option || 'label' in option)) match = option.match;
    if (match !== undefined) {
      try { assert.throws(() => { throw failure.error; }, match); }
      catch { return failure; }
    }
    entry.expectedFailure = option === '' ? true : typeof option === 'string' ? option : true;
    return undefined;
  }

  function run(options = {}) {
    checkType(options, 'options', 'object');
    const { files, cwd = process.cwd(), isolation = 'process', setup, signal, timeout, only = false } = options;
    if (isolation !== 'process') throw invalidValue("Only 'process' test isolation is supported");
    if (!Array.isArray(files)) {
      throw invalidArgumentValue('options.files', 'an instance of Array', files);
    }
    for (const file of files) checkType(file, 'options.files entry', 'string');
    checkType(cwd, 'options.cwd', 'string');
    checkType(only, 'options.only', 'boolean');
    if (setup !== undefined) checkType(setup, 'options.setup', 'function');
    if (signal !== undefined && !(signal instanceof AbortSignal)) {
      throw invalidArgumentValue('options.signal', 'an instance of AbortSignal', signal);
    }
    if (timeout != null) checkTimeout(timeout, 'options.timeout');
    const { Readable } = builtins.stream;
    const stream = new Readable({ objectMode: true, read() {} });
    function send(type, data) {
      if (!stream.destroyed) {
        stream.push({ type, data });
        stream.emit(type, data);
      }
    }
    Promise.resolve().then(async () => {
      if (setup) await setup(stream);
      let success = true;
      for (const path of files) {
        if (stream.destroyed || signal?.aborted) break;
        const file = builtins.path.resolve(cwd, path);
        const token = builtins.crypto.randomUUID();
        const prefix = eventPrefix(token);
        const child = builtins.child_process.spawn(process.execPath, [file], {
          cwd,
          env: { ...process.env, NODE_TEST_CONTEXT: 'child-v8', ODEN3_TEST_EVENTS: token,
            ODEN3_TEST_ONLY: only ? '1' : '0' },
          stdio: ['ignore', 'pipe', 'pipe'],
        });
        let buffer = '';
        let reportedFailure = false;
        let stderr = '';
        function reportLine(line) {
          const split = line.indexOf(prefix);
          if (split !== -1) {
            const { type, data } = JSON.parse(line.slice(split + prefix.length));
            if (split !== 0) send('test:stdout', { file, message: line.slice(0, split) });
            if (data.details?.error) {
              const { message, ...properties } = data.details.error;
              data.details.error = Object.assign(new Error(message), properties);
            }
            reportedFailure ||= type === 'test:fail' && !data.todo;
            send(type, { ...data, entryFile: file });
          } else send('test:stdout', { file, message: line + '\n' });
        }
        child.stdout?.setEncoding('utf8').on('data', chunk => {
          buffer += chunk;
          let newline;
          while ((newline = buffer.indexOf('\n')) !== -1) {
            const line = buffer.slice(0, newline);
            buffer = buffer.slice(newline + 1);
            reportLine(line);
          }
        });
        child.stderr?.setEncoding('utf8').on('data', chunk => {
          stderr += chunk;
          send('test:stderr', { file, message: chunk });
        });
        const abort = () => child.kill();
        signal?.addEventListener('abort', abort, { once: true });
        stream.once('close', abort);
        const timer = timeout != null && timeout !== Infinity ? timers.setTimeout(abort, timeout) : undefined;
        try {
          const code = await new Promise((resolve, reject) => {
            child.once('error', reject);
            child.once('close', resolve);
          });
          if (buffer) send('test:stdout', { file, message: buffer });
          if (code !== 0) {
            success = false;
            if (!reportedFailure) send('test:fail', { name: path, file, line: 1, column: 1, nesting: 0, details: {
              error: testError(stderr.trim() || 'test process failed', 'testCodeFailure'),
            } });
          }
        } finally {
          timers.clearTimeout(timer);
          signal?.removeEventListener('abort', abort);
          stream.removeListener('close', abort);
        }
      }
      send('test:summary', { success: success && !signal?.aborted });
      stream.push(null);
    }).catch(error => stream.destroy(error));
    return stream;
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

  async function withTimeout(work, timeout, onTimeout) {
    if (timeout == null || timeout === Infinity) return work();
    let timer;
    try {
      return await Promise.race([work(), new Promise((_, reject) => {
        timer = timers.setTimeout(() => {
          const error = new Error('Test timed out');
          reject(error);
          onTimeout?.(error);
        }, timeout);
      })]);
    } finally {
      if (timer !== undefined) timers.clearTimeout(timer);
    }
  }

  function createContext(entry) {
    const controller = new AbortController();
    entry.controller = controller;
    return {
      name: entry.name,
      fullName: entry.fullName,
      filePath: process.argv[1],
      signal: controller.signal,
      attempt: 0,
      get passed() { return entry.passed === true; },
      diagnostic(message) { (entry.diagnostics ??= []).push(String(message)); },
    };
  }

  function concurrency(entry) {
    for (let parent = entry; parent; parent = parent.parent) {
      const value = parent.options.concurrency;
      if (value != null) return value === true ? Infinity : value || 1;
    }
    return 1;
  }

  function scheduler(entry) {
    const limit = concurrency(entry);
    const waiting = [];
    let active = 0;
    function start() {
      if (active >= limit || waiting.length === 0) return;
      const { work, resolve } = waiting.shift();
      active++;
      resolve(Promise.resolve().then(work).finally(() => {
        active--;
        start();
      }));
    }
    return (work) => new Promise((resolve) => {
      waiting.push({ work, resolve });
      start();
    });
  }

  async function runHooks(owner, name, context = owner.context, cleanup = false) {
    let failure;
    for (const { fn, options } of owner.hooks[name] ?? []) {
      try { await withTimeout(() => callback(fn, context), options.timeout); }
      catch (error) {
        if (!cleanup) throw error;
        failure ??= { error };
      }
    }
    if (failure) throw failure.error;
  }

  function setupTest(entry) {
    const context = entry.context;
    const enqueue = scheduler(entry);
    const children = [];
    let count = 0;
    let planned;
    let wait;
    let finishPlan;
    function record() {
      count++;
      if (count === planned) finishPlan?.();
    }
    const assertions = new Map(Object.entries(assert).filter(([name, fn]) =>
      typeof fn === 'function' && !['AssertionError', 'Assert', 'strict'].includes(name)));
    for (const [name, fn] of Object.entries(mockAssertions)) assertions.set(name, fn);
    for (const [name, fn] of customAssertions) assertions.set(name, fn);
    context.assert = Object.fromEntries(Array.from(assertions, ([name, fn]) => [name, (...args) => {
      record();
      return fn.apply(context, args);
    }]));
    context.plan = (total, options = {}) => {
      checkType(total, 'count', 'number');
      if (!Number.isSafeInteger(total) || total < 0) throw outOfRange('count', 'a non-negative integer', total);
      checkType(options, 'options', 'object');
      const { wait: delay = false } = options;
      if (typeof delay !== 'boolean' && typeof delay !== 'number') {
        const error = invalidArgumentValue('options.wait', 'one of type boolean or number', delay);
        error.message = error.message.replace(' argument ', ' property ');
        throw error;
      }
      if (typeof delay === 'number') checkTimeout(delay, 'options.wait');
      wait = delay === true ? Infinity : delay;
      planned = total;
    };
    if (entry.options.plan != null) context.plan(entry.options.plan);
    context.skip = (message = true) => { entry.skip = message; };
    context.todo = (message = true) => { entry.todo = message; };
    context.waitFor = waitFor;
    Object.defineProperty(context, 'mock', { enumerable: true, get() {
      return entry.mock ??= createMockTracker();
    } });
    let before;
    context.test = (...args) => {
      if (entry.finished) throw new Error('Cannot start a subtest after its parent finished');
      const child = initialize(parse(...args), entry);
      record();
      report('enqueue', child);
      const completion = enqueue(async () => {
        before ??= runHooks(entry, 'before');
        await before;
        await execute(child);
      });
      children.push(completion);
      return completion;
    };
    for (const name of hookNames) context[name] = (...args) => registerHook(entry, name, ...args);
    return async () => {
      try {
        await callback(entry.fn ?? (() => {}), context);
        if (wait !== false && count < planned) {
          try {
            await withTimeout(() => new Promise(resolve => { finishPlan = resolve; }), wait);
          } catch (error) {
            throw testError('plan expected ' + planned + ' assertions but received ' + count, 'testCodeFailure', error);
          }
        }
      } finally {
        finishPlan = undefined;
        entry.finished = true;
        await Promise.all(children);
      }
      if (planned != null && planned !== count) {
        throw new Error('plan expected ' + planned + ' assertions but received ' + count);
      }
    };
  }

  function waitFor(condition, options = {}) {
    checkType(condition, 'condition', 'function');
    checkType(options, 'options', 'object');
    const { interval = 50, timeout = 1000 } = options;
    for (const [name, value] of [['interval', interval], ['timeout', timeout]]) {
      if (typeof value !== 'number') {
        throw Object.assign(new TypeError('The "options.' + name + '" property must be of type number'),
          { code: 'ERR_INVALID_ARG_TYPE' });
      }
    }
    checkTimeout(interval, 'options.interval');
    checkTimeout(timeout, 'options.timeout');
    return pollUntilDone(condition, interval, timeout);
  }

  async function pollUntilDone(condition, interval, timeout) {
    let lastError;
    let timedOut = false;
    let poll;
    let deadline;
    const work = async () => {
      while (!timedOut) {
        try { return await condition(); }
        catch (error) { lastError = error; }
        if (!timedOut) await new Promise((resolve) => { poll = timers.setTimeout(resolve, interval); });
      }
    };
    try {
      if (timeout === Infinity) return await work();
      return await Promise.race([work(), new Promise((_, reject) => {
        deadline = timers.setTimeout(() => {
          timedOut = true;
          reject(new Error('waitFor() timed out', { cause: lastError }));
        }, timeout);
      })]);
    } finally {
      timers.clearTimeout(deadline);
      timers.clearTimeout(poll);
    }
  }

  async function execute(entry) {
    const started = Date.now();
    function hasOnly(test) { return test.options.only || test.tests?.some(hasOnly); }
    let selected = !onlyTests || hasOnly(entry);
    for (let ancestor = entry.parent; !selected && ancestor; ancestor = ancestor.parent) {
      selected = ancestor.options.only === true;
    }
    entry.skip = entry.options.skip || !selected;
    entry.todo = entry.options.todo;
    report('dequeue', entry);
    report('start', entry);
    if (entry.skip || entry.parent.skip) {
      reportResult(entry, undefined, started);
      return;
    }
    entry.context ??= createContext(entry);
    const parents = [];
    for (let ancestor = entry.parent; ancestor; ancestor = ancestor.parent) parents.unshift(ancestor);
    let failure;
    try {
      if (entry.tests) {
        if (entry.error) throw entry.error.value;
        await withTimeout(async () => {
          await runHooks(entry, 'before');
          const enqueue = scheduler(entry);
          await Promise.all(entry.tests.map(child => enqueue(() => execute(child))));
        }, entry.options.timeout, error => entry.controller.abort(error));
      } else {
        const work = setupTest(entry);
        await withTimeout(async () => {
          for (const ancestor of parents) await runHooks(ancestor, 'beforeEach', entry.context);
          await work();
        }, entry.options.timeout, error => entry.controller.abort(error));
      }
    } catch (error) { failure = { error }; }
    entry.passed = !failure;
    entry.finished = true;
    try { await runHooks(entry, 'after', entry.context, true); }
    catch (error) { failure ??= { error }; }
    if (!entry.tests) {
      for (const ancestor of parents.reverse()) {
        try { await runHooks(ancestor, 'afterEach', entry.context, true); }
        catch (error) { failure ??= { error }; }
      }
    }
    try { entry.mock?.reset(); }
    catch (error) { failure ??= { error }; }
    entry.controller.abort();
    failure = expectedFailure(entry, failure);
    const inheritedTodo = parents.some(parent => parent.todo);
    if (failure && inheritedTodo && !entry.todo) entry.todo = true;
    reportResult(entry, failure, started);
    if (failure && !entry.skip && !entry.todo) {
      fail(entry.fullName, failure.error);
    }
  }

  function register(entry) {
    report('enqueue', entry);
    if (suite) {
      suite.tests.push(entry);
      return Promise.resolve();
    }
    pending++;
    queue = queue.then(async () => {
      try {
        root.context ??= createContext(root);
        rootBefore ??= runHooks(root, 'before').then(
          () => true,
          (error) => { fail(root.name, error); return false; });
        if (await rootBefore) await execute(entry);
      }
      finally { pending--; }
    });
    return queue;
  }

  function test(...args) {
    return register(initialize(parse(...args), suite ?? root));
  }

  function describe(...args) {
    const entry = { ...initialize(parse(...args), suite ?? root), tests: [] };
    entry.context = createContext(entry);
    const previous = suite;
    suite = entry;
    try {
      if (!entry.options.skip && entry.fn) {
        const result = entry.fn(entry.context);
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
      return register(name, { ...options, name, fn, [option]: true }, fn);
    };
  }
  for (const register of [test, describe]) {
    register.skip = withOption(register, 'skip');
    register.todo = withOption(register, 'todo');
    register.only = withOption(register, 'only');
  }
  Object.assign(test, { test, it: test, describe, suite: describe, run, mock: createMockTracker(), assert: {
    register(name, fn) {
      checkType(name, 'name', 'string');
      checkType(fn, 'fn', 'function');
      customAssertions.set(name, fn);
    },
  } });
  for (const name of hookNames) test[name] = (...args) => registerHook(suite ?? root, name, ...args);
  return {
    test,
    beforeExit() {
      if (pending || rootAfter || !root.hooks.after) return;
      root.context ??= createContext(root);
      pending++;
      rootAfter = runHooks(root, 'after', root.context, true).catch(error => fail(root.name, error))
        .finally(() => { pending--; });
    },
    check() {
      if (pending) fail('node:test', new Error('Test did not finish before the event loop became idle'));
    },
  };
})
