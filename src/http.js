(function (host, builtins, validateAbortOptions, abortError, onAbort) {
  'use strict';

  const { net, process } = builtins;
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

  function parseHeaders(lines) {
    const headers = Object.create(null);
    const rawHeaders = [];
    for (const line of lines) {
      const colon = line.indexOf(':');
      const name = line.slice(0, colon).toLowerCase();
      const value = line.slice(colon + 1).replace(/^[ \t]+|[ \t]+$/g, '');
      if (colon < 1 || !token.test(name) || badValue.test(value)) throw error('HPE_INVALID_HEADER_TOKEN', 'Invalid HTTP header');
      rawHeaders.push(line.slice(0, colon), value);
      if (name === 'set-cookie') (headers[name] ??= []).push(value);
      else if (Object.hasOwn(headers, name)) {
        if (name === 'content-length' || name === 'host') throw error('HPE_INVALID_HEADER_TOKEN', 'Duplicate HTTP header');
        headers[name] += ', ' + value;
      } else headers[name] = value;
    }
    if (headers['transfer-encoding'] !== undefined &&
        (headers['content-length'] !== undefined || headers['transfer-encoding'].toLowerCase() !== 'chunked')) {
      throw error('HPE_UNEXPECTED_CONTENT_LENGTH', 'Unsupported HTTP message framing');
    }
    if (headers['content-length'] !== undefined &&
        (!/^\d+$/.test(headers['content-length']) || !Number.isSafeInteger(+headers['content-length']))) {
      throw error('HPE_INVALID_CONTENT_LENGTH', 'Invalid Content-Length');
    }
    return { headers, rawHeaders };
  }

  const crlf = Buffer.from('\r\n');
  const separator = Buffer.from('\r\n\r\n');
  const hangUp = () => error('ECONNRESET', 'socket hang up');
  const bodyComplete = Symbol('bodyComplete');

  function receive(socket, request, onHead, onError, emptyBody = false) {
    let pending = Buffer.alloc(0);
    let message;
    let length;
    let chunked = false;
    let trailers = false;
    let chunk = null;
    let suffix = false;
    let finished = false;
    const consume = (size) => {
      const data = pending.subarray(0, size);
      pending = pending.subarray(size);
      return data;
    };
    const cleanup = () => {
      if (finished) return;
      finished = true;
      socket.removeListener('data', read);
      socket.removeListener('end', ended);
      socket.removeListener('error', failed);
      socket.removeListener('close', closed);
    };
    function finish() {
      cleanup();
      if (message) {
        message[bodyComplete] = true;
        message.end();
        message.emit(bodyComplete);
      }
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
    function ended() {
      if (message && length === Infinity && !chunked) finish();
      else failed(hangUp());
    }
    function read(data) {
      pending = pending.length ? Buffer.concat([pending, data]) : data;
      try {
        if (!message) {
          const end = pending.indexOf(separator);
          if ((end < 0 ? pending.length : end) > 16 * 1024) throw error('HPE_HEADER_OVERFLOW', 'HTTP headers are too large');
          if (end < 0) return;
          const [start, ...lines] = consume(end + 4).toString('latin1').slice(0, -4).split('\r\n');
          const parts = request ? /^(\S+) ([^\x00-\x20\x7f]+) HTTP\/(1\.[01])$/.exec(start) :
            /^HTTP\/(1\.[01]) ([1-9]\d\d)(?: ([\t\x20-\x7e\x80-\xff]*))?$/.exec(start);
          if (!parts || (request && !token.test(parts[1]))) throw error('HPE_INVALID_CONSTANT', 'Invalid HTTP start line');
          const { headers, rawHeaders } = parseHeaders(lines);
          if (!request && +parts[2] >= 100 && +parts[2] < 200 && +parts[2] !== 101) {
            if (pending.length) read(Buffer.alloc(0));
            return;
          }
          const noBody = emptyBody || (!request && [101, 204, 304].includes(+parts[2]));
          chunked = !noBody && headers['transfer-encoding'] !== undefined;
          length = noBody ? 0 : +(headers['content-length'] ?? (request ? 0 : Infinity));
          if (request && parts[1] === 'CONNECT') cleanup();
          try { message = onHead(parts, headers, pending, rawHeaders); }
          catch (reason) {
            cleanup();
            socket.destroy();
            queueMicrotask(() => { throw reason; });
            return;
          }
          if (finished) return;
        }
        if (!chunked) {
          const size = Math.min(length, pending.length);
          if (size) message.write(consume(size));
          length -= size;
          if (length === 0) finish();
          return;
        }
        while (pending.length) {
          if (trailers) {
            if (pending.indexOf(crlf) === 0 || pending.indexOf(separator) >= 0) { finish(); return; }
            if (pending.length > 16 * 1024) throw error('HPE_HEADER_OVERFLOW', 'HTTP trailers are too large');
            return;
          }
          if (suffix) {
            if (pending.length < 2) return;
            if (!consume(2).equals(crlf)) throw error('HPE_INVALID_CHUNK_SIZE', 'Invalid HTTP chunk delimiter');
            suffix = false;
          }
          if (chunk === null) {
            const end = pending.indexOf(crlf);
            if (end < 0 && pending.length < 1024) return;
            const line = end < 0 ? '' : consume(end + 2).toString('latin1').slice(0, -2);
            const size = /^([a-f0-9]+)(?:;[\t\x20-\x7e]*)?$/i.exec(line);
            chunk = size ? parseInt(size[1], 16) : NaN;
            if (!Number.isSafeInteger(chunk)) throw error('HPE_INVALID_CHUNK_SIZE', 'Invalid HTTP chunk size');
            if (chunk === 0) { trailers = true; continue; }
          }
          const size = Math.min(chunk, pending.length);
          if (size) message.write(consume(size));
          chunk -= size;
          if (chunk !== 0) return;
          chunk = null;
          suffix = true;
        }
      } catch (reason) { failed(reason); }
    }
    socket.on('data', read);
    socket.once('end', ended);
    socket.once('error', failed);
    socket.once('close', closed);
    return cleanup;
  }

  class IncomingMessage extends PassThrough {
    aborted = false;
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
    chunks = [];
    headersSent = false;
    headers = new Headers();
    _write(data, encoding, callback) { this.chunks.push(Buffer.from(data)); callback(); }
    setHeader(name, value) { this.headers.set(name, value); return this; }
    getHeader(name) { return this.headers.get(name); }
    hasHeader(name) { return this.headers.has(name); }
    removeHeader(name) { this.headers.delete(name); }
    getHeaders() { return this.headers.object(); }
  }

  const statuses = {
    200: 'OK', 201: 'Created', 202: 'Accepted', 204: 'No Content', 301: 'Moved Permanently',
    302: 'Found', 304: 'Not Modified', 400: 'Bad Request', 401: 'Unauthorized',
    403: 'Forbidden', 404: 'Not Found', 405: 'Method Not Allowed', 407: 'Proxy Authentication Required',
    500: 'Internal Server Error', 502: 'Bad Gateway', 503: 'Service Unavailable',
  };

  class ServerResponse extends OutgoingMessage {
    statusCode = 200;
    sendDate = true;
    constructor(req) { super(); this.req = req; this.socket = req.socket; }
    _destroy(reason, callback) {
      if (!this.writableFinished) this.socket.destroy();
      callback(reason);
    }
    writeHead(status, message, headers) {
      if (typeof message !== 'string') { headers = message; message = undefined; }
      if (!Number.isInteger(status) || status < 100 || status > 999) throw error('ERR_HTTP_INVALID_STATUS_CODE', 'Invalid status code', RangeError);
      if (message && badValue.test(message)) throw error('ERR_INVALID_CHAR', 'Invalid status message', TypeError);
      this.statusCode = status;
      this.statusMessage = message;
      for (const [name, value] of Object.entries(new Headers(headers).object())) this.setHeader(name, value);
      return this;
    }
    _final(callback) {
      const body = Buffer.concat(this.chunks);
      const status = this.statusCode;
      const message = this.statusMessage ?? statuses[status] ?? 'Unknown';
      if (!Number.isInteger(status) || status < 100 || status > 999 || badValue.test(message)) {
        callback(error('ERR_HTTP_INVALID_STATUS_CODE', 'Invalid HTTP response status line'));
        return;
      }
      this.headers.delete('transfer-encoding');
      this.headers.set('connection', 'close');
      const hasBody = this.req.method !== 'HEAD' && this.statusCode >= 200 && ![204, 304].includes(this.statusCode);
      if (hasBody) this.headers.set('content-length', body.length);
      if (this.sendDate && !this.headers.has('date')) this.headers.set('date', new Date().toUTCString());
      this.headersSent = true;
      const start = 'HTTP/1.1 ' + status + ' ' + message + '\r\n';
      this.socket.end(Buffer.concat([Buffer.from(start + this.headers.lines() + '\r\n', 'latin1'),
        hasBody ? body : Buffer.alloc(0)]), (reason) => {
        callback(reason);
        if (!reason && this.req.readableFlowing === null && !this.req.readableDidRead) this.req.resume();
        if (reason || this.req[bodyComplete]) this.socket.destroy();
        else this.req.once(bodyComplete, () => this.socket.destroy());
      });
    }
  }

  class Server extends net.Server {
    constructor(listener) {
      super({ allowHalfOpen: true });
      if (listener) this.on('request', listener);
      this.on('connection', (socket) => {
        const receiveError = (reason) => {
          if (!this.emit('clientError', reason, socket)) socket.destroy();
        };
        receive(socket, true, ([, method, url, version], headers, head, rawHeaders) => {
          const req = Object.assign(new IncomingMessage(socket, headers, rawHeaders), { method, url, httpVersion: version });
          if (method === 'CONNECT') {
            socket.pause();
            if (!this.emit('connect', req, socket, head)) socket.destroy();
            return;
          }
          this.emit('request', req, new ServerResponse(req));
          return req;
        }, receiveError);
      });
    }
  }

  class Agent extends builtins.events {
    #active = new Map();
    #waiting = new Map();
    #sockets = new Set();
    constructor(options = {}, protocol = 'http:') {
      super();
      this.config = options.proxyEnv === undefined ? startupConfig : proxyConfig(options.proxyEnv ?? {}, false);
      this.protocol = protocol;
      this.keepAlive = options.keepAlive ?? false;
      this.maxSockets = options.maxSockets ?? Infinity;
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
    destroy() { for (const socket of this.#sockets) socket.destroy(); }
  }

  let globalConfig;
  let startupConfig;
  const httpAgent = new Agent({ keepAlive: true });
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
    const agent = options.agent === false ? new Agent({ proxyEnv: null }, protocol) : options.agent ?? builtins.http.globalAgent;
    if (!(agent instanceof Agent)) throw error('ERR_INVALID_ARG_TYPE', 'agent must be an Agent', TypeError);
    const proxy = selectProxy(agent === httpAgent ? globalConfig : agent.config, protocol, hostname, port);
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
    return { options, callback, hostname, port, proxy, agent, protocol, method, path, headers };
  }

  class ClientRequest extends OutgoingMessage {
    #config;
    #socket;
    #connected;
    #removeAbort;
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
    }
    _destroy(reason, callback) {
      this.#removeAbort?.();
      this.#socket?.destroy();
      callback(reason);
    }
    #connect(resolve) {
      const { options, hostname, port, proxy, agent, protocol } = this.#config;
      if (this.destroyed) { resolve(null); return; }
      if (protocol !== 'http:' || (proxy && proxy.protocol !== 'http:')) {
        this.destroy(error('ERR_NOT_IMPLEMENTED', 'TLS HTTP connections are not implemented'));
        resolve(null);
        return;
      }
      const name = agent.getName({ hostname, port });
      const connectTo = proxy ? unbracket(proxy.hostname) : hostname;
      const connectPort = proxy ? +(proxy.port || 80) : port;
      agent.enqueue(name, () => {
        if (this.destroyed) { agent.done(name); resolve(null); return; }
        const socket = this.#socket = net.connect({
          host: connectTo, port: connectPort, lookup: proxy ? undefined : options.lookup, allowHalfOpen: true,
        });
        agent.track(socket);
        this.socket = this.connection = socket;
        socket.once('close', () => { this.#removeAbort?.(); agent.done(name); resolve(null); });
        this.emit('socket', socket);
        const timeout = options.timeout ?? agent.timeout;
        if (timeout) socket.setTimeout(timeout, () => this.emit('timeout'));
        receive(socket, false, ([, version, status, text], headers, _head, rawHeaders) => {
          const response = Object.assign(new IncomingMessage(socket, headers, rawHeaders), {
            httpVersion: version, statusCode: +status, statusMessage: text ?? '',
          });
          response.once('end', () => this.#removeAbort?.());
          response.once('finish', () => socket.destroy());
          if (!this.emit('response', response)) response.resume();
          return response;
        }, (reason) => {
          if (!(reason instanceof AggregateError)) {
            if (reason.code === 'ECONNREFUSED') reason = error(reason.code, 'connect ECONNREFUSED ' + connectTo + ':' + connectPort);
            if (reason.code === 'ECONNRESET') reason = hangUp();
          }
          this.destroy(reason);
        }, this.method === 'HEAD');
        socket.once('connect', () => resolve(socket));
      });
    }
    _final(callback) {
      this.#connected.then((socket) => {
        if (!socket || this.destroyed) { callback(); return; }
        const { proxy, agent, method, path, protocol, hostname, port } = this.#config;
        const body = Buffer.concat(this.chunks);
        const headers = this.headers;
        if (proxy && protocol === 'http:' && method !== 'CONNECT' && !(method === 'OPTIONS' && path === '*') &&
            (!headers.has('host') || !matchAuthority(headers.get('host'), protocol, hostname, port))) {
          throw invalid('Host header must match the request authority');
        }
        const connection = agent.keepAlive || Number.isFinite(agent.maxSockets) ? 'keep-alive' : 'close';
        if (!headers.has('connection')) headers.set('connection', connection);
        if (proxy) {
          if (!headers.has('proxy-connection')) headers.set('proxy-connection', connection);
          if ((proxy.username || proxy.password) && !headers.has('proxy-authorization')) {
            const credentials = decodeURIComponent(proxy.username) + ':' + decodeURIComponent(proxy.password);
            headers.set('proxy-authorization', 'Basic ' + Buffer.from(credentials).toString('base64'));
          }
        }
        headers.delete('transfer-encoding');
        if (body.length || headers.has('content-length') || ['POST', 'PUT', 'PATCH'].includes(method)) {
          headers.set('content-length', body.length);
        }
        this.headersSent = true;
        const head = method + ' ' + path + ' HTTP/1.1\r\n' + headers.lines() + '\r\n';
        socket.write(Buffer.concat([Buffer.from(head, 'latin1'), body]), callback);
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
    createServer: (options, listener) => new Server(typeof options === 'function' ? options : listener),
    setGlobalProxyFromEnv,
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
