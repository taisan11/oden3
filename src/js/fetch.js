(function (host, web, getProxyConfig, resolveObjectURL) {
  'use strict';

  const { onAbort, blobBytes, percentDecode, join, view, utf8 } = web;
  const token = /^[!#$%&'*+\-.^_\x60|~0-9a-zA-Z]+$/;
  const badHeaderValue = /[\0\r\n\u0100-\uffff]/;
  const kHeaders = Symbol('headers');
  const kBody = Symbol('body');
  const kRequest = Symbol('request');
  const kResponse = Symbol('response');
  const hasSlot = (object, slot) => object != null && Object.hasOwn(object, slot);
  const domString = (value) => {
    if (typeof value === 'symbol') throw new TypeError('Cannot convert a Symbol to a string');
    return String(value);
  };
  const bytestring = (value) => {
    const text = domString(value);
    if (/[^\x00-\xff]/.test(text)) throw new TypeError('Expected a ByteString');
    return text;
  };
  function headerName(value) {
    const raw = typeof value === 'string' ? value : domString(value);
    if (!token.test(raw)) throw new TypeError('Invalid header name');
    return raw.toLowerCase();
  }
  function headerValue(value) {
    let text = typeof value === 'string' ? value : domString(value);
    const len = text.length;
    if (len > 0 && (text.charCodeAt(0) <= 0x20 || text.charCodeAt(len - 1) <= 0x20)) {
      text = text.replace(/^[\t\r\n ]+|[\t\r\n ]+$/g, '');
    }
    if (badHeaderValue.test(text)) throw new TypeError('Invalid header value');
    return text;
  }
  const noCorsNames = ['accept', 'accept-language', 'content-language', 'content-type'];
  const forbiddenRequestNames = new Set([
    'accept-charset', 'accept-encoding', 'access-control-request-headers', 'access-control-request-method',
    'connection', 'content-length', 'cookie2', 'date', 'dnt', 'expect', 'host', 'keep-alive', 'origin',
    'referer', 'set-cookie', 'te', 'trailer', 'transfer-encoding', 'upgrade', 'via',
  ]);
  const forbiddenResponseName = (name) => name === 'set-cookie2';
  function forbiddenRequest(name, value) {
    return forbiddenRequestNames.has(name) || name.startsWith('proxy-') || name.startsWith('sec-') ||
      (['x-http-method', 'x-http-method-override', 'x-method-override'].includes(name) &&
        value.split(',').some((method) => /^(CONNECT|TRACE|TRACK)$/i.test(method.trim())));
  }
  function noCorsSafe(name, value) {
    if (!noCorsNames.includes(name) || value.length > 128) return false;
    if (name.endsWith('-language')) return /^[0-9a-zA-Z *,\-.;=]*$/.test(value);
    if (/[\x00-\x08\x0a-\x1f\x7f"():<>?@\[\]{}\\]/.test(value)) return false;
    return name !== 'content-type' || ['application/x-www-form-urlencoded', 'multipart/form-data', 'text/plain']
      .includes(value.split(';', 1)[0].trim().toLowerCase());
  }
  function headerState(object) {
    const state = hasSlot(object, kHeaders) && object[kHeaders];
    if (!state) throw new TypeError('Invalid Headers receiver');
    return state;
  }
  function combined(pairs, key) {
    let result = null;
    for (let i = 0; i < pairs.length; i++) {
      const pair = pairs[i];
      if (pair[0] === key) result = result === null ? pair[1] : result + ', ' + pair[1];
    }
    return result;
  }
  function mutateHeader(object, name, value, replace) {
    const state = headerState(object);
    const key = headerName(name);
    const text = replace === 'delete' ? null : headerValue(value);
    if (state.guard === 'immutable') throw new TypeError('Headers are immutable');
    if (state.guard === 'request' && forbiddenRequest(key, text ?? '')) return;
    if (state.guard === 'response' && forbiddenResponseName(key)) return;
    if (state.guard === 'request-no-cors') {
      const prior = replace ? null : combined(state.pairs, key);
      if (text === null ? !noCorsNames.includes(key) && key !== 'range'
        : !noCorsSafe(key, prior === null ? text : prior + ', ' + text)) return;
      state.pairs = state.pairs.filter(([entry]) => entry !== 'range');
    }
    if (replace) state.pairs = state.pairs.filter(([entry]) => entry !== key);
    if (text !== null) state.pairs.push([key, text]);
    state.sorted = null;
  }
  function fillHeaders(object, init) {
    if (init === undefined) return;
    if (init === null || (typeof init !== 'object' && typeof init !== 'function')) {
      throw new TypeError('Expected Headers, an object, or a sequence');
    }
    const state = object[kHeaders];
    const append = state.guard === 'none'
      ? (name, value) => state.pairs.push([headerName(name), headerValue(value)])
      : (name, value) => mutateHeader(object, name, value, false);
    if (init[Symbol.iterator] != null) {
      for (const item of init) {
        if (item === null || (typeof item !== 'object' && typeof item !== 'function')) throw new TypeError('Expected a header pair');
        const pair = [...item];
        if (pair.length !== 2) throw new TypeError('Expected a header name/value pair');
        append(pair[0], pair[1]);
      }
    } else {
      for (const [name, value] of Object.entries(init)) append(name, value);
    }
  }
  function guardedHeaders(init, guard, copyHeaderList = true) {
    const object = new Headers();
    headerState(object).guard = guard;
    if (copyHeaderList && hasSlot(init, kHeaders)) {
      for (const [name, value] of headerState(init).pairs) mutateHeader(object, name, value, false);
    } else {
      fillHeaders(object, init);
    }
    return object;
  }
  function cloneHeaders(source) {
    const object = new Headers();
    const { pairs, guard } = headerState(source);
    object[kHeaders] = { pairs: pairs.slice(), guard };
    return object;
  }
  class Headers {
    constructor(init) {
      this[kHeaders] = { pairs: [], guard: 'none' };
      if (hasSlot(init, kHeaders) && init[Symbol.iterator] === headerIterator && init.entries === headerEntries) {
        this[kHeaders].pairs = init[kHeaders].pairs.slice();
        return;
      }
      fillHeaders(this, init);
    }
    append(name, value) {
      if (arguments.length < 2) throw new TypeError('Name and value are required');
      mutateHeader(this, name, value, false);
    }
    delete(name) {
      if (arguments.length === 0) throw new TypeError('Name is required');
      mutateHeader(this, name, undefined, 'delete');
    }
    get(name) {
      if (arguments.length === 0) throw new TypeError('Name is required');
      return combined(headerState(this).pairs, headerName(name));
    }
    getSetCookie() { return headerState(this).pairs.filter(([name]) => name === 'set-cookie').map(([, value]) => value); }
    has(name) {
      if (arguments.length === 0) throw new TypeError('Name is required');
      return combined(headerState(this).pairs, headerName(name)) !== null;
    }
    set(name, value) {
      if (arguments.length < 2) throw new TypeError('Name and value are required');
      mutateHeader(this, name, value, true);
    }
    entries() { return iterateHeaders(this, 'entries'); }
    keys() { return iterateHeaders(this, 'keys'); }
    values() { return iterateHeaders(this, 'values'); }
    forEach(callback, thisArg) {
      if (typeof callback !== 'function') throw new TypeError('Expected a callback');
      for (const [key, value] of iterateHeaders(this, 'entries')) Reflect.apply(callback, thisArg, [value, key, this]);
    }
  }
  Object.defineProperty(Headers.prototype, Symbol.iterator, { value: Headers.prototype.entries, writable: true, configurable: true });
  function iterateHeaders(object, kind) {
    const state = headerState(object);
    return (function* () {
      for (let index = 0;; index++) {
        if (!state.sorted) {
          const sorted = new Map();
          for (const [name, value] of state.pairs) {
            if (!sorted.has(name)) sorted.set(name, [value]);
            else if (name === 'set-cookie') sorted.get(name).push(value);
            else sorted.get(name)[0] += ', ' + value;
          }
          state.sorted = [...sorted.keys()].sort().flatMap((name) => sorted.get(name).map((value) => [name, value]));
        }
        const pair = state.sorted[index];
        if (pair === undefined) return;
        yield kind === 'entries' ? pair.slice() : pair[kind === 'keys' ? 0 : 1];
      }
    })();
  }
  function immutable(object) { object[kHeaders].guard = 'immutable'; return object; }

  const { entries: headerEntries, get: headerGet, getSetCookie, [Symbol.iterator]: headerIterator } = Headers.prototype;
  function serverResponseHeaders(object) {
    const pairs = object[kHeaders]?.pairs;
    if (pairs !== undefined && (pairs.length <= 1 || (pairs.length === 2 && pairs[0][0] !== pairs[1][0]))
        && object[Symbol.iterator] === headerIterator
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
    return [utf8(domString(value)), 'text/plain;charset=UTF-8'];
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
    const state = { stream: null, transferred: false, buffered: undefined };
    object[kBody] = state;
    if (input === null) return;
    const source = isStream ? input : byteStream(input);
    state.stream = signal ? proxyStream(source, signal) : source;
  }
  function attachBuffered(object, buffered) {
    object[kBody] = { stream: null, transferred: false, buffered };
  }
  function proxyStream(source, signal, reader) {
    let removeAbort;
    return new ReadableStream({
      type: 'bytes',
      start(controller) {
        if (signal?.aborted) controller.error(signal.reason);
        else if (signal) removeAbort = abortBody(signal, controller);
      },
      async pull(controller) {
        reader ??= source.getReader();
        try {
          for (;;) {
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
              return;
            }
            if (!(value instanceof Uint8Array)) throw new TypeError('Expected a byte stream');
            if (value.byteLength) {
              controller.enqueue(new Uint8Array(value));
              return;
            }
          }
        } catch (error) {
          removeAbort?.();
          reader.releaseLock();
          throw error;
        }
      },
      cancel(reason) {
        removeAbort?.();
        if (!reader) return source.cancel(reason);
        const result = reader.cancel(reason);
        reader.releaseLock();
        return result;
      },
    });
  }
  const emptyBytes = new Uint8Array();
  const emptyBody = { stream: null, transferred: false, buffered: undefined };
  function bodyState(object) {
    const state = object[kBody] ?? (object[kRequest]?.serverAbort ? emptyBody : undefined);
    if (!state) throw new TypeError('Invalid Body receiver');
    return state;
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
      } else state.stream = byteStream(bytes);
    }
    return state.stream;
  }
  const bodyUsed = (state) => state.transferred || isDisturbed(state.stream);
  const bodyUnusable = (state) => state.stream?.locked || bodyUsed(state);
  function cloneBody(from, to) {
    const state = bodyState(from);
    if (bodyUnusable(state)) throw new TypeError('Body is unusable');
    const stream = bodyStream(state);
    if (!stream) return attach(to, null);
    const [left, right] = stream.tee();
    state.stream = left;
    attach(to, right, true);
  }
  async function consume(object, TypeErrorCtor = TypeError) {
    const state = bodyState(object);
    if (bodyUnusable(state)) throw new TypeErrorCtor('Body is unusable');
    const stream = bodyStream(state);
    if (!stream) return new Uint8Array();
    const parts = [];
    for await (const part of stream) {
      if (!(part instanceof Uint8Array)) throw new TypeError('Expected a byte stream');
      parts.push(new Uint8Array(part));
    }
    return join(parts);
  }
  const decode = (bytes) => new TextDecoder().decode(bytes);
  const decodeWithoutBOM = (bytes) => new TextDecoder('utf-8', { ignoreBOM: true }).decode(bytes);
  function parseParameters(value) {
    const [first] = value.split(';', 1);
    const parameters = new Map();
    const parameter = /;[\t ]*([^;=]+)(?:=(?:"((?:[^"\\]|\\.)*)"?|([^;]*)))?/g;
    parameter.lastIndex = first.length;
    for (const [, rawName, quoted, unquoted] of value.matchAll(parameter)) {
      const name = rawName.toLowerCase();
      if (!token.test(name) || parameters.has(name)) continue;
      if (quoted !== undefined) parameters.set(name, quoted.replace(/\\(.)/g, '$1'));
      else if (unquoted?.trimEnd()) parameters.set(name, unquoted.replace(/[\t ]+$/, ''));
    }
    return [first.trim().toLowerCase(), parameters];
  }
  function mimeType(object) {
    const contentType = combined(headerState(hasSlot(object, kRequest) ? requestHeaders(object[kRequest])
      : object[kResponse].headers).pairs, 'content-type');
    if (contentType === null) return null;
    let result = null;
    let charset;
    for (const value of contentType.match(/(?:[^",]|"(?:[^"\\]|\\.)*")+/g) ?? []) {
      const [essence, parameters] = parseParameters(value);
      const parts = essence.split('/');
      if (parts.length !== 2 || !parts.every((part) => token.test(part)) || essence === '*/*') continue;
      if (essence !== result?.[0]) charset = parameters.get('charset');
      else if (!parameters.has('charset') && charset !== undefined) parameters.set('charset', charset);
      result = [essence, parameters];
    }
    return result;
  }
  function serializedMimeType(mime) {
    if (!mime) return '';
    let [text, parameters] = mime;
    for (const [name, value] of parameters) {
      if (/[^\t\x20-\x7e\x80-\xff]/.test(value)) continue;
      text += ';' + name + '=' + (token.test(value) ? value : '"' + value.replace(/["\\]/g, '\\$&') + '"');
    }
    return text;
  }
  function formDataFrom(bytes, type) {
    const form = new FormData();
    if (type?.[0] === 'application/x-www-form-urlencoded') {
      for (const [key, value] of new URLSearchParams('?' + decodeWithoutBOM(bytes))) form.append(key, value);
      return form;
    }
    const boundary = type?.[0] === 'multipart/form-data' && type[1].get('boundary');
    if (!boundary || !/^[0-9a-z'()+_,\-./:=? ]{0,69}[0-9a-z'()+_,\-./:=?]$/i.test(boundary)) {
      throw new TypeError('Not a form-data response');
    }
    const marker = '--' + boundary;
    const input = Buffer.from(bytes).toString('latin1');
    const boundaryLine = /(--)?[\t ]*(?:\r\n|$)/y;
    function matchBoundary(offset) {
      boundaryLine.lastIndex = offset + marker.length;
      const match = boundaryLine.exec(input);
      if (match && (match[1] || match[0].endsWith('\r\n'))) return { last: !!match[1], end: boundaryLine.lastIndex, offset };
    }
    function delimiter(start, prefix) {
      let index = input.indexOf(prefix + marker, start);
      while (index >= 0) {
        const match = matchBoundary(index + prefix.length);
        if (match) return match;
        index = input.indexOf(prefix + marker, index + prefix.length + marker.length);
      }
      throw new TypeError('Malformed multipart boundary');
    }
    let part = (input.startsWith(marker) && matchBoundary(0)) || delimiter(0, '\r\n');
    for (;;) {
      if (part.last) return form;
      const offset = part.end;
      const headerEnd = input.indexOf('\r\n\r\n', offset);
      if (headerEnd < 0) throw new TypeError('Missing multipart headers');
      const head = decodeWithoutBOM(bytes.subarray(offset, headerEnd)).replace(/\r\n[\t ]+/g, ' ');
      const disposition = /^content-disposition:[\t ]*([^\r\n]*)/im.exec(head)?.[1] ?? '';
      const [kind, parameters] = parseParameters(disposition);
      const name = parameters.get('name');
      const filename = parameters.get('filename');
      if (kind !== 'form-data' || name === undefined) throw new TypeError('Missing multipart name');
      const start = headerEnd + 4;
      part = delimiter(start, '\r\n');
      const value = bytes.subarray(start, part.offset - 2);
      if (filename === undefined) form.append(name, decodeWithoutBOM(value));
      else {
        const contentType = /^content-type:[\t ]*([^\r\n]*)/im.exec(head)?.[1].trim() ?? 'text/plain';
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
    async json() { return JSON.parse(decode(await consume(this))); }
    async blob() { return new Blob([await consume(this)], { type: serializedMimeType(mimeType(this)) }); }
    async formData() { return formDataFrom(await consume(this), mimeType(this)); }
  }
  const nullStatus = (status) => status === 204 || status === 205 || status === 304;
  const redirectStatuses = [301, 302, 303, 307, 308];
  const referrerPolicies = ['', 'no-referrer', 'no-referrer-when-downgrade', 'same-origin', 'origin',
    'strict-origin', 'origin-when-cross-origin', 'strict-origin-when-cross-origin', 'unsafe-url'];
  function dictionary(value) {
    if (value == null) return {};
    if (typeof value !== 'object' && typeof value !== 'function') throw new TypeError('Expected an options object');
    return value;
  }
  const requestOptions = ['body', 'cache', 'credentials', 'duplex', 'headers', 'integrity', 'keepalive', 'method',
    'mode', 'priority', 'redirect', 'referrer', 'referrerPolicy', 'signal', 'window'];
  function requestInit(value) {
    const options = dictionary(value);
    const result = Object.create(null);
    for (const name of requestOptions) {
      const value = options[name];
      if (value !== undefined) result[name] = value;
    }
    return result;
  }
  function parseURL(value) {
    const url = new URL(domString(value));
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
    const text = domString(value);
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
      init = requestInit(init);
      if (init.window != null) throw new TypeError('Request window must be null');
      const emptyInit = Object.keys(init).length === 0;
      const prior = hasSlot(input, kRequest) ? input[kRequest] : undefined;
      const url = prior ? requestURL(prior) : parseURL(input);
      const method = init.method === undefined ? prior ? requestVerb(prior) : 'GET' : requestMethod(init.method);
      const signal = init.signal === undefined ? prior && requestSignal(prior) : init.signal;
      if (signal != null && !(signal instanceof AbortSignal)) throw new TypeError('Expected an AbortSignal');
      const redirect = option(init.redirect, prior?.redirect ?? 'follow', ['follow', 'error', 'manual']);
      const credentials = option(init.credentials, prior?.credentials ?? 'same-origin', ['omit', 'same-origin', 'include']);
      const mode = option(init.mode, prior?.mode ?? 'cors', ['cors', 'no-cors', 'same-origin']);
      const cache = option(init.cache, prior?.cache ?? 'default', ['default', 'no-store', 'reload', 'no-cache', 'force-cache', 'only-if-cached']);
      if (cache === 'only-if-cached' && mode !== 'same-origin') throw new TypeError('Invalid mode for only-if-cached');
      if (mode === 'no-cors' && !['GET', 'HEAD', 'POST'].includes(method)) throw new TypeError('Invalid method for no-cors');
      const guard = mode === 'no-cors' ? 'request-no-cors' : 'request';
      const headerInit = init.headers;
      const ownHeaders = emptyInit && prior
        ? cloneHeaders(requestHeaders(prior))
        : headerInit === undefined
          ? guardedHeaders(prior ? requestHeaders(prior) : undefined, guard)
          : guardedHeaders(headerInit, guard, false);
      headerState(ownHeaders).guard = guard;
      const keepalive = init.keepalive === undefined ? prior?.keepalive ?? false : Boolean(init.keepalive);
      const duplex = option(init.duplex, undefined, ['half']);
      option(init.priority, 'auto', ['high', 'low', 'auto']);
      let referrer = init.referrer === undefined ? (emptyInit ? prior?.referrer : undefined) ?? 'about:client' : domString(init.referrer);
      if (referrer !== '' && referrer !== 'about:client') referrer = new URL(referrer).href;
      const referrerPolicy = option(init.referrerPolicy, (emptyInit ? prior?.referrerPolicy : undefined) ?? '', referrerPolicies);
      const body = init.body;
      const previousStream = prior && input[kBody]?.stream;
      const streaming = body == null ? prior?.streaming ?? false : body instanceof ReadableStream;
      if (['GET', 'HEAD'].includes(method) && (body != null || previousStream)) throw new TypeError('GET and HEAD cannot have a body');
      if (streaming && (mode === 'no-cors' || (body != null && (duplex !== 'half' || keepalive)))) {
        throw new TypeError('Streaming bodies require duplex: half, cors or same-origin mode, and no keepalive');
      }
      const integrity = init.integrity === undefined ? prior?.integrity ?? '' : domString(init.integrity);
      if (body != null) {
        const [value, type] = bodyInit(body);
        attach(this, value, streaming);
        if (type && !ownHeaders.has('content-type')) ownHeaders.set('content-type', type);
      } else if (previousStream) {
        const state = bodyState(input);
        if (bodyUnusable(state)) throw new TypeError('Body is unusable');
        attach(this, proxyStream(previousStream, null, previousStream.getReader()), true);
        state.transferred = true;
      } else {
        attach(this, null);
      }
      this[kRequest] = { url, method, headers: ownHeaders, signal: AbortSignal.any(signal ? [signal] : []),
        redirect, credentials, mode, cache, keepalive, referrer, referrerPolicy, streaming, integrity };
    }
    get url() { return requestURL(this[kRequest]); }
    get method() { return requestVerb(this[kRequest]); }
    get headers() { return requestHeaders(this[kRequest]); }
    get signal() { return requestSignal(this[kRequest]); }
    get redirect() { return this[kRequest].redirect ?? 'follow'; }
    get credentials() { return this[kRequest].credentials ?? 'same-origin'; }
    get mode() { return this[kRequest].mode ?? 'cors'; }
    get cache() { return this[kRequest].cache ?? 'default'; }
    get keepalive() { return this[kRequest].keepalive ?? false; }
    get isReloadNavigation() { requestBrand(this); return false; }
    get isHistoryNavigation() { requestBrand(this); return false; }
    get referrer() { return this[kRequest].referrer ?? 'about:client'; }
    get referrerPolicy() { return this[kRequest].referrerPolicy ?? ''; }
    get integrity() { return this[kRequest].integrity ?? ''; }
    get destination() { requestBrand(this); return ''; }
    get duplex() { requestBrand(this); return 'half'; }
    clone() {
      const result = Object.create(Request.prototype);
      const state = this[kRequest];
      const clonedHeaders = cloneHeaders(requestHeaders(state));
      result[kRequest] = { ...state, headers: clonedHeaders, serverAbort: undefined,
        signal: AbortSignal.any([requestSignal(state)]) };
      cloneBody(this, result);
      return result;
    }
  }
  function requestBrand(object) {
    if (!hasSlot(object, kRequest)) throw new TypeError('Invalid Request receiver');
  }

  function makeServerRequest(metadata, stream, serverAbort) {
    const request = Object.create(Request.prototype);
    request[kRequest] = { url: undefined, method: undefined, headers: null, metadata, serverAbort, streaming: !!stream };
    if (stream) attach(request, stream, true, serverAbort.signal);
    return request;
  }

  class Response extends Body {
    constructor(body = null, init) {
      super();
      if (init != null) init = dictionary(init);
      const status = init?.status === undefined ? 200 : +init.status & 0xffff;
      if (status < 200 || status > 599) throw new RangeError('Invalid response status');
      let statusText = '';
      if (init?.statusText !== undefined) {
        statusText = bytestring(init.statusText);
        if (/[^\x09\x20-\x7e\x80-\xff]/.test(statusText)) throw new TypeError('Invalid response status text');
      }
      const responseHeaders = guardedHeaders(init?.headers, 'response');
      if (body !== null) {
        if (nullStatus(status)) throw new TypeError('This response status cannot have a body');
        let type;
        if (typeof body === 'string') {
          attachBuffered(this, body);
          type = 'text/plain;charset=UTF-8';
        } else {
          const [value, inferred] = bodyInit(body);
          type = inferred;
          if (value instanceof ReadableStream) attach(this, value, true);
          else attachBuffered(this, value);
        }
        const pairs = responseHeaders[kHeaders].pairs;
        if (type && combined(pairs, 'content-type') === null) {
          pairs.push(['content-type', typeof body === 'string' ? type : headerValue(type)]);
        }
      } else {
        attach(this, null);
      }
      this[kResponse] = { status, statusText, headers: responseHeaders, type: 'default', url: '', redirected: false };
    }
    get status() { return this[kResponse].status; }
    get statusText() { return this[kResponse].statusText; }
    get headers() { return this[kResponse].headers; }
    get ok() { const status = this[kResponse].status; return status >= 200 && status <= 299; }
    get type() { return this[kResponse].type; }
    get url() { return this[kResponse].url; }
    get redirected() { return this[kResponse].redirected; }
    clone() {
      const copy = Object.create(Response.prototype);
      const state = this[kResponse];
      const cloned = cloneHeaders(state.headers);
      copy[kResponse] = { ...state, headers: cloned };
      cloneBody(this, copy);
      return copy;
    }
    static error() { return networkResponse(0, '', [], '', false, null, 'error'); }
    static redirect(url, status = 302) {
      const location = new URL(domString(url)).href;
      status = +status & 0xffff;
      if (!redirectStatuses.includes(status)) throw new RangeError('Invalid redirect status');
      return networkResponse(status, '', [['location', location]], '', false, null, 'default');
    }
    static json(data, init) {
      const json = JSON.stringify(data);
      if (json === undefined) throw new TypeError('Value is not JSON serializable');
      init = dictionary(init);
      const responseHeaders = guardedHeaders(init.headers, 'response');
      if (!responseHeaders.has('content-type')) responseHeaders.set('content-type', 'application/json');
      return new Response(json, { status: init.status, statusText: init.statusText, headers: responseHeaders });
    }
  }
  async function wasmResponseBytes(source, TypeErrorCtor) {
    const response = await source;
    const state = response instanceof Response && Object.hasOwn(response, kResponse) ? response[kResponse] : undefined;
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
    const state = response[kBody];
    if (state?.buffered === undefined || state.transferred || Object.getPrototypeOf(response) !== Response.prototype
        || Object.hasOwn(response, 'body') || Object.hasOwn(Response.prototype, 'body')
        || Object.getPrototypeOf(Response.prototype) !== Body.prototype) return;
    const buffered = state.buffered;
    state.buffered = emptyBytes;
    state.transferred = true;
    return buffered;
  }
  function networkResponse(status, statusText, pairs, url, redirected, stream, type = 'basic', signal = null) {
    const result = Object.create(Response.prototype);
    result[kResponse] = { status, statusText, headers: immutable(new Headers(pairs)), type, url, redirected };
    attach(result, stream, true, signal);
    return result;
  }
  function fromDataURL(request) {
    const url = request.url.split('#', 1)[0];
    const comma = url.indexOf(',');
    if (comma < 0) throw new TypeError('Invalid data URL');
    let type = url.slice(5, comma).replace(/^[\t\n\f\r ]+|[\t\n\f\r ]+$/g, '');
    let bytes = percentDecode(url.slice(comma + 1));
    if (/; *base64$/i.test(type)) {
      type = type.replace(/; *base64$/i, '');
      bytes = new Uint8Array(Buffer.from(atob(Buffer.from(bytes).toString('latin1')), 'latin1'));
    }
    if (type.startsWith(';')) type = 'text/plain' + type;
    const mime = parseParameters(type);
    const names = mime[0].split('/');
    type = names.length === 2 && names.every((name) => token.test(name))
      ? serializedMimeType(mime) : 'text/plain;charset=US-ASCII';
    return networkResponse(200, 'OK', [['content-type', type]], url, false,
      request.method === 'HEAD' ? null : byteStream(bytes));
  }
  const transfers = new FinalizationRegistry((cleanup) => cleanup());
  function receive(id, signal, releaseResponse, cancelFetch) {
    const key = {};
    function cleanup() {
      transfers.unregister(key);
      releaseResponse();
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
      cancel(reason) {
        transfers.unregister(key);
        cancelFetch(reason);
      },
    });
    transfers.register(stream, cleanup, key);
    return stream;
  }
  function uploadBody(id, body) {
    const reader = body.getReader();
    let stopped = false;
    function stop(reason) {
      if (stopped) return;
      stopped = true;
      void reader.cancel(reason).catch(() => {});
      reader.releaseLock();
    }
    const done = (async () => {
      let complete = false;
      try {
        while (!stopped) {
          const { value, done } = await reader.read();
          if (stopped) break;
          if (done) {
            complete = true;
            return;
          }
          if (!(value instanceof Uint8Array)) throw new TypeError('Expected a byte stream');
          if (value.byteLength && !await host('fetch', 'write', id, value)) stop();
        }
      } finally {
        host('fetch', 'closeUpload', id, complete);
        if (!stopped) {
          stopped = true;
          reader.releaseLock();
        }
      }
    })();
    void host('fetch', 'uploadClosed', id).then(() => stop());
    return { done, stop };
  }
  async function verifyIntegrity(response, { integrity, signal }) {
    if (!integrity) return response;
    if (!response.body) throw new TypeError('Response has no body to verify');
    const bytes = await consume(response);
    signal.throwIfAborted();
    if (!host('fetch', 'integrity', integrity, bytes)) throw new TypeError('Subresource integrity mismatch');
    attachBuffered(response, bytes);
    return response;
  }
  async function runFetch(input, init) {
    const request = new Request(input, init);
    const signal = request.signal;
    if (signal.aborted) {
      void request.body?.cancel(signal.reason).catch(() => {});
      throw signal.reason;
    }
    const protocol = new URL(request.url).protocol;
    if (protocol === 'blob:') {
      const blob = resolveObjectURL(request.url);
      if (!blob || request.method !== 'GET') throw new TypeError('Invalid blob URL request');
      const headers = { 'content-length': String(blob.size), 'content-type': blob.type };
      const response = new Response(blob, { headers });
      response[kResponse].url = request.url;
      return await verifyIntegrity(response, request);
    }
    if (protocol === 'data:') {
      try { return await verifyIntegrity(fromDataURL(request), request); }
      catch (error) { throw signal.aborted ? signal.reason : new TypeError('Invalid data URL', { cause: error }); }
    }
    if (protocol !== 'http:' && protocol !== 'https:') throw new TypeError('Unsupported fetch protocol');
    if (request.cache === 'only-if-cached') throw new TypeError('No cached response is available');
    const streaming = request[kRequest].streaming;
    const body = request.body === null ? null : streaming ? true : await consume(request);
    if (request.keepalive && body?.byteLength > 65536) throw new TypeError('Keepalive body exceeds 64 KiB');
    signal.throwIfAborted();
    const outgoing = new Headers(request.headers);
    if (request.cache === 'no-cache' && !outgoing.has('cache-control')) outgoing.set('cache-control', 'max-age=0');
    if (request.cache === 'no-store' || request.cache === 'reload') {
      if (!outgoing.has('cache-control')) outgoing.set('cache-control', 'no-cache');
      if (!outgoing.has('pragma')) outgoing.set('pragma', 'no-cache');
    }
    if (outgoing.has('range')) outgoing.set('accept-encoding', 'identity');
    const pairs = [...outgoing].map(([name, value]) => [name, Buffer.from(value, 'latin1')]);
    const config = getProxyConfig();
    const proxies = config && [config['http:']?.href ?? '', config['https:']?.href ?? '', config.bypass];
    const [id, head] = host('fetch', 'start', request.url, request.method, pairs, body, request.redirect, proxies,
      request.referrer, request.referrerPolicy);
    const upload = streaming ? uploadBody(id, request.body) : null;
    const removeAbort = onAbort(signal, () => cancelFetch(signal.reason));
    function cancelFetch(reason) {
      host('fetch', 'cancel', id);
      upload?.stop(reason);
      removeAbort();
    }
    let responseDone = false;
    let uploadDone = !upload;
    function releaseResponse() {
      responseDone = true;
      host('fetch', 'releaseResponse', id);
      if (uploadDone) removeAbort();
    }
    function finishUpload() {
      uploadDone = true;
      if (responseDone) removeAbort();
    }
    void upload?.done.then(finishUpload, finishUpload);
    try {
      const info = await (upload ? Promise.race([head, upload.done.then(() => head)]) : head);
      signal.throwIfAborted();
      if (!info) {
        releaseResponse();
        return await verifyIntegrity(networkResponse(0, '', [], '', false, null, 'opaqueredirect'), request);
      }
      const [status, statusText, receivedHeaders, url, redirected] = info;
      if (request.method === 'HEAD' || nullStatus(status)) {
        releaseResponse();
        return await verifyIntegrity(networkResponse(status, statusText, receivedHeaders, url, redirected, null), request);
      }
      return await verifyIntegrity(
        networkResponse(status, statusText, receivedHeaders, url, redirected, receive(id, signal, releaseResponse, cancelFetch), 'basic', signal), request);
    } catch (error) {
      cancelFetch(error);
      throw signal.aborted ? signal.reason : error;
    }
  }
  for (const interfaceObject of [Headers, Request, Response]) {
    Object.defineProperty(interfaceObject.prototype, Symbol.toStringTag, { value: interfaceObject.name, configurable: true });
  }
  return { fetch(input, init = undefined) { return runFetch(input, init); }, Request, Response, Headers, makeServerRequest, takeServerBody, serverResponseHeaders, installWasmStreaming };
})
