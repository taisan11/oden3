(function (process, timers, builtins, invalidArgumentValue) {
  'use strict';

  const { assert } = builtins;
  const { reporters, useColor } = makeTestReporters(process, builtins);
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
  const defaultTimeout = process.env.ODEN3_TEST_TIMEOUT ? Number(process.env.ODEN3_TEST_TIMEOUT) : undefined;
  delete process.env.ODEN3_TEST_TIMEOUT;
  const selection = process.env.ODEN3_TEST_SELECTION;
  delete process.env.ODEN3_TEST_SELECTION;
  const [namePatterns, skipPatterns] = selection ? JSON.parse(selection).map(
    patterns => patterns.map(([source, flags]) => new RegExp(source, flags))) : [[], []];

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
    entry.selectionName = parent === root ? entry.name : parent.selectionName + ' ' + entry.name;
    const expectFailure = entry.options.expectFailure;
    entry.expectFailure = expectFailure == null || expectFailure === false ? parent.expectFailure : expectFailure;
    entry.hooks = Object.create(null);
    entry.id = nextId++;
    entry.nesting = (parent.nesting ?? -1) + 1;
    if (eventToken) entry.location = location();
    return entry;
  }

  function location() {
    const previous = Error.prepareStackTrace;
    try {
      Error.prepareStackTrace = (_, frames) => frames;
      for (const frame of new Error().stack) {
        let file = frame.getFileName();
        if (file && !file.startsWith('oden3:') && !file.startsWith('node:internal/')) {
          if (file.startsWith('file:')) file = builtins.url.fileURLToPath(file);
          return { file, line: frame.getLineNumber(), column: frame.getColumnNumber() };
        }
      }
    } finally { Error.prepareStackTrace = previous; }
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
    const cause = error?.code === 'ERR_TEST_FAILURE' ? error.cause : error;
    function inspect(value) {
      try { return builtins.util.inspect(value, { customInspect: false }); }
      catch { return undefined; }
    }
    return { message: error?.message ?? String(error), name: cause?.name, stack: cause?.stack,
      code: cause?.code ?? error?.code, failureType: error?.failureType ?? 'testCodeFailure',
      operator: cause?.operator,
      actual: cause?.operator === undefined ? undefined : inspect(cause.actual),
      expected: cause?.operator === undefined ? undefined : inspect(cause.expected) };
  }

  function report(type, entry, extra = {}) {
    if (!eventToken) return;
    const data = { name: entry.name, nesting: entry.nesting, testId: entry.id, parentId: entry.parent?.id,
      file: process.argv[1], ...entry.location, ...extra };
    process.stdout.write(eventPrefix(eventToken) + JSON.stringify({ type: 'test:' + type, data }) + '\n');
  }

  function reportResult(entry, failure, started) {
    if (!eventToken) return;
    const details = { duration_ms: Number(process.hrtime.bigint() - started) / 1e6,
      type: entry.tests ? 'suite' : 'test' };
    if (failure) details.error = errorData(failure.error);
    const skip = entry.skip || undefined;
    const result = { details, skip, todo: skip ? undefined : entry.todo, expectFailure: entry.expectedFailure,
      presentation: { color: useColor(), columns: process.stdout.columns } };
    report('complete', entry, { ...result, passed: !failure });
    report(failure ? 'fail' : 'pass', entry, result);
    for (const message of entry.diagnostics ?? []) report('diagnostic', entry, { message });
  }

  function expectedFailure(entry, failure) {
    const option = entry.expectFailure;
    if (option == null || entry.skip || entry.todo) return failure;
    entry.expectedFailure = typeof option === 'string' ? option || true : option.label || true;
    if (!failure) return { error: testError('test was expected to fail but passed', 'expectedFailure') };
    let match = option;
    if (typeof option === 'boolean' || typeof option === 'string') match = undefined;
    else if (typeof option === 'object' && ('match' in option || 'label' in option)) match = option.match;
    if (match !== undefined) {
      try { assert.throws(() => { throw failure.error; }, match); }
      catch { return failure; }
    }
    return undefined;
  }

  function run(options = {}) {
    checkType(options, 'options', 'object');
    const { files, cwd = process.cwd(), isolation = 'process', setup, signal, timeout, only = false,
      concurrency = false, testNamePatterns, testSkipPatterns } = options;
    if (isolation !== 'process') throw invalidValue("Only 'process' test isolation is supported");
    if (files !== undefined && !Array.isArray(files)) {
      throw invalidArgumentValue('options.files', 'an instance of Array', files);
    }
    for (const file of files ?? []) checkType(file, 'options.files entry', 'string');
    checkType(cwd, 'options.cwd', 'string');
    checkType(only, 'options.only', 'boolean');
    if (typeof concurrency !== 'boolean') checkIndex(concurrency, 'options.concurrency', 1);
    if (setup !== undefined) checkType(setup, 'options.setup', 'function');
    if (signal !== undefined && !(signal instanceof AbortSignal)) {
      throw invalidArgumentValue('options.signal', 'an instance of AbortSignal', signal);
    }
    if (timeout != null) checkTimeout(timeout, 'options.timeout');
    const names = normalizePatterns(testNamePatterns);
    const skips = normalizePatterns(testSkipPatterns);
    return runFiles({ files: files ?? findFiles([], cwd), cwd, setup, signal, timeout, only, concurrency, names, skips });
  }

  function runFiles({ files, cwd, setup, signal, timeout, only, concurrency, names, skips, args = [], includeEmpty }) {
    const { Readable } = builtins.stream;
    const stream = new Readable({ objectMode: true, read() {} });
    const started = process.hrtime.bigint();
    const active = new Set();
    const abort = () => { for (const child of active) child.kill(); };
    signal?.addEventListener('abort', abort, { once: true });
    stream.once('close', abort);
    function send(type, data) {
      if (!stream.destroyed) {
        stream.push({ type, data });
        stream.emit(type, data);
      }
    }
    Promise.resolve().then(async () => {
      if (setup) await setup(stream);
      let success = true;
      let index = 0;
      const limit = concurrency === true ? Math.max(builtins.os.availableParallelism() - 1, 1) : concurrency || 1;
      const serializedPatterns = JSON.stringify([names, skips].map(patterns =>
        patterns.map(pattern => [pattern.source, pattern.flags])));
      const execArgv = [];
      for (let i = 0; i < process.execArgv.length; i++) {
        const arg = process.execArgv[i];
        if (['-e', '--eval', '-pe', '--input-type'].includes(arg)) i++;
        else if (!arg.startsWith('--eval=') && !arg.startsWith('--input-type=')) execArgv.push(arg);
      }
      async function work(_, workerIndex) {
        while (index < files.length && !stream.destroyed && !signal?.aborted) {
          await runFile(files[index++], workerIndex + 1);
        }
      }
      async function runFile(path, workerId) {
        const file = builtins.path.resolve(cwd, path);
        const token = builtins.crypto.randomUUID();
        const prefix = eventPrefix(token);
        const child = builtins.child_process.spawn(process.execPath, [...execArgv, file, ...args], {
          cwd,
          env: { ...process.env, NODE_TEST_CONTEXT: 'child-v8', ODEN3_TEST_EVENTS: token,
            NODE_TEST_WORKER_ID: String(workerId), ODEN3_TEST_ONLY: only ? '1' : '0',
            ODEN3_TEST_SELECTION: serializedPatterns, ODEN3_TEST_TIMEOUT: timeout == null ? '' : String(timeout) },
          stdio: ['ignore', 'pipe', 'pipe'],
        });
        active.add(child);
        let buffer = '';
        let reportedFailure = false;
        let reportedResult = false;
        let stderr = '';
        const ids = new Map();
        function eventId(id) {
          if (id === undefined) return undefined;
          if (!ids.has(id)) ids.set(id, nextId++);
          return ids.get(id);
        }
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
            reportedResult ||= type === 'test:pass' || type === 'test:fail';
            send(type, { ...data, entryFile: file, testId: eventId(data.testId), parentId: eventId(data.parentId) });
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
          } else if (includeEmpty && !reportedResult) {
            send('test:pass', { name: path, file, line: 1, column: 1, nesting: 0, details: { type: 'test' } });
          }
        } finally {
          active.delete(child);
        }
      }
      await Promise.all(Array.from({ length: Math.min(files.length, limit) }, work));
      const duration_ms = Number(process.hrtime.bigint() - started) / 1e6;
      send('test:summary', { success: success && !signal?.aborted, duration_ms });
      stream.push(null);
    }).catch(error => stream.destroy(error)).finally(() => signal?.removeEventListener('abort', abort));
    return stream;
  }

  function normalizePatterns(value) {
    if (value === undefined) return [];
    return (Array.isArray(value) ? value : [value]).map(pattern => {
      if (pattern instanceof RegExp) return pattern;
      checkType(pattern, 'test pattern', 'string');
      const literal = /^\/(.*)\/([a-z]*)$/.exec(pattern);
      return literal ? new RegExp(literal[1], literal[2]) : new RegExp(pattern);
    });
  }

  function matches(patterns, name) {
    return patterns.some(pattern => {
      pattern.lastIndex = 0;
      return pattern.test(name);
    });
  }

  function findFiles(requested, cwd) {
    const { fs, path } = builtins;
    const files = new Set();
    const script = /\.[cm]?[jt]s$/;
    const testName = /^(?:test|test-[\s\S]*|[\s\S]*[._-]test)\.[cm]?[jt]s$/;
    function walk(directory, inTest, accept, skipHidden = false) {
      for (const entry of fs.readdirSync(directory, { withFileTypes: true })) {
        if (skipHidden && entry.name.startsWith('.')) continue;
        const filename = path.join(directory, entry.name);
        if (entry.isDirectory() && entry.name !== 'node_modules' && entry.name !== '.git') {
          walk(filename, inTest || entry.name === 'test', accept, skipHidden);
        } else if (entry.isFile() && accept(filename, entry.name, inTest)) {
          files.add(path.relative(cwd, filename));
        }
      }
    }
    const defaults = (filename, base, inTest) => (inTest ? script : testName).test(base);
    if (!requested.length) walk(cwd, false, defaults, true);
    for (const filename of requested) {
      const absolute = path.resolve(cwd, filename);
      if (fs.existsSync(absolute)) {
        if (fs.statSync(absolute).isDirectory()) walk(absolute, path.basename(absolute) === 'test', defaults, true);
        else files.add(path.relative(cwd, absolute));
      } else if (/[*?\[\]{]/.test(filename)) {
        let matched = false;
        walk(cwd, false, file => {
          const match = path.matchesGlob(file, absolute);
          matched ||= match;
          return match;
        });
        if (!matched) throw new Error('Could not find ' + JSON.stringify(filename));
      } else throw new Error('Could not find ' + JSON.stringify(filename));
    }
    return [...files].sort();
  }

  async function commandLine(argv) {
    const names = [];
    const skips = [];
    const outputs = [];
    const destinations = [];
    const files = [];
    let args = [];
    let only = false;
    let test = false;
    let concurrency = true;
    let timeout;
    try {
      for (let i = 0; i < argv.length; i++) {
        const arg = argv[i];
        if (arg === '--') {
          if (test) files.push(...argv.slice(i + 1));
          else if (i + 1 < argv.length) { files.push(argv[i + 1]); args = argv.slice(i + 2); }
          break;
        }
        if (!arg.startsWith('-')) {
          files.push(arg);
          if (!test) { args = argv.slice(i + 1); break; }
          continue;
        }
        const split = arg.indexOf('=');
        const key = split === -1 ? arg : arg.slice(0, split);
        const value = () => {
          const word = split === -1 ? argv[++i] : arg.slice(split + 1);
          if (word === undefined || word === '') throw new Error(key + ' requires an argument');
          return word;
        };
        switch (key) {
          case '--test': test = true; break;
          case '--test-only': only = true; break;
          case '--test-concurrency': concurrency = Number(value()); checkIndex(concurrency, key, 1); break;
          case '--test-timeout': timeout = Number(value()); checkTimeout(timeout, key); break;
          case '--test-name-pattern': names.push(...normalizePatterns(value())); break;
          case '--test-skip-pattern': skips.push(...normalizePatterns(value())); break;
          case '--test-reporter': outputs.push(value()); break;
          case '--test-reporter-destination': destinations.push(value()); break;
          case '--test-isolation':
            if (value() !== 'process') throw new Error("Only 'process' test isolation is supported");
            break;
          default: throw new Error('bad option: ' + arg);
        }
      }
      if (!test && !files.length) throw new Error('No test file specified');
      if (!outputs.length && !destinations.length) outputs.push('spec');
      if (outputs.length === 1 && !destinations.length) destinations.push('stdout');
      if (outputs.length !== destinations.length) {
        throw new Error("The argument '--test-reporter' must match the number of specified '--test-reporter-destination'. Received " +
          builtins.util.inspect(outputs));
      }
      for (const output of outputs) {
        if (!Object.hasOwn(reporters, output)) throw new Error('Unknown test reporter: ' + output);
      }
      const cwd = process.cwd();
      const paths = findFiles(files, cwd);
      const source = runFiles({ files: paths, cwd, names, skips, only, timeout, concurrency, args, includeEmpty: test });
      const streams = outputs.map(() => new builtins.stream.Readable({ objectMode: true, read() {} }));
      const write = outputs.map(async (output, index) => {
        const destination = destinations[index];
        const std = destination === 'stdout' || destination === 'stderr' ? process[destination] : null;
        const chunks = [];
        for await (const chunk of reporters[output](streams[index])) {
          if (std) std.write(chunk);
          else chunks.push(chunk);
        }
        if (!std) builtins.fs.writeFileSync(destination, chunks.join(''));
      });
      const distribute = async () => {
        try {
          for await (const event of source) {
            if (event.type === 'test:summary' && !event.data.success) process.exitCode = 1;
            for (const stream of streams) stream.push(event);
          }
        } finally { for (const stream of streams) stream.push(null); }
      };
      await Promise.all([distribute(), ...write]);
    } catch (error) {
      process.stderr.write(error.message + '\n');
      process.exitCode = 1;
    }
  }

  function callback(fn, context) {
    if (fn.length < 2) return fn.call(context, context);
    return new Promise((resolve, reject) => {
      const returned = fn.call(context, context, (error) => error == null ? resolve() : reject(error));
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
          const error = testError('test timed out after ' + timeout + 'ms', 'testTimeoutFailure');
          reject(error);
          onTimeout?.(error);
        }, timeout);
      })]);
    } finally {
      if (timer !== undefined) timers.clearTimeout(timer);
    }
  }

  class TestContext {}
  class SuiteContext {}

  function createContext(entry) {
    const controller = new AbortController();
    entry.controller = controller;
    return Object.setPrototypeOf({
      name: entry.name,
      fullName: entry.fullName,
      filePath: process.argv[1],
      signal: controller.signal,
      attempt: 0,
      workerId: Number(process.env.NODE_TEST_WORKER_ID ?? 0),
      get passed() { return entry.passed === true; },
      diagnostic(message) { (entry.diagnostics ??= []).push(String(message)); },
    }, entry.tests ? SuiteContext.prototype : TestContext.prototype);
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
    const { signal } = entry.controller;
    let active = 0;
    signal.addEventListener('abort', () => {
      for (const { child, resolve } of waiting.splice(0)) {
        resolve(execute(child, true));
      }
    }, { once: true });
    function start() {
      if (active >= limit || waiting.length === 0) return;
      const { child, work, resolve } = waiting.shift();
      active++;
      resolve(Promise.resolve().then(() => {
        return signal.aborted ? execute(child, true) : work();
      }).finally(() => {
        active--;
        start();
      }));
    }
    return (child, work) => new Promise((resolve) => {
      if (signal.aborted) {
        resolve(execute(child, true));
        return;
      }
      waiting.push({ child, work, resolve });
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
      const completion = enqueue(child, async () => {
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

  function finish(entry, failure, started) {
    failure = expectedFailure(entry, failure);
    if (!failure && entry.failedChildren) {
      failure = { error: testError(entry.failedChildren + ' subtest(s) failed', 'subtestsFailed') };
    }
    if (failure && !entry.todo) {
      for (let ancestor = entry.parent; ancestor; ancestor = ancestor.parent) {
        if (ancestor.todo) { entry.todo = true; break; }
      }
    }
    reportResult(entry, failure, started);
    if (failure && !entry.skip && !entry.todo) {
      entry.parent.failedChildren = (entry.parent.failedChildren ?? 0) + 1;
      if (failure.error?.failureType !== 'subtestsFailed') fail(entry.fullName, failure.error);
    }
  }

  async function execute(entry, cancelled = false) {
    const started = process.hrtime.bigint();
    const matchesName = (test) => matches(namePatterns, test.name) || matches(namePatterns, test.selectionName.trim());
    function hasMatchingChild(test) {
      return test.tests?.some(child => matchesName(child) || hasMatchingChild(child));
    }
    entry.nameMatched = !namePatterns.length || entry.parent.nameMatched || matchesName(entry);
    if (!entry.nameMatched && !hasMatchingChild(entry)) return;
    if (matches(skipPatterns, entry.name) || matches(skipPatterns, entry.selectionName.trim())) return;
    function hasOnly(test) { return test.options.only || test.tests?.some(hasOnly); }
    let selected = !onlyTests || hasOnly(entry);
    for (let ancestor = entry.parent; !selected && ancestor; ancestor = ancestor.parent) {
      selected = ancestor.options.only === true;
    }
    if (cancelled && !selected) return;
    entry.skip = entry.options.skip || !selected;
    entry.todo = entry.options.todo;
    report('dequeue', entry);
    report('start', entry);
    if (entry.skip || entry.parent.skip) {
      reportResult(entry, undefined, started);
      return;
    }
    if (cancelled) {
      finish(entry, { error: testError('test did not finish before its parent and was cancelled',
        'cancelledByParent') }, started);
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
          await Promise.all(entry.tests.map(child => enqueue(child, () => execute(child))));
        }, entry.options.timeout, error => entry.controller.abort(error));
      } else {
        const work = setupTest(entry);
        await withTimeout(async () => {
          for (const ancestor of parents) await runHooks(ancestor, 'beforeEach', entry.context);
          await work();
        }, entry.options.timeout ?? defaultTimeout, error => entry.controller.abort(error));
      }
    } catch (error) { failure = { error }; }
    entry.passed = !failure;
    entry.finished = true;
    if (!entry.tests) {
      for (const ancestor of parents.reverse()) {
        try { await runHooks(ancestor, 'afterEach', entry.context, true); }
        catch (error) { failure ??= { error }; }
      }
    }
    try { await runHooks(entry, 'after', entry.context, true); }
    catch (error) { failure ??= { error }; }
    try { entry.mock?.reset(); }
    catch (error) { failure ??= { error }; }
    entry.controller.abort();
    finish(entry, failure, started);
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
      finally {
        if (--pending === 0 && root.hooks.after) timers.setImmediate(runRootAfter);
      }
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
  function runRootAfter() {
    if (pending || rootAfter || !root.hooks.after) return;
    root.context ??= createContext(root);
    pending++;
    rootAfter = runHooks(root, 'after', root.context, true).catch(error => fail(root.name, error))
      .finally(() => { pending--; });
  }
  return {
    test,
    reporters,
    commandLine,
    beforeExit: runRootAfter,
    check() {
      if (pending) fail('node:test', new Error('Test did not finish before the event loop became idle'));
    },
  };
})
