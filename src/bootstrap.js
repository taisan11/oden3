(function (host, argv, makeBuiltins, makeTestBuiltin, makeChildProcess, makeWeb, installStreams, makeFetch, installNodeStreams, installCompressionCrypto, makeAsyncHooks, execArgv, makeServe, installNetwork) {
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
  const testBuiltin = makeTestBuiltin(process, timers, builtins, invalidArgumentValue);
  builtins.test = testBuiltin.test;
  builtins['test/reporters'] = testBuiltin.reporters;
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
        ctxId = host('vm', 'createContext');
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
          const ctxId = host('vm', 'createContext');
          try {
            return host('vm', 'runInContext', this._id, ctxId, ctx, opts.timeout);
          } finally {
            host('vm', 'destroyContext', ctxId);
          }
        }
        const ctxId = ensureContext(contextObject);
        return host('vm', 'runInContext', this._id, ctxId, contextObject, opts.timeout);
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
      runInNewContext(code, contextObject, options) {
        return new Script(code, options).runInNewContext(contextObject, options);
      },
      runInContext(code, contextifiedObject, options) {
        return new Script(code, options).runInContext(contextifiedObject, options);
      },
    };
  }
  {
    const EventEmitter = builtins.events;
    class Worker extends EventEmitter {
      constructor(filename, options = {}) {
        super();
        const isEval = Boolean(options && options.eval);
        const [threadId, done] = host('workerThreads', 'start', String(filename), isEval);
        this.threadId = threadId;
        this._exitPromise = done.then(([exitCode, errorMessage]) => {
          if (errorMessage != null) {
            const err = new Error(errorMessage);
            if (this.listenerCount('error') > 0) this.emit('error', err);
          }
          this.emit('exit', exitCode);
          return exitCode;
        });
      }
      terminate() {
        host('workerThreads', 'terminate', this.threadId);
        return this._exitPromise;
      }
    }
    builtins.worker_threads = {
      Worker,
      isMainThread: host('workerThreads', 'isMainThread'),
      threadId: host('workerThreads', 'threadId'),
      parentPort: null,
      workerData: undefined,
    };
  }
  {
    const EventEmitter = builtins.events;
    const { Readable, Writable } = builtins.stream;
    const STATUS_CODES = {
      200: 'OK', 201: 'Created', 204: 'No Content', 301: 'Moved Permanently',
      302: 'Found', 304: 'Not Modified', 400: 'Bad Request', 401: 'Unauthorized',
      403: 'Forbidden', 404: 'Not Found', 405: 'Method Not Allowed',
      500: 'Internal Server Error', 502: 'Bad Gateway', 503: 'Service Unavailable',
    };
    function parseHeaders(lines) {
      const headers = {};
      const rawHeaders = [];
      for (const line of lines) {
        const idx = line.indexOf(':');
        if (idx <= 0) continue;
        const name = line.slice(0, idx).trim();
        const value = line.slice(idx + 1).trim();
        rawHeaders.push(name, value);
        const key = name.toLowerCase();
        headers[key] = headers[key] === undefined ? value : headers[key] + ', ' + value;
      }
      return { headers, rawHeaders };
    }
    class IncomingMessage extends Readable {
      constructor(rawBytes, isResponse) {
        super({ read() {} });
        const buf = Buffer.from(rawBytes);
        const sep = buf.indexOf('\r\n\r\n');
        const headText = (sep >= 0 ? buf.subarray(0, sep) : buf).toString('latin1');
        const body = sep >= 0 ? buf.subarray(sep + 4) : Buffer.alloc(0);
        const lines = headText.split('\r\n');
        const first = lines[0] || '';
        const { headers, rawHeaders } = parseHeaders(lines.slice(1));
        this.headers = headers;
        this.rawHeaders = rawHeaders;
        this.httpVersion = '1.1';
        if (isResponse) {
          const match = /^HTTP\/(\S+)\s+(\d+)\s*(.*)$/.exec(first);
          this.httpVersion = match ? match[1] : '1.1';
          this.statusCode = match ? Number(match[2]) : 200;
          this.statusMessage = match ? match[3] : '';
        } else {
          const parts = first.split(' ');
          this.method = parts[0] || 'GET';
          this.url = parts[1] || '/';
          this.httpVersion = (parts[2] || 'HTTP/1.1').replace(/^HTTP\//, '');
        }
        if (body.length > 0) this.push(body);
        this.push(null);
      }
    }
    class ServerResponse extends Writable {
      constructor(streamId) {
        super();
        this._streamId = streamId;
        this.statusCode = 200;
        this.statusMessage = undefined;
        this._headers = new Map();
        this._chunks = [];
        this.headersSent = false;
      }
      setHeader(name, value) {
        this._headers.set(String(name).toLowerCase(), [String(name), String(value)]);
        return this;
      }
      getHeader(name) {
        return this._headers.get(String(name).toLowerCase())?.[1];
      }
      removeHeader(name) {
        this._headers.delete(String(name).toLowerCase());
      }
      writeHead(statusCode, statusMessage, headers) {
        if (typeof statusMessage === 'object' && statusMessage !== null) {
          headers = statusMessage;
          statusMessage = undefined;
        }
        this.statusCode = statusCode;
        if (statusMessage !== undefined) this.statusMessage = statusMessage;
        if (headers) {
          for (const [k, v] of Object.entries(headers)) this.setHeader(k, v);
        }
        return this;
      }
      _write(chunk, encoding, callback) {
        this._chunks.push(Buffer.isBuffer(chunk) ? chunk : Buffer.from(chunk, encoding));
        callback();
      }
      _final(callback) {
        const body = Buffer.concat(this._chunks);
        const statusMsg = this.statusMessage ?? STATUS_CODES[this.statusCode] ?? 'OK';
        if (!this._headers.has('content-length')) this.setHeader('Content-Length', body.length);
        if (!this._headers.has('connection')) this.setHeader('Connection', 'close');
        let head = `HTTP/1.1 ${this.statusCode} ${statusMsg}\r\n`;
        for (const [name, value] of this._headers.values()) head += `${name}: ${value}\r\n`;
        head += '\r\n';
        this.headersSent = true;
        const payload = Buffer.concat([Buffer.from(head, 'latin1'), body]);
        host('http', 'respond', this._streamId, payload).then(() => callback(), (err) => callback(err));
      }
    }
    class ClientRequest extends Writable {
      constructor(options, cb) {
        super();
        const opts = typeof options === 'string' || options instanceof builtins.url.URL
          ? builtins.url.urlToHttpOptions(new builtins.url.URL(String(options)))
          : { ...(options || {}) };
        this._host = opts.hostname || opts.host || '127.0.0.1';
        this._port = Number(opts.port || 80);
        this._method = (opts.method || 'GET').toUpperCase();
        this._path = opts.path || '/';
        this._headers = new Map();
        if (opts.headers) {
          for (const [k, v] of Object.entries(opts.headers)) {
            this._headers.set(k.toLowerCase(), [k, String(v)]);
          }
        }
        this._chunks = [];
        this.parser = {
          consume(input) {
            if (typeof input !== 'object' || input === null) {
              host('http', 'parserConsumeAbort');
            }
          },
        };
        if (typeof cb === 'function') this.once('response', cb);
      }
      setHeader(name, value) {
        this._headers.set(String(name).toLowerCase(), [String(name), String(value)]);
      }
      _write(chunk, encoding, callback) {
        this._chunks.push(Buffer.isBuffer(chunk) ? chunk : Buffer.from(chunk, encoding));
        callback();
      }
      _final(callback) {
        const body = Buffer.concat(this._chunks);
        if (!this._headers.has('host')) this.setHeader('Host', `${this._host}:${this._port}`);
        if (!this._headers.has('connection')) this.setHeader('Connection', 'close');
        if (body.length > 0 && !this._headers.has('content-length')) {
          this.setHeader('Content-Length', body.length);
        }
        let head = `${this._method} ${this._path} HTTP/1.1\r\n`;
        for (const [name, value] of this._headers.values()) head += `${name}: ${value}\r\n`;
        head += '\r\n';
        const payload = Buffer.concat([Buffer.from(head, 'latin1'), body]);
        host('http', 'request', this._host, this._port, payload).then(
          (raw) => {
            callback();
            const res = new IncomingMessage(raw, true);
            this.emit('response', res);
          },
          (err) => {
            if (err && typeof err.message === 'string') {
              if (/temporary failure in name resolution|try again/i.test(err.message)) {
                err.code = 'EAI_AGAIN';
                err.syscall = 'getaddrinfo';
                err.hostname = this._host;
              } else if (/name or service not known|nodename nor servname|no address associated|name does not resolve/i.test(err.message)) {
                err.code = 'ENOTFOUND';
                err.syscall = 'getaddrinfo';
                err.hostname = this._host;
              }
            }
            callback(err);
          },
        );
      }
    }
    class Server extends EventEmitter {
      constructor(requestListener) {
        super();
        this._id = null;
        this._address = null;
        this._closed = false;
        if (typeof requestListener === 'function') this.on('request', requestListener);
      }
      listen(port, hostArg, callback) {
        let listenPort = 0;
        let listenHost = '127.0.0.1';
        let cb;
        if (typeof port === 'object' && port !== null) {
          listenPort = port.port ?? 0;
          listenHost = port.host ?? '127.0.0.1';
          cb = typeof hostArg === 'function' ? hostArg : callback;
        } else {
          if (typeof port === 'function') cb = port;
          else {
            listenPort = port ?? 0;
            if (typeof hostArg === 'function') cb = hostArg;
            else {
              if (typeof hostArg === 'string') listenHost = hostArg;
              cb = callback;
            }
          }
        }
        if (typeof cb === 'function') this.once('listening', cb);
        const [id, address, family, boundPort] = host('http', 'listen', listenHost, listenPort);
        this._id = id;
        this._address = { address, family, port: boundPort };
        this._closed = false;
        const acceptLoop = () => {
          if (this._closed || this._id === null) return;
          const p = host('http', 'accept', this._id);
          if (!p) return;
          p.then((streamId) => {
            if (streamId === null || this._closed) return;
            acceptLoop();
            host('http', 'readRequest', streamId).then((rawReq) => {
              if (!rawReq || rawReq.length === 0) return;
              const req = new IncomingMessage(rawReq, false);
              const res = new ServerResponse(streamId);
              this.emit('request', req, res);
            }, () => {});
          }, (err) => {
            if (!this._closed) this.emit('error', err);
          });
        };
        acceptLoop();
        process.nextTick(() => this.emit('listening'));
        return this;
      }
      address() {
        return this._address;
      }
      close(cb) {
        if (typeof cb === 'function') this.once('close', cb);
        if (!this._closed) {
          this._closed = true;
          if (this._id !== null) {
            host('http', 'closeServer', this._id);
            this._id = null;
          }
          process.nextTick(() => this.emit('close'));
        }
        return this;
      }
    }
    function request(urlOrOpts, options, cb) {
      if (typeof options === 'function') {
        cb = options;
        options = undefined;
      }
      if (options && (typeof urlOrOpts === 'string' || urlOrOpts instanceof builtins.url.URL)) {
        const parsed = builtins.url.urlToHttpOptions(new builtins.url.URL(String(urlOrOpts)));
        return new ClientRequest({ ...parsed, ...options }, cb);
      }
      return new ClientRequest(urlOrOpts, cb);
    }
    function get(urlOrOpts, options, cb) {
      const req = request(urlOrOpts, options, cb);
      req.end();
      return req;
    }
    builtins.http = {
      Server, IncomingMessage, ServerResponse, ClientRequest, STATUS_CODES,
      METHODS: ['DELETE', 'GET', 'HEAD', 'OPTIONS', 'PATCH', 'POST', 'PUT'],
      createServer(options, requestListener) {
        if (typeof options === 'function') return new Server(options);
        return new Server(requestListener);
      },
      request,
      get,
    };
  }
  const exposeInternals = host('exposeInternals');
  const internalBindings = {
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
    'internal/test/binding': {
      internalBinding(name) {
        if (Object.hasOwn(internalBindings, name)) return internalBindings[name];
        throw new Error('No such module: ' + name);
      },
    },
  };
  const { makeServerRequest, ...fetchGlobals } = makeFetch(host, web);
  Object.assign(globalThis, fetchGlobals);
  Object.defineProperty(globalThis, 'Oden', {
    value: { serve: makeServe(host, web, makeServerRequest) }, writable: true, configurable: true,
  });
  installNetwork(host, builtins, invalidArgumentValue);
  builtins.url.URLSearchParams = URLSearchParams;
  builtins.url.bindSearchParams(web.bindSearchParams);
  delete builtins.url.bindSearchParams;

  const cache = Object.create(null);
  const preparsedCommonJS = new Map();
  const loadedCommonJSSources = new WeakMap();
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
      request !== 'test/reporters' &&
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

  function resolveFile(mode, request, from, roots, ErrorType, conditions) {
    const result = host('resolveModule', mode, request, from, roots, conditions);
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
    if (!Array.isArray(paths) || isBuiltin(request) || request.startsWith('node:')) return resolve(request, dir, conditions);
    if (path.isAbsolute(request)) return resolve(request, dir, conditions);
    const roots = paths.flatMap(directory => nodeModulePaths(directory));
    if (host('resolveModule', 'relative', request)) {
      for (const directory of paths) {
        try { return resolveFile('require', request, path.resolve(directory), []); }
        catch (error) { if (error.code !== 'MODULE_NOT_FOUND') throw error; }
      }
    } else if (roots.length) {
      // No extra ancestor lookup from the caller's own directory for explicit paths.
      return resolveFile('require', request, path.resolve(path.sep), roots, undefined, conditions);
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
      const source = kind === 'addon' ? null : readText(filename);
      return { format: kind ?? (host('detectModule', filename, source) ? 'module' : 'commonjs'), source };
    });
    const { source } = result;
    const text = source == null || typeof source === 'string' ? source : new TextDecoder().decode(source);
    return { format: result.format ?? format ??
      (typeof text === 'string' && host('detectModule', name, text) ? 'module' : 'commonjs'), source: text };
  }
  function validateImport(format, attributes) {
    if (format === 'json' && !Object.hasOwn(attributes, 'type')) {
      throw moduleError('ERR_IMPORT_ATTRIBUTE_MISSING', 'JSON modules require an import attribute of "type: json"', TypeError);
    }
    for (const key of Object.keys(attributes)) {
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
      if (preloadRequire && typeof request === 'string') {
        const overrides = preloadRequire(parent?.filename);
        if (overrides && Object.hasOwn(overrides, request)) return overrides[request];
      }
      if (moduleHooks.length) {
        validateRequest(request);
        const { id, format, attributes } = resolveModule(request, referrer, 'require', {}, dirname);
        if (Object.hasOwn(cache, id)) return cache[id].exports;
        return loadSelected(id, parent, preparsedCommonJS.get(id) ?? moduleSource(id, 'require', format, attributes));
      }
      const id = resolve(request, dirname);
      if (exposeInternals && Object.hasOwn(internalModules, id)) return internalModules[id];
      if (!path.isAbsolute(id)) return builtins[id.startsWith('node:') ? id.slice(5) : id];
      return load(id, parent, false);
    };
    require.resolve = (request, options) => {
      validateRequest(request);
      if (!moduleHooks.length) return resolve(request, dirname);
      const { id } = resolveModule(request, referrer, 'require', {}, dirname, options?.paths);
      return request.startsWith('node:') ? id : id.replace(/^node:/, '');
    };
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
  const moduleBuiltin = {
    createRequire, isBuiltin, registerHooks,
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

  function loadSelected(id, parent, descriptor) {
    switch (descriptor.format) {
      case 'builtin': return builtins[resolve(id, process.cwd()).slice(5)];
      case 'module': return host('requireModule', id, descriptor);
      case 'json':
      case 'commonjs': return load(id, parent, false, descriptor);
      default: throw moduleError('ERR_UNKNOWN_MODULE_FORMAT', 'Unknown module format: ' + descriptor.format);
    }
  }

  function load(id, parent, isMain = !parent, descriptor) {
    if (Object.hasOwn(cache, id)) return cache[id].exports;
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
      if (descriptor?.format === 'json' || (!descriptor && filename.endsWith('.json'))) {
        module.exports = descriptor ? JSON.parse(descriptor.source.replace(/^\uFEFF/, '')) : parseJSON(filename);
      } else {
        if (!descriptor && isModule(filename)) throw moduleError('ERR_REQUIRE_ESM', 'Unsupported module type: ' + filename);
        if (!descriptor && filename.endsWith('.node')) throw new Error('Unsupported module type: ' + filename);
        const source = descriptor ? descriptor.source : readText(filename);
        loadedCommonJSSources.set(module, source);
        const compiled = host('compile', id, source.replace(/^\uFEFF/, '').replace(/^#![^\r\n]*/, ''));
        compiled.call(module.exports, module.exports, require, module, filename, dirname);
      }
      module.loaded = true;
      return module.exports;
    } catch (error) {
      delete cache[id];
      if (parent) parent.children.splice(parent.children.indexOf(module), 1);
      throw error;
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
      case 'eval': {
        const dirname = process.cwd();
        const filename = '[eval]';
        const mod = { id: '[eval]', path: dirname, filename, exports: {}, loaded: false, parent: null, children: [] };
        const req = makeRequire(dirname, mod);
        mod.require = req;
        const compiled = host('compile', filename, name);
        return invoke(compiled, mod.exports, [mod.exports, req, mod, filename, dirname]);
      }
      case 'testCLI': return testBuiltin.commandLine(argv.slice(1));
      case 'isModule': return isModule(name);
      case 'resolveImport': return resolveModule(name, referrer.referrer, 'import', referrer.attributes);
      case 'loadImport': {
        const descriptor = moduleSource(name, 'import', referrer.format, referrer.attributes);
        validateImport(descriptor.format, referrer.attributes);
        return descriptor;
      }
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
