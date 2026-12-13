(function (host, web, getProxyConfig) {
  'use strict';

  const { onAbort, blobBytes, percentDecode, join, view, utf8 } = web;
  const token = /^[!#$%&'*+\-.^_\x60|~0-9a-zA-Z]+$/;
  const headers = new WeakMap();
  const bodies = new WeakMap();
  const requests = new WeakMap();
  const responses = new WeakMap();
  const bytestring = (value) => {
    const text = String(value);
    if (/[^\x00-\xff]/.test(text)) throw new TypeError('Expected a ByteString');
    return text;
  };
  function headerName(value) {
    const name = bytestring(value).toLowerCase();
    if (!token.test(name)) throw new TypeError('Invalid header name');
    return name;
  }
  function headerValue(value) {
    const text = bytestring(value).replace(/^[\t\r\n ]+|[\t\r\n ]+$/g, '');
    if (/[\r\n\0]/.test(text)) throw new TypeError('Invalid header value');
    return text;
  }
  class Headers {
    constructor(init) {
      headers.set(this, { pairs: [], guard: 'none' });
      if (init === undefined) return;
      if (init instanceof Headers) {
        headers.get(this).pairs = headers.get(init).pairs.map((pair) => pair.slice());
      } else if (init !== null && typeof init === 'object') {
        if (init[Symbol.iterator]) {
          for (const item of init) {
            const pair = [...item];
            if (pair.length !== 2) throw new TypeError('Expected a header name/value pair');
            this.append(pair[0], pair[1]);
          }
        } else {
          for (const [name, value] of Object.entries(init)) this.append(name, value);
        }
      } else {
        throw new TypeError('Expected Headers, an object, or a sequence');
      }
    }
    append(name, value) {
      if (arguments.length < 2) throw new TypeError('Name and value are required');
      mutableHeaders(this).push([headerName(name), headerValue(value)]);
    }
    delete(name) {
      if (arguments.length === 0) throw new TypeError('Name is required');
      const key = headerName(name);
      headers.get(this).pairs = mutableHeaders(this).filter(([entry]) => entry !== key);
    }
    get(name) {
      if (arguments.length === 0) throw new TypeError('Name is required');
      const key = headerName(name);
      const pairs = headers.get(this).pairs;
      let result = null;
      for (let i = 0; i < pairs.length; i++) {
        const pair = pairs[i];
        if (pair[0] === key) result = result === null ? pair[1] : result + ', ' + pair[1];
      }
      return result;
    }
    getSetCookie() { return headers.get(this).pairs.filter(([name]) => name === 'set-cookie').map(([, value]) => value); }
    has(name) {
      if (arguments.length === 0) throw new TypeError('Name is required');
      return this.get(name) !== null;
    }
    set(name, value) {
      if (arguments.length < 2) throw new TypeError('Name and value are required');
      const key = headerName(name);
      const text = headerValue(value);
      const pairs = mutableHeaders(this).filter(([entry]) => entry !== key);
      pairs.push([key, text]);
      headers.get(this).pairs = pairs;
    }
    *entries() {
      const pairs = headers.get(this).pairs;
      if (pairs.length === 0) return;
      if (pairs.length === 1 && pairs[0][0] !== 'set-cookie') {
        const name = pairs[0][0];
        yield [name, this.get(name)];
        return;
      }
      const names = [...new Set(pairs.map(([name]) => name))].sort();
      for (const name of names) {
        if (name === 'set-cookie') for (const value of this.getSetCookie()) yield [name, value];
        else yield [name, this.get(name)];
      }
    }
    *keys() { for (const [key] of this) yield key; }
    *values() { for (const [, value] of this) yield value; }
    [Symbol.iterator]() { return this.entries(); }
    forEach(callback, thisArg) { for (const [key, value] of this) callback.call(thisArg, value, key, this); }
  }
  function mutableHeaders(object) {
    const state = headers.get(object);
    if (state.guard === 'immutable') throw new TypeError('Headers are immutable');
    return state.pairs;
  }
  function immutable(object) { headers.get(object).guard = 'immutable'; return object; }

  const { entries: headerEntries, get: headerGet, getSetCookie, [Symbol.iterator]: headerIterator } = Headers.prototype;
  function serverResponseHeaders(object) {
    const pairs = headers.get(object)?.pairs;
    if (pairs?.length <= 1 && object[Symbol.iterator] === headerIterator
        && object.entries === headerEntries && object.get === headerGet && object.getSetCookie === getSetCookie) {
      return pairs;
    }
    return Array.from(object, ([name, value]) => [
      name, typeof value === 'string' ? value : Buffer.from(value, 'latin1'),
    ]);
  }

  const normalizeLines = (text) => text.replace(/\r\n|\r|\n/g, '\r\n');
  const escapeName = (text) => text.replace(/[\r\n"]/g, (char) => '%' + char.charCodeAt(0).toString(16).padStart(2, '0').toUpperCase());
  function multipart(form) {
    const boundary = '----oden3-' + crypto.randomUUID();
    const parts = [];
    for (const [name, value] of form) {
      let header = '--' + boundary + '\r\nContent-Disposition: form-data; name="' + escapeName(normalizeLines(name)) + '"';
      if (value instanceof File) {
        header += '; filename="' + escapeName(value.name) + '"\r\nContent-Type: ' + (value.type || 'application/octet-stream');
      }
      parts.push(utf8(header + '\r\n\r\n'), value instanceof File ? blobBytes(value) : utf8(normalizeLines(value)), utf8('\r\n'));
    }
    parts.push(utf8('--' + boundary + '--\r\n'));
    return [join(parts), 'multipart/form-data; boundary=' + boundary];
  }
  const isDisturbed = (stream) => stream?._disturbed === true;
  function bodyInit(value) {
    if (value instanceof ReadableStream) {
      if (value.locked || isDisturbed(value)) throw new TypeError('Body stream is unusable');
      return [value, null];
    }
    if (value instanceof Blob) return [blobBytes(value), value.type || null];
    if (value instanceof FormData) return multipart(value);
    if (value instanceof URLSearchParams) return [utf8(value), 'application/x-www-form-urlencoded;charset=UTF-8'];
    if (ArrayBuffer.isView(value) || value instanceof ArrayBuffer) return [view(value).slice(), null];
    return [utf8(value), 'text/plain;charset=UTF-8'];
  }
  function byteStream(bytes) {
    return new ReadableStream({
      type: 'bytes',
      start(controller) {
        if (bytes.length) controller.enqueue(bytes);
        controller.close();
      },
    });
  }
  function abortBody(signal, controller) {
    const weak = new WeakRef(controller);
    return onAbort(signal, () => weak.deref()?.error(signal.reason));
  }
  function attach(object, input, isStream = false, signal = null) {
    const state = { source: null, stream: null, transferred: false, signal, buffered: undefined };
    bodies.set(object, state);
    if (input === null) return;
    wrapStream(state, isStream ? input : byteStream(input));
  }
  function attachBuffered(object, buffered) {
    bodies.set(object, { source: null, stream: null, transferred: false, signal: null, buffered });
  }
  function wrapStream(state, source) {
    const { signal } = state;
    state.source = source;
    let reader;
    let removeAbort;
    state.stream = new ReadableStream({
      type: 'bytes',
      start(controller) {
        if (signal?.aborted) controller.error(signal.reason);
        else if (signal) removeAbort = abortBody(signal, controller);
      },
      async pull(controller) {
        reader ??= state.source.getReader();
        try {
          const { done, value } = await reader.read();
          if (signal?.aborted) {
            reader.releaseLock();
            return;
          }
          if (done) {
            removeAbort?.();
            controller.close();
            controller.byobRequest?.respond(0);
            reader.releaseLock();
          } else {
            if (!(value instanceof Uint8Array)) throw new TypeError('Expected a byte stream');
            controller.enqueue(value);
          }
        } catch (error) {
          removeAbort?.();
          reader.releaseLock();
          throw error;
        }
      },
      cancel(reason) {
        removeAbort?.();
        return reader ? reader.cancel(reason) : state.source.cancel(reason);
      },
    });
  }
  const emptyBytes = new Uint8Array();
  const emptyBody = { source: null, stream: null, transferred: false, buffered: undefined };
  function bodyState(object) {
    return bodies.get(object) ?? (requests.get(object)?.serverAbort ? emptyBody : undefined);
  }
  function bodyStream(state) {
    if (state.buffered !== undefined) {
      const buffered = state.buffered;
      const bytes = typeof buffered === 'string' ? utf8(buffered) : buffered;
      state.buffered = undefined;
      if (state.transferred) {
        state.stream = byteStream(bytes);
        const reader = state.stream.getReader();
        void reader.read();
        reader.releaseLock();
      } else {
        wrapStream(state, byteStream(bytes));
      }
    }
    return state.stream;
  }
  const bodyUsed = (state) => state.transferred || isDisturbed(state.stream);
  const bodyUnusable = (state) => state.stream?.locked || bodyUsed(state);
  function cloneBody(from, to) {
    const state = bodyState(from);
    if (bodyUnusable(state)) throw new TypeError('Body is unusable');
    bodyStream(state);
    if (!state.source) return attach(to, null);
    const [left, right] = state.source.tee();
    state.source = left;
    attach(to, right, true, state.signal);
  }
  async function consume(object, TypeErrorCtor = TypeError) {
    const state = bodyState(object);
    if (bodyUnusable(state)) throw new TypeErrorCtor('Body is unusable');
    const stream = bodyStream(state);
    if (!stream) return new Uint8Array();
    const parts = [];
    for await (const part of stream) parts.push(part);
    return join(parts);
  }
  const decode = (bytes) => new TextDecoder().decode(bytes);
  function formDataFrom(bytes, type) {
    const form = new FormData();
    if (/^application\/x-www-form-urlencoded(\s*;|$)/i.test(type)) {
      for (const [key, value] of new URLSearchParams(decode(bytes))) form.append(key, value);
      return form;
    }
    const boundary = /^multipart\/form-data\s*;/i.test(type) &&
      /;\s*boundary=(?:"([^"]+)"|([^\s;]+))/i.exec(type);
    if (!boundary) throw new TypeError('Not a form-data response');
    const marker = '--' + (boundary[1] ?? boundary[2]);
    const input = Buffer.from(bytes).toString('latin1');
    function delimiter(start, prefix) {
      let index = input.indexOf(prefix + marker, start);
      while (index >= 0) {
        const following = index + prefix.length + marker.length;
        if (input.startsWith('\r\n', following) || input.startsWith('--', following)) return index + prefix.length;
        index = input.indexOf(prefix + marker, following);
      }
      throw new TypeError('Malformed multipart boundary');
    }
    let offset = input.startsWith(marker) ? 0 : delimiter(0, '\r\n');
    for (;;) {
      offset += marker.length;
      if (input.startsWith('--', offset)) return form;
      if (!input.startsWith('\r\n', offset)) throw new TypeError('Malformed multipart form');
      offset += 2;
      const headerEnd = input.indexOf('\r\n\r\n', offset);
      if (headerEnd < 0) throw new TypeError('Missing multipart headers');
      const head = decode(bytes.subarray(offset, headerEnd));
      const disposition = /^content-disposition:\s*form-data([^\r\n]*)/im.exec(head)?.[1] ?? '';
      const name = /(?:^|;)\s*name="([^"]*)"/i.exec(disposition)?.[1];
      const filename = /(?:^|;)\s*filename="([^"]*)"/i.exec(disposition)?.[1];
      if (name === undefined) throw new TypeError('Missing multipart name');
      const start = headerEnd + 4;
      offset = delimiter(start, '\r\n');
      const value = bytes.subarray(start, offset - 2);
      if (filename === undefined) form.append(name, decode(value));
      else {
        const contentType = /^content-type:[\t ]*([^\r\n]+)/im.exec(head)?.[1] ?? 'text/plain';
        form.append(name, new File([value], filename, { type: contentType }));
      }
    }
  }
  class Body {
    get body() { return bodyStream(bodyState(this)); }
    get bodyUsed() { return bodyUsed(bodyState(this)); }
    async arrayBuffer() { return (await consume(this)).buffer; }
    async bytes() { return consume(this); }
    async text() { return decode(await consume(this)); }
    async json() { return JSON.parse(await this.text()); }
    async blob() { return new Blob([await consume(this)], { type: this.headers.get('content-type') ?? '' }); }
    async formData() { return formDataFrom(await consume(this), this.headers.get('content-type') ?? ''); }
  }
  const getBody = Object.getOwnPropertyDescriptor(Body.prototype, 'body').get;
  const nullStatus = (status) => status === 204 || status === 205 || status === 304;
  const redirectStatuses = [301, 302, 303, 307, 308];
  function parseURL(value) {
    const url = new URL(value);
    if (url.username || url.password) throw new TypeError('Request URL cannot contain credentials');
    return url.href;
  }
  function requestMethod(value) {
    const method = bytestring(value);
    const upper = method.toUpperCase();
    if (!token.test(method) || ['CONNECT', 'TRACE', 'TRACK'].includes(upper)) throw new TypeError('Invalid HTTP method');
    return ['DELETE', 'GET', 'HEAD', 'OPTIONS', 'POST', 'PUT'].includes(upper) ? upper : method;
  }
  function option(value, fallback, choices) {
    if (value === undefined) return fallback;
    const text = String(value);
    if (!choices.includes(text)) throw new TypeError('Invalid Request option: ' + text);
    return text;
  }
  function requestURL(state) {
    if (state.url === undefined) {
      const begin = state.metadata.indexOf('\0') + 1;
      state.url = state.metadata.slice(begin, state.metadata.indexOf('\0', begin));
    }
    return state.url;
  }
  function requestVerb(state) {
    return state.method ??= state.metadata.slice(0, state.metadata.indexOf('\0'));
  }
  function requestHeaders(state) {
    if (state.headers === null) {
      const raw = state.metadata;
      const begin = raw.indexOf('\0', raw.indexOf('\0') + 1) + 1;
      const fields = raw.slice(begin).split('\0');
      const pairs = [];
      for (let i = 0; i + 1 < fields.length; i += 2) pairs.push([fields[i], fields[i + 1]]);
      state.headers = immutable(new Headers(pairs));
    }
    return state.headers;
  }
  function requestSignal(state) {
    return state.serverAbort?.signal ?? state.signal;
  }
  class Request extends Body {
    constructor(input, init = {}) {
      super();
      if (arguments.length === 0) throw new TypeError('A Request needs an input');
      const prior = requests.get(input);
      const url = prior ? requestURL(prior) : parseURL(input);
      const method = init.method === undefined ? prior ? requestVerb(prior) : 'GET' : requestMethod(init.method);
      const ownHeaders = new Headers(init.headers ?? (prior && requestHeaders(prior)));
      const signal = init.signal === undefined ? prior && requestSignal(prior) : init.signal;
      if (signal != null && !(signal instanceof AbortSignal)) throw new TypeError('Expected an AbortSignal');
      const redirect = option(init.redirect, prior?.redirect ?? 'follow', ['follow', 'error', 'manual']);
      const credentials = option(init.credentials, prior?.credentials ?? 'same-origin', ['omit', 'same-origin', 'include']);
      const mode = option(init.mode, prior?.mode ?? 'cors', ['cors', 'no-cors', 'same-origin']);
      const cache = option(init.cache, prior?.cache ?? 'default', ['default', 'no-store', 'reload', 'no-cache', 'force-cache', 'only-if-cached']);
      if (cache === 'only-if-cached' && mode !== 'same-origin') throw new TypeError('Invalid mode for only-if-cached');
      if (mode === 'no-cors' && !['GET', 'HEAD', 'POST'].includes(method)) throw new TypeError('Invalid method for no-cors');
      if (['GET', 'HEAD'].includes(method) && (init.body != null || bodies.get(input)?.source)) throw new TypeError('GET and HEAD cannot have a body');
      if (init.body != null) {
        const [body, type] = bodyInit(init.body);
        if (body instanceof ReadableStream) throw new TypeError('Streaming request uploads are not supported');
        attach(this, body);
        if (type && !ownHeaders.has('content-type')) ownHeaders.set('content-type', type);
      } else if (prior) {
        const state = bodyState(input);
        if (bodyUnusable(state)) throw new TypeError('Body is unusable');
        attach(this, state.source, true);
        if (state.source) {
          state.transferred = true;
          state.stream.getReader();
        }
      } else {
        attach(this, null);
      }
      requests.set(this, { url, method, headers: ownHeaders, signal: AbortSignal.any(signal ? [signal] : []),
        redirect, credentials, mode, cache, keepalive: Boolean(init.keepalive ?? prior?.keepalive),
        referrer: init.referrer === undefined ? prior?.referrer ?? 'about:client' : String(init.referrer),
        referrerPolicy: init.referrerPolicy === undefined ? prior?.referrerPolicy ?? '' : String(init.referrerPolicy),
        integrity: init.integrity === undefined ? prior?.integrity ?? '' : String(init.integrity) });
    }
    get url() { return requestURL(requests.get(this)); }
    get method() { return requestVerb(requests.get(this)); }
    get headers() { return requestHeaders(requests.get(this)); }
    get signal() { return requestSignal(requests.get(this)); }
    get redirect() { return requests.get(this).redirect; }
    get credentials() { return requests.get(this).credentials; }
    get mode() { return requests.get(this).mode; }
    get cache() { return requests.get(this).cache; }
    get keepalive() { return requests.get(this).keepalive; }
    get referrer() { return requests.get(this).referrer; }
    get referrerPolicy() { return requests.get(this).referrerPolicy; }
    get integrity() { return requests.get(this).integrity; }
    get destination() { return ''; }
    get duplex() { return 'half'; }
    clone() {
      const result = Object.create(Request.prototype);
      const state = requests.get(this);
      const clonedHeaders = new Headers(requestHeaders(state));
      requests.set(result, { ...state, headers: clonedHeaders, serverAbort: undefined,
        signal: AbortSignal.any([requestSignal(state)]) });
      cloneBody(this, result);
      return result;
    }
  }

  function makeServerRequest(metadata, stream, serverAbort) {
    const request = Object.create(Request.prototype);
    requests.set(request, { url: undefined, method: undefined, headers: null, metadata, serverAbort,
      redirect: 'follow', credentials: 'same-origin', mode: 'cors', cache: 'default', keepalive: false,
      referrer: 'about:client', referrerPolicy: '', integrity: '' });
    if (stream) attach(request, stream, true, serverAbort.signal);
    return request;
  }

  class Response extends Body {
    constructor(body = null, init = {}) {
      super();
      const status = init.status === undefined ? 200 : Number(init.status) & 0xffff;
      if (status < 200 || status > 599) throw new RangeError('Invalid response status');
      const statusText = bytestring(init.statusText ?? '');
      if (/[^\x09\x20-\x7e\x80-\xff]/.test(statusText)) throw new TypeError('Invalid response status text');
      const responseHeaders = new Headers(init.headers);
      if (body !== null) {
        if (nullStatus(status)) throw new TypeError('This response status cannot have a body');
        const [value, type] = typeof body === 'string' ? [body, 'text/plain;charset=UTF-8'] : bodyInit(body);
        if (value instanceof ReadableStream) attach(this, value, true);
        else attachBuffered(this, value);
        if (type && !responseHeaders.has('content-type')) responseHeaders.set('content-type', type);
      } else {
        attach(this, null);
      }
      responses.set(this, { status, statusText, headers: responseHeaders, type: 'default', url: '', redirected: false });
    }
    get status() { return responses.get(this).status; }
    get statusText() { return responses.get(this).statusText; }
    get headers() { return responses.get(this).headers; }
    get ok() { return this.status >= 200 && this.status <= 299; }
    get type() { return responses.get(this).type; }
    get url() { return responses.get(this).url; }
    get redirected() { return responses.get(this).redirected; }
    clone() {
      const copy = Object.create(Response.prototype);
      const state = responses.get(this);
      const cloned = new Headers(state.headers);
      if (headers.get(state.headers).guard === 'immutable') immutable(cloned);
      responses.set(copy, { ...state, headers: cloned });
      cloneBody(this, copy);
      return copy;
    }
    static error() { return networkResponse(0, '', [], '', false, null, 'error'); }
    static redirect(url, status = 302) {
      const location = new URL(url).href;
      status = Number(status) & 0xffff;
      if (!redirectStatuses.includes(status)) throw new RangeError('Invalid redirect status');
      return networkResponse(status, '', [['location', location]], '', false, null, 'default');
    }
    static json(data, init) {
      const json = JSON.stringify(data);
      if (json === undefined) throw new TypeError('Value is not JSON serializable');
      const responseHeaders = new Headers(init?.headers);
      if (!responseHeaders.has('content-type')) responseHeaders.set('content-type', 'application/json');
      return new Response(json, { status: init?.status, statusText: init?.statusText, headers: responseHeaders });
    }
  }
  async function wasmResponseBytes(source, TypeErrorCtor) {
    const response = await source;
    const state = responses.get(response);
    if (!state) throw new TypeErrorCtor('Expected a Response');
    const type = headerGet.call(state.headers, 'content-type');
    if (type?.replace(/^[\t ]+|[\t ]+$/g, '').toLowerCase() !== 'application/wasm') {
      throw new TypeErrorCtor('Expected Content-Type application/wasm');
    }
    if (state.status < 200 || state.status > 299 || state.type === 'opaque' || state.type === 'opaqueredirect') {
      throw new TypeErrorCtor('Invalid WebAssembly response');
    }
    return consume(response, TypeErrorCtor);
  }
  function installWasmStreaming({ WebAssembly: wasm, Promise: PromiseCtor, TypeError: TypeErrorCtor }) {
    const { compile, instantiate } = wasm;
    const methods = {
      compileStreaming(source, options = undefined) {
        return new PromiseCtor(resolve => resolve(
          wasmResponseBytes(source, TypeErrorCtor).then(bytes => compile(bytes, options))));
      },
      instantiateStreaming(source, imports = undefined, options = undefined) {
        return new PromiseCtor(resolve => {
          if (imports !== undefined && (imports === null || (typeof imports !== 'object' && typeof imports !== 'function'))) {
            throw new TypeErrorCtor('Expected an imports object');
          }
          resolve(wasmResponseBytes(source, TypeErrorCtor).then(bytes => instantiate(bytes, imports, options)));
        });
      },
    };
    for (const [name, value] of Object.entries(methods)) {
      Object.defineProperty(wasm, name, { value, writable: true, configurable: true, enumerable: false });
    }
  }
  function takeServerBody(response) {
    const state = bodies.get(response);
    if (state?.buffered === undefined || state.transferred || Object.getPrototypeOf(response) !== Response.prototype
        || Object.hasOwn(response, 'body') || Object.hasOwn(Response.prototype, 'body')
        || Object.getPrototypeOf(Response.prototype) !== Body.prototype
        || Object.getOwnPropertyDescriptor(Body.prototype, 'body')?.get !== getBody) return;
    const buffered = state.buffered;
    state.buffered = emptyBytes;
    state.transferred = true;
    return buffered;
  }
  function networkResponse(status, statusText, pairs, url, redirected, stream, type = 'basic', signal = null) {
    const result = Object.create(Response.prototype);
    responses.set(result, { status, statusText, headers: immutable(new Headers(pairs)), type, url, redirected });
    attach(result, stream, true, signal);
    return result;
  }
  function fromDataURL(request) {
    const url = request.url.split('#', 1)[0];
    if (request.method !== 'GET') throw new TypeError('Unsupported method for a data URL');
    const comma = url.indexOf(',');
    if (comma < 0) throw new TypeError('Invalid data URL');
    let type = url.slice(5, comma).replace(/^[\t\n\f\r ]+|[\t\n\f\r ]+$/g, '');
    let bytes = percentDecode(url.slice(comma + 1));
    if (/; *base64$/i.test(type)) {
      type = type.replace(/; *base64$/i, '');
      bytes = new Uint8Array(Buffer.from(atob(Buffer.from(bytes).toString('latin1')), 'latin1'));
    }
    if (type.startsWith(';')) type = 'text/plain' + type;
    if (!/^[a-z0-9!#$%&'*+.^_~-]+\/[a-z0-9!#$%&'*+.^_~-]+(?:;|$)/i.test(type)) type = 'text/plain;charset=US-ASCII';
    return networkResponse(200, 'OK', [['content-type', type]], url, false, byteStream(bytes));
  }
  const transfers = new FinalizationRegistry((cleanup) => cleanup());
  function receive(id, signal, removeAbort) {
    const key = {};
    function cleanup() {
      transfers.unregister(key);
      removeAbort();
      host('fetch', 'cancel', id);
    }
    const stream = new ReadableStream({
      type: 'bytes',
      async pull(controller) {
        try {
          signal.throwIfAborted();
          const value = await host('fetch', 'read', id);
          signal.throwIfAborted();
          if (value === null) {
            cleanup();
            controller.close();
            controller.byobRequest?.respond(0);
          } else {
            controller.enqueue(value);
          }
        } catch (error) {
          cleanup();
          controller.error(signal.aborted ? signal.reason : error);
        }
      },
      cancel: cleanup,
    });
    transfers.register(stream, cleanup, key);
    return stream;
  }
  async function runFetch(input, init) {
    const request = new Request(input, init);
    const signal = request.signal;
    signal.throwIfAborted();
    const protocol = new URL(request.url).protocol;
    if (protocol === 'data:') {
      try { return fromDataURL(request); }
      catch (error) { throw new TypeError('Invalid data URL', { cause: error }); }
    }
    if (protocol !== 'http:' && protocol !== 'https:') throw new TypeError('Unsupported fetch protocol');
    if (request.integrity) throw new TypeError('Subresource integrity is not supported');
    const body = request.body === null ? null : await consume(request);
    signal.throwIfAborted();
    const outgoing = [...request.headers].map(([name, value]) => [name, Buffer.from(value, 'latin1')]);
    const config = getProxyConfig();
    const proxies = config && [config['http:']?.href ?? '', config['https:']?.href ?? '', config.bypass];
    const [id, head] = host('fetch', 'start', request.url, request.method, outgoing, body, request.redirect, proxies);
    const removeAbort = onAbort(signal, () => host('fetch', 'cancel', id));
    try {
      const info = await head;
      signal.throwIfAborted();
      if (!info) {
        removeAbort();
        return networkResponse(0, '', [], '', false, null, 'opaqueredirect');
      }
      const [status, statusText, pairs, url, redirected] = info;
      if (request.method === 'HEAD' || nullStatus(status)) {
        removeAbort();
        host('fetch', 'cancel', id);
        return networkResponse(status, statusText, pairs, url, redirected, null);
      }
      return networkResponse(status, statusText, pairs, url, redirected, receive(id, signal, removeAbort), 'basic', signal);
    } catch (error) {
      removeAbort();
      host('fetch', 'cancel', id);
      throw signal.aborted ? signal.reason : error;
    }
  }
  return { fetch(input, init = undefined) { return runFetch(input, init); }, Request, Response, Headers, makeServerRequest, takeServerBody, serverResponseHeaders, installWasmStreaming };
})
