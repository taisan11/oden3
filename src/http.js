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
      if (Array.isArray(input)) {
        const pairs = Array.isArray(input[0]);
        for (let i = 0; i < input.length; i += pairs ? 1 : 2) {
          if (pairs && !Array.isArray(input[i])) {
            throw invalid('Each header must be an array when headers is passed as an array of pairs');
          }
          const [name, value] = pairs ? input[i] : [input[i], input[i + 1]];
          if (checkHost && String(name).toLowerCase() === 'host' && this.has('host')) {
            throw invalid('Headers must not contain duplicate Host headers');
          }
          this.set(name, value);
        }
      } else if (input) {
        for (const [name, value] of Object.entries(input)) {
          if (checkHost && name.toLowerCase() === 'host' && this.has('host')) {
            throw invalid('Headers must not contain duplicate Host headers');
          }
          this.set(name, value);
        }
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
    lines() {
      return Array.from(this.#entries.values(), ([name, value]) =>
        [].concat(value).map((value) => name + ': ' + value + '\r\n').join('')).join('');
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
          try { head = host('http', 'parseHead', pending, request); }
          catch (cause) {
            throw error(cause.message.includes('too large') ? 'HPE_HEADER_OVERFLOW' : 'HPE_INVALID_CONSTANT', cause.message);
          }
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
      this._head = Buffer.from(start + headers.lines() + '\r\n', 'latin1');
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
      this.socket.write('HTTP/1.1 100 Continue\r\n\r\n', callback);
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
        start = 'HTTP/' + (this.req.httpVersion ?? '1.1') + ' ' + status + ' ' + message + '\r\n';
      }
      this._frame(start, this.socket, data, final, callback);
    }
    _write(data, encoding, callback) { this._send(data, false, callback); }
    _final(callback) { this._send(empty, true, callback); }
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
      this.on(secure ? 'secureConnection' : 'connection', (socket) => {
        let idleTimer;
        const leaveIdle = () => {
          this.#idle.delete(socket);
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
          this.#idle.add(socket);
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
      });
    }
    close(callback) {
      super.close(callback);
      for (const socket of this.#idle) socket.destroy();
      return this;
    }
  };
  class Server extends httpServer(net.Server, false) {}
  class HttpsServer extends httpServer(tls.Server, true) {}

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
        socket.removeListener('end', discard);
        socket.removeListener('data', discard);
        socket.removeListener('error', discard);
        free.splice(free.indexOf(entry), 1);
        if (!free.length) this.#free.delete(name);
      };
      const timer = setTimeout(discard, this.timeout > 0 ? this.timeout : 4000);
      timer.unref();
      const entry = { socket, remove };
      free.push(entry);
      this.#free.set(name, free);
      socket.once('close', remove);
      socket.once('end', discard);
      socket.once('data', discard);
      socket.once('error', discard);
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
      if (/^[a-z][a-z0-9+.-]*:\/\//i.test(path)) {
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
      headers.set('host', auth);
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
      this._storeHead(method + ' ' + path + ' HTTP/1.1\r\n');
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
    _write(data, encoding, callback) { this._send(data, false, callback); }
    _final(callback) { this._send(empty, true, callback); }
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
  builtins.http2 = {
    Http2ServerResponse: class Http2ServerResponse {
      constructor() { throw error('ERR_NOT_IMPLEMENTED', 'HTTP/2 servers are not supported'); }
    },
    createSecureServer() { throw error('ERR_NOT_IMPLEMENTED', 'HTTP/2 servers are not supported'); },
  };
  let useProxy = process.env.NODE_USE_ENV_PROXY === '1';
  for (let i = 0; i < process.execArgv.length; i++) {
    const flag = process.execArgv[i];
    if (flag === '-e' || flag === '--eval') { i++; continue; }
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
