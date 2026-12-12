(function (host, argv, makeBuiltins, makeTestBuiltin, makeChildProcess, makeWeb, installStreams, makeFetch, installNodeStreams, installCompressionCrypto, makeAsyncHooks, execArgv, makeServe) {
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
    if (pending.delete(id)) host('timer', 1, id);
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
    removeTimeout(timer.id);
    timer._onTimeout = null;
    timer._idleTimeout = -1;
    timer._destroyed = true;
    destroyTimer(timer);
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
  const nextTick = (callback, ...args) => {
    validateCallback(callback);
    ticks.push({ resource: asyncHooks.init('TickObject', {}), callback, args });
  };

  const { builtins, path, process, Buffer, finishExit, invalidArgumentValue,
    validateAbortOptions, abortError, setWebEvents, installFileStreams } =
    makeBuiltins(host, argv, timers, nextTick, execArgv);
  const asyncHooks = makeAsyncHooks(host, process, invalidArgumentValue);
  builtins.async_hooks = asyncHooks.builtin;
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
  const testBuiltin = makeTestBuiltin(process, timers);
  builtins.test = testBuiltin.test;
  Object.assign(globalThis, timers, { process, Buffer, console: builtins.console, queueMicrotask, global: globalThis });
  globalThis.URL = builtins.url.URL;
  const web = makeWeb(host, timers, Buffer);
  Object.assign(globalThis, web.globals);
  const { TextEncoder, TextDecoder, Blob, File } = web.globals;
  Object.assign(builtins.util, { TextEncoder, TextDecoder });
  Object.assign(builtins.buffer, { Blob, File, atob: web.globals.atob, btoa: web.globals.btoa });
  setWebEvents(web);
  function timerOptions(options) {
    const signal = validateAbortOptions(options);
    if (options.ref !== undefined && typeof options.ref !== 'boolean') {
      throw invalidArgumentValue('options.ref', 'of type boolean', options.ref);
    }
    if (signal?.aborted) throw abortError(signal);
    return signal;
  }
  async function waitTimer(start, stop, value, options) {
    const signal = timerOptions(options);
    return new Promise((resolve, reject) => {
      let remove;
      const handle = start(() => { remove?.(); resolve(value); });
      if (options.ref === false) handle.unref();
      if (signal) remove = web.onAbort(signal, () => { stop(handle); reject(abortError(signal)); });
    });
  }
  const timerPromises = {
    setTimeout(delay, value, options = {}) {
      return waitTimer(callback => timers.setTimeout(callback, delay), timers.clearTimeout, value, options);
    },
    setImmediate(value, options = {}) {
      return waitTimer(timers.setImmediate, timers.clearImmediate, value, options);
    },
    async *setInterval(delay, value, options = {}) {
      const signal = timerOptions(options);
      const emitter = new builtins.events();
      const events = builtins.events.on(emitter, 'tick', { signal });
      const handle = timers.setInterval(() => emitter.emit('tick'), delay);
      if (options.ref === false) handle.unref();
      const remove = signal && web.onAbort(signal, () => timers.clearInterval(handle));
      try { for await (const _ of events) yield value; }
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

  installStreams();
  installNodeStreams(builtins, web.kResistStopPropagation);
  installCompressionCrypto(host, builtins, web.globals.crypto, invalidArgumentValue);
  installFileStreams(builtins.stream);
  builtins.child_process = makeChildProcess(host, process, timers, builtins.events, Buffer, builtins.stream);
  const { makeServerRequest, ...fetchGlobals } = makeFetch(host, web);
  Object.assign(globalThis, fetchGlobals);
  Object.defineProperty(globalThis, 'Oden', {
    value: { serve: makeServe(host, web, makeServerRequest) }, writable: true, configurable: true,
  });
  builtins.url.URLSearchParams = URLSearchParams;
  builtins.url.bindSearchParams(web.bindSearchParams);
  delete builtins.url.bindSearchParams;

  const cache = Object.create(null);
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
  function moduleError(code, message, ErrorType = Error) {
    const error = new ErrorType(message);
    error.code = code;
    return error;
  }
  function nodeModulePaths(dirname) {
    return host('resolveModule', 'paths', String(dirname));
  }
  function isBuiltin(request) {
    return typeof request === 'string' &&
      request !== 'test' &&
      Object.hasOwn(builtins, request.startsWith('node:') ? request.slice(5) : request);
  }

  function lookupPaths(request, dirname) {
    if (isBuiltin(request)) return null;
    if (typeof request === 'string' && host('resolveModule', 'relative', request)) return [dirname || '.'];
    return dirname ? [...nodeModulePaths(dirname), ...globalPaths] : globalPaths.slice();
  }
  function validateRequest(request) {
    if (typeof request === 'string') return;
    const received = request == null ? String(request) :
      typeof request === 'object' ? 'an instance of ' + (request.constructor?.name || 'Object') :
      'type ' + typeof request + ' (' + builtins.util.inspect(request) + ')';
    throw Object.assign(new TypeError('The "request" argument must be of type string. Received ' + received),
      { code: 'ERR_INVALID_ARG_TYPE' });
  }
  function resolve(request, dirname) {
    validateRequest(request);
    if (!request) {
      throw Object.assign(new TypeError("The argument 'id' must be a non-empty string. Received ''"),
        { code: 'ERR_INVALID_ARG_VALUE' });
    }
    const prefixed = request.startsWith('node:');
    if (isBuiltin(request)) return request;
    if (prefixed) {
      const error = new Error('No such built-in module: ' + request);
      error.code = 'ERR_UNKNOWN_BUILTIN_MODULE';
      throw error;
    }

    return resolveFile('require', request, dirname, globalPaths);
  }

  function resolveFile(mode, request, from, roots, ErrorType) {
    const result = host('resolveModule', mode, request, from, roots);
    if (Array.isArray(result)) throw moduleError(result[0], result[1], ErrorType);
    return result;
  }

  let preloadRequire;
  function makeRequire(dirname, parent) {
    const require = (request) => {
      if (preloadRequire && typeof request === 'string') {
        const overrides = preloadRequire(parent?.filename);
        if (overrides && Object.hasOwn(overrides, request)) return overrides[request];
      }
      const id = resolve(request, dirname);
      if (!path.isAbsolute(id)) return builtins[id.startsWith('node:') ? id.slice(5) : id];
      return load(id, parent, false);
    };
    require.resolve = (request) => resolve(request, dirname);
    require.resolve.paths = (request) => {
      validateRequest(request);
      return lookupPaths(request, dirname);
    };
    require.cache = cache;
    require.main = main;
    return require;
  }

  function createRequire(filename) {
    const { URL, fileURLToPath } = builtins.url;
    let local = filename;
    try {
      if (filename instanceof URL || (typeof filename === 'string' && filename.startsWith('file:'))) {
        local = fileURLToPath(filename);
      }
      if (typeof local === 'string' && path.isAbsolute(local)) {
        const directory = local.endsWith('/') || (path.sep === '\\' && local.endsWith('\\'));
        return makeRequire(directory ? local : path.dirname(local));
      }
    } catch {}
    throw Object.assign(new TypeError("The argument 'filename' must be a file URL object, file URL " +
      'string, or absolute path string. Received ' + builtins.util.inspect(filename)),
      { code: 'ERR_INVALID_ARG_VALUE' });
  }
  const moduleBuiltin = {
    createRequire, isBuiltin,
    _nodeModulePaths: nodeModulePaths,
    _resolveLookupPaths: (request, parent) => lookupPaths(request, parent?.path),
    _stat(filename) {
      const kind = host('kind', filename);
      return kind === 0 ? -2 : kind - 1;
    },
    _initPaths() {
      globalPaths = (process.env.NODE_PATH || '').split(process.platform === 'win32' ? ';' : ':').filter(Boolean);
      moduleBuiltin.globalPaths = globalPaths.slice();
    },
  };
  builtins.module = moduleBuiltin;
  moduleBuiltin.builtinModules = Object.keys(builtins).filter((name) => isBuiltin(name)).sort();
  moduleBuiltin._initPaths();

  function load(filename, parent, isMain = !parent) {
    if (Object.hasOwn(cache, filename)) return cache[filename].exports;
    const dirname = path.dirname(filename);
    const module = {
      id: isMain ? '.' : filename, path: dirname, filename, exports: {}, loaded: false, parent, children: [],
    };
    if (isMain) main = module;
    if (parent) parent.children.push(module);
    cache[filename] = module;
    const require = makeRequire(dirname, module);
    module.require = require;
    try {
      if (filename.endsWith('.json')) {
        module.exports = parseJSON(filename);
      } else {
        if (isModule(filename)) throw moduleError('ERR_REQUIRE_ESM', 'Unsupported module type: ' + filename);
        if (filename.endsWith('.node')) throw new Error('Unsupported module type: ' + filename);
        const source = readText(filename).replace(/^\uFEFF/, '').replace(/^#![^\r\n]*/, '');
        const compiled = host('compile', filename, source);
        compiled.call(module.exports, module.exports, require, module, filename, dirname);
      }
      module.loaded = true;
      return module.exports;
    } catch (error) {
      delete cache[filename];
      if (parent) parent.children.splice(parent.children.indexOf(module), 1);
      throw error;
    }
  }

  function resolveImport(request, referrer, ErrorType) {
    if (isBuiltin(request)) return request.startsWith('node:') ? request : 'node:' + request;
    if (request.startsWith('node:')) return resolve(request, path.dirname(referrer));
    if (/^file:/i.test(request)) {
      const url = new builtins.url.URL(request);
      if (/[?#]/.test(url.href)) throw new TypeError('File imports with a query or fragment are not supported');
      request = builtins.url.fileURLToPath(url);
    }
    return resolveFile('import', request, referrer, undefined, ErrorType);
  }

  function dispatchUncaught(error) {
    const origin = 'uncaughtException';
    process.emit('uncaughtExceptionMonitor', error, origin);
    if (captureCallback) captureCallback(error);
    else if (!process.emit('uncaughtException', error, origin)) throw error;
  }

  function invoke(callback, receiver, args) {
    try {
      return Reflect.apply(callback, receiver, args);
    } catch (error) {
      dispatchUncaught(error);
    }
  }

  return function step(operation, name, referrer, context) {
    if (operation === 'rejection') {
      return asyncHooks.runRejection(referrer, context, () =>
        process.listenerCount('unhandledRejection') > 0 && process.emit('unhandledRejection', name, referrer));
    }
    switch (operation) {
      case 'preload': {
        const setup = load(resolve(name, process.cwd()), undefined, false);
        if (typeof setup === 'function') preloadRequire = setup;
        return;
      }
      case 'entry': return invoke(load, undefined, [argv[1], null]);
      case 'isModule': return isModule(name);
      case 'resolveImport': return resolveImport(name, referrer);
      case 'resolveImportMeta': return resolveImport(name, referrer, TypeError);
      case 'builtinExports': return Object.keys(builtins[name]);
      case 'importBuiltin': return builtins[name];
      case 'importCommonJS': return load(name, undefined, false);
    }
    if (microtaskFailed) throw microtaskError;
    if (operation === 'destroyAsyncResources') return asyncHooks.flushDestroy();
    if (operation === 'beforeExit') { invoke(process.emit, process, ['beforeExit', process.exitCode ?? 0]); return; }
    if (operation === 'exit') {
      testBuiltin.check();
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
