(function (host, argv, makeBuiltins, makeTestBuiltin, makeChildProcess, makeWeb, installStreams, makeFetch, installNodeStreams, installCompressionCrypto, makeAsyncHooks, installHttp, execArgv, makeServe, installNetwork, openAddon, makeDiagnosticsChannel) {
  'use strict';

  const ticks = [];
  const pending = new Map();
  const immediates = new Map();
  let immediateBatch = [];
  let immediateIndex = 0;
  const legacyTimers = new WeakMap();
  const timerResources = new WeakMap();
  const refed = Symbol('refed');
  const timerLimit = 2147483647;
  const durationWarnings = new Set();
  const activeLegacyTimers = {};
  const linkedlist = {
    init(list) { list._idleNext = list._idlePrev = list; },
    peek(list) { return list._idlePrev === list ? null : list._idlePrev; },
    isEmpty(list) { return list._idleNext === list; },
    remove(item) {
      if (item._idleNext) item._idleNext._idlePrev = item._idlePrev;
      if (item._idlePrev) item._idlePrev._idleNext = item._idleNext;
      item._idleNext = item._idlePrev = null;
    },
    append(list, item) {
      linkedlist.remove(item);
      item._idleNext = list._idleNext;
      item._idlePrev = list;
      list._idleNext._idlePrev = item;
      list._idleNext = item;
    },
  };
  linkedlist.init(activeLegacyTimers);
  let timerId = 0;
  let microtaskError;
  let microtaskFailed = false;
  function validateCallback(callback) {
    if (typeof callback !== 'function') {
      throw invalidArgumentValue('callback', 'of type function', callback);
    }
  }
  function queueMicrotask(callback) {
    validateCallback(callback);
    const resource = asyncHooks.init('Microtask', {});
    host('queueMicrotask', () => {
      try {
        if (!microtaskFailed) asyncHooks.run(resource, invoke, undefined, [callback, undefined, []]);
      } catch (error) {
        microtaskError = error;
        microtaskFailed = true;
      } finally {
        asyncHooks.destroy(resource);
      }
    });
  }
  function overflowWarning(delay, replacement) {
    process.emitWarning(delay + ' does not fit into a 32-bit signed integer.\n' + replacement, 'TimeoutOverflowWarning');
  }
  function timeoutDelay(delay) {
    delay = +delay;
    if (delay >= 1 && delay <= timerLimit) return Math.trunc(delay);
    const replacement = 'Timeout duration was set to 1.';
    if (delay > timerLimit) overflowWarning(delay, replacement);
    else {
      const [type, description] = delay < 0 ? ['TimeoutNegativeWarning', 'a negative number'] :
        Number.isNaN(delay) ? ['TimeoutNaNWarning', 'not a number'] : [];
      if (type && !durationWarnings.has(type)) {
        durationWarnings.add(type);
        process.emitWarning(delay + ' is ' + description + '.\n' + replacement, type);
      }
    }
    return 1;
  }
  class TimerHandle {
    constructor() {
      this.id = ++timerId;
      this[refed] = true;
      this._destroyed = false;
    }
    ref() { this[refed] = true; return this; }
    unref() { this[refed] = false; return this; }
    hasRef() { return this[refed]; }
  }
  class Timeout extends TimerHandle {
    constructor(callback, delay, repeat, args) {
      super();
      validateCallback(callback);
      this._idleTimeout = timeoutDelay(delay);
      this._repeat = repeat ? this._idleTimeout : null;
      this._onTimeout = callback;
      this.args = args;
      this.refresh();
    }
    refresh() {
      if (this._onTimeout && this._idleTimeout >= 0) {
        this._destroyed = false;
        queueTimeout(this, this.id, this._idleTimeout);
      }
      return this;
    }
    close() { clearTimeout(this); return this; }
    [Symbol.dispose]() { clearTimeout(this); }
    [Symbol.toPrimitive]() { return this.id; }
  }
  class Immediate extends TimerHandle {
    constructor(callback, args) {
      super();
      this.callback = callback;
      this.args = args;
      const resource = asyncHooks.init('Immediate', this);
      if (this._destroyed) {
        asyncHooks.destroy(resource);
      } else {
        timerResources.set(this, resource);
        immediates.set(this.id, this);
      }
    }
    ref() { if (!this._destroyed) super.ref(); return this; }
    [Symbol.dispose]() { clearImmediate(this); }
  }
  function queueTimeout(timer, id, delay) {
    if (!timerResources.has(timer)) timerResources.set(timer, asyncHooks.init('Timeout', timer));
    timer._idleStart = host('timer', 0, id, delay);
    pending.set(id, { timer });
  }
  function removeTimeout(id) {
    const entry = pending.get(id);
    if (!entry) return;
    pending.delete(id);
    if (!(entry.timer instanceof Timeout)) linkedlist.remove(entry.timer);
    host('timer', 1, id);
  }
  function destroyTimer(timer) {
    const resource = timerResources.get(timer);
    if (resource) {
      timerResources.delete(timer);
      asyncHooks.destroy(resource);
    }
  }
  function clearTimeout(handle) {
    const timer = handle instanceof Timeout ? handle :
      typeof handle === 'number' || typeof handle === 'string' ? pending.get(+handle)?.timer : undefined;
    if (!(timer instanceof Timeout)) return;
    timer._onTimeout = null;
    unenroll(timer);
  }
  function removeImmediate(handle) {
    if (!(handle instanceof Immediate)) return;
    immediates.delete(handle.id);
    handle._destroyed = true;
    handle[refed] = false;
  }
  function clearImmediate(handle) {
    if (!(handle instanceof Immediate)) return;
    removeImmediate(handle);
    destroyTimer(handle);
  }
  function enroll(timer, msecs) {
    if (typeof msecs !== 'number') throw Object.assign(new TypeError('msecs must be a number'), { code: 'ERR_INVALID_ARG_TYPE' });
    if (!Number.isFinite(msecs) || msecs < 0) {
      throw Object.assign(new RangeError('The value of "msecs" is out of range. It must be a non-negative finite number. Received ' +
        msecs), { code: 'ERR_OUT_OF_RANGE' });
    }
    if (msecs > timerLimit) overflowWarning(msecs, 'Timer duration was truncated to ' + timerLimit + '.');
    unenroll(timer);
    timer._idleTimeout = Math.min(msecs, timerLimit);
  }
  function unenroll(timer) {
    const id = timer instanceof Timeout ? timer.id : legacyTimers.get(timer);
    removeTimeout(id);
    timer._idleTimeout = -1;
    timer._destroyed = true;
    destroyTimer(timer);
  }
  function activate(timer, keepAlive) {
    if (!(timer._idleTimeout >= 0) || !Number.isFinite(timer._idleTimeout)) return;
    let id = timer instanceof Timeout ? timer.id : legacyTimers.get(timer);
    if (id === undefined) legacyTimers.set(timer, id = ++timerId);
    timer._destroyed = false;
    timer[refed] = keepAlive;
    if (!(timer instanceof Timeout)) linkedlist.append(activeLegacyTimers, timer);
    queueTimeout(timer, id, timer._idleTimeout);
  }
  const timers = {
    setTimeout: (callback, delay = 1, ...args) => new Timeout(callback, delay, false, args),
    setInterval: (callback, delay = 1, ...args) => new Timeout(callback, delay, true, args),
    clearTimeout, clearInterval: clearTimeout,
    setImmediate(callback, ...args) {
      validateCallback(callback);
      return new Immediate(callback, args);
    },
    clearImmediate,
  };
  const evalContext = globalThis.Deno.core.evalContext;
  function timerHandler(handler) {
    if (typeof handler !== 'string') return handler;
    return () => {
      const [, error] = evalContext(handler, 'oden3:timer');
      if (error) throw error.thrown;
    };
  }
  const webTimers = {
    setTimeout(handler, delay = 1, ...args) {
      return new Timeout(timerHandler(handler), delay, false, args);
    },
    setInterval(handler, delay = 1, ...args) {
      return new Timeout(timerHandler(handler), delay, true, args);
    },
  };
  const nextTick = (callback, ...args) => {
    validateCallback(callback);
    ticks.push({ resource: asyncHooks.init('TickObject', {}), callback, args });
  };

  const { builtins, path, process, Buffer, finishExit, invalidArgumentValue, ERR_OUT_OF_RANGE, bufferBinding,
    validateAbortOptions, abortError, automaticReport, setWebEvents, installFileStreams, osBinding } =
    makeBuiltins(host, argv, timers, nextTick, execArgv);
  const asyncHooks = makeAsyncHooks(host, process, invalidArgumentValue);
  delete globalThis.Deno;
  delete globalThis.__bootstrap;
  process.dlopen = (module, filename) => {
    if (module === null || typeof module !== 'object') throw invalidArgumentValue('module', 'of type object', module);
    if (typeof filename !== 'string') throw invalidArgumentValue('filename', 'of type string', filename);
    module.exports = openAddon(path.resolve(filename), module.exports, Buffer.prototype);
  };
  builtins.async_hooks = asyncHooks.builtin;
  builtins.diagnostics_channel = makeDiagnosticsChannel(invalidArgumentValue, reportException, nextTick);
  Object.assign(builtins.timers, { enroll, unenroll, active: (timer) => activate(timer, true),
    _unrefActive: (timer) => activate(timer, false) });
  process.getActiveResourcesInfo = () => [
    ...Array(host('fsRequestCount')).fill('FSReqPromise'),
    ...Array.from(pending.values()).filter(({ timer }) => timer[refed]).map(() => 'Timeout'),
    ...Array.from(immediates.values()).filter((immediate) => immediate[refed]).map(() => 'Immediate'),
  ];
  let captureCallback;
  process.hasUncaughtExceptionCaptureCallback = () => captureCallback !== undefined;
  process.setUncaughtExceptionCaptureCallback = (fn) => {
    if (fn === null) { captureCallback = undefined; return; }
    if (typeof fn !== 'function') {
      throw invalidArgumentValue('fn', 'of type function or null', fn);
    }
    if (captureCallback !== undefined) {
      throw Object.assign(new Error('`process.setupUncaughtExceptionCapture()` was called while a capture callback was already active'),
        { code: 'ERR_UNCAUGHT_EXCEPTION_CAPTURE_ALREADY_SET' });
    }
    captureCallback = fn;
  };
  const testBuiltin = makeTestBuiltin(process, timers, builtins, invalidArgumentValue);
  builtins.test = testBuiltin.test;
  builtins['test/reporters'] = testBuiltin.reporters;
  Object.assign(globalThis, timers, webTimers, {
    process, Buffer, console: builtins.console, queueMicrotask, global: globalThis });
  const web = makeWeb(host, timers, Buffer, reportException, builtins.events, invalidArgumentValue, nextTick);
  Object.assign(globalThis, web.globals);
  Object.defineProperty(globalThis, 'crypto', Object.getOwnPropertyDescriptor({
    get crypto() {
      if (this != null && this !== globalThis) throw new TypeError('Illegal invocation');
      return web.globals.crypto;
    },
  }, 'crypto'));
  Object.defineProperty(globalThis, 'performance', Object.getOwnPropertyDescriptor({
    get performance() {
      if (this != null && this !== globalThis) throw new TypeError('Illegal invocation');
      return web.globals.performance;
    },
    set performance(value) {
      if (this != null && this !== globalThis) throw new TypeError('Illegal invocation');
      Object.defineProperty(this, 'performance', { value, writable: true, enumerable: true, configurable: true });
    },
  }, 'performance'));
  builtins.perf_hooks.performance = web.globals.performance;
  for (const [name, value] of Object.entries({
    URL: builtins.url.URL, URLSearchParams: web.globals.URLSearchParams, URLPattern: web.globals.URLPattern,
    TextEncoder: web.globals.TextEncoder, TextDecoder: web.globals.TextDecoder,
    TextEncoderStream: web.globals.TextEncoderStream, TextDecoderStream: web.globals.TextDecoderStream,
    CompressionStream: web.globals.CompressionStream, DecompressionStream: web.globals.DecompressionStream,
    Performance: web.globals.Performance, Blob: web.globals.Blob, File: web.globals.File,
    FormData: web.globals.FormData, DOMException: web.globals.DOMException,
  })) {
    Object.defineProperty(globalThis, name, { value, writable: true, configurable: true, enumerable: false });
  }
  const { EventTarget, ErrorEvent, PromiseRejectionEvent } = web.globals;
  Object.setPrototypeOf(globalThis, EventTarget.prototype);
  Object.defineProperty(globalThis, Symbol.toStringTag, { value: 'global', configurable: true });
  const navigatorToken = Symbol();
  class Navigator {
    constructor(token) { if (token !== navigatorToken) throw new TypeError('Illegal constructor'); }
    get hardwareConcurrency() { return host('parallelism'); }
    get language() { return Intl.DateTimeFormat().resolvedOptions().locale; }
    get languages() { return [this.language]; }
    get platform() {
      const { platform, arch } = process;
      if (platform === 'darwin') return 'MacIntel';
      if (platform === 'win32') return 'Win32';
      return platform[0].toUpperCase() + platform.slice(1) + ' ' + ({ x64: 'x86_64', ia32: 'i686' }[arch] ?? arch);
    }
    get userAgent() { return 'oden3'; }
  }
  Object.defineProperty(globalThis, 'Navigator', { value: Navigator, writable: true, configurable: true });
  Object.assign(globalThis, { self: globalThis, navigator: new Navigator(navigatorToken) });
  for (const [name, value] of Object.entries({ ErrorEvent, PromiseRejectionEvent,
    reportError(error) {
      if (arguments.length === 0) throw new TypeError("reportError requires 1 argument");
      reportException(error);
    } })) Object.defineProperty(globalThis, name, { value, writable: true, enumerable: false, configurable: true });
  for (const type of ['error', 'unhandledrejection', 'rejectionhandled']) {
    let handler = null;
    const listener = (event) => {
      if (handler === null) return;
      const legacy = type === 'error' && event instanceof ErrorEvent;
      const result = legacy ? handler.call(globalThis, event.message, event.filename, event.lineno, event.colno, event.error) :
        handler.call(globalThis, event);
      if (legacy ? result === true : result === false) event.preventDefault();
    };
    Object.defineProperty(globalThis, 'on' + type, {
      configurable: true,
      get: () => handler,
      set(value) {
        value = typeof value === 'function' ? value : null;
        if (!handler && value) globalThis.addEventListener(type, listener);
        if (handler && !value) globalThis.removeEventListener(type, listener);
        handler = value;
      },
    });
  }
  for (const [name, value] of Object.entries({ ...web.cryptoClasses, ...web.messagingClasses })) {
    Object.defineProperty(globalThis, name, { value, writable: true, enumerable: false, configurable: true });
  }
  const { TextEncoder, TextDecoder, Blob, File } = web.globals;
  Object.assign(builtins.util, { TextEncoder, TextDecoder });
  Object.assign(builtins.buffer, { Blob, File, atob: web.globals.atob, btoa: web.globals.btoa });
  setWebEvents(web);
  function timerArgumentError(name, expected, value) {
    const error = invalidArgumentValue(name, expected, value);
    Object.defineProperty(error, 'toString', {
      value() { return this.name + ' [' + this.code + ']: ' + this.message; },
      configurable: true, writable: true,
    });
    return error;
  }
  function validateTimerDelay(delay) {
    if (delay !== undefined && typeof delay !== 'number') {
      throw timerArgumentError('delay', 'of type number', delay);
    }
  }
  function timerOptions(options) {
    if (options === null || typeof options !== 'object') {
      throw timerArgumentError('options', 'of type object', options);
    }
    const { signal, ref = true } = options;
    if (signal !== undefined && (signal === null || typeof signal !== 'object' ||
        typeof signal.aborted !== 'boolean' ||
        typeof signal.addEventListener !== 'function' || typeof signal.removeEventListener !== 'function')) {
      throw timerArgumentError('options.signal', 'an instance of AbortSignal', signal);
    }
    if (typeof ref !== 'boolean') throw timerArgumentError('options.ref', 'of type boolean', ref);
    if (signal?.aborted) throw abortError(signal);
    return { signal, ref };
  }
  function watchTimerAbort(signal, callback) {
    if (!signal) return;
    signal.addEventListener('abort', callback);
    const remove = signal instanceof AbortSignal ? web.onAbort(signal, callback) : undefined;
    return () => {
      remove?.();
      signal.removeEventListener('abort', callback);
    };
  }
  async function waitTimer(start, stop, value, options) {
    const { signal, ref } = timerOptions(options);
    return new Promise((resolve, reject) => {
      let remove;
      const handle = start(() => { remove?.(); resolve(value); });
      if (!ref) handle.unref();
      remove = watchTimerAbort(signal, () => {
        remove?.();
        stop(handle);
        reject(abortError(signal));
      });
    });
  }
  const timerPromises = {
    async setTimeout(delay, value, options = {}) {
      validateTimerDelay(delay);
      return waitTimer(callback => timers.setTimeout(callback, delay), timers.clearTimeout, value, options);
    },
    setImmediate(value, options = {}) {
      return waitTimer(timers.setImmediate, timers.clearImmediate, value, options);
    },
    async *setInterval(delay, value, options = {}) {
      validateTimerDelay(delay);
      const { signal, ref } = timerOptions(options);
      let ticks = 0, wake, error;
      const handle = timers.setInterval(() => { ++ticks; wake?.(); }, delay);
      if (!ref) handle.unref();
      let remove;
      remove = watchTimerAbort(signal, () => {
        remove?.();
        error = abortError(signal);
        timers.clearInterval(handle);
        wake?.();
      });
      try {
        while (true) {
          if (!ticks && !error) await new Promise(resolve => { wake = resolve; });
          wake = undefined;
          if (!ticks && error) throw error;
          while (ticks > 0) {
            --ticks;
            yield value;
          }
        }
      }
      finally { remove?.(); timers.clearInterval(handle); }
    },
  };
  const schedulerToken = Symbol();
  class Scheduler {
    constructor(token) {
      if (token !== schedulerToken) {
        throw Object.assign(new TypeError('Illegal constructor'), { code: 'ERR_ILLEGAL_CONSTRUCTOR' });
      }
    }
    wait(delay, options) { return timerPromises.setTimeout(delay, undefined, options); }
    yield() { return timerPromises.setImmediate(); }
  }
  timerPromises.scheduler = new Scheduler(schedulerToken);
  builtins['timers/promises'] = timers.promises = timerPromises;
  for (const name of ['setTimeout', 'setImmediate']) {
    Object.defineProperty(timers[name], builtins.util.promisify.custom, { value: timerPromises[name] });
  }
  Object.defineProperty(webTimers.setTimeout, builtins.util.promisify.custom, { value: timerPromises.setTimeout });

  const EventEmitter = builtins.events;
  const { AsyncResource } = asyncHooks.builtin;
  EventEmitter.EventEmitterAsyncResource = class EventEmitterAsyncResource extends EventEmitter {
    #resource;
    constructor(options = {}) {
      if (typeof options === 'string') options = { name: options };
      super(options);
      const { name = new.target.name } = options;
      this.#resource = new AsyncResource(name, options);
      this.#resource.eventEmitter = this;
    }
    emit(...args) { return this.#resource.runInAsyncScope(super.emit, this, ...args); }
    emitDestroy() { this.#resource.emitDestroy(); }
    get asyncId() { return this.#resource.asyncId(); }
    get triggerAsyncId() { return this.#resource.triggerAsyncId(); }
    get asyncResource() { return this.#resource; }
  };

  const isDisturbed = installStreams(web.onAbort);
  installNodeStreams(host, builtins, web.kResistStopPropagation);
  installCompressionCrypto(host, builtins, web.globals.crypto, invalidArgumentValue);
  installFileStreams(builtins.stream);
  builtins.child_process = makeChildProcess(host, process, timers, builtins.events, Buffer,
    builtins.stream, builtins.os.constants.signals);
  if (host('workerThreads', 'isMainThread')) {
    const previous = process.stdin;
    const stdin = new builtins.stream.Readable({
      read() {
        host('processIo', 'stdinRead', wantsInput()).then((chunk) => {
          if (chunk === null || chunk.byteLength === 0) this.push(null);
          else this.push(Buffer.from(chunk.buffer, chunk.byteOffset, chunk.byteLength));
        });
      },
    });
    stdin.fd = 0;
    if (previous.isTTY) stdin.isTTY = true;
    let refed = true;
    const wantsInput = () => refed && !stdin.destroyed &&
      (stdin.readableFlowing !== false || stdin.listenerCount('readable') > 0);
    const updateRef = () => host('processIo', 'stdinRef', wantsInput());
    if (host('processIo', 'stdinCanRef')) {
      stdin.ref = () => { refed = true; updateRef(); return stdin; };
      stdin.unref = () => { refed = false; updateRef(); return stdin; };
    }
    stdin.on('pause', updateRef);
    stdin.on('resume', updateRef);
    stdin.on('close', updateRef);
    stdin.on('newListener', (name) => {
      if (name === 'readable') host('processIo', 'stdinRef', refed && !stdin.destroyed);
    });
    stdin.on('removeListener', (name) => {
      if (name === 'readable') updateRef();
    });
    process.stdin = stdin;
    if (process.platform !== 'win32') {
      const signals = builtins.os.constants.signals;
      const watched = new Set();
      const watch = (name) => {
        host('processIo', 'signalWatch', signals[name]);
        watched.add(name);
        const next = () => host('processIo', 'signalWait', signals[name]).then(() => {
          if (process.listenerCount(name) === 0) {
            watched.delete(name);
            host('processIo', 'signalDefault', signals[name]);
            return;
          }
          process.emit(name, name, signals[name]);
          next();
        });
        next();
      };
      const isSignal = (name) => typeof name === 'string' && name.startsWith('SIG') && Object.hasOwn(signals, name);
      process.on('newListener', (name) => {
        if (!isSignal(name)) return;
        if (!watched.has(name)) watch(name);
        else if (process.listenerCount(name) === 0) host('processIo', 'signalWatch', signals[name]);
      });
      process.on('removeListener', (name) => {
        if (isSignal(name) && watched.has(name) && process.listenerCount(name) === 0) {
          host('processIo', 'signalReset', signals[name]);
        }
      });
    }
  }
  {
    const vmContexts = new WeakMap();
    const vmContextRegistry = new FinalizationRegistry((ctxId) => {
      host('vm', 'destroyContext', ctxId);
    });
    function parseVmOptions(options) {
      if (typeof options === 'string') return { filename: options, lineOffset: 0, columnOffset: 0, timeout: undefined };
      const opts = options && typeof options === 'object' ? options : {};
      return {
        filename: opts.filename ?? 'evalmachine.<anonymous>',
        lineOffset: opts.lineOffset ?? 0,
        columnOffset: opts.columnOffset ?? 0,
        timeout: opts.timeout,
      };
    }
    function ensureContext(contextObject) {
      let ctxId = vmContexts.get(contextObject);
      if (ctxId === undefined) {
        ctxId = host('vm', 'createContext', installWasmStreaming);
        vmContexts.set(contextObject, ctxId);
        vmContextRegistry.register(contextObject, ctxId);
      }
      return ctxId;
    }
    class Script {
      constructor(code, options) {
        const opts = parseVmOptions(options);
        this._id = host('vm', 'compile', String(code), opts.filename, opts.lineOffset, opts.columnOffset);
      }
      runInThisContext(options) {
        const opts = parseVmOptions(options);
        return host('vm', 'run', this._id, opts.timeout);
      }
      runInNewContext(contextObject, options) {
        const opts = parseVmOptions(options);
        if (contextObject == null) {
          const ctx = {};
          const ctxId = host('vm', 'createContext', installWasmStreaming);
          try {
            return host('vm', 'runInContext', this._id, ctxId, ctx, opts.timeout);
          } finally {
            host('vm', 'destroyContext', ctxId);
          }
        }
        return this.runInContext(contextObject, opts);
      }
      runInContext(contextifiedObject, options) {
        const ctxId = ensureContext(contextifiedObject);
        const opts = parseVmOptions(options);
        return host('vm', 'runInContext', this._id, ctxId, contextifiedObject, opts.timeout);
      }
    }
    builtins.vm = {
      Script,
      createContext(contextObject = {}) {
        ensureContext(contextObject);
        return contextObject;
      },
      isContext(object) {
        return object !== null && typeof object === 'object' && vmContexts.has(object);
      },
      runInThisContext(code, options) {
        return new Script(code, options).runInThisContext(options);
      },
      runInNewContext: function runInNewContext(code, contextObject, options) {
        return new Script(code, options).runInNewContext(contextObject, options);
      },
      runInContext(code, contextifiedObject, options) {
        return new Script(code, options).runInContext(contextifiedObject, options);
      },
    };
  }
  {
    const EventEmitter = builtins.events;
    const { MessageChannel, MessagePort } = web.messagingClasses;
    const workerErrorTypes = { __proto__: null, Error, EvalError, RangeError, ReferenceError, SyntaxError, TypeError, URIError };
    class Worker extends EventEmitter {
      constructor(filename, options = {}) {
        super();
        const isEval = Boolean(options && options.eval);
        const execArgv = Array.isArray(options?.execArgv) ? options.execArgv.map(String) : undefined;
        const captureStdout = Boolean(options?.stdout);
        const preserveSymlinks = options?.env == null ? undefined : String(options.env.NODE_PRESERVE_SYMLINKS) === '1';
        const [threadId, done] = host('workerThreads', 'start', String(filename), isEval, execArgv, captureStdout, preserveSymlinks);
        this.threadId = threadId;
        if (captureStdout) {
          this.stdout = new builtins.stream.Readable({ read() {} });
          const pump = () => host('workerThreads', 'stdoutRead', threadId).then((chunk) => {
            if (chunk === null) return this.stdout.push(null);
            this.stdout.push(Buffer.from(chunk.buffer, chunk.byteOffset, chunk.byteLength));
            pump();
          });
          pump();
        }
        this._exitPromise = done.then(([exitCode, error]) => {
          try {
            if (error != null) {
              const [kind, name, message, code, stack] = error;
              const err = new (workerErrorTypes[kind] ?? Error)(message);
              if (name !== undefined && name !== err.name) {
                Object.defineProperty(err, 'name', { value: name, writable: true, enumerable: true, configurable: true });
              }
              if (code !== undefined) {
                Object.defineProperty(err, 'code', { value: code, writable: true, enumerable: true, configurable: true });
              }
              if (stack !== undefined) {
                Object.defineProperty(err, 'stack', { value: stack, writable: true, configurable: true });
              }
              if (this.listenerCount('error') > 0) this.emit('error', err);
            }
          } finally {
            this.emit('exit', exitCode);
          }
          return exitCode;
        });
      }
      terminate() {
        host('workerThreads', 'terminate', this.threadId);
        return this._exitPromise;
      }
    }
    builtins.worker_threads = {
      Worker, MessageChannel, MessagePort,
      isMainThread: host('workerThreads', 'isMainThread'),
      threadId: host('workerThreads', 'threadId'),
      parentPort: null,
      workerData: undefined,
    };
  }
  const exposeInternals = host('exposeInternals');
  const internalBindings = {
    buffer: { Buffer, ...bufferBinding },
    os: osBinding,
    timers: { getLibuvNow: () => Math.floor(host('uptime') * 1000) },
    process_methods: {
      causeSegfault() {
        host('causeSegfault');
      },
    },
    zlib: {
      Zlib: class Zlib {
        constructor(mode) {
          this._mode = mode;
        }
        init(...args) {
          if (args.length === 5) {
            const eol = builtins.os.EOL;
            process.stderr.write(
              'WARNING: You are likely using a version of node-tar or npm that ' +
              `is incompatible with this version of Node.js.${eol}` +
              'Please use either the version of npm that is bundled with Node.js, or ' +
              'a version of npm (> 5.5.1 or < 5.4.0) or node-tar (> 4.0.1) that is ' +
              `compatible with Node.js 9 and above.${eol}`,
            );
            host('abort');
          }
        }
      },
    },
  };
  const internalModules = {
    'internal/errors': { codes: { ERR_OUT_OF_RANGE } },
    'internal/event_target': web.eventTargetInternals,
    'internal/linkedlist': linkedlist,
    'internal/timers': {
      setUnrefTimeout(callback, delay) { return timers.setTimeout(callback, delay).unref(); },
    },
    'internal/util': {
      sleep: (milliseconds) => Atomics.wait(sleepWord, 0, 0, milliseconds),
    },
    'internal/test/binding': {
      internalBinding(name) {
        if (Object.hasOwn(internalBindings, name)) return internalBindings[name];
        throw new Error('No such module: ' + name);
      },
    },
  };
  const sleepWord = new Int32Array(new SharedArrayBuffer(4));
  installNetwork(host, builtins, invalidArgumentValue);
  const getProxyConfig = installHttp(host, builtins, validateAbortOptions, abortError, web.onAbort);
  const objectURLs = new Map();
  const { URL } = builtins.url;
  const blobType = Object.getOwnPropertyDescriptor(Blob.prototype, 'type').get;
  const resolveObjectURL = (url) => {
    const blob = objectURLs.get(String(url).split('#', 1)[0]);
    if (blob) return new Blob([blob], { type: blobType.call(blob) });
  };
  Object.defineProperties(URL, {
    createObjectURL: { configurable: true, writable: true, enumerable: true, value: function createObjectURL(blob) {
      let type;
      try { type = blobType.call(blob); }
      catch { throw invalidArgumentValue('obj', 'an instance of Blob', blob); }
      const id = 'blob:nodedata:' + web.globals.crypto.randomUUID();
      objectURLs.set(id, new Blob([blob], { type }));
      return id;
    } },
    revokeObjectURL: { configurable: true, writable: true, enumerable: true, value: function revokeObjectURL(url) {
      if (!arguments.length) throw moduleError('ERR_MISSING_ARGS', 'The "url" argument must be specified', TypeError);
      objectURLs.delete(String(url).split('#', 1)[0]);
    } },
  });
  builtins.buffer.resolveObjectURL = resolveObjectURL;
  const { makeServerRequest, takeServerBody, serverResponseHeaders, installWasmStreaming, ...fetchGlobals } =
    makeFetch(host, web, getProxyConfig, resolveObjectURL, isDisturbed);
  Object.assign(globalThis, fetchGlobals);
  installWasmStreaming(globalThis);
  Object.defineProperty(globalThis, 'Oden', {
    value: { serve: makeServe(host, web, makeServerRequest, takeServerBody, serverResponseHeaders) }, writable: true, configurable: true,
  });
  builtins.url.URLPattern = web.globals.URLPattern;
  builtins.url.URLSearchParams = web.globals.URLSearchParams;
  builtins.url.bindSearchParams(web.bindSearchParams);
  delete builtins.url.bindSearchParams;

  const cache = Object.create(null);
  const preparsedCommonJS = new Map();
  const loadedCommonJSSources = new WeakMap();
  let hookedEntryModule;
  const preserveSymlinks = execArgv.includes('--preserve-symlinks') ||
    (host('workerThreads', 'preserveSymlinks') ?? (process.env.NODE_PRESERVE_SYMLINKS === '1'));
  let main;
  let globalPaths;
  const readText = (filename) => host('decode', host('read', filename));

  function parseJSON(filename) {
    try {
      return JSON.parse(readText(filename).replace(/^\uFEFF/, ''));
    } catch (error) {
      error.message = filename + ': ' + error.message;
      throw error;
    }
  }
  function isModule(filename) {
    return host('resolveModule', 'type', filename);
  }
  function isTypeScript(filename) {
    return /\.[cm]?ts$/.test(filename);
  }
  function stripModuleTypes(source, filename) {
    if (filename.split(path.sep).includes('node_modules')) {
      throw moduleError('ERR_UNSUPPORTED_NODE_MODULES_TYPE_STRIPPING',
        'Stripping types is unsupported for files under node_modules, for "' + filename + '"');
    }
    return host('stripTypeScript', source, filename)[0];
  }
  function moduleError(code, message, ErrorType = Error) {
    const error = new ErrorType(message);
    error.code = code;
    return error;
  }
  function nodeModulePaths(dirname) {
    return host('resolveModule', 'paths', String(dirname));
  }
  function isBuiltin(request) {
    if (typeof request !== 'string') return false;
    if (request.startsWith('node:')) return Object.hasOwn(builtins, request.slice(5));
    return request !== 'test' && request !== 'test/reporters' && Object.hasOwn(builtins, request);
  }

  function lookupPaths(request, dirname) {
    if (isBuiltin(request)) return null;
    if (typeof request === 'string' && host('resolveModule', 'relative', request)) return [dirname || '.'];
    return dirname ? [...nodeModulePaths(dirname), ...globalPaths] : globalPaths.slice();
  }
  function validateRequest(request, argument = 'request') {
    if (typeof request === 'string') return;
    const received = request == null ? String(request) :
      typeof request === 'object' ? 'an instance of ' + (request.constructor?.name || 'Object') :
      'type ' + typeof request + ' (' + builtins.util.inspect(request) + ')';
    throw Object.assign(new TypeError(`The "${argument}" argument must be of type string. Received ` + received),
      { code: 'ERR_INVALID_ARG_TYPE' });
  }
  function resolve(request, dirname, conditions) {
    validateRequest(request);
    if (!request) {
      throw Object.assign(new TypeError("The argument 'id' must be a non-empty string. Received ''"),
        { code: 'ERR_INVALID_ARG_VALUE' });
    }
    const prefixed = request.startsWith('node:');
    if (exposeInternals && Object.hasOwn(internalModules, request)) return request;
    if (isBuiltin(request)) return request;
    if (prefixed) {
      const error = new Error('No such built-in module: ' + request);
      error.code = 'ERR_UNKNOWN_BUILTIN_MODULE';
      throw error;
    }

    return resolveFile('require', request, dirname, globalPaths, undefined, conditions);
  }

  function resolveFile(mode, request, from, roots, ErrorType, conditions, explicitPaths = false) {
    const result = host('resolveModule', mode, request, from, roots, conditions, preserveSymlinks, explicitPaths);
    if (Array.isArray(result)) throw moduleError(result[0], result[1], ErrorType);
    return result;
  }

  let preloadRequire;
  const moduleHooks = [];
  const hookConditions = {
    require: Object.freeze(['node', 'require']),
    import: Object.freeze(['node', 'import']),
  };
  function registerHooks(options) {
    if (!options || typeof options !== 'object') throw invalidArgumentValue('hooks', 'of type object', options);
    const { resolve, load } = options;
    for (const [name, hook] of [['resolve', resolve], ['load', load]]) {
      if (hook !== undefined && typeof hook !== 'function') throw invalidArgumentValue(name, 'of type function', hook);
    }
    const registration = { resolve, load };
    moduleHooks.push(registration);
    function deregister() {
      const index = moduleHooks.indexOf(registration);
      if (index !== -1) moduleHooks.splice(index, 1);
    }
    return { deregister, [Symbol.dispose]: deregister };
  }

  function runModuleHooks(method, value, context, fallback) {
    const hooks = moduleHooks.map(hooks => hooks[method]).filter(Boolean);
    function run(index, value) {
      if (index < 0) return fallback(value, context);
      let advanced = false;
      const hook = hooks[index];
      const result = hook(value, context, (next, extra) => {
        advanced = true;
        if (extra != null) Object.assign(context, extra);
        return run(index - 1, next);
      });
      const name = hook.name || '<anonymous>';
      if (!result || typeof result !== 'object') {
        throw moduleError('ERR_INVALID_RETURN_VALUE', `Expected an object from the "${method}" hook ${name}`, TypeError);
      }
      if (!advanced && result.shortCircuit !== true) {
        throw moduleError('ERR_INVALID_RETURN_PROPERTY_VALUE', `"${name}" must call the next hook or set shortCircuit to true`, TypeError);
      }
      if (method === 'resolve' && typeof result.url !== 'string') {
        throw moduleError('ERR_INVALID_RETURN_PROPERTY_VALUE', 'Invalid "url" from the "resolve" hook', TypeError);
      }
      if (method === 'load' && !(result.format === 'builtin' && result.source == null) &&
          typeof result.source !== 'string' &&
          !(result.source instanceof ArrayBuffer) && !ArrayBuffer.isView(result.source)) {
        throw moduleError('ERR_INVALID_RETURN_PROPERTY_VALUE', 'Invalid "source" from the "load" hook', TypeError);
      }
      return result;
    }
    return run(hooks.length - 1, value);
  }

  function moduleURL(name) {
    return path.isAbsolute(name) ? host('url', 1, name, false) : name;
  }
  function moduleFilename(name) {
    if (!name.startsWith('file:')) return name;
    return builtins.url.fileURLToPath(new builtins.url.URL(name));
  }
  function moduleIdentity(url) {
    if (url.startsWith('file:') && !/[?#]/.test(url)) return moduleFilename(url);
    return url;
  }
  function resolveModule(request, referrer, mode, attributes = {}, dir = path.dirname(moduleFilename(referrer)), paths) {
    const result = runModuleHooks('resolve', request, {
      parentURL: moduleURL(referrer), conditions: hookConditions[mode], importAttributes: attributes,
    }, (specifier, context) => {
      const { conditions } = context;
      if (conditions !== undefined && !Array.isArray(conditions)) {
        throw moduleError('ERR_INVALID_ARG_VALUE', 'The "conditions" option must be an array', TypeError);
      }
      if (mode === 'require') {
        const parentDir = context.parentURL === moduleURL(referrer) ? dir : path.dirname(moduleFilename(context.parentURL));
        const id = resolveWithPaths(specifier, parentDir, paths, conditions);
        return { url: path.isAbsolute(id) ? moduleURL(id) : 'node:' + id.replace(/^node:/, '') };
      }
      return { url: moduleURL(resolveImport(specifier, moduleFilename(context.parentURL), undefined, conditions)),
        importAttributes: context.importAttributes };
    });
    return { id: moduleIdentity(result.url), format: result.format, attributes: result.importAttributes ?? attributes };
  }
  function resolveWithPaths(request, dir, paths, conditions) {
    if (!request || paths === undefined || isBuiltin(request) || request.startsWith('node:')) {
      return resolve(request, dir, conditions);
    }
    if (!Array.isArray(paths)) {
      throw moduleError('ERR_INVALID_ARG_VALUE', 'The "options.paths" option must be an array', TypeError);
    }
    for (let i = 0; i < paths.length; i++) validateRequest(paths[i], `options.paths[${i}]`);
    if (path.isAbsolute(request)) return resolve(request, dir, conditions);
    if (host('resolveModule', 'relative', request)) {
      for (const directory of paths) {
        try { return resolveFile('require', request, path.resolve(directory), [], undefined, conditions); }
        catch (error) { if (error.code !== 'MODULE_NOT_FOUND') throw error; }
      }
    } else {
      const roots = [...new Set(paths.flatMap(directory => [...nodeModulePaths(directory), ...globalPaths]))];
      return resolveFile('require', request, dir, roots, undefined, conditions, true);
    }
    throw moduleError('MODULE_NOT_FOUND', `Cannot find module '${request}' from '${dir}'`);
  }
  function moduleSource(name, mode, format, attributes) {
    const result = runModuleHooks('load', moduleURL(name), {
      format, conditions: hookConditions[mode], importAttributes: attributes,
    }, (url, context) => {
      if (url.startsWith('node:')) return { format: 'builtin', source: null };
      if (url.startsWith('data:')) {
        const data = new builtins.url.URL(url).href.slice(5).split('#', 1)[0];
        const comma = data.indexOf(',');
        const header = data.slice(0, comma);
        const mime = header.split(';')[0].toLowerCase();
        const kind = context.format ?? (mime === 'text/javascript' ? 'module' : mime === 'application/json' ? 'json' : undefined);
        if (comma < 0 || !kind) throw moduleError('ERR_UNKNOWN_MODULE_FORMAT', 'Unknown data URL module format: ' + url);
        const content = decodeURIComponent(data.slice(comma + 1));
        return { format: kind, source: /;base64$/i.test(header) ? Buffer.from(content, 'base64').toString() : content };
      }
      const filename = moduleFilename(url);
      if (!path.isAbsolute(filename)) {
        throw moduleError('ERR_UNSUPPORTED_ESM_URL_SCHEME', 'Unsupported module URL: ' + url);
      }
      const kind = context.format ?? (filename.endsWith('.json') ? 'json' :
        filename.endsWith('.node') ? 'addon' : host('resolveModule', 'format', filename));
      let source = kind === 'addon' ? null : readText(filename);
      if (source !== null && isTypeScript(filename) && (kind === undefined || kind === 'module' || kind === 'commonjs')) {
        source = stripModuleTypes(source, filename);
      }
      return { format: kind ?? (host('detectModule', filename, source) ? 'module' : 'commonjs'), source };
    });
    const { source } = result;
    const text = source == null || typeof source === 'string' ? source : new TextDecoder().decode(source);
    const kind = result.format ?? format;
    if (kind === 'commonjs-typescript' || kind === 'module-typescript') {
      return { format: kind === 'commonjs-typescript' ? 'commonjs' : 'module',
        source: stripModuleTypes(text, moduleFilename(name)) };
    }
    return { format: kind ??
      (typeof text === 'string' && host('detectModule', name, text) ? 'module' : 'commonjs'), source: text };
  }
  function validateImport(format, attributes) {
    if (format === 'json' && !Object.hasOwn(attributes, 'type')) {
      throw moduleError('ERR_IMPORT_ATTRIBUTE_MISSING', 'JSON modules require an import attribute of "type: json"', TypeError);
    }
    const keys = Object.keys(attributes);
    for (let i = 0; i < keys.length; i++) {
      const key = keys[i];
      if (key !== 'type' || attributes[key] !== 'json') {
        throw moduleError('ERR_IMPORT_ATTRIBUTE_UNSUPPORTED',
          `Import attribute "${key}" with value "${attributes[key]}" is not supported`, TypeError);
      }
      if (format !== 'json') {
        throw moduleError('ERR_IMPORT_ATTRIBUTE_TYPE_INCOMPATIBLE', 'Module is not of type "json"', TypeError);
      }
    }
    if (!['builtin', 'commonjs', 'module', 'json'].includes(format)) {
      throw moduleError('ERR_UNKNOWN_MODULE_FORMAT', 'Unknown module format: ' + format);
    }
  }

  function makeRequire(dirname, parent, referrer = parent?.filename ?? path.join(dirname, '__require__.cjs')) {
    const require = (request) => {
      validateRequest(request, 'id');
      if (preloadRequire && typeof request === 'string') {
        const overrides = preloadRequire(parent?.filename);
        if (overrides && Object.hasOwn(overrides, request)) return overrides[request];
      }
      if (moduleHooks.length) {
        const { id, format, attributes } = resolveModule(request, referrer, 'require', {}, dirname);
        if (Object.hasOwn(cache, id) && !id.startsWith('node:')) return cachedExports(id, parent);
        return loadSelected(id, parent, preparsedCommonJS.get(id) ?? moduleSource(id, 'require', format, attributes));
      }
      const id = resolve(request, dirname);
      if (exposeInternals && Object.hasOwn(internalModules, id)) return internalModules[id];
      if (!path.isAbsolute(id)) {
        if (id.startsWith('node:')) return builtins[id.slice(5)];
        return Object.hasOwn(cache, id) ? cachedExports(id, parent) : builtins[id];
      }
      if (isTypeScript(id) && !Object.hasOwn(cache, id)) {
        return loadSelected(id, parent, preparsedCommonJS.get(id) ?? moduleSource(id, 'require'));
      }
      return load(id, parent, false);
    };
    require.resolve = (request, options) => {
      validateRequest(request);
      try {
        if (!moduleHooks.length) return resolveWithPaths(request, dirname, options?.paths);
        const { id } = resolveModule(request, referrer, 'require', {}, dirname, options?.paths);
        return request.startsWith('node:') ? id : id.replace(/^node:/, '');
      } catch (error) {
        if (error.code !== 'ERR_UNKNOWN_BUILTIN_MODULE') throw error;
        throw moduleError('MODULE_NOT_FOUND', `Cannot find module '${request}' from '${dirname}'`);
      }
    };
    require.resolve.paths = (request) => {
      validateRequest(request);
      return lookupPaths(request, dirname);
    };
    require.cache = cache;
    Object.defineProperty(require, 'main', { value: main, writable: true, enumerable: true, configurable: true });
    return require;
  }

  function createRequire(filename) {
    const { URL, fileURLToPath } = builtins.url;
    let local = filename;
    try {
      let referrer;
      if (filename instanceof URL || (typeof filename === 'string' && filename.startsWith('file:'))) {
        referrer = new URL(filename).href;
        local = fileURLToPath(referrer);
      }
      if (typeof local === 'string' && path.isAbsolute(local)) {
        const directory = local.endsWith('/') || (path.sep === '\\' && local.endsWith('\\'));
        const dirname = directory ? local : path.dirname(local);
        return makeRequire(dirname, undefined, referrer ?? (directory ? path.join(dirname, '__require__.cjs') : local));
      }
    } catch {}
    throw Object.assign(new TypeError("The argument 'filename' must be a file URL object, file URL " +
      'string, or absolute path string. Received ' + builtins.util.inspect(filename)),
      { code: 'ERR_INVALID_ARG_VALUE' });
  }
  const wrapper = ['(function (exports, require, module, __filename, __dirname) { ', '\n});'];
  const [wrapperHeader, wrapperFooter] = wrapper;
  function wrap(script) {
    return moduleBuiltin.wrapper[0] + script + moduleBuiltin.wrapper[1];
  }

  const base64Digits = 'ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/';
  function decodeMapping(segment) {
    const values = [];
    let value = 0, factor = 1;
    for (const character of segment) {
      const digit = base64Digits.indexOf(character);
      if (digit < 0) return [];
      value += (digit & 31) * factor;
      if (!Number.isSafeInteger(value)) return [];
      if (digit & 32) {
        factor *= 32;
      } else {
        values.push(Math.floor(value / 2) * (value % 2 ? -1 : 1));
        value = 0;
        factor = 1;
      }
    }
    return factor === 1 ? values : [];
  }

  function parseMappings(entries, map, line = 0, column = 0) {
    if (Array.isArray(map.sections)) {
      for (const { offset, map: section } of map.sections) {
        parseMappings(entries, section, line + offset.line, offset.column + (offset.line === 0 ? column : 0));
      }
      return;
    }
    let source = 0, originalLine = 0, originalColumn = 0, name = 0;
    for (const mappings of map.mappings.split(';')) {
      for (const segment of mappings.split(',')) {
        const values = decodeMapping(segment);
        if (values.length !== 1 && values.length !== 4 && values.length !== 5) continue;
        column += values[0];
        if (values.length === 1) {
          entries.push([line, column]);
        } else {
          source += values[1];
          originalLine += values[2];
          originalColumn += values[3];
          if (values.length === 5) name += values[4];
          entries.push([line, column, map.sources[source], originalLine, originalColumn,
            values.length === 5 ? map.names?.[name] : undefined]);
        }
      }
      line++;
      column = 0;
    }
  }

  class SourceMap {
    #payload;
    #lineLengths;
    #entries = [];
    constructor(payload, { lineLengths } = {}) {
      if (payload === null || typeof payload !== 'object' || Array.isArray(payload)) {
        throw sourceMapArgumentError('payload', 'object', payload);
      }
      this.#payload = structuredClone(payload);
      this.#lineLengths = Array.isArray(lineLengths) && lineLengths.length ? lineLengths.slice() : undefined;
      parseMappings(this.#entries, this.#payload);
      this.#entries.sort((a, b) => a[0] - b[0] || a[1] - b[1]);
    }
    get payload() { return structuredClone(this.#payload); }
    get lineLengths() { return this.#lineLengths?.slice(); }
    findEntry(lineOffset, columnOffset) {
      let low = 0, high = this.#entries.length;
      while (low < high) {
        const middle = Math.floor((low + high) / 2);
        const [line, column] = this.#entries[middle];
        if (line < lineOffset || (line === lineOffset && column <= columnOffset)) low = middle + 1;
        else high = middle;
      }
      if (!low) return {};
      const [generatedLine, generatedColumn, originalSource, originalLine, originalColumn, name] = this.#entries[low - 1];
      return { generatedLine, generatedColumn, originalSource, originalLine, originalColumn, name };
    }
    findOrigin(lineNumber, columnNumber) {
      const entry = this.findEntry(lineNumber - 1, columnNumber - 1);
      if (entry.originalSource === undefined) return {};
      return {
        name: entry.name, fileName: entry.originalSource,
        lineNumber: entry.originalLine + lineNumber - entry.generatedLine,
        columnNumber: entry.originalColumn + columnNumber - entry.generatedColumn,
      };
    }
  }

  const sourceMaps = new Map();
  const sourceMapAliases = new Map();
  const generatedSourceMaps = new Map();
  let sourceMapsSupport;
  function sourceMapArgumentError(name, type, value) {
    const error = invalidArgumentValue(name, 'of type ' + type, value);
    return Object.defineProperty(error, 'toString', {
      value() { return `${this.name} [${this.code}]: ${this.message}`; },
      writable: true, configurable: true,
    });
  }
  function setSourceMapsSupport(enabled, options = { __proto__: null }) {
    if (typeof enabled !== 'boolean') throw sourceMapArgumentError('enabled', 'boolean', enabled);
    if (options === null || typeof options !== 'object' || Array.isArray(options)) {
      throw sourceMapArgumentError('options', 'object', options);
    }
    const { nodeModules = false, generatedCode = false } = options;
    for (const [name, value] of [['nodeModules', nodeModules], ['generatedCode', generatedCode]]) {
      if (typeof value !== 'boolean') throw sourceMapArgumentError('options.' + name, 'boolean', value);
    }
    sourceMapsSupport = Object.freeze({ __proto__: null, enabled, nodeModules, generatedCode });
    if (enabled && Error.prepareStackTrace === undefined) Error.prepareStackTrace = prepareMappedStack;
    else if (!enabled && Error.prepareStackTrace === prepareMappedStack) delete Error.prepareStackTrace;
  }
  function getSourceMapsSupport() { return sourceMapsSupport; }
  const inNodeModules = (name) => /(?:^|[/\\])node_modules[/\\]/.test(name);
  function sourceMapKey(name) {
    if (!path.isAbsolute(name) && /^[a-z][a-z\d+.-]*:/i.test(name)) {
      return new builtins.url.URL(name).href;
    }
    return moduleURL(path.resolve(name));
  }

  function cacheCompiledSourceMap(filename, source, compiled, generated = false) {
    if (sourceMapsSupport.enabled && (!generated || sourceMapsSupport.generatedCode)) {
      const directives = host('sourceMapDirectives', compiled);
      if (directives) cacheSourceMap(filename, source, directives[0], directives[1], generated);
    }
  }
  function cacheSourceMap(filename, source, reference, sourceURL, generated = false) {
    if (!sourceMapsSupport.enabled || typeof reference !== 'string' ||
        (!sourceMapsSupport.nodeModules && inNodeModules(filename))) return;
    try {
      const alias = typeof sourceURL === 'string' && sourceURL !== filename ? sourceMapKey(sourceURL) : undefined;
      if (generated && !alias) return;
      const file = generated ? alias : sourceMapKey(filename);
      const url = new builtins.url.URL(reference, file);
      const inline = url.protocol === 'data:';
      let text;
      if (inline) {
        const comma = reference.indexOf(',');
        if (comma < 0 || !/^data:application\/json(?:;|$)/i.test(reference.slice(0, comma))) return;
        text = decodeURIComponent(reference.slice(comma + 1));
        if (/;base64$/i.test(reference.slice(0, comma))) text = Buffer.from(text, 'base64').toString();
      } else {
        if (url.protocol !== 'file:') return;
        text = readText(moduleFilename(url.href));
      }
      const payload = JSON.parse(text.replace(/^\uFEFF/, ''));
      const base = inline ? file : url;
      function resolveSources(map) {
        if (Array.isArray(map.sections)) {
          for (const section of map.sections) resolveSources(section.map);
        } else {
          const root = map.sourceRoot ? new builtins.url.URL(map.sourceRoot.replace(/\/?$/, '/'), base) : base;
          map.sources = map.sources.map((source) => new builtins.url.URL(source, root).href);
          map.sourceRoot = '';
        }
      }
      resolveSources(payload);
      const lineLengths = source.split(/\r\n|[\r\n\u2028\u2029]/).map((line) => line.length);
      const map = new SourceMap(payload, { lineLengths });
      if (generated) {
        generatedSourceMaps.set(file, map);
      } else {
        sourceMaps.set(file, map);
        if (alias) sourceMapAliases.set(alias, map);
      }
    } catch {}
  }
  function findSourceMap(filename) {
    return lookupSourceMap(filename);
  }
  function lookupSourceMap(filename, generatedOnly = false) {
    if (typeof filename !== 'string' || filename.startsWith('node:') ||
        (!sourceMapsSupport.nodeModules && inNodeModules(filename))) return undefined;
    try {
      const key = sourceMapKey(filename);
      if (generatedOnly) return generatedSourceMaps.get(key);
      return sourceMaps.get(key) ?? sourceMapAliases.get(key) ?? generatedSourceMaps.get(key);
    } catch { return undefined; }
  }
  function prepareMappedStack(error, sites) {
    return [String(error), ...sites.map((site) => {
      const raw = String(site);
      const filename = site.getScriptNameOrSourceURL();
      const line = site.getLineNumber(), column = site.getColumnNumber();
      const scriptFile = site.getFileName();
      const evalMap = (scriptFile === '[eval]' || site.isEval()) ? lookupSourceMap(filename, true) : undefined;
      const map = evalMap ?? findSourceMap(scriptFile) ?? findSourceMap(filename);
      const entry = map?.findEntry(line - 1, column - 1);
      if (entry?.originalSource === undefined) return '    at ' + raw;
      const file = entry.originalSource.startsWith('file:') ? moduleFilename(entry.originalSource) : entry.originalSource;
      return '    at ' + raw.replace(`${filename}:${line}:${column}`,
        `${file}:${entry.originalLine + 1}:${entry.originalColumn + 1}`);
    })].join('\n');
  }
  const enableSourceMaps = execArgv.lastIndexOf('--enable-source-maps') > execArgv.lastIndexOf('--no-enable-source-maps');
  setSourceMapsSupport(enableSourceMaps, enableSourceMaps ? { nodeModules: true, generatedCode: true } : undefined);
  Object.defineProperty(process, 'sourceMapsEnabled', {
    get: () => sourceMapsSupport.enabled, enumerable: true, configurable: true,
  });
  process.setSourceMapsEnabled = function setSourceMapsEnabled(enabled) {
    setSourceMapsSupport(enabled, { nodeModules: enabled, generatedCode: enabled });
  };

  let stripTypeScriptWarned = false;
  function stripTypeScriptTypes(code, options = {}) {
    validateRequest(code, 'code');
    if (options === null || typeof options !== 'object' || Array.isArray(options)) {
      throw moduleError('ERR_INVALID_ARG_TYPE', 'The "options" argument must be of type object', TypeError);
    }
    const { mode = 'strip', sourceMap = false, sourceUrl } = options;
    if (mode !== 'strip' && mode !== 'transform') {
      throw moduleError('ERR_INVALID_ARG_VALUE', 'The "options.mode" property must be "strip" or "transform"', TypeError);
    }
    if (typeof sourceMap !== 'boolean') {
      throw moduleError('ERR_INVALID_ARG_TYPE', 'The "options.sourceMap" property must be of type boolean', TypeError);
    }
    if (sourceUrl !== undefined) validateRequest(sourceUrl, 'options.sourceUrl');
    if (sourceMap && mode === 'strip') {
      throw moduleError('ERR_INVALID_ARG_VALUE', 'The "options.sourceMap" property requires transform mode', TypeError);
    }
    if (!stripTypeScriptWarned) {
      stripTypeScriptWarned = true;
      process.emitWarning('stripTypeScriptTypes is an experimental feature and might change at any time', 'ExperimentalWarning');
    }
    const [result, map] = host('stripTypeScript', code, sourceUrl, mode === 'transform', sourceMap);
    if (map !== undefined) {
      const { version, names, mappings } = JSON.parse(map);
      const sourceMap = { version, sources: [sourceUrl ?? ''], names, mappings };
      return result + '\n\n//# sourceMappingURL=data:application/json;base64,' +
        Buffer.from(JSON.stringify(sourceMap)).toString('base64');
    }
    return sourceUrl ? result + '\n\n//# sourceURL=' + sourceUrl : result;
  }
  const moduleBuiltin = {
    createRequire, isBuiltin, registerHooks, stripTypeScriptTypes, wrap, wrapper,
    SourceMap, findSourceMap, getSourceMapsSupport, setSourceMapsSupport,
    runMain(filename = argv[1]) { return load(filename, null); },
    _nodeModulePaths: nodeModulePaths,
    _resolveLookupPaths: (request, parent) => lookupPaths(request, parent?.path),
    _stat(filename) {
      const kind = host('kind', filename);
      return kind === 0 ? -2 : kind - 1;
    },
    _initPaths() {
      const home = builtins.os.homedir();
      const prefix = process.platform === 'win32' ? path.dirname(process.execPath) : path.dirname(path.dirname(process.execPath));
      const nodePath = (process.env.NODE_PATH || '').split(path.delimiter).filter(Boolean);
      globalPaths = [...nodePath, ...(home ? [path.join(home, '.node_modules'), path.join(home, '.node_libraries')] : []),
        path.join(prefix, 'lib', 'node')];
      moduleBuiltin.globalPaths = globalPaths.slice();
    },
  };
  process.loadEnvFile = (path = '.env') => {
    const values = host('parseEnv', builtins.fs.readFileSync(path, 'utf8'));
    for (const [name, value] of Object.entries(values)) {
      if (!Object.hasOwn(process.env, name)) process.env[name] = value;
    }
  };
  builtins.module = moduleBuiltin;
  moduleBuiltin.Module = moduleBuiltin;
  moduleBuiltin.builtinModules = Object.keys(builtins).filter((name) => isBuiltin(name)).sort();
  moduleBuiltin._initPaths();

  function loadSelected(id, parent, descriptor) {
    switch (descriptor.format) {
      case 'builtin': return builtins[resolve(id, process.cwd()).slice(5)];
      case 'module': return host('requireModule', id, descriptor);
      case 'json':
      case 'commonjs':
      case 'addon': return load(id, parent, false, descriptor);
      default: throw moduleError('ERR_UNKNOWN_MODULE_FORMAT', 'Unknown module format: ' + descriptor.format);
    }
  }

  const circularExportsPrototype = new Proxy({}, {
    get(target, property) {
      if (property in target) return Reflect.get(target, property);
      if (property !== '__esModule') {
        process.emitWarning(`Accessing non-existent property '${String(property)}' of module exports inside circular dependency`);
      }
    },
  });
  const { isProxy } = builtins.util.types;
  const circularExports = new WeakMap();
  function cachedExports(id, parent) {
    const module = cache[id];
    if (parent && !parent.children.includes(module)) parent.children.push(module);
    const exports = module.exports;
    if (module.loaded === false && exports && typeof exports === 'object' && !isProxy(exports) &&
        Object.getPrototypeOf(exports) === Object.prototype && Object.isExtensible(exports) &&
        !exports.__esModule) {
      Object.setPrototypeOf(exports, circularExportsPrototype);
      circularExports.set(module, exports);
    }
    return exports;
  }

  function load(id, parent, isMain = !parent, descriptor) {
    if (Object.hasOwn(cache, id)) return cachedExports(id, parent);
    descriptor ??= preparsedCommonJS.get(id);
    if (descriptor?.format === 'commonjs') preparsedCommonJS.delete(id);
    const filename = moduleFilename(id);
    const dirname = path.dirname(filename);
    const module = {
      id: isMain ? '.' : filename, path: dirname, filename, exports: {}, loaded: false, parent, children: [],
    };
    if (isMain) main = module;
    if (parent) parent.children.push(module);
    cache[id] = module;
    const require = makeRequire(dirname, module, id);
    module.require = require;
    try {
      if (descriptor?.format === 'addon' || (!descriptor && filename.endsWith('.node'))) {
        process.dlopen(module, filename);
      } else if (descriptor?.format === 'json' || (!descriptor && filename.endsWith('.json'))) {
        module.exports = descriptor ? JSON.parse(descriptor.source.replace(/^\uFEFF/, '')) : parseJSON(filename);
      } else {
        if (!descriptor && isModule(filename)) {
          throw moduleError('ERR_REQUIRE_ESM', 'Unsupported module type: ' + filename +
            '. Use dynamic import() which is available in all CommonJS modules.');
        }
        let source = descriptor ? descriptor.source : readText(filename);
        if (!descriptor && isTypeScript(filename)) source = stripModuleTypes(source, filename);
        loadedCommonJSSources.set(module, source);
        const body = source.replace(/^\uFEFF/, '').replace(/^#![^\r\n]*/, '');
        const compiled = moduleBuiltin.wrap === wrap && moduleBuiltin.wrapper === wrapper &&
          wrapper[0] === wrapperHeader && wrapper[1] === wrapperFooter
          ? host('compile', id, body)
          : host('compile', id, 'return ' + moduleBuiltin.wrap(body).trimStart())();
        cacheCompiledSourceMap(id, source, compiled);
        compiled.call(module.exports, module.exports, require, module, filename, dirname);
      }
      module.loaded = true;
      return module.exports;
    } catch (error) {
      delete cache[id];
      if (parent) parent.children.splice(parent.children.indexOf(module), 1);
      throw error;
    } finally {
      const exports = circularExports.get(module);
      if (exports && Object.isExtensible(exports) && Object.getPrototypeOf(exports) === circularExportsPrototype) {
        Object.setPrototypeOf(exports, Object.prototype);
      }
      circularExports.delete(module);
    }
  }

  let parseCommonJS;
  function commonJSExports(id, source) {
    if (!parseCommonJS) {
      const lexer = { exports: {} };
      host('compile', 'oden3:cjs-module-lexer', host('cjsLexerSource'))(lexer.exports, undefined, lexer);
      parseCommonJS = lexer.exports.parse;
    }
    const names = new Set(['module.exports']);
    const seen = new Set([id]);
    function collect(id, source) {
      let parsed;
      try { parsed = parseCommonJS(source); } catch { return; }
      for (const name of parsed.exports) if (name !== 'default') names.add(name);
      for (const request of parsed.reexports) {
        let target;
        try { target = resolveModule(request, id, 'require'); } catch { continue; }
        if (seen.has(target.id) || target.id.startsWith('node:')) continue;
        seen.add(target.id);
        const loadedSource = loadedCommonJSSources.get(cache[target.id]);
        if (loadedSource !== undefined) {
          collect(target.id, loadedSource);
          continue;
        }
        const descriptor = preparsedCommonJS.get(target.id) ??
          moduleSource(target.id, 'require', target.format, target.attributes);
        if (descriptor.format === 'commonjs') {
          preparsedCommonJS.set(target.id, descriptor);
          collect(target.id, descriptor.source);
        }
      }
    }
    collect(id, source);
    return Array.from(names);
  }

  function resolveImport(request, referrer, ErrorType, conditions) {
    if (isBuiltin(request)) return request.startsWith('node:') ? request : 'node:' + request;
    if (request.startsWith('node:')) return resolve(request, path.dirname(referrer));
    if (request.startsWith('data:')) return new builtins.url.URL(request).href;
    if (/^file:/i.test(request)) {
      const url = new builtins.url.URL(request);
      const filename = moduleFilename(url.href);
      const resolved = resolveFile('import', filename, referrer, undefined, ErrorType);
      const suffix = url.href.match(/[?#].*$/)?.[0];
      return suffix ? moduleURL(resolved) + suffix : resolved;
    }
    if (request.startsWith('./') || request.startsWith('../') ||
        (request.startsWith('/') && path.isAbsolute(referrer))) {
      // Preserve legacy literal filenames before interpreting URL delimiters.
      if (/[?#]/.test(request)) {
        try { return resolveFile('import', request, referrer, undefined, ErrorType); }
        catch (error) { if (error.code !== 'ERR_MODULE_NOT_FOUND') throw error; }
      }
      const url = new builtins.url.URL(request, moduleURL(referrer));
      const filename = moduleFilename(url.href);
      let resolved;
      try { resolved = resolveFile('import', filename, referrer, undefined, ErrorType); }
      catch (error) {
        if (error.code === 'ERR_MODULE_NOT_FOUND') {
          throw moduleError(error.code, `Cannot import module '${request}' from '${referrer}'`, ErrorType);
        }
        throw error;
      }
      const suffix = url.href.match(/[?#].*$/)?.[0];
      return suffix ? moduleURL(resolved) + suffix : resolved;
    }
    return resolveFile('import', request, referrer, undefined, ErrorType, conditions);
  }

  const reporting = new Set();
  function fireGlobal(event) {
    if (reporting.has(event.type)) return false;
    reporting.add(event.type);
    try { return !web.dispatchTrustedEvent(globalThis, event); } finally { reporting.delete(event.type); }
  }
  function errorEvent(error) {
    let name = 'exception', filename = '', lineno = 0, colno = 0;
    try {
      name = error instanceof Error ? error.name + ': ' + error.message : String(error);
      [, filename = '', lineno = 0, colno = 0] = (error instanceof Error && /\(?([^\s()]+):(\d+):(\d+)\)?$/m.exec(error.stack ?? '')) || [];
    } catch {}
    return new ErrorEvent('error', { cancelable: true, message: 'Uncaught ' + name, filename, lineno, colno, error });
  }
  function reportException(error) {
    try { dispatchUncaught(error); } catch (fatal) {
      microtaskError ??= fatal;
      microtaskFailed = true;
    }
  }
  process._fatalException = function fatalException(error, fromPromise = false) {
    if (fireGlobal(errorEvent(error))) return true;
    const origin = fromPromise ? 'unhandledRejection' : 'uncaughtException';
    process.emit('uncaughtExceptionMonitor', error, origin);
    if (!captureCallback) return process.emit('uncaughtException', error, origin);
    captureCallback(error);
    return true;
  };
  function dispatchUncaught(error, fromPromise = false) {
    if (!host('workerThreads', 'isMainThread')) {
      if (!process._fatalException(error)) throw error;
      return;
    }
    if (!captureCallback && host('abortOnUncaught')) {
      if (!fireGlobal(errorEvent(error))) throw error;
      return;
    }
    if (typeof process._fatalException !== 'function') {
      host('stderr', (error?.stack ?? String(error)) + '\n');
      process.reallyExit(6);
    }
    let handled;
    try {
      handled = process._fatalException(error, fromPromise);
    } catch (fatal) {
      host('stderr', (fatal?.stack ?? String(fatal)) + '\n');
      process.reallyExit(7);
    }
    if (!handled) {
      if (process.report.reportOnUncaughtException) automaticReport(error instanceof Error ? error : undefined,
        'Exception', 'Exception');
      throw error;
    }
  }

  function invoke(callback, receiver, args) {
    try {
      return Reflect.apply(callback, receiver, args);
    } catch (error) {
      dispatchUncaught(error);
    }
  }

  return function step(operation, name, referrer, context) {
    if (operation === 'entryRejection') return dispatchUncaught(name, true);
    if (operation === 'rejection') {
      return asyncHooks.runRejection(referrer, context, () =>
        fireGlobal(new PromiseRejectionEvent('unhandledrejection', { cancelable: true, promise: referrer, reason: name })) ||
        process.listenerCount('unhandledRejection') > 0 && process.emit('unhandledRejection', name, referrer));
    }
    if (operation === 'rejectionHandled') {
      fireGlobal(new PromiseRejectionEvent('rejectionhandled', { promise: referrer, reason: name }));
      return invoke(process.emit, process, ['rejectionHandled', referrer]);
    }
    switch (operation) {
      case 'preload': {
        const setup = load(resolve(name, process.cwd()), undefined, false);
        if (typeof setup === 'function') preloadRequire = setup;
        return;
      }
      case 'requirePreloads': {
        const require = makeRequire(process.cwd(), null);
        for (let i = 0; i < execArgv.length; i++) {
          const arg = execArgv[i];
          if (['-e', '--eval', '-pe', '--input-type', '--max-old-space-size', '--max-semi-space-size'].includes(arg)) i++;
          else if (arg === '-r' || arg === '--require') require(execArgv[++i]);
          else if (arg.startsWith('--require=')) require(arg.slice('--require='.length));
        }
        return;
      }
      case 'resolveEntry': {
        const result = host('resolveModule', 'require', argv[1], process.cwd());
        if (Array.isArray(result)) throw moduleError(result[0], result[1] + ' [' + result[0] + ']');
        argv[1] = result;
        return result;
      }
      case 'entry': return invoke(moduleBuiltin.runMain, moduleBuiltin, [argv[1]]);
      case 'eval': {
        const dirname = process.cwd();
        const filename = '[eval]';
        const mod = { id: '[eval]', path: dirname, filename, exports: {}, loaded: false, parent: null, children: [] };
        const req = makeRequire(dirname, mod);
        mod.require = req;
        for (const id of Object.keys(builtins)) {
          if (/^[a-zA-Z_$][\w$]*$/.test(id) && !(id in globalThis)) {
            const builtin = Object.getOwnPropertyDescriptor(builtins, id);
            if (builtin.get) {
              Object.defineProperty(globalThis, id, {
                configurable: true, get: builtin.get,
                set(value) { Object.defineProperty(globalThis, id, { configurable: true, writable: true, value }); },
              });
            } else {
              Object.defineProperty(globalThis, id, { configurable: true, writable: true, value: builtin.value });
            }
          }
        }
        let print = false;
        for (let i = 0; i < execArgv.length; ++i) {
          const flag = execArgv[i];
          if (flag === '--input-type') { ++i; continue; }
          if (flag.startsWith('--eval=')) print = false;
          if (['-e', '--eval', '-pe'].includes(flag)) {
            print = flag === '-pe';
            ++i;
          }
        }
        const compiled = host('compile', filename, print ? 'return eval(' + JSON.stringify(name) + ');' : name);
        cacheCompiledSourceMap(filename, name, print ? name : compiled, true);
        const result = invoke(compiled, mod.exports, [mod.exports, req, mod, filename, dirname]);
        if (print) builtins.console.log(result);
        return result;
      }
      case 'testCLI': return testBuiltin.commandLine(argv.slice(1));
      case 'isModule': {
        if (!isTypeScript(name)) return isModule(name);
        const format = host('resolveModule', 'format', name);
        if (moduleHooks.length) {
          const descriptor = moduleSource(name, format === 'module' ? 'import' : 'require', format, {});
          if (descriptor.format === 'module') {
            if (format !== undefined) hookedEntryModule = { name, descriptor };
            return true;
          }
          preparsedCommonJS.set(name, descriptor);
          return false;
        }
        if (format !== undefined) return format === 'module';
        const source = stripModuleTypes(readText(name), name);
        if (host('detectModule', name, source)) return true;
        preparsedCommonJS.set(name, { format: 'commonjs', source });
        return false;
      }
      case 'resolveImport': return resolveModule(name, referrer.referrer, 'import', referrer.attributes);
      case 'loadImport': {
        let descriptor;
        if (hookedEntryModule?.name === name) {
          descriptor = hookedEntryModule.descriptor;
          hookedEntryModule = undefined;
        } else {
          descriptor = moduleSource(name, 'import', referrer.format, referrer.attributes);
        }
        validateImport(descriptor.format, referrer.attributes);
        return descriptor;
      }
      case 'cacheModuleSourceMap': return cacheSourceMap(name, referrer[0], referrer[1], referrer[2]);
      case 'validateImport': return validateImport(referrer.format, referrer.attributes);
      case 'requireModuleError': throw moduleError(name, 'Cannot synchronously require ES module ' + referrer);
      case 'resolveImportMeta': return resolveImport(name, referrer, TypeError);
      case 'builtinExports': return Object.keys(builtins[name]);
      case 'commonJSExports': return commonJSExports(name, referrer.source);
      case 'commonJSExport': {
        const value = referrer;
        if (name === 'module.exports') return value;
        try { return value != null && Object.hasOwn(value, name) ? value[name] : undefined; }
        catch { return undefined; }
      }
      case 'importBuiltin': return builtins[name];
      case 'importSynthetic':
        if (referrer.format === 'json' && !path.isAbsolute(name)) {
          return JSON.parse(referrer.source.replace(/^\uFEFF/, ''));
        }
        return load(name, undefined, false, referrer);
    }
    if (microtaskFailed) throw microtaskError;
    if (operation === 'destroyAsyncResources') return asyncHooks.flushDestroy();
    if (operation === 'beforeExit') {
      testBuiltin.beforeExit();
      invoke(process.emit, process, ['beforeExit', process.exitCode ?? 0]);
      return;
    }
    if (operation === 'exit') {
      testBuiltin.check();
      return finishExit();
    }
    if (operation === 'fatalExit') {
      process.exitCode = 1;
      return finishExit();
    }
    if (operation === 'ticks') {
      for (let i = 0; i < ticks.length; ++i) {
        const { resource, callback, args } = ticks[i];
        try {
          asyncHooks.run(resource, invoke, undefined, [callback, undefined, args]);
        } finally {
          asyncHooks.destroy(resource);
        }
      }
      ticks.length = 0;
      return;
    }
    if (operation !== 'timers') return ticks.length > 0;

    while (immediateIndex < immediateBatch.length) {
      const immediate = immediateBatch[immediateIndex++];
      if (immediate._destroyed) continue;
      removeImmediate(immediate);
      try {
        asyncHooks.run(timerResources.get(immediate), invoke, undefined,
          [immediate.callback, immediate, immediate.args]);
      } finally {
        destroyTimer(immediate);
      }
      return 0;
    }
    immediateBatch = [];
    immediateIndex = 0;
    const hasWork = name || Array.from(pending.values()).some(({ timer }) => timer[refed]) ||
      Array.from(immediates.values()).some((immediate) => immediate[refed]);
    if (!hasWork) return -1;
    const firstId = host('timer', 2);
    if (firstId > 0) {
      const first = pending.get(firstId);
      const { timer } = first;
      try {
        if (timer._onTimeout) {
          asyncHooks.run(timerResources.get(timer), invoke, undefined,
            [timer._onTimeout, timer, timer.args ?? []]);
        }
      } finally {
        if (pending.get(firstId) === first) {
          removeTimeout(firstId);
          if (timer._repeat && timer._idleTimeout >= 0 && timer._onTimeout) {
            timer._idleTimeout = timer._repeat;
            queueTimeout(timer, firstId, timer._repeat);
          } else {
            timer._destroyed = true;
            destroyTimer(timer);
          }
        }
      }
      return 0;
    }
    if (immediates.size) {
      immediateBatch = Array.from(immediates.values());
      return 0;
    }
    return firstId < 0 ? -firstId : -1;
  };
})
