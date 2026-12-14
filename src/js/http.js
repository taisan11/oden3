(function (host, builtins, validateAbortOptions, abortError, onAbort) {
  'use strict';

  const { net, process, tls } = builtins;
  const { PassThrough, Writable } = builtins.stream;
  const token = /^[!#$%&'*+.^_`|~0-9A-Za-z-]+$/;
  const badValue = /[^\t\x20-\x7e\x80-\xff]/;
  const error = (code, message, Type = Error) => Object.assign(new Type(message), { code });
  const invalid = (message) => error('ERR_INVALID_ARG_VALUE', message, TypeError);
  const invalidProxy = (message) => error('ERR_PROXY_INVALID_CONFIG', message, TypeError);
  const unbracket = (name) => name.startsWith('[') && name.endsWith(']') ? name.slice(1, -1) : name;
  const defaultPort = { 'http:': 80, 'https:': 443 };
  const authority = (host, port, protocol) =>
    (net.isIPv6(unbracket(host)) ? '[' + unbracket(host) + ']' : host) +
    (port === defaultPort[protocol] ? '' : ':' + port);

  function proxyDisplay(value) {
    if (!value.includes('@')) return value.replace(/[\x00-\x1f\x7f]/g, '');
    const scheme = /^https?:\/\//i.exec(value)?.[0] ?? '';
    return scheme.toLowerCase() + '[redacted]@';
  }

  function proxyConfig(env, strict) {
    if (env === null || typeof env !== 'object' || Array.isArray(env)) {
      throw error('ERR_INVALID_ARG_TYPE', 'Proxy environment must be an object', TypeError);
    }
    const read = (key) => env[key.toLowerCase()] || env[key];
    const parse = (value) => {
      if (value === undefined || value === '') return null;
      if (typeof value !== 'string') throw error('ERR_INVALID_ARG_TYPE', 'Proxy URL must be a string', TypeError);
      const invalid = () => invalidProxy((strict ?
        (/^https?:\/\//i.test(value) || value.includes('@') ? '' : 'Invalid URL: ') : 'Invalid proxy URL: ') +
        proxyDisplay(value));
      if (/[\r\n]/.test(value)) throw invalid();
      if (!/^https?:\/\//i.test(value)) {
        if (strict) throw invalid();
        return null;
      }
      try {
        const url = new URL(value);
        const rawAuthority = value.slice(value.indexOf('//') + 2).split(/[\\/?#]/, 1)[0];
        if (!rawAuthority || (value.includes('@') && !rawAuthority.includes('@'))) throw invalid();
        const username = decodeURIComponent(url.username);
        const password = decodeURIComponent(url.password);
        if (/[\x00-\x1f\x7f]/.test(username + password)) throw invalid();
        return url;
      } catch {
        throw invalid();
      }
    };
    const bypass = read('NO_PROXY');
    if (bypass && typeof bypass !== 'string') {
      throw error('ERR_INVALID_ARG_TYPE', 'NO_PROXY must be a string', TypeError);
    }
    return {
      'http:': parse(read('HTTP_PROXY')),
      'https:': parse(read('HTTPS_PROXY')),
      bypass: (bypass || '').toLowerCase().split(',').map((name) => name.trim()).filter(Boolean).join(','),
    };
  }

  function selectProxy(config, protocol, hostname, port) {
    if (!config?.[protocol]) return null;
    return host('fetch', 'bypassProxy', config.bypass, hostname, port) ? null : config[protocol];
  }

  class Headers {
    #entries = new Map();
    constructor(input, checkHost = false) {
      if (!input) return;
      const pairs = !Array.isArray(input) ? Object.entries(input) : Array.isArray(input[0]) ? input :
        Array.from({ length: Math.ceil(input.length / 2) }, (_, i) => [input[2 * i], input[2 * i + 1]]);
      for (const pair of pairs) {
        if (!Array.isArray(pair)) throw invalid('Each header must be an array when headers is passed as an array of pairs');
        const [name, value] = pair;
        if (checkHost && String(name).toLowerCase() === 'host' && this.has('host')) {
          throw invalid('Headers must not contain duplicate Host headers');
        }
        this.set(name, value);
      }
    }
    set(name, value) {
      if (typeof name !== 'string' || !token.test(name)) throw error('ERR_INVALID_HTTP_TOKEN', 'Invalid header name', TypeError);
      if (value === undefined) throw error('ERR_HTTP_INVALID_HEADER_VALUE', 'Invalid header value', TypeError);
      const values = Array.isArray(value) ? value.map(String) : [String(value)];
      if (values.some((value) => badValue.test(value))) {
        throw error('ERR_INVALID_CHAR', 'Invalid character in header content', TypeError);
      }
      this.#entries.set(name.toLowerCase(), [name, Array.isArray(value) ? values : values[0]]);
    }
    get(name) { return this.#entries.get(String(name).toLowerCase())?.[1]; }
    has(name) { return this.#entries.has(String(name).toLowerCase()); }
    delete(name) { this.#entries.delete(String(name).toLowerCase()); }
    object() { return Object.fromEntries(Array.from(this.#entries, ([key, [, value]]) => [key, value])); }
    pairs() {
      return Array.from(this.#entries.values()).flatMap(([name, value]) =>
        [].concat(value).map((value) => [name, value]));
    }
  }

  function parseHeaders(rawHeaders, framing = true) {
    const headers = Object.create(null);
    for (let i = 0; i < rawHeaders.length; i += 2) {
      const name = rawHeaders[i].toLowerCase();
      const value = rawHeaders[i + 1];
      if (badValue.test(value)) throw error('HPE_INVALID_HEADER_TOKEN', 'Invalid HTTP header');
      if (name === 'set-cookie') (headers[name] ??= []).push(value);
      else if (Object.hasOwn(headers, name)) {
        if (framing && (name === 'content-length' || name === 'host')) {
          throw error('HPE_INVALID_HEADER_TOKEN', 'Duplicate HTTP header');
        }
        headers[name] += (name === 'cookie' ? '; ' : ', ') + value;
      } else headers[name] = value;
    }
    if (framing && headers['transfer-encoding'] !== undefined &&
        (headers['content-length'] !== undefined || headers['transfer-encoding'].toLowerCase() !== 'chunked')) {
      throw error('HPE_UNEXPECTED_CONTENT_LENGTH', 'Unsupported HTTP message framing');
    }
    if (framing && headers['content-length'] !== undefined &&
        (!/^\d+$/.test(headers['content-length']) || !Number.isSafeInteger(+headers['content-length']))) {
      throw error('HPE_INVALID_CONTENT_LENGTH', 'Invalid Content-Length');
    }
    return headers;
  }

  const empty = Buffer.alloc(0);
  const hangUp = () => error('ECONNRESET', 'socket hang up');
  const bodyComplete = Symbol('bodyComplete');
  const closes = (header) => /(?:^|,)\s*close\s*(?:,|$)/i.test(header ?? '');
  const persistent = (version, header) => !closes(header) &&
    (version === '1.1' || /(?:^|,)\s*keep-alive\s*(?:,|$)/i.test(header ?? ''));

  function receive(socket, request, onHead, onError, options = {}) {
    let pending = options.pending ?? empty;
    let message;
    let length;
    let chunked = false;
    let chunk = 0;
    let suffix = false;
    let finished = false;
    let blocked = false;
    let discarding = false;
    let ended = socket.readableEnded;
    const consume = (size) => {
      const data = pending.subarray(0, size);
      pending = pending.subarray(size);
      return data;
    };
    const cleanup = () => {
      if (finished) return;
      finished = true;
      socket.removeListener('data', read);
      socket.removeListener('end', onEnd);
      socket.removeListener('error', failed);
      socket.removeListener('close', closed);
      message?.removeListener('drain', drain);
    };
    function finish() {
      socket.pause();
      cleanup();
      message.complete = message[bodyComplete] = true;
      message.end();
      message.emit(bodyComplete, pending);
    }
    function closed() { failed(hangUp()); }
    function failed(reason) {
      if (finished) return;
      cleanup();
      if (message) {
        message.aborted = true;
        message.emit('aborted');
        message.destroy(message.listenerCount('error') ? reason : undefined);
      } else onError(reason);
    }
    function onEnd() { ended = true; read(empty); }
    function drain() {
      blocked = false;
      read(empty);
      if (!blocked && !finished) socket.resume();
    }
    function deliver(size) {
      if (size === 0) return;
      const bytes = consume(size);
      if (!discarding && !message.write(bytes)) {
        blocked = true;
        socket.pause();
        message.once('drain', drain);
      }
    }
    function discardBody() {
      if (finished) return;
      discarding = true;
      message.resume();
      if (blocked) {
        message.removeListener('drain', drain);
        drain();
      }
    }
    function read(data) {
      if (data.length) pending = pending.length ? Buffer.concat([pending, data]) : data;
      if (blocked || finished) return;
      try {
        while (!message) {
          let head;
          head = host('http', 'parseHead', pending, request);
          if (!head) break;
          const [used, version, first, second, rawHeaders] = head;
          consume(used);
          const headers = parseHeaders(rawHeaders);
          if (!request && first < 100) throw error('HPE_INVALID_STATUS', 'Invalid HTTP status');
          if (!request && first >= 100 && first < 200 && first !== 101) {
            options.onInformation?.(version, first, second, headers, rawHeaders);
            continue;
          }
          const noBody = options.emptyBody || (!request && [101, 204, 304].includes(first));
          chunked = !noBody && headers['transfer-encoding'] !== undefined;
          length = noBody ? 0 : +(headers['content-length'] ?? (request ? 0 : Infinity));
          if (request && (first === 'CONNECT' || (headers.upgrade && options.upgrade))) cleanup();
          try { message = onHead(version, first, second, headers, pending, rawHeaders, discardBody); }
          catch (reason) {
            cleanup();
            socket.destroy();
            queueMicrotask(() => { throw reason; });
            return;
          }
          if (finished || socket.destroyed) return;
        }
        if (message && !chunked) {
          const size = Math.min(length, pending.length);
          length -= size;
          deliver(size);
          if (length === 0 || (ended && length === Infinity)) { finish(); return; }
        } else if (message) {
          while (!blocked && pending.length) {
            if (chunk === 0) {
              let prefix;
              try { prefix = host('http', 'parseChunk', pending, suffix); }
              catch (cause) { throw error('HPE_INVALID_CHUNK_SIZE', cause.message); }
              if (!prefix) break;
              const [used, size, trailers] = prefix;
              consume(used);
              if (size === 0) {
                message.rawTrailers = trailers;
                message.trailers = parseHeaders(trailers, false);
                finish();
                return;
              }
              chunk = size;
              suffix = true;
            }
            const size = Math.min(chunk, pending.length);
            chunk -= size;
            deliver(size);
          }
        }
        if (ended && !blocked) failed(hangUp());
      } catch (reason) { failed(reason); }
    }
    socket.on('data', read);
    socket.once('end', onEnd);
    socket.once('error', failed);
    socket.once('close', closed);
    read(empty);
    if (!blocked && !finished) socket.resume();
    return cleanup;
  }

  class IncomingMessage extends PassThrough {
    aborted = false;
    complete = false;
    constructor(socket, headers = {}, rawHeaders = []) {
      super();
      this.socket = this.connection = socket;
      this.headers = headers;
      this.rawHeaders = rawHeaders;
      this.trailers = {};
      this.rawTrailers = [];
    }
    destroy(reason) {
      if (!this.readableEnded) this.socket.destroy();
      return super.destroy(reason);
    }
    pipe(destination, options) {
      if (destination === process.stdout || destination === process.stderr) {
        this.on('data', (data) => destination.write(data));
        return destination;
      }
      return super.pipe(destination, options);
    }
  }

  class OutgoingMessage extends Writable {
    headersSent = false;
    headers = new Headers();
    _length = null;
    _chunked = false;
    _hasBody = true;
    _knownLength = null;
    _head = empty;
    setHeader(name, value) {
      if (this.headersSent) throw error('ERR_HTTP_HEADERS_SENT', 'Cannot set headers after they are sent');
      this.headers.set(name, value);
      return this;
    }
    getHeader(name) { return this.headers.get(name); }
    hasHeader(name) { return this.headers.has(name); }
    removeHeader(name) {
      if (this.headersSent) throw error('ERR_HTTP_HEADERS_SENT', 'Cannot remove headers after they are sent');
      this.headers.delete(name);
    }
    getHeaders() { return this.headers.object(); }
    end(chunk, encoding, callback) {
      if (!this.headersSent && !this.writableLength && this._knownLength === null) {
        if (typeof chunk === 'string') {
          if (typeof encoding === 'function') { callback = encoding; encoding = undefined; }
          if (encoding && !Buffer.isEncoding(encoding)) return super.end(chunk, encoding, callback);
          chunk = Buffer.from(chunk, encoding || this._writableState.defaultEncoding);
          encoding = undefined;
        }
        this._knownLength = ArrayBuffer.isView(chunk) ? chunk.byteLength : 0;
      }
      return super.end(chunk, encoding, callback);
    }
    _write(data, encoding, callback) { this._send(data, false, callback); }
    _final(callback) { this._send(empty, true, callback); }
    _frame(start, socket, data, final, callback) {
      try {
        if (!this.headersSent) this._storeHead(start);
        if (this._hasBody && this._length !== null) {
          this._length -= data.length;
          if (this._length < 0 || (final && this._length !== 0)) {
            throw error('ERR_HTTP_CONTENT_LENGTH_MISMATCH', 'Body length does not match Content-Length');
          }
        }
        const head = this._head;
        this._head = empty;
        if (!this._hasBody) data = empty;
        const terminal = final && this._chunked;
        if (!head.length && !data.length && !terminal) { callback(); return; }
        const packet = !data.length && !terminal ? head :
          !head.length && !this._chunked ? data :
          host('http', 'encode', head, data, this._chunked, terminal);
        socket.write(packet, callback);
      } catch (reason) {
        process.nextTick(() => {
          try { callback(reason); }
          finally { this.destroy(reason); }
        });
      }
    }
    _storeHead(start) {
      const headers = this.headers;
      const length = headers.get('content-length');
      const transfer = headers.get('transfer-encoding');
      if (this._hasBody && transfer !== undefined &&
          (String(transfer).toLowerCase() !== 'chunked' || length !== undefined)) {
        throw error('ERR_HTTP_INVALID_HEADER_VALUE', 'Unsupported HTTP message framing');
      }
      if (this._hasBody && length !== undefined) {
        if (!/^\d+$/.test(String(length)) || Array.isArray(length) || !Number.isSafeInteger(+length)) {
          throw error('ERR_HTTP_INVALID_HEADER_VALUE', 'Invalid Content-Length');
        }
        this._length = +length;
      }
      this._chunked = this._hasBody && transfer !== undefined;
      this._head = host('http', 'encodeHead', ...start, headers.pairs());
      this.headersSent = true;
    }
  }

  const statuses = {
    200: 'OK', 201: 'Created', 202: 'Accepted', 204: 'No Content', 301: 'Moved Permanently',
    302: 'Found', 304: 'Not Modified', 400: 'Bad Request', 401: 'Unauthorized',
    403: 'Forbidden', 404: 'Not Found', 405: 'Method Not Allowed', 407: 'Proxy Authentication Required',
    500: 'Internal Server Error', 502: 'Bad Gateway', 503: 'Service Unavailable',
  };

  let dateSecond = -1;
  let dateValue;
  class ServerResponse extends OutgoingMessage {
    statusCode = 200;
    sendDate = true;
    constructor(req) {
      super();
      this.req = req;
      this.socket = req.socket;
      this.shouldKeepAlive = persistent(req.httpVersion, req.headers.connection);
    }
    _destroy(reason, callback) {
      if (!this.writableFinished) this.socket.destroy();
      callback(reason);
    }
    writeContinue(callback) {
      this._sent100 = true;
      this.socket.write(host('http', 'encodeHead', 'HTTP/1.1', 100, 'Continue', []), callback);
    }
    writeHead(status, message, headers) {
      if (this.headersSent) throw error('ERR_HTTP_HEADERS_SENT', 'Cannot write headers after they are sent');
      if (typeof message !== 'string') { headers = message; message = undefined; }
      if (!Number.isInteger(status) || status < 100 || status > 999) throw error('ERR_HTTP_INVALID_STATUS_CODE', 'Invalid status code', RangeError);
      if (message && badValue.test(message)) throw error('ERR_INVALID_CHAR', 'Invalid status message', TypeError);
      this.statusCode = status;
      this.statusMessage = message;
      for (const [name, value] of Object.entries(new Headers(headers).object())) this.setHeader(name, value);
      return this;
    }
    _send(data, final, callback) {
      let start;
      if (!this.headersSent) {
        const status = this.statusCode;
        const message = this.statusMessage ?? statuses[status] ?? 'Unknown';
        if (!Number.isInteger(status) || status < 100 || status > 999 || badValue.test(message)) {
          callback(error('ERR_HTTP_INVALID_STATUS_CODE', 'Invalid HTTP response status line'));
          return;
        }
        const headers = this.headers;
        this._hasBody = this.req.method !== 'HEAD' && status >= 200 && status !== 204 && status !== 304;
        if (!this._hasBody) headers.delete('transfer-encoding');
        else if (!headers.has('transfer-encoding') && !headers.has('content-length')) {
          if (this._knownLength !== null) headers.set('content-length', this._knownLength);
          else if (this.req.httpVersion !== '1.0') headers.set('transfer-encoding', 'chunked');
          else this.shouldKeepAlive = false;
        }
        this.shouldKeepAlive &&= !closes(headers.get('connection')) && (!this._expectContinue || this._sent100);
        if (!this.shouldKeepAlive) headers.set('connection', 'close');
        else if (this.req.httpVersion === '1.0') headers.set('connection', 'keep-alive');
        if (this.sendDate && !headers.has('date')) {
          const now = Date.now();
          const second = Math.floor(now / 1000);
          if (dateSecond !== second) { dateSecond = second; dateValue = new Date(now).toUTCString(); }
          headers.set('date', dateValue);
        }
        start = ['HTTP/' + (this.req.httpVersion ?? '1.1'), status, message];
      }
      this._frame(start, this.socket, data, final, callback);
    }
  }

  function attachHttp1(socket, idle) {
        let idleTimer;
        const leaveIdle = () => {
          idle.delete(socket);
          clearTimeout(idleTimer);
        };
        const receiveError = (reason) => {
          leaveIdle();
          if (!this.emit('clientError', reason, socket)) socket.destroy();
        };
        socket.on('error', () => {});
        socket.once('close', leaveIdle);
        const next = (pending) => {
          if (socket.destroyed) return;
          idle.add(socket);
          if (this.keepAliveTimeout > 0 && pending !== undefined) {
            idleTimer = setTimeout(() => socket.destroy(), this.keepAliveTimeout);
            idleTimer.unref();
          }
          receive(socket, true, (version, method, url, headers, head, rawHeaders, discardBody) => {
            leaveIdle();
            const req = Object.assign(new IncomingMessage(socket, headers, rawHeaders), { method, url, httpVersion: version });
            if (method === 'CONNECT' || (headers.upgrade && this.listenerCount('upgrade'))) {
              socket.readableFlowing = null;
              if (!this.emit(method === 'CONNECT' ? 'connect' : 'upgrade', req, socket, head)) socket.destroy();
              return;
            }
            const res = new ServerResponse(req);
            res._expectContinue = version === '1.1' && /\b100-continue\b/i.test(headers.expect ?? '');
            let leftover;
            const advance = () => {
              if (!res.writableFinished || leftover === undefined || socket.destroyed ||
                  (res._expectContinue && !res._sent100)) return;
              const pending = leftover;
              leftover = undefined;
              if (!res.shouldKeepAlive || !this.listening ||
                  (socket.readableEnded && (!this.httpAllowHalfOpen || !pending.length))) {
                socket.end(() => socket.destroy());
              } else next(pending);
            };
            req.once(bodyComplete, (bytes) => { leftover = bytes; advance(); });
            res.once('finish', () => {
              if (res._expectContinue && !res._sent100) {
                socket.end(() => socket.destroy());
                return;
              }
              if (req.readableFlowing === null && !req.readableDidRead) req.resume();
              else if (req.readableFlowing === false && !req.listenerCount('readable') &&
                  !req._readableState.pipes.length) discardBody();
              advance();
            });
            if (res._expectContinue && this.listenerCount('checkContinue')) {
              this.emit('checkContinue', req, res);
            } else {
              if (res._expectContinue) res.writeContinue();
              this.emit('request', req, res);
            }
            return req;
          }, receiveError, { pending, upgrade: this.listenerCount('upgrade') !== 0 });
        };
        next();
  }

  const httpServer = (Base, secure) => class extends Base {
    #idle = new Set();
    keepAliveTimeout = 5000;
    httpAllowHalfOpen = false;
    constructor(options, listener) {
      if (typeof options === 'function') { listener = options; options = undefined; }
      super({ ...options, allowHalfOpen: true, noDelay: options?.noDelay ?? true });
      if (options?.keepAliveTimeout !== undefined) this.keepAliveTimeout = options.keepAliveTimeout;
      if (listener) this.on('request', listener);
      this.on(secure ? 'secureConnection' : 'connection', socket => attachHttp1.call(this, socket, this.#idle));
    }
    close(callback) {
      super.close(callback);
      for (const socket of this.#idle) socket.destroy();
      return this;
    }
  };
  class Server extends httpServer(net.Server, false) {}
  class HttpsServer extends httpServer(tls.Server, true) {}

  const discardEvents = ['end', 'data', 'error'];
  class Agent extends builtins.events {
    #active = new Map();
    #waiting = new Map();
    #sockets = new Set();
    #free = new Map();
    constructor(options = {}, protocol = 'http:') {
      super();
      this.config = options.proxyEnv === undefined ? startupConfig : proxyConfig(options.proxyEnv ?? {}, false);
      this.protocol = protocol;
      this.keepAlive = options.keepAlive ?? false;
      this.maxSockets = options.maxSockets ?? Infinity;
      this.maxFreeSockets = options.maxFreeSockets ?? 256;
      this.timeout = options.timeout;
    }
    getName(options = {}) {
      return (options.hostname ?? options.host ?? 'localhost') + ':' + (options.port ?? '');
    }
    enqueue(name, start) {
      if ((this.#active.get(name) ?? 0) >= this.maxSockets) {
        if (!this.#waiting.has(name)) this.#waiting.set(name, []);
        this.#waiting.get(name).push(start);
      } else {
        this.#active.set(name, (this.#active.get(name) ?? 0) + 1);
        start();
      }
    }
    done(name) {
      const waiting = this.#waiting.get(name);
      if (waiting?.length) {
        const next = waiting.shift();
        if (!waiting.length) this.#waiting.delete(name);
        next();
      } else {
        const count = this.#active.get(name) - 1;
        if (count) this.#active.set(name, count);
        else this.#active.delete(name);
      }
    }
    track(socket) { this.#sockets.add(socket); socket.once('close', () => this.#sockets.delete(socket)); }
    take(name) {
      const free = this.#free.get(name);
      while (free?.length) {
        const { socket, remove } = free[free.length - 1];
        remove();
        if (socket.readableLength) {
          socket.destroy();
          continue;
        }
        if (!socket.destroyed && !socket.readableEnded) {
          socket.ref();
          return socket;
        }
      }
    }
    release(name, socket) {
      const free = this.#free.get(name) ?? [];
      if (socket.readableLength || free.length >= this.maxFreeSockets) { socket.destroy(); return; }
      const discard = () => socket.destroy();
      const remove = () => {
        clearTimeout(timer);
        socket.removeListener('close', remove);
        for (const event of discardEvents) socket.removeListener(event, discard);
        free.splice(free.indexOf(entry), 1);
        if (!free.length) this.#free.delete(name);
      };
      const timer = setTimeout(discard, this.timeout > 0 ? this.timeout : 4000);
      timer.unref();
      const entry = { socket, remove };
      free.push(entry);
      this.#free.set(name, free);
      socket.once('close', remove);
      for (const event of discardEvents) socket.once(event, discard);
      socket.unref();
      socket.resume();
    }
    destroy() { for (const socket of this.#sockets) socket.destroy(); }
  }

  let globalConfig;
  let startupConfig;
  const httpAgent = new Agent({ keepAlive: true });
  class HttpsAgent extends Agent {
    constructor(options = {}) {
      super(options, 'https:');
      this.options = { ...options };
    }
    createConnection(...args) {
      const [port, host, options] = args;
      const isObject = (value) => value !== null && typeof value === 'object';
      const config = { ...(isObject(port) ? port : isObject(host) ? host : options) };
      if (typeof port === 'number') config.port = port;
      if (typeof host === 'string') config.host = host;
      return tls.connect(config);
    }
    getName(options = {}) {
      const { ca, crl, servername, rejectUnauthorized, ALPNProtocols, family, localAddress } = {
        ...options, ...this.options,
      };
      const hash = (pem) => pem === undefined ? null :
        [].concat(pem).map((value) => builtins.crypto.hash('sha256', Buffer.from(value)));
      return super.getName(options) + ':' + JSON.stringify([
        servername, rejectUnauthorized !== false, hash(ca), hash(crl), ALPNProtocols, family, localAddress,
      ]);
    }
  }
  const httpsAgent = new HttpsAgent({ keepAlive: true });
  function setGlobalProxyFromEnv(env = process.env) {
    const old = globalConfig;
    const next = proxyConfig(env, true);
    globalConfig = next;
    return () => { globalConfig = old; };
  }

  function matchAuthority(value, protocol, hostname, port) {
    if (typeof value !== 'string' || /[\s@\\/?#]/.test(value)) return false;
    const parsed = URL.parse(protocol + '//' + value);
    return !!parsed && unbracket(parsed.hostname).toLowerCase() === unbracket(hostname).toLowerCase() &&
      +(parsed.port || defaultPort[protocol]) === port;
  }

  function optionsFor(protocol, input, options, callback) {
    let parsed;
    if (typeof input === 'string') {
      parsed = new URL(input);
    } else if (input instanceof URL) parsed = input;
    if (typeof options === 'function') [options, callback] = [undefined, options];
    if (parsed) {
      options = {
        protocol: parsed.protocol, hostname: parsed.hostname, port: parsed.port,
        path: parsed.pathname + parsed.search,
        auth: parsed.username || parsed.password ? decodeURIComponent(parsed.username) + ':' + decodeURIComponent(parsed.password) : undefined,
        ...options,
      };
    } else {
      options = { ...input, ...options };
    }
    if (options.protocol && options.protocol !== protocol) throw error('ERR_INVALID_PROTOCOL', 'Unsupported HTTP protocol', TypeError);
    const rawHost = options.hostname ?? options.host ?? 'localhost';
    const rawPort = options.port || options.defaultPort || defaultPort[protocol];
    if (/[\r\n]/.test(String(rawHost) + String(rawPort))) throw error('ERR_INVALID_CHAR', 'Invalid character in request authority', TypeError);
    if (typeof rawHost !== 'string') throw error('ERR_INVALID_ARG_TYPE', 'HTTP hostname must be a string', TypeError);
    const port = +rawPort;
    if (!Number.isInteger(port) || port < 0 || port > 65535) throw error('ERR_SOCKET_BAD_PORT', 'Invalid HTTP port', RangeError);
    if (/[\\/?#@\s]/.test(rawHost)) throw invalid('Invalid request hostname');
    const hostname = unbracket(rawHost).toLowerCase();
    const defaultAgent = protocol === 'https:' ? builtins.https.globalAgent : builtins.http.globalAgent;
    const agent = options.agent === false
      ? new (protocol === 'https:' ? HttpsAgent : Agent)({ proxyEnv: null }) : options.agent ?? defaultAgent;
    if (!(agent instanceof Agent)) throw error('ERR_INVALID_ARG_TYPE', 'agent must be an Agent', TypeError);
    if (agent.protocol !== protocol) throw error('ERR_INVALID_PROTOCOL', 'Unsupported Agent protocol', TypeError);
    const createConnection = protocol === 'https:' && options.agent == null && typeof options.createConnection === 'function'
      ? options.createConnection : undefined;
    const proxy = createConnection ? null :
      selectProxy(agent === httpAgent || agent === httpsAgent ? globalConfig : agent.config, protocol, hostname, port);
    const headers = new Headers(options.headers, !!proxy);
    const method = String(options.method ?? 'GET').toUpperCase();
    if (!token.test(method)) throw error('ERR_INVALID_HTTP_TOKEN', 'Invalid HTTP method', TypeError);
    let path = String(options.path ?? '/');
    if (/[^\x21-\xff]/.test(path)) throw error('ERR_UNESCAPED_CHARACTERS', 'Request path contains unescaped characters', TypeError);
    const auth = authority(hostname, port, protocol);
    if (proxy && protocol === 'http:' && method !== 'CONNECT' && !(method === 'OPTIONS' && path === '*')) {
      const absolute = /^[a-z][a-z0-9+.-]*:\/\/([^/?#]*)/i.exec(path);
      if (absolute) {
        const target = URL.parse(path);
        if (!target || target.protocol !== protocol) throw invalid('Absolute-form path must use http: scheme');
        if (target.username || target.password || /^https?:\/\/[^/?#]*@/i.test(path)) throw invalid('Absolute-form path must not contain userinfo');
        if (!matchAuthority(target.host, protocol, hostname, port)) throw invalid('Path must match the request authority');
      } else {
        if (!path.startsWith('/')) throw invalid('Path must be in absolute-form or start with /');
        path = protocol + '//' + auth + path;
      }
      if (headers.has('host') && !matchAuthority(headers.get('host'), protocol, hostname, port)) {
        throw invalid('Host header must match the request authority');
      }
      headers.set('host', absolute ? absolute[1] : auth);
    } else if (!headers.has('host') && options.setHost !== false) {
      headers.set('host', auth);
    }
    if (options.auth && !headers.has('authorization')) {
      headers.set('authorization', 'Basic ' + Buffer.from(options.auth).toString('base64'));
    }
    return { options, callback, hostname, port, proxy, agent, protocol, method, path, headers, createConnection };
  }

  class ClientRequest extends OutgoingMessage {
    #config;
    #socket;
    #connected;
    #removeAbort;
    #discardOutgoing = false;
    #continued = false;
    constructor(config) {
      super({ autoDestroy: false });
      this.#config = config;
      this.method = config.method;
      this.path = config.path;
      this.headers = config.headers;
      this.parser = {
        consume(input) {
          if (typeof input !== 'object' || input === null) host('http', 'parserConsumeAbort');
        },
      };
      if (config.callback) this.once('response', config.callback);
      const signal = validateAbortOptions(config.options);
      if (signal) {
        const abort = () => this.destroy(abortError(signal));
        if (signal.aborted) process.nextTick(abort);
        else this.#removeAbort = onAbort(signal, abort);
      }
      this.#connected = new Promise((resolve) => process.nextTick(() => this.#connect(resolve)));
      if (this.headers.has('expect')) this.flushHeaders();
    }
    flushHeaders() {
      if (!this.headersSent) {
        if (['GET', 'HEAD', 'DELETE', 'OPTIONS', 'TRACE', 'CONNECT'].includes(this.method)) this._knownLength ??= 0;
        this.#prepareHead();
        this._send(empty, false, (reason) => { if (reason) this.destroy(reason); });
      }
    }
    _destroy(reason, callback) {
      this.#removeAbort?.();
      this.#socket?.destroy();
      callback(reason);
    }
    #connect(resolve) {
      const { options, hostname, port, proxy, agent, protocol, createConnection } = this.#config;
      if (this.destroyed) { resolve(null); return; }
      const secure = protocol === 'https:';
      if (proxy && (secure || proxy.protocol !== 'http:')) {
        this.destroy(error('ERR_NOT_IMPLEMENTED', 'TLS HTTP proxy connections are not implemented'));
        resolve(null);
        return;
      }
      const connectTo = proxy ? unbracket(proxy.hostname) : hostname;
      const connectPort = proxy ? +(proxy.port || 80) : port;
      const connectOptions = {
        host: connectTo, port: connectPort, lookup: proxy ? undefined : options.lookup,
        allowHalfOpen: true, noDelay: true,
      };
      let tlsOptions, name;
      try {
        if (secure) {
          const agentOptions = createConnection ? undefined : agent.options;
          tlsOptions = {
            ...options, ...agentOptions, ...connectOptions,
            lookup: agentOptions?.lookup ?? connectOptions.lookup, socket: undefined,
          };
          tlsOptions.servername ??= net.isIP(hostname) ? undefined : hostname;
          tlsOptions.ALPNProtocols = ['http/1.1'];
          tlsOptions.path = tlsOptions.socketPath;
          if (!createConnection && agent.createConnection === HttpsAgent.prototype.createConnection) {
            for (const key of ['ca', 'crl']) {
              if (tlsOptions[key] !== undefined) tlsOptions[key] = [].concat(tlsOptions[key]).map((pem) => Buffer.from(pem));
            }
          }
        }
        name = (createConnection ? '' : agent.getName(secure ? { ...tlsOptions, hostname } : { hostname, port })) +
          (proxy ? ' via ' + proxy.href : '');
      } catch (reason) {
        this.destroy(reason);
        resolve(null);
        return;
      }
      const canPool = !options.lookup && (!secure ||
        (!createConnection && !tlsOptions.lookup && agent.createConnection === HttpsAgent.prototype.createConnection &&
          tls._supportsClientOptions(tlsOptions)));
      const failed = (reason) => {
        agent.done(name);
        this.destroy(reason);
        resolve(null);
      };
      const attach = (socket, reused, custom) => {
        if (!socket || typeof socket.on !== 'function' || typeof socket.write !== 'function') {
          failed(error('ERR_INVALID_ARG_TYPE', 'createConnection must provide a socket', TypeError));
          return;
        }
        if (this.destroyed) {
          socket.destroy();
          agent.done(name);
          resolve(null);
          return;
        }
        this.#socket = socket;
        this.reusedSocket = !!reused;
        if (!reused) agent.track(socket);
        this.socket = this.connection = socket;
        const onTimeout = () => this.emit('timeout');
        const onClose = () => {
          this.#removeAbort?.();
          agent.done(name);
          resolve(null);
        };
        socket.once('close', onClose);
        this.emit('socket', socket);
        const timeout = options.timeout ?? agent.timeout;
        if (timeout) socket.setTimeout?.(timeout, onTimeout);
        receive(socket, false, (version, status, text, headers, _head, rawHeaders) => {
          const response = Object.assign(new IncomingMessage(socket, headers, rawHeaders), {
            httpVersion: version, statusCode: status, statusMessage: text,
          });
          let leftover;
          let released = false;
          const release = () => {
            const earlyFinal = secure && this.headers.has('expect') && !this.writableFinished;
            if (released || leftover === undefined || !response.readableEnded || socket.destroyed ||
                (!this.writableFinished && !earlyFinal)) return;
            released = true;
            this.#discardOutgoing = earlyFinal;
            this.removeListener('finish', release);
            this.#removeAbort?.();
            this.#socket = null;
            socket.removeListener('timeout', onTimeout);
            socket.setTimeout?.(0);
            if (!earlyFinal && canPool && agent.keepAlive && !leftover.length && !socket.readableEnded &&
                this.method !== 'CONNECT' && status !== 101 &&
                (this.method === 'HEAD' || status === 204 || status === 304 ||
                  headers['content-length'] !== undefined || headers['transfer-encoding'] !== undefined) &&
                persistent(version, headers.connection) && !closes(this.headers.get('connection'))) {
              socket.removeListener('close', onClose);
              agent.release(name, socket);
              agent.done(name);
            } else if (earlyFinal && this.#continued) {
              socket.destroy();
            } else if (secure) {
              socket.removeListener('close', onClose);
              socket.once('error', () => socket.destroy());
              socket.setTimeout?.(4000, () => socket.destroy());
              socket.unref?.();
              socket.resume();
              socket.end();
              agent.done(name);
            } else socket.destroy();
            this.emit('close');
          };
          response.once(bodyComplete, (bytes) => { leftover = bytes; release(); });
          response.once('end', () => { this.#removeAbort?.(); release(); });
          this.once('finish', release);
          if (!this.emit('response', response)) response.resume();
          return response;
        }, (reason) => {
          if (!(reason instanceof AggregateError)) {
            if (reason.code === 'ECONNREFUSED') reason = error(reason.code, 'connect ECONNREFUSED ' + connectTo + ':' + connectPort);
            if (reason.code === 'ECONNRESET') reason = hangUp();
          }
          this.destroy(reason);
        }, {
          emptyBody: this.method === 'HEAD',
          onInformation: (httpVersion, statusCode, statusMessage, headers, rawHeaders) => {
            if (statusCode === 100) {
              this.#continued = true;
              this.emit('continue');
            }
            this.emit('information', {
              httpVersion, httpVersionMajor: +httpVersion[0], httpVersionMinor: +httpVersion[2],
              statusCode, statusMessage, headers, rawHeaders,
            });
          },
        });
        if (reused || (custom && !socket.connecting && !socket._tlsPending)) resolve(socket);
        else socket.once(secure && (!custom || socket.encrypted) ? 'secureConnect' : 'connect', () => resolve(socket));
      };
      agent.enqueue(name, () => {
        if (this.destroyed) { agent.done(name); resolve(null); return; }
        const reused = canPool && agent.take(name);
        const factory = secure && (createConnection || agent.createConnection);
        let socket;
        let settled = false;
        const connected = (reason, socket) => {
          if (settled) return;
          settled = true;
          if (reason) process.nextTick(failed, reason);
          else attach(socket, reused, Boolean(factory));
        };
        let returned = false;
        let pending;
        const onConnection = (reason, socket) => {
          if (returned) connected(reason, socket);
          else pending ??= [reason, socket];
        };
        try {
          if (reused) socket = reused;
          else if (!secure) socket = net.connect(connectOptions);
          else socket = factory ? factory.call(createConnection ? options : agent, tlsOptions, onConnection) : tls.connect(tlsOptions);
        } catch (reason) {
          connected(reason);
          return;
        }
        returned = true;
        if (pending) connected(...pending);
        else if (socket || !factory) connected(null, socket);
      });
    }
    #prepareHead() {
      const { proxy, agent, method, path, protocol, hostname, port, createConnection } = this.#config;
      const headers = this.headers;
      if (proxy && protocol === 'http:' && method !== 'CONNECT' && !(method === 'OPTIONS' && path === '*') &&
          (!headers.has('host') || !matchAuthority(headers.get('host'), protocol, hostname, port))) {
        throw invalid('Host header must match the request authority');
      }
      const connection = !createConnection && (agent.keepAlive || Number.isFinite(agent.maxSockets)) ? 'keep-alive' : 'close';
      if (!headers.has('connection')) headers.set('connection', connection);
      if (proxy) {
        if (!headers.has('proxy-connection')) headers.set('proxy-connection', connection);
        if ((proxy.username || proxy.password) && !headers.has('proxy-authorization')) {
          const credentials = decodeURIComponent(proxy.username) + ':' + decodeURIComponent(proxy.password);
          headers.set('proxy-authorization', 'Basic ' + Buffer.from(credentials).toString('base64'));
        }
      }
      if (!headers.has('content-length') && !headers.has('transfer-encoding')) {
        if (this._knownLength === null) headers.set('transfer-encoding', 'chunked');
        else if (this._knownLength || ['POST', 'PUT', 'PATCH'].includes(method)) {
          headers.set('content-length', this._knownLength);
        }
      }
      this._storeHead(['HTTP/1.1', method, path]);
    }
    _send(data, final, callback) {
      this.#connected.then((socket) => {
        if (this.#discardOutgoing) {
          callback(data.length === 0 ? undefined : error('ERR_STREAM_DESTROYED', 'Cannot write after the final response'));
          return;
        }
        if (!socket || this.destroyed) { callback(); return; }
        if (!this.headersSent) this.#prepareHead();
        this._frame(undefined, socket, data, final, callback);
      }).catch(callback);
    }
  }

  function moduleFor(protocol, AgentClass, globalAgent) {
    const request = (input, options, callback) => new ClientRequest(optionsFor(protocol, input, options, callback));
    return {
      Agent: AgentClass, globalAgent, request,
      get(input, options, callback) {
        const req = request(input, options, callback);
        req.end();
        return req;
      },
    };
  }

  builtins.http = {
    ...moduleFor('http:', Agent, httpAgent), Server, ServerResponse, IncomingMessage, ClientRequest,
    STATUS_CODES: statuses,
    METHODS: [
      'ACL', 'BIND', 'CHECKOUT', 'CONNECT', 'COPY', 'DELETE', 'GET', 'HEAD', 'LINK', 'LOCK',
      'M-SEARCH', 'MERGE', 'MKACTIVITY', 'MKCALENDAR', 'MKCOL', 'MOVE', 'NOTIFY', 'OPTIONS',
      'PATCH', 'POST', 'PROPFIND', 'PROPPATCH', 'PURGE', 'PUT', 'QUERY', 'REBIND', 'REPORT',
      'SEARCH', 'SOURCE', 'SUBSCRIBE', 'TRACE', 'UNBIND', 'UNLINK', 'UNLOCK', 'UNSUBSCRIBE',
    ],
    createServer: (options, listener) => new Server(options, listener),
    setGlobalProxyFromEnv,
  };
  builtins.https = {
    ...moduleFor('https:', HttpsAgent, httpsAgent),
    Server: HttpsServer,
    createServer: (options, listener) => new HttpsServer(options, listener),
  };
  const h2call = (...args) => host('http2', ...args);
  const h2Buffer = (value) => Buffer.from(value.buffer, value.byteOffset, value.byteLength);
  const h2Error = (message) => error('ERR_HTTP2_STREAM_ERROR', message);
  const h2constants = {};
  for (const [code, name] of [
    'NO_ERROR', 'PROTOCOL_ERROR', 'INTERNAL_ERROR', 'FLOW_CONTROL_ERROR', 'SETTINGS_TIMEOUT',
    'STREAM_CLOSED', 'FRAME_SIZE_ERROR', 'REFUSED_STREAM', 'CANCEL', 'COMPRESSION_ERROR',
    'CONNECT_ERROR', 'ENHANCE_YOUR_CALM', 'INADEQUATE_SECURITY', 'HTTP_1_1_REQUIRED',
  ].entries()) h2constants['NGHTTP2_' + name] = code;
  Object.assign(h2constants, { NGHTTP2_FLAG_END_STREAM: 1, NGHTTP2_SESSION_SERVER: 0,
    NGHTTP2_SESSION_CLIENT: 1, HTTP2_HEADER_STATUS: ':status',
    HTTP2_HEADER_METHOD: ':method', HTTP2_HEADER_PATH: ':path', HTTP2_HEADER_SCHEME: ':scheme',
    HTTP2_HEADER_AUTHORITY: ':authority' });
  for (const name of ['accept', 'content-type', 'content-length', 'cookie', 'date', 'host', 'location', 'set-cookie', 'te', 'user-agent']) {
    h2constants['HTTP2_HEADER_' + name.toUpperCase().replaceAll('-', '_')] = name;
  }

  function h2fields(headers) {
    const pseudo = [], ordinary = [];
    for (const [key, raw] of Object.entries(headers)) {
      const name = key.toLowerCase();
      const fields = name.startsWith(':') ? pseudo : ordinary;
      for (const value of Array.isArray(raw) ? raw : [raw]) {
        if (value !== undefined) {
          const text = String(value);
          if (badValue.test(text)) throw invalid('Invalid HTTP/2 header value');
          fields.push(name, Buffer.from(text, 'latin1'));
        }
      }
    }
    return pseudo.concat(ordinary);
  }

  function h2headers(fields) {
    const headers = Object.create(null);
    for (let i = 0; i < fields.length; i += 2) {
      const [key, value] = [fields[i], fields[i + 1]];
      if (key === 'set-cookie') (headers[key] ??= []).push(value);
      else if (headers[key] === undefined) headers[key] = key === ':status' ? Number(value) : value;
      else headers[key] += (key === 'cookie' ? '; ' : ', ') + value;
    }
    return headers;
  }

  class Http2Stream extends builtins.stream.Duplex {
    constructor(session, id, end = false) {
      super({ allowHalfOpen: true, autoDestroy: true });
      this.session = session;
      this.id = id;
      this.rstCode = 0;
      this._inbound = [];
      this._wanted = false;
      this._ended = end;
      this._wireClosed = false;
      this._ready = Promise.resolve(id);
    }

    async *[Symbol.asyncIterator]() {
      yield* super[Symbol.asyncIterator]();
      if (this._cancelledRead) throw error('ERR_STREAM_PREMATURE_CLOSE', 'Premature close');
    }

    _read() {
      this._wanted = true;
      this._pump();
    }

    _pump() {
      while (this._wanted && this._inbound.length && !this.destroyed) {
        const [chunk, tag] = this._inbound.shift();
        this._wanted = !chunk.byteLength || this.push(h2Buffer(chunk));
        this.session._credit(tag);
      }
      if (this._ended && !this._inbound.length && !this._eof && !this.destroyed) {
        this._eof = true;
        this.push(null);
      }
    }

    _operation(op, payload, end, code) {
      return this._ready.then(id => this.session._call(op, id, payload, end, code));
    }

    _write(chunk, encoding, callback) {
      if (this._uploadStopped) return callback();
      this._sendHeaders().then(() => this._operation('data', chunk, false)).then(() => callback(), callback);
    }

    _sendHeaders() { return Promise.resolve(); }

    _final(callback) {
      this._sendHeaders().then(() => {
        if (this._sentEnd || this._uploadStopped) return;
        if (this._waitForTrailers) {
          this._wantsTrailers = true;
          return new Promise((resolve, reject) => {
            this._finishTrailers = [resolve, reject];
            this.emit('wantTrailers');
          });
        }
        this._sentEnd = true;
        return this._operation('data', Buffer.alloc(0), true);
      }).then(() => callback(), callback);
    }

    sendTrailers(headers) {
      if (!this._wantsTrailers || this._sentEnd) throw h2Error('HTTP/2 trailers are not ready');
      const fields = h2fields(headers);
      this._sentEnd = true;
      const [resolve, reject] = this._finishTrailers;
      this._operation('trailers', fields).then(resolve, reject);
    }

    close(code = 0, callback) {
      if (this.destroyed || (this._explicitReset && code === 0)) return;
      if (typeof callback === 'function') this.once('close', callback);
      this.rstCode = code;
      this._explicitReset = true;
      if (code === 0 && this.writableEnded && !this.writableFinished) {
        this.once('finish', () => this.destroy());
      } else {
        this.destroy();
      }
    }

    _destroy(err, callback) {
      for (const [, tag] of this._inbound.splice(0)) this.session._credit(tag);
      this._finishTrailers?.[1](err ?? h2Error('HTTP/2 stream closed'));
      const reset = !this._wireClosed && !this.session.destroyed
        ? this._operation('reset', undefined, false, this._explicitReset ? this.rstCode : (err ? 2 : 8))
        : Promise.resolve();
      reset.then(() => callback(err), () => callback(err));
    }
  }

  class ServerHttp2Stream extends Http2Stream {
    constructor(session, id, end) {
      super(session, id, end);
      this.on('error', () => {});
    }

    respond(headers = {}, options = {}) {
      if (this.headersSent) throw error('ERR_HTTP2_HEADERS_SENT', 'HTTP/2 headers already sent');
      const fields = h2fields({ ':status': 200, ...headers });
      this.headersSent = true;
      this._waitForTrailers = Boolean(options.waitForTrailers);
      this._sentEnd = Boolean(options.endStream);
      this._response = this._operation('respond', fields, this._sentEnd);
      this._response.catch(err => this.destroy(err));
      if (this._sentEnd) this.end();
    }

    _sendHeaders() {
      if (!this.headersSent) this.respond();
      return this._response;
    }

    additionalHeaders(headers) {
      if (this.headersSent) throw h2Error('HTTP/2 response already sent');
      this._operation('respond', h2fields(headers), false).catch(err => this.destroy(err));
    }
  }

  class ClientHttp2Stream extends Http2Stream {
    write(chunk, encoding, callback) {
      if (!this._uploadStopped) return super.write(chunk, encoding, callback);
      if (typeof encoding === 'function') callback = encoding;
      if (this.destroyed) {
        if (typeof callback === 'function') {
          process.nextTick(callback, error('ERR_STREAM_DESTROYED', 'Cannot call write after a stream was destroyed'));
        }
        return false;
      }
      if (typeof callback === 'function') process.nextTick(callback);
      return true;
    }

    end(chunk, encoding, callback) {
      if (!this._uploadStopped) return super.end(chunk, encoding, callback);
      if (typeof chunk === 'function') callback = chunk;
      else if (typeof encoding === 'function') callback = encoding;
      if (this.destroyed) {
        if (typeof callback === 'function') {
          process.nextTick(callback, error('ERR_STREAM_DESTROYED', 'Cannot call end after a stream was destroyed'));
        }
        return this;
      }
      if (!this.writableEnded) return super.end(callback);
      if (typeof callback === 'function') process.nextTick(callback);
      return this;
    }
  }

  class Http2Session extends builtins.events {
    constructor(socket, server, origin) {
      super();
      this.socket = socket;
      this.type = server ? 0 : 1;
      this.encrypted = Boolean(socket.encrypted);
      this.alpnProtocol = this.encrypted ? undefined : 'h2c';
      this.connecting = !server;
      this.closed = false;
      this.destroyed = false;
      this._server = server;
      this._origin = origin;
      this._streams = new Map();
      this._pending = new Set();
      this._ready = new Promise((resolve, reject) => { this._resolve = resolve; this._reject = reject; });
      this._ready.catch(() => {});
      socket.on('error', err => this.destroy(err));
      socket.once('close', () => {
        if (!this.destroyed) this.destroy();
      });
    }

    _attach() {
      if (this.destroyed) return;
      try {
        if (this.encrypted && this.socket.alpnProtocol !== 'h2') {
          throw error('ERR_HTTP2_ERROR', 'TLS did not negotiate HTTP/2');
        }
        this.alpnProtocol = this.encrypted ? 'h2' : 'h2c';
        this._id = h2call('attach', this.socket._id, Boolean(this._server));
        this.socket._id = null;
        this.connecting = false;
        this._resolve();
        this._receive().catch(err => this.destroy(err));
        this.emit('connect', this, this.socket);
        this._maybeClose();
      } catch (err) {
        this.destroy(err);
      }
    }

    _call(op, id, value, end, code) {
      return this._ready.then(() => h2call(op, this._id, id, value, end, code));
    }

    _credit(tag) {
      if (!this.destroyed) h2call('credit', this._id, tag);
    }

    request(headers = {}, options = {}) {
      if (this.type === 0 || this.closed || this.destroyed) throw error('ERR_HTTP2_INVALID_SESSION', 'HTTP/2 session is closed');
      const method = headers[':method'] ?? 'GET';
      const pseudo = method === 'CONNECT'
        ? { ':method': method, ':authority': this._origin.host }
        : { ':method': method, ':scheme': this._origin.protocol.slice(0, -1),
          ':authority': this._origin.host, ':path': '/' };
      const fields = h2fields({ ...pseudo, ...headers });
      const end = options.endStream ?? ['GET', 'HEAD', 'DELETE'].includes(method);
      const stream = new ClientHttp2Stream(this);
      stream._sentEnd = Boolean(end);
      stream._waitForTrailers = Boolean(options.waitForTrailers);
      this._pending.add(stream);
      stream._ready = this._call('open', 0, fields, end).then(id => {
        stream.id = id;
        this._pending.delete(stream);
        this._streams.set(id, stream);
        stream.emit('ready');
        return id;
      });
      stream._ready.catch(err => stream.destroy(err));
      stream.once('close', () => { this._pending.delete(stream); this._maybeClose(); });
      if (end) stream.end();
      return stream;
    }

    async _receive() {
      while (!this.destroyed) {
        const event = await h2call('next', this._id);
        if (this.destroyed) return;
        if (event === null) {
          for (const stream of this._streams.values()) {
            if (!stream.destroyed) stream.destroy(h2Error('HTTP/2 connection closed before stream completion'));
          }
          return this.destroy();
        }
        const [type, id, value, end, tag] = event;
        let stream = this._streams.get(id);
        if (type === 0) {
          const headers = h2headers(value);
          if (!stream && this._server) {
            stream = new ServerHttp2Stream(this, id, end);
            stream._headOnly = headers[':method'] === 'HEAD';
            this._streams.set(id, stream);
            this.emit('stream', stream, headers, Number(end), value);
            this._server.emit('stream', stream, headers, Number(end), value);
            const checkContinue = headers.expect === '100-continue' && this._server.listenerCount('checkContinue');
            if (checkContinue || this._server.listenerCount('request')) {
              const request = new Http2ServerRequest(stream, headers, value);
              const response = new Http2ServerResponse(stream);
              response.once('finish', () => {
                if (request.readableFlowing === null && !request.readableDidRead && !request.listenerCount('readable')) {
                  request.resume();
                }
              });
              if (checkContinue) {
                this._server.emit('checkContinue', request, response);
              } else {
                if (headers.expect === '100-continue') response.writeContinue();
                this._server.emit('request', request, response);
              }
            }
          } else if (stream) {
            stream.emit(headers[':status'] < 200 ? 'headers' : 'response', headers, Number(end), value);
            if (headers[':status'] === 100) stream.emit('continue');
          }
          if (stream && end) { stream._ended = true; stream._pump(); }
        } else if (type === 1) {
          if (!stream || stream.destroyed) this._credit(tag);
          else {
            stream._inbound.push([value, tag]);
            stream._ended ||= end;
            stream._pump();
          }
        } else if (type === 2 && stream) {
          stream.emit('trailers', h2headers(value), 1, value);
          stream._ended = true;
          stream._pump();
        } else if ((type === 3 || type === 4) && stream) {
          this._streams.delete(id);
          stream._wireClosed = true;
          if (type === 3) {
            stream.rstCode = value;
            if (this.type === 1 && value === 0 && stream._ended) {
              stream._uploadStopped = true;
              stream._finishTrailers?.[0]();
              stream.end();
            } else {
              stream._cancelledRead = value === 8 && !stream._ended;
              if (!stream._ended || (this._server && value !== 0 && !stream.writableEnded)) {
                stream.emit('aborted');
              }
              stream.destroy(value && value !== 8 ? h2Error('Stream reset with code ' + value) : undefined);
            }
          }
          this._maybeClose();
        } else if (type === 5) {
          this.closed = true;
          for (const [sid, item] of this._streams) {
            if (this.type === 1 && sid > id) {
              this._streams.delete(sid);
              item._wireClosed = true;
              item.destroy(h2Error('Stream not processed before GOAWAY'));
            }
          }
          this.emit('goaway', value, id, h2Buffer(end));
          this._maybeClose();
        }
      }
    }

    _maybeClose() {
      if (this.closed && !this.destroyed && !this._streams.size && !this._pending.size && !this._closing) {
        this._closing = true;
        this._call('goaway', 0, Buffer.alloc(0), false, 0).catch(err => this.destroy(err));
      }
    }

    goaway(code = 0, lastStreamID = 0, opaqueData = Buffer.alloc(0)) {
      this.closed = true;
      this._closing = true;
      this._call('goaway', lastStreamID, opaqueData, false, code).catch(err => this.destroy(err));
    }

    close(callback) {
      if (typeof callback === 'function') this.once('close', callback);
      this.closed = true;
      this._maybeClose();
    }

    destroy(err) {
      if (this.destroyed) return;
      this.destroyed = this.closed = true;
      this.connecting = false;
      this._reject(err ?? h2Error('HTTP/2 session closed'));
      if (this._id !== undefined) h2call('destroy', this._id);
      this.socket.destroy();
      for (const stream of [...this._streams.values(), ...this._pending]) stream.destroy(err);
      this._streams.clear();
      this._pending.clear();
      process.nextTick(() => {
        if (err) this.emit('error', err);
        this.emit('close');
      });
    }
  }

  class Http2ServerRequest extends builtins.stream.Readable {
    constructor(stream, headers, rawHeaders) {
      super();
      this.stream = stream;
      this.headers = headers;
      this.rawHeaders = rawHeaders;
      this.httpVersion = '2.0';
      this.httpVersionMajor = 2;
      this.httpVersionMinor = 0;
      this.method = headers[':method'];
      this.url = headers[':path'];
      this.authority = headers[':authority'];
      this.scheme = headers[':scheme'];
      this.socket = stream.session.socket;
      this.trailers = Object.create(null);
      this.rawTrailers = [];
      this.complete = false;
      this.on('error', () => {});
      stream.on('readable', () => this._pull());
      stream.on('end', () => { this.complete = true; this.push(null); });
      stream.on('trailers', (trailers, _, raw) => { this.trailers = trailers; this.rawTrailers = raw; });
      const abort = () => {
        if (this.aborted) return;
        this.aborted = true;
        this.emit('aborted');
        if (!this.complete) this.destroy(error('ERR_STREAM_PREMATURE_CLOSE', 'Premature close'));
      };
      stream.on('aborted', abort);
      stream.on('close', () => { if (!this.complete) abort(); });
    }

    _pull() {
      while (this._reading) {
        const chunk = this.stream.read();
        if (chunk === null) break;
        this._reading = this.push(chunk);
      }
    }

    _read() { this._reading = true; this._pull(); }
  }

  class Http2ServerResponse extends Writable {
    constructor(stream) {
      super();
      this.stream = stream;
      this.socket = stream.session.socket;
      this.statusCode = 200;
      this._headers = Object.create(null);
      this.on('error', () => {});
      stream.on('close', () => { if (!this.writableFinished) this.destroy(); });
    }

    get headersSent() { return Boolean(this.stream.headersSent); }
    getHeader(name) { return this._headers[name.toLowerCase()]; }
    getHeaderNames() { return Object.keys(this._headers); }
    getHeaders() { return { ...this._headers }; }
    hasHeader(name) { return Object.hasOwn(this._headers, name.toLowerCase()); }
    removeHeader(name) {
      if (this.headersSent) throw error('ERR_HTTP2_HEADERS_SENT', 'HTTP/2 headers already sent');
      delete this._headers[name.toLowerCase()];
    }
    setHeader(name, value) {
      if (this.headersSent) throw error('ERR_HTTP2_HEADERS_SENT', 'HTTP/2 headers already sent');
      this._headers[name.toLowerCase()] = value;
      return this;
    }
    writeHead(status, headers) {
      this.statusCode = status;
      for (const [name, value] of Object.entries(headers ?? {})) this.setHeader(name, value);
      const endStream = this.stream._headOnly || [204, 304].includes(status);
      this.stream.respond({ ...this._headers, ':status': status }, { endStream });
      return this;
    }
    addTrailers(headers) { this._trailers = { ...this._trailers, ...headers }; }
    writeContinue() {
      if (this.headersSent || this.stream.destroyed) return false;
      this.stream.additionalHeaders({ ':status': 100 });
      return true;
    }
    flushHeaders() { if (!this.headersSent) this.writeHead(this.statusCode); }
    _write(chunk, encoding, callback) {
      try {
        this.flushHeaders();
        if (![204, 304].includes(this.statusCode) && !this.stream._headOnly) this.stream.write(chunk, encoding, callback);
        else callback();
      } catch (err) { callback(err); }
    }
    _final(callback) {
      try {
        this.flushHeaders();
        if (this._trailers && !this.stream._sentEnd) {
          this.stream._waitForTrailers = true;
          this.stream.once('wantTrailers', () => this.stream.sendTrailers(this._trailers));
        }
        if (this.stream.writableFinished) callback();
        else this.stream.end(callback);
      }
      catch (err) { callback(err); }
    }
    _destroy(err, callback) {
      if (!this.writableFinished) this.stream.destroy(err);
      callback(err);
    }
  }

  function http2Server(Base, secure) {
    return class extends Base {
      #http1Idle = new Set();
      keepAliveTimeout = 5000;
      constructor(options, listener) {
        if (typeof options === 'function') { listener = options; options = {}; }
        options ??= {};
        super({ ...options, allowHalfOpen: Boolean(options.allowHTTP1),
          ...(secure ? { ALPNProtocols: options.allowHTTP1 ? ['h2', 'http/1.1'] : ['h2'] } : {}),
          pauseOnConnect: true });
        if (listener) this.on('request', listener);
        this.on(secure ? 'secureConnection' : 'connection', socket => {
          if (secure && socket.alpnProtocol !== 'h2') {
            if (options.allowHTTP1) {
              attachHttp1.call(this, socket, this.#http1Idle);
            } else {
              const handled = this.emit('unknownProtocol', socket);
              if (!handled) socket.destroy();
            }
            return;
          }
          const session = new Http2Session(socket, this);
          session.on('error', err => this.emit('sessionError', err, session));
          session._attach();
          if (!session.destroyed) this.emit('session', session);
        });
      }

      close(callback) {
        super.close(callback);
        for (const socket of this.#http1Idle) socket.destroy();
        return this;
      }
    };
  }

  const Http2Server = http2Server(net.Server, false);
  const Http2SecureServer = http2Server(tls.Server, true);
  builtins.http2 = {
    constants: h2constants, Http2ServerRequest, Http2ServerResponse,
    createServer: (options, listener) => new Http2Server(options, listener),
    createSecureServer: (options, listener) => new Http2SecureServer(options, listener),
    connect(input, options, listener) {
      if (typeof options === 'function') { listener = options; options = {}; }
      options ??= {};
      const url = new URL(input);
      const secure = url.protocol === 'https:';
      if (!secure && url.protocol !== 'http:') throw invalid('Invalid HTTP/2 protocol');
      const hostname = unbracket(url.hostname);
      const address = { host: hostname, port: Number(url.port) || (secure ? 443 : 80) };
      const socket = secure
        ? tls.connect({ ...address, ...(net.isIP(hostname) ? {} : { servername: hostname }), ...options, ALPNProtocols: ['h2'] })
        : net.connect({ ...address, ...options });
      const session = new Http2Session(socket, null, url);
      if (listener) session.once('connect', listener);
      socket.once(secure ? 'secureConnect' : 'connect', () => session._attach());
      return session;
    },
  };
  let useProxy = process.env.NODE_USE_ENV_PROXY === '1';
  for (let i = 0; i < process.execArgv.length; i++) {
    const flag = process.execArgv[i];
    if (['-e', '--eval', '-pe', '--input-type'].includes(flag)) { i++; continue; }
    if (flag === '--use-env-proxy') useProxy = true;
    if (flag === '--no-use-env-proxy') useProxy = false;
  }
  if (useProxy) {
    try {
      setGlobalProxyFromEnv();
      startupConfig = globalConfig;
    }
    catch (reason) {
      throw new TypeError('[' + reason.code + '] ' + reason.message);
    }
  }
  return () => globalConfig;
})
