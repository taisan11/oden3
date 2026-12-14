(function (host, argv, timers, nextTick, execArgv) {
  'use strict';

  const getCwd = () => process.cwd();
  function makePath(windows) {
    const call = (op, value, extra, extra2) => host('path', windows, op, value, extra, extra2);
    const sep = windows ? '\\' : '/';
    const toNamespacedPath = (value) => windows && typeof value === 'string' && value ? call('namespace', value, getCwd) : value;
    return {
      sep, delimiter: windows ? ';' : ':',
      normalize: (value) => call('normalize', value),
      resolve: (...values) => call('resolve', values, getCwd),
      dirname: (value) => call('dirname', value),
      basename: (value, suffix) => call('basename', value, suffix),
      extname: (value) => call('extname', value),
      isAbsolute: (value) => call('isAbsolute', value),
      join: (...values) => call('join', values),
      relative: (from, to) => call('relative', from, to, getCwd),
      parse: (value) => call('parse', value),
      format(pathObject) {
        if (pathObject === null || typeof pathObject !== 'object') throw invalidArgumentValue('pathObject', 'of type object', pathObject);
        const { root = '', dir = '', base, name = '', ext = '' } = pathObject;
        const folder = dir || root;
        const file = base || name + (ext && !ext.startsWith('.') ? '.' : '') + ext;
        return windows ? folder + (folder && folder !== root ? sep : '') + file :
          folder ? folder + (folder === root ? '' : sep) + file : file;
      },
      toNamespacedPath,
      _makeLong: toNamespacedPath,
      matchesGlob(value, pattern) {
        if (typeof value !== 'string') throw invalidArgumentValue('path', 'of type string', value);
        if (typeof pattern !== 'string') throw invalidArgumentValue('pattern', 'of type string', pattern);
        return call('glob', value, pattern);
      },
    };
  }
  const posix = makePath(false);
  const win32 = makePath(true);
  posix.posix = win32.posix = posix;
  posix.win32 = win32.win32 = win32;
  const path = host('platform') === 'win32' ? win32 : posix;

  function unescapeQuery(value) {
    return host('querystring', 1, value);
  }
  function unescapeBuffer(value, decodeSpaces) {
    return Buffer.from(host('querystring', 3, String(value), Boolean(decodeSpaces)));
  }
  function escapeQuery(value) {
    const encoded = host('querystring', 2, value);
    if (encoded === null) throw Object.assign(new URIError('URI malformed'), { code: 'ERR_INVALID_URI' });
    return encoded;
  }
  function parseQuery(value, separator = '&', equals = '=', options) {
    if (typeof value !== 'string' || !value) return Object.create(null);
    separator = String(separator || '&');
    equals = String(equals || '=');
    const max = typeof options?.maxKeys === 'number' ? options.maxKeys : 1000;
    const decode = options?.decodeURIComponent || querystring.unescape;
    const decodePart = decode === unescapeQuery ? undefined : (encoded) => {
      try { return decode(encoded); } catch { return unescapeQuery(encoded); }
    };
    const limit = Number.isFinite(max) && max > 0 && max < 0xffffffff ? Math.ceil(max) : Infinity;
    return host('querystring', 0, value, separator, equals, limit, decodePart);
  }
  function stringifyQuery(object, separator = '&', equals = '=', options) {
    if (object === null || typeof object !== 'object') return '';
    const encode = options?.encodeURIComponent || querystring.escape;
    const pairs = [];
    for (const key of Object.keys(object)) {
      const values = Array.isArray(object[key]) ? object[key] : [object[key]];
      for (const value of values) {
        const text = ['string', 'boolean', 'bigint'].includes(typeof value) || Number.isFinite(value) ? String(value) : '';
        pairs.push(encode(key) + (equals || '=') + encode(text));
      }
    }
    return pairs.join(separator || '&');
  }
  const querystring = {
    parse: parseQuery, decode: parseQuery, stringify: stringifyQuery, encode: stringifyQuery,
    escape: escapeQuery, unescape: unescapeQuery, unescapeBuffer,
  };

  let bindSearchParams;
  const urlParts = Symbol();
  let isURL;
  const urlString = (value) => `${value}`;
  const rejectUrlClone = () => { throw new globalThis.DOMException('URL cannot be cloned', 'DataCloneError'); };
  class URL {
    static { isURL = (value) => #parts in value; }
    #parts;
    #searchParams;
    #updateSearchParams;
    constructor(input, base = undefined) {
      if (base === urlParts) {
        this.#parts = input;
        host('web', 'registerClone', this, rejectUrlClone);
        return;
      }
      if (arguments.length === 0) throw Object.assign(new TypeError('The "url" argument must be specified'), { code: 'ERR_MISSING_ARGS' });
      this.#parts = URL.#parse(input, base);
      host('web', 'registerClone', this, rejectUrlClone);
    }
    static canParse(input, base = undefined) {
      if (arguments.length === 0) throw Object.assign(new TypeError('The "url" argument must be specified'), { code: 'ERR_MISSING_ARGS' });
      return host('url', 7, urlString(input), base === undefined ? undefined : urlString(base));
    }
    static parse(input, base = undefined) {
      if (arguments.length === 0) throw Object.assign(new TypeError('The "url" argument must be specified'), { code: 'ERR_MISSING_ARGS' });
      const parts = host('url', 0, urlString(input), base === undefined ? undefined : urlString(base));
      return parts === null ? null : new URL(parts, urlParts);
    }
    static #parse(input, base) {
      const value = urlString(input);
      const parts = host('url', 0, value, base === undefined ? undefined : urlString(base));
      if (!parts) throw Object.assign(new TypeError('Invalid URL'), { code: 'ERR_INVALID_URL', input: value });
      return parts;
    }
    #set(field, value) {
      const input = urlString(value);
      this.#parts = host('url', 6, this.#parts[10], field, input);
    }
    get href() { return this.#parts[0]; }
    set href(input) { this.#setHref(input); }
    #setHref(input) {
      this.#parts = URL.#parse(input);
      this.#updateSearchParams?.(this.#parts[8]);
    }
    get origin() { return this.#parts[1]; }
    get protocol() { return this.#parts[2]; }
    set protocol(value) { this.#set(3, value); }
    get username() { return this.#parts[3]; }
    set username(value) { this.#set(4, value); }
    get password() { return this.#parts[4]; }
    set password(value) { this.#set(5, value); }
    get hostname() { return this.#parts[5]; }
    set hostname(value) { this.#set(6, value); }
    get port() { return this.#parts[6]; }
    set port(value) { this.#set(7, value); }
    get host() { return this.#parts[5] + (this.#parts[6] ? ':' + this.#parts[6] : ''); }
    set host(value) { this.#set(8, value); }
    get pathname() { return this.#parts[7]; }
    set pathname(value) { this.#set(2, value); }
    get search() { return this.#parts[8]; }
    set search(value) {
      this.#set(0, value);
      this.#updateSearchParams?.(this.#parts[8]);
    }
    get searchParams() {
      if (!this.#searchParams) {
        [this.#searchParams, this.#updateSearchParams] = bindSearchParams(this.#parts[8], (query) => {
          this.#set(0, query);
        });
      }
      return this.#searchParams;
    }
    get hash() { return this.#parts[9]; }
    set hash(value) { this.#set(1, value); }
    toString() { return this.#parts[0]; }
    toJSON() { return this.#parts[0]; }
  }
  Object.defineProperty(URL.prototype, Symbol.toStringTag, { value: 'URL', configurable: true });
  for (const name of Object.getOwnPropertyNames(URL.prototype)) {
    if (name !== 'constructor') Object.defineProperty(URL.prototype, name, { enumerable: true });
  }
  Object.defineProperty(URL, 'canParse', { enumerable: true });
  Object.defineProperty(URL, 'parse', { enumerable: true });
  function fileURLToPath(input, options) {
    const url = typeof input === 'string' ? new URL(input) : input;
    if (!(url instanceof URL)) throw invalidArgument('path', 'a string or URL', typeof url);
    if (options !== undefined && options !== null && typeof options !== 'object') {
      throw invalidArgument('options', 'of type object', describeReceived(options));
    }
    const windows = options?.windows !== undefined ? options.windows : path === win32;
    if (typeof windows !== 'boolean') {
      throw invalidArgument('options.windows', 'of type boolean', describeReceived(windows));
    }
    const result = host('url', 2, url.pathname, url.hostname, url.protocol === 'file:', windows);
    switch (result) {
      case 1: throw Object.assign(new TypeError('The URL must be of scheme file'), { code: 'ERR_INVALID_URL_SCHEME' });
      case 2: throw Object.assign(new TypeError('File URL host must be "localhost" or empty'), { code: 'ERR_INVALID_FILE_URL_HOST' });
      case 3: throw Object.assign(new TypeError('File URL path must not include encoded / characters'), { code: 'ERR_INVALID_FILE_URL_PATH' });
      case 4: throw new URIError('URI malformed');
      case 5: throw Object.assign(new TypeError('File URL must have an absolute Windows path'), { code: 'ERR_INVALID_FILE_URL_PATH' });
      default: return result;
    }
  }
  function pathToFileURL(filename, options) {
    if (typeof filename !== 'string') {
      throw invalidArgument('path', 'of type string', describeReceived(filename));
    }
    if (options !== undefined && options !== null && typeof options !== 'object') {
      throw invalidArgument('options', 'of type object', describeReceived(options));
    }
    const windows = options?.windows !== undefined ? options.windows : path === win32;
    if (typeof windows !== 'boolean') {
      throw invalidArgument('options.windows', 'of type boolean', describeReceived(windows));
    }
    const resolved = (windows ? win32 : posix).resolve(filename);
    const trailing = filename.endsWith('/') || (windows && filename.endsWith('\\'));
    const href = host('url', 1, resolved, trailing, windows, filename);
    if (href === 1) {
      throw Object.assign(new TypeError("The argument 'path' Empty UNC servername. Received " + inspect(filename)), { code: 'ERR_INVALID_ARG_VALUE' });
    }
    if (href === 2) {
      throw Object.assign(new TypeError("The argument 'path' Missing UNC resource path. Received " + inspect(filename)), { code: 'ERR_INVALID_ARG_VALUE' });
    }
    return new URL(href);
  }
  function domainName(value, op) {
    if (op === undefined) throw Object.assign(new TypeError('The "domain" argument must be specified'), { code: 'ERR_MISSING_ARGS' });
    return host('url', op, `${value}`);
  }
  function formatURL(value, options) {
    if (value instanceof URL) {
      if (options !== undefined && (options === null || typeof options !== 'object')) {
        throw invalidArgumentValue('options', 'of type object', options);
      }
      const { auth = true, search = true, fragment = true, unicode = false } = options ?? {};
      return host('url', 5, value.href, !!auth, !!search, !!fragment, !!unicode);
    }
    if (typeof value === 'string') {
      if (!value) return '';
      try { return new URL(value).href; } catch { return value; }
    }
    if (value === null || typeof value !== 'object') {
      throw invalidArgumentValue('urlObject', 'of type string or object', value);
    }
    let protocol = value.protocol || '';
    if (protocol && !protocol.endsWith(':')) protocol += ':';
    const auth = value.auth ? encodeURIComponent(value.auth).replace(/%3A/gi, ':') + '@' : '';
    let authority = value.host || '';
    if (!authority && value.hostname) {
      authority = value.hostname.includes(':') && !value.hostname.startsWith('[') ?
        '[' + value.hostname + ']' : value.hostname;
      if (value.port) authority += ':' + value.port;
    }
    let pathname = String(value.pathname || '').replace(/[?#]/g, encodeURIComponent);
    const slashes = value.slashes || (authority && (!protocol || /^(?:file|ftp|http|https|ws|wss):$/.test(protocol))) ||
      protocol === 'file:';
    if (slashes && pathname && !pathname.startsWith('/')) pathname = '/' + pathname;
    let search = value.search || (value.query && typeof value.query === 'object' ? stringifyQuery(value.query) : '');
    if (search && !search.startsWith('?')) search = '?' + search;
    search = search.replace(/#/g, '%23');
    let hash = value.hash || '';
    if (hash && !hash.startsWith('#')) hash = '#' + hash;
    return protocol + (slashes ? '//' : '') + (authority ? auth + authority : '') + pathname + search + hash;
  }
  function urlToHttpOptions(value) {
    const { protocol, hostname, hash, search, pathname, href, port, username, password } = value;
    const options = Object.assign(Object.create(null), value, {
      protocol, hostname: hostname?.startsWith('[') ? hostname.slice(1, -1) : hostname,
      hash, search, pathname, path: (pathname || '') + (search || ''), href,
    });
    if (port !== '') options.port = Number(port);
    if (username || password) options.auth = decodeURIComponent(username) + ':' + decodeURIComponent(password);
    return options;
  }
  const url = {
    URL, fileURLToPath, pathToFileURL, urlToHttpOptions, format: formatURL,
    domainToASCII(value) { return domainName(value, arguments.length ? 3 : undefined); },
    domainToUnicode(value) { return domainName(value, arguments.length ? 4 : undefined); },
    bindSearchParams: (bind) => { bindSearchParams = bind; },
  };

  function encodingName(encoding = 'utf8', strict = true) {
    const name = String(encoding);
    switch (name.toLowerCase()) {
      case 'utf-8': case 'utf8': return 'utf8';
      case 'hex': return 'hex';
      case 'base64': return 'base64';
      case 'base64url': return 'base64url';
      case 'binary': case 'latin1': return 'latin1';
      case 'ascii': return 'ascii';
      case 'ucs2': case 'ucs-2': case 'utf16le': case 'utf-16le': return 'utf16le';
      default:
        if (strict) throw Object.assign(new TypeError('Unknown encoding: ' + name), { code: 'ERR_UNKNOWN_ENCODING' });
    }
  }
  function invalidArgument(name, expectation, received) {
    return Object.assign(new TypeError('The "' + name + '" argument must be ' + expectation +
      '. Received ' + received), { code: 'ERR_INVALID_ARG_TYPE' });
  }
  function describeReceived(value) {
    return value == null ? String(value) :
      typeof value === 'object'
        ? typeof value.constructor?.name === 'string' ? 'an instance of ' + value.constructor.name : inspect(value)
        : 'type ' + typeof value + ' (' + inspect(value, { customInspect: false }) + ')';
  }
  function invalidArgumentValue(name, expectation, value) {
    return invalidArgument(name, expectation, describeReceived(value));
  }
  class ERR_OUT_OF_RANGE extends RangeError {
    constructor(name, range, value) {
      let received = String(value);
      if ((typeof value === 'bigint' || Number.isInteger(value)) &&
          (value > 2 ** 32 || value < -(2 ** 32))) {
        received = received.replace(/(\d)(?=(?:\d{3})+$)/g, '$1_');
      }
      if (typeof value === 'bigint') received += 'n';
      super('The value of "' + name + '" is out of range. It must be ' + range + '. Received ' + received);
      this.code = 'ERR_OUT_OF_RANGE';
    }
  }
  const bufferRange = (name, range, value) => new ERR_OUT_OF_RANGE(name, range, value);
  function bufferInteger(value, name) {
    if (typeof value !== 'number') throw invalidArgumentValue(name, 'of type number', value);
    if (Math.floor(value) !== value) throw bufferRange(name, 'an integer', value);
  }
  function bufferBounds(buffer, offset, width) {
    bufferInteger(offset, 'offset');
    const max = buffer.length - width;
    if (max < 0) throw Object.assign(new RangeError('Attempt to access memory outside buffer bounds'),
      { code: 'ERR_BUFFER_OUT_OF_BOUNDS' });
    if (offset < 0 || offset > max) throw bufferRange('offset', '>= 0 and <= ' + max, offset);
  }
  function bufferWidth(width) {
    bufferInteger(width, 'byteLength');
    if (width < 1 || width > 6) throw bufferRange('byteLength', '>= 1 and <= 6', width);
  }
  function bufferValue(value, width, signed, bigint = false) {
    const bits = width * 8 - Number(signed);
    const limit = bigint ? 1n << BigInt(bits) : 2 ** bits;
    const min = signed ? -limit : bigint ? 0n : 0;
    const max = bigint ? limit - 1n : limit - 1;
    if (value >= min && value <= max || Number.isNaN(value)) return;
    const n = bigint ? 'n' : '';
    const power = '2' + n + ' ** ' + bits + n;
    const range = width <= 4 ? '>= ' + min + ' and <= ' + max :
      '>= ' + (signed ? '-(' + power + ')' : '0' + n) + ' and < ' + power;
    throw bufferRange('value', range, value);
  }
  const kMaxLength = Number.MAX_SAFE_INTEGER;
  function validateBufferSize(size) {
    if (typeof size !== 'number') throw invalidArgumentValue('size', 'of type number', size);
    if (!(size >= 0 && size <= kMaxLength)) throw bufferRange('size', '>= 0 and <= ' + kMaxLength, size);
  }
  function allocateBuffer(size) {
    validateBufferSize(size);
    return new Buffer(size);
  }
  function bufferOffset(value, name, max) {
    bufferInteger(value, name);
    if (!Number.isFinite(value) || value < 0 || value > max) {
      throw bufferRange(name, max === undefined ? '>= 0' : '>= 0 && <= ' + max, value);
    }
  }
  function swapBytes(buffer, width) {
    if (buffer.length % width !== 0) {
      throw Object.assign(new RangeError('Buffer size must be a multiple of ' + (width * 8) + '-bits'),
        { code: 'ERR_INVALID_BUFFER_SIZE' });
    }
    host('buffer', 'swap', buffer, width);
    return buffer;
  }
  function writeBuffer(buffer, value, offset, length, encoding) {
    if (typeof value !== 'string') throw invalidArgumentValue('string', 'of type string', value);
    const kind = encodingName(encoding || 'utf8');
    if (kind === 'utf8' || kind === 'latin1' || kind === 'ascii') {
      return host('buffer', 'write', buffer, value, offset, length, kind === 'utf8' ? kind : 'latin1');
    }
    const bytes = Buffer.from(value, kind);
    let count = Math.min(length, bytes.length);
    if (kind === 'utf16le') count -= count % 2;
    if (kind === 'utf8') {
      while (count > 0 && (bytes[count] & 0xc0) === 0x80) count--;
    }
    buffer.set(bytes.subarray(0, count), offset);
    return count;
  }
  function bufferIndexOf(buffer, value, offset, encoding, forward) {
    if (!ArrayBuffer.isView(buffer)) {
      throw invalidArgumentValue('buffer', 'an instance of Buffer, TypedArray, or DataView', buffer);
    }
    if (!(buffer instanceof Uint8Array)) buffer = new Uint8Array(buffer.buffer, buffer.byteOffset, buffer.byteLength);
    if (typeof offset === 'string') [offset, encoding] = [undefined, offset];
    offset = Math.trunc(+offset);
    if (Number.isNaN(offset)) offset = forward ? 0 : buffer.length;
    if (offset < 0) offset += buffer.length;
    if (typeof value === 'number') {
      const method = forward ? Uint8Array.prototype.indexOf : Uint8Array.prototype.lastIndexOf;
      if (offset < 0 && !forward) return -1;
      return Reflect.apply(method, buffer, [value & 0xff, Math.max(offset, 0)]);
    }
    const kind = encodingName(encoding, typeof value === 'string');
    const needle = typeof value === 'string' ? Buffer.from(value, kind) : value;
    if (!(needle instanceof Uint8Array)) {
      throw invalidArgumentValue('value', 'one of type number or string or an instance of Buffer or Uint8Array', value);
    }
    if (needle.length === 0) return Math.min(Math.max(0, offset), buffer.length);
    const width = kind === 'utf16le' ? 2 : 1;
    return host('buffer', 'search', buffer, needle, offset, width, forward);
  }
  const bufferByteLength = Object.getOwnPropertyDescriptor(ArrayBuffer.prototype, 'byteLength').get;
  const sharedByteLength = Object.getOwnPropertyDescriptor(SharedArrayBuffer.prototype, 'byteLength').get;
  const typedArrayPrototype = Object.getPrototypeOf(Uint8Array.prototype);
  const typedArrayName = Object.getOwnPropertyDescriptor(typedArrayPrototype, Symbol.toStringTag).get;
  const typedArrayLength = Object.getOwnPropertyDescriptor(typedArrayPrototype, 'length').get;
  const typedArrayBytes = Object.getOwnPropertyDescriptor(typedArrayPrototype, 'byteLength').get;
  const typedArrayOffset = Object.getOwnPropertyDescriptor(typedArrayPrototype, 'byteOffset').get;
  const typedArrayBuffer = Object.getOwnPropertyDescriptor(typedArrayPrototype, 'buffer').get;
  const dataViewBytes = Object.getOwnPropertyDescriptor(DataView.prototype, 'byteLength').get;
  const dataViewOffset = Object.getOwnPropertyDescriptor(DataView.prototype, 'byteOffset').get;
  const dataViewBuffer = Object.getOwnPropertyDescriptor(DataView.prototype, 'buffer').get;
  function arrayBufferLength(value) {
    try { return bufferByteLength.call(value); } catch {}
    try { return sharedByteLength.call(value); } catch {}
  }
  function invalidBufferInput(value) {
    return Object.assign(new TypeError('The first argument must be of type string or an instance of ' +
      'Buffer, ArrayBuffer, or Array or an Array-like Object. Received ' + describeReceived(value)), { code: 'ERR_INVALID_ARG_TYPE' });
  }
  let pool, poolOffset = 0;
  function pooledBuffer(size) {
    if (size === 0 || size >= (Buffer.poolSize >>> 1)) return new Buffer(size);
    if (!pool || size > pool.byteLength - poolOffset) {
      pool = host('buffer', 'createPool', Buffer.poolSize);
      poolOffset = 0;
    }
    const buffer = new Buffer(pool, poolOffset, size);
    poolOffset = Math.ceil((poolOffset + size) / 8) * 8;
    return buffer;
  }
  function bufferFromObject(Constructor, value, encodingOrOffset, length) {
    const primitive = typeof value.valueOf === 'function' ? value.valueOf() : undefined;
    if (primitive !== value && (typeof primitive === 'string' || primitive !== null && typeof primitive === 'object')) {
      return Buffer.from.call(Constructor, primitive, encodingOrOffset, length);
    }
    const arrayLength = value.length;
    if (arrayLength !== undefined || (value.buffer != null && arrayBufferLength(value.buffer) !== undefined)) {
      const size = typeof arrayLength === 'number' ? Math.max(0, Math.trunc(arrayLength) || 0) : 0;
      const buffer = new Constructor(size);
      if (size) buffer.set(value);
      return buffer;
    }
    if (value.type === 'Buffer' && Array.isArray(value.data)) return Uint8Array.from.call(Constructor, value.data);
    if (typeof value[Symbol.toPrimitive] === 'function') {
      const string = value[Symbol.toPrimitive]('string');
      if (typeof string === 'string') return Buffer.from.call(Constructor, string, encodingOrOffset, length);
    }
    throw invalidBufferInput(value);
  }
  let inspectMaxBytes = 50;
  function bufferInspectBytes(buffer) {
    const length = typedArrayLength.call(buffer);
    const limit = Math.min(length, inspectMaxBytes);
    const hex = limit ? host('buffer', 'decode', new Uint8Array(buffer.buffer, buffer.byteOffset, limit), 'hex') : '';
    const remaining = length - limit;
    return hex.replace(/../g, '$& ').trimEnd() + (remaining ? ' ... ' + remaining +
      ' more byte' + (remaining === 1 ? '' : 's') : '');
  }
  function bufferFill(target, value, start, end, encoding) {
    const size = typedArrayLength.call(target);
    if (start < 0 || end < 0 || start > end || end > size) return -2;
    if (typeof value !== 'string' && typedArrayName.call(value) !== 'Uint8Array') {
      Uint8Array.prototype.fill.call(target, value, start, end);
      return;
    }
    const pattern = Buffer.from(value, encoding);
    if (!pattern.length) return -1;
    host('buffer', 'fill', target, pattern, start, end);
  }
  const BufferView = class Buffer extends Uint8Array {
    static from(value, encodingOrOffset, length) {
      const Constructor = this === Buffer || this?.prototype instanceof Buffer ? this : Buffer;
      if (typeof value === 'string') {
        const encoding = encodingName(typeof encodingOrOffset === 'string' && encodingOrOffset ? encodingOrOffset : 'utf8');
        const bytes = host('buffer', 'encode', value, encoding);
        if (Constructor !== Buffer || bytes.length === 0 || bytes.length >= (Buffer.poolSize >>> 1)) {
          return new Constructor(bytes.buffer);
        }
        const buffer = pooledBuffer(bytes.length);
        buffer.set(bytes);
        return buffer;
      }
      if (value === null || typeof value !== 'object') throw invalidBufferInput(value);
      if (ArrayBuffer.isView(value)) {
        return Constructor === Buffer ? Reflect.construct(BufferView, [value], Buffer) : new Constructor(value);
      }
      const byteLength = Array.isArray(value) ? undefined : arrayBufferLength(value);
      if (byteLength !== undefined) {
        const offset = +encodingOrOffset || 0;
        const count = length === undefined ? undefined : Math.max(0, +length || 0);
        const key = offset < 0 || offset > byteLength ? 'offset' : count > byteLength - offset ? 'length' : null;
        if (key) throw Object.assign(new RangeError('"' + key + '" is outside of buffer bounds'),
          { code: 'ERR_BUFFER_OUT_OF_BOUNDS' });
        return Constructor === Buffer ? Reflect.construct(BufferView, [value, offset, count], Buffer) :
          new Constructor(value, offset, count);
      }
      return bufferFromObject(Constructor, value, encodingOrOffset, length);
    }
    static copyBytesFrom(view, offset = 0, length) {
      if (typedArrayName.call(view) === undefined) throw invalidArgumentValue('view', 'an instance of TypedArray', view);
      const size = typedArrayLength.call(view);
      if (size === 0) return new Buffer(0);
      for (const [name, value] of [['offset', offset], ['length', length]]) {
        if (value === undefined) continue;
        bufferInteger(value, name);
        if (!Number.isFinite(value) || value < 0) throw bufferRange(name, 'a non-negative integer', value);
      }
      const count = Math.min(length ?? size, size - offset);
      if (count <= 0) return new Buffer(0);
      const width = typedArrayBytes.call(view) / size;
      const bytes = new Uint8Array(typedArrayBuffer.call(view), typedArrayOffset.call(view) + offset * width, count * width);
      return Reflect.construct(BufferView, [bytes], Buffer);
    }
    static alloc(size, fill = 0, encoding) {
      validateBufferSize(size);
      size = Math.trunc(size);
      const buffer = new Buffer(size);
      if (size && fill !== 0) buffer.fill(fill, 0, size, encoding);
      return buffer;
    }
    static allocUnsafe(size) {
      validateBufferSize(size);
      return pooledBuffer(Math.trunc(size));
    }
    static allocUnsafeSlow(size) { return allocateBuffer(size); }
    static isBuffer(value) { return value instanceof Buffer; }
    static isEncoding(encoding) {
      return typeof encoding === 'string' && encoding !== '' && encodingName(encoding, false) !== undefined;
    }
    static byteLength(value, encoding) {
      if (typeof value !== 'string') {
        if (ArrayBuffer.isView(value)) return value.byteLength;
        const length = value !== null && typeof value === 'object' ? arrayBufferLength(value) : undefined;
        if (length !== undefined) return length;
        throw invalidArgumentValue('string', 'of type string or an instance of Buffer or ArrayBuffer', value);
      }
      const kind = encodingName(encoding, false) ?? 'utf8';
      if (kind === 'utf8') return host('buffer', 'byteLength', value);
      if (kind === 'hex') return Math.floor(value.length / 2);
      if (kind === 'base64' || kind === 'base64url') {
        let length = value.length;
        if (value[length - 1] === '=') length--;
        if (value[length - 1] === '=') length--;
        return Math.floor(length * 3 / 4);
      }
      return kind === 'utf16le' ? value.length * 2 : value.length;
    }
    static concat(list, length) {
      if (!Array.isArray(list)) throw invalidArgumentValue('list', 'an instance of Array', list);
      for (const [i, bytes] of list.entries()) {
        if (!(bytes instanceof Uint8Array)) throw invalidArgumentValue('list[' + i + ']', 'an instance of Buffer or Uint8Array', bytes);
      }
      if (length === undefined) length = list.reduce((sum, bytes) => sum + bytes.length, 0);
      if (list.length === 0) return Buffer.alloc(0);
      const result = Buffer.alloc(length);
      let i = 0;
      for (const bytes of list) {
        const chunk = bytes.subarray(0, length - i);
        result.set(chunk, i);
        i += chunk.length;
        if (i >= length) break;
      }
      return result;
    }
    static compare(a, b) {
      if (!(a instanceof Uint8Array)) throw invalidArgumentValue('buf1', 'an instance of Buffer or Uint8Array', a);
      if (!(b instanceof Uint8Array)) throw invalidArgumentValue('buf2', 'an instance of Buffer or Uint8Array', b);
      if (!ArrayBuffer.isView(a) || !ArrayBuffer.isView(b)) throw new TypeError('Expected Uint8Array inputs');
      return host('buffer', 'compare', a, b);
    }
    equals(other) {
      if (!(other instanceof Uint8Array)) throw invalidArgumentValue('otherBuffer', 'an instance of Buffer or Uint8Array', other);
      return Buffer.compare(this, other) === 0;
    }
    inspect(depth, options) {
      return options === undefined ? '<Buffer ' + bufferInspectBytes(this) + '>' :
        inspectValue(this, { ...options, depth }, this);
    }
    get parent() { return Buffer.isBuffer(this) ? this.buffer : undefined; }
    get offset() { return Buffer.isBuffer(this) ? this.byteOffset : undefined; }
    compare(target, targetStart = 0, targetEnd, sourceStart = 0, sourceEnd = this.length) {
      if (!(target instanceof Uint8Array)) throw invalidArgumentValue('target', 'an instance of Buffer or Uint8Array', target);
      if (targetEnd === undefined) targetEnd = target.length;
      bufferOffset(targetStart, 'targetStart');
      bufferOffset(targetEnd, 'targetEnd', target.length);
      bufferOffset(sourceStart, 'sourceStart');
      bufferOffset(sourceEnd, 'sourceEnd', this.length);
      return Buffer.compare(this.subarray(sourceStart, sourceEnd), target.subarray(targetStart, targetEnd));
    }
    swap16() { return swapBytes(this, 2); }
    swap32() { return swapBytes(this, 4); }
    swap64() { return swapBytes(this, 8); }
    includes(value, offset, encoding) { return this.indexOf(value, offset, encoding) !== -1; }
    write(value, offset = 0, length, encoding) {
      if (typeof offset === 'string' && length === undefined) [offset, encoding] = [0, offset];
      bufferOffset(offset, 'offset', this.length);
      if (typeof length === 'string') [length, encoding] = [undefined, length];
      if (length !== undefined) bufferOffset(length, 'length', this.length);
      return writeBuffer(this, value, offset, Math.min(length ?? this.length, this.length - offset), encoding);
    }
    fill(value, offset = 0, end = this.length, encoding) {
      if (typeof value === 'string') {
        if (typeof offset === 'string') [offset, end, encoding] = [0, this.length, offset];
        else if (typeof end === 'string') [end, encoding] = [this.length, end];
        if (encoding != null && typeof encoding !== 'string') {
          throw invalidArgumentValue('encoding', 'of type string', encoding);
        }
        encoding = encodingName(encoding || 'utf8');
      }
      bufferInteger(offset, 'offset');
      bufferInteger(end, 'end');
      if (offset < 0 || offset > kMaxLength) throw bufferRange('offset', '>= 0 && <= ' + kMaxLength, offset);
      if (end < 0 || end > this.length) throw bufferRange('end', '>= 0 && <= ' + this.length, end);
      if (end <= offset) return this;
      const status = bufferFill(this, value === '' ? 0 : value, offset, end, encoding);
      if (status === -2) throw Object.assign(new RangeError('Attempt to access memory outside buffer bounds'),
        { code: 'ERR_BUFFER_OUT_OF_BOUNDS' });
      if (status === -1) {
        throw Object.assign(new TypeError("The argument 'value' is invalid. Received " + inspect(value)),
          { code: 'ERR_INVALID_ARG_VALUE' });
      }
      return this;
    }
    copy(target, targetStart = 0, sourceStart = 0, sourceEnd = this.length) {
      if (!(this instanceof Uint8Array)) throw invalidArgumentValue('source', 'an instance of Buffer or Uint8Array', this);
      if (!(target instanceof Uint8Array)) throw invalidArgumentValue('target', 'an instance of Buffer or Uint8Array', target);
      const integer = (value) => { const n = +value; return Number.isFinite(n) ? Math.trunc(n) : 0; };
      targetStart = integer(targetStart);
      sourceStart = integer(sourceStart);
      sourceEnd = integer(sourceEnd);
      if (targetStart < 0) throw bufferRange('targetStart', '>= 0', targetStart);
      if (sourceStart < 0 || sourceStart > this.length) {
        throw bufferRange('sourceStart', '>= 0 && <= ' + this.length, sourceStart);
      }
      if (sourceEnd < 0) throw bufferRange('sourceEnd', '>= 0', sourceEnd);
      const count = Math.min(sourceEnd - sourceStart, this.length - sourceStart, target.length - targetStart);
      if (count <= 0) return 0;
      target.set(this.subarray(sourceStart, sourceStart + count), targetStart);
      return count;
    }
    toString(encoding, start = 0, end = this.length) {
      const bytes = this.subarray(Math.max(0, start), Math.max(0, end));
      if (bytes.length === 0) return '';
      return host('buffer', 'decode', bytes, encodingName(encoding));
    }
    slice(start, end) { return this.subarray(start, end); }
    toJSON() { return { type: 'Buffer', data: Array.from(this) }; }
  };
  const Buffer = new Proxy(BufferView, {
    apply(target, receiver, args) {
      return typeof args[0] === 'number' ? Reflect.construct(Buffer, args) : Buffer.from(...args);
    },
    construct(target, args, newTarget) {
      const [value, encoding] = args;
      if (typeof value === 'number') {
        if (typeof encoding === 'string') throw invalidArgumentValue('string', 'of type string', value);
        validateBufferSize(value);
      } else if (newTarget === Buffer && !(value instanceof ArrayBuffer || value instanceof SharedArrayBuffer)) {
        return Buffer.from(...args);
      }
      return Reflect.construct(target, args, newTarget);
    },
  });
  const bufferFrom = BufferView.from, bufferAlloc = BufferView.alloc;
  BufferView.from = function from(value, encodingOrOffset, length) {
    return bufferFrom.call(this, value, encodingOrOffset, length);
  };
  BufferView.alloc = function alloc(size, fill = 0, encoding) {
    return bufferAlloc(size, fill, encoding);
  };
  for (const name of Object.getOwnPropertyNames(Buffer.prototype)) {
    if (name !== 'constructor' && typeof Object.getOwnPropertyDescriptor(Buffer.prototype, name).value === 'function') {
      Object.defineProperty(Buffer.prototype, name, { enumerable: true });
    }
  }
  Object.defineProperty(Buffer.prototype, 'constructor', { value: Buffer });
  defineBufferMethod('toString', Buffer.prototype.toString, 'toLocaleString');
  const inspectCustom = Symbol.for('nodejs.util.inspect.custom');
  const bufferInspect = Buffer.prototype.inspect;
  Object.defineProperty(Buffer.prototype, inspectCustom, { value: bufferInspect, writable: true, configurable: true });
  Buffer.poolSize = 8192;
  defineBufferMethod('indexOf', function (value, offset, encoding) {
    return bufferIndexOf(this, value, offset, encoding, true);
  });
  defineBufferMethod('lastIndexOf', function (value, offset, encoding) {
    return bufferIndexOf(this, value, offset, encoding, false);
  });
  for (const name of ['ascii', 'latin1', 'utf8', 'hex', 'base64', 'base64url', 'ucs2']) {
    defineBufferMethod(name + 'Write', function (value, offset = 0, length) {
      const size = typedArrayLength.call(this);
      length ??= size - offset;
      if (offset < 0 || length < 0 || offset > size) {
        throw Object.assign(new RangeError('Attempt to access memory outside buffer bounds'),
          { code: 'ERR_BUFFER_OUT_OF_BOUNDS' });
      }
      return writeBuffer(this, value, offset, Math.min(length, size - offset), name);
    });
    defineBufferMethod(name + 'Slice', function (start = 0, end) {
      const typed = typedArrayName.call(this) !== undefined;
      const size = (typed ? typedArrayBytes : dataViewBytes).call(this);
      const first = Math.max(0, Math.trunc(+start) || 0);
      const last = end === undefined ? size : Math.max(0, Math.trunc(+end) || 0);
      if (last > size) throw bufferRange('end', '<= ' + size, last);
      if (first >= last) return '';
      const buffer = (typed ? typedArrayBuffer : dataViewBuffer).call(this);
      const offset = (typed ? typedArrayOffset : dataViewOffset).call(this);
      const bytes = new Uint8Array(buffer, offset + first, last - first);
      return host('buffer', 'decode', bytes, encodingName(name));
    });
  }
  function SlowBuffer(size) { return allocateBuffer(size); }
  function checkBufferEncoding(kind, input) {
    const view = ArrayBuffer.isView(input);
    const buffer = view ? input.buffer : input;
    if (!(buffer instanceof ArrayBuffer || buffer instanceof SharedArrayBuffer)) {
      throw invalidArgumentValue('input', 'an instance of ArrayBuffer, Buffer, TypedArray, or DataView', input);
    }
    if (buffer.detached) throw Object.assign(new Error('ArrayBuffer is detached'), { code: 'ERR_INVALID_STATE' });
    return host('buffer', kind, view ? new Uint8Array(buffer, input.byteOffset, input.byteLength) : new Uint8Array(buffer));
  }
  function readBufferNumber(buffer, offset, width, type, signed, little) {
    const bytes = new Uint8Array(buffer.buffer, buffer.byteOffset + offset, width);
    return host('buffer', 'readNumber', bytes, undefined, type, signed, little);
  }
  function writeBufferNumber(buffer, value, offset, width, type, little) {
    const bytes = host('buffer', 'writeNumber', value, width, type, false, little);
    new Uint8Array(buffer.buffer, buffer.byteOffset + offset, width).set(bytes);
    return offset + width;
  }
  function addNumericPair(suffix, method, width, little, type, alias) {
    const signed = method.startsWith('Int') || method === 'BigInt64';
    const read = function (offset = 0) {
      bufferBounds(this, offset, width);
      return readBufferNumber(this, offset, width, type, signed, little);
    };
    const write = function (value, offset = 0) {
      if (type === 'bigint') {
        if (typeof value !== 'bigint') throw invalidArgumentValue('value', 'of type bigint', value);
        bufferValue(value, width, signed, true);
      } else {
        value = +value;
        if (type === 'integer') bufferValue(value, width, signed);
      }
      bufferBounds(this, offset, width);
      return writeBufferNumber(this, value, offset, width, type, little);
    };
    defineBufferMethod('read' + suffix, read, alias && 'read' + alias);
    defineBufferMethod('write' + suffix, write, alias && 'write' + alias);
  }
  function defineBufferMethod(name, fn, alias) {
    Object.defineProperty(fn, 'name', { value: name, configurable: true });
    const descriptor = { value: fn, writable: true, configurable: true, enumerable: true };
    Object.defineProperty(Buffer.prototype, name, descriptor);
    if (alias) Object.defineProperty(Buffer.prototype, alias, descriptor);
  }
  addNumericPair('UInt8', 'Uint8', 1, false, 'integer', 'Uint8');
  addNumericPair('Int8', 'Int8', 1, false, 'integer');
  for (const endian of ['LE', 'BE']) {
    const little = endian === 'LE';
    for (const width of [2, 4]) {
      const bits = width * 8;
      addNumericPair('UInt' + bits + endian, 'Uint' + bits, width, little, 'integer', 'Uint' + bits + endian);
      addNumericPair('Int' + bits + endian, 'Int' + bits, width, little, 'integer');
    }
    addNumericPair('Float' + endian, 'Float32', 4, little, 'float');
    addNumericPair('Double' + endian, 'Float64', 8, little, 'float');
    addNumericPair('BigUInt64' + endian, 'BigUint64', 8, little, 'bigint', 'BigUint64' + endian);
    addNumericPair('BigInt64' + endian, 'BigInt64', 8, little, 'bigint');
    for (const signed of [false, true]) {
      const suffix = (signed ? 'Int' : 'UInt') + endian;
      defineBufferMethod('read' + suffix, function (offset, width) {
        bufferWidth(width);
        bufferBounds(this, offset, width);
        return readBufferNumber(this, offset, width, 'integer', signed, little);
      }, !signed && 'readUint' + endian);
      defineBufferMethod('write' + suffix, function (value, offset, width) {
        value = +value;
        bufferWidth(width);
        bufferValue(value, width, signed);
        bufferBounds(this, offset, width);
        return writeBufferNumber(this, value, offset, width, 'integer', little);
      }, !signed && 'writeUint' + endian);
    }
  }

  const fileEncoding = (options) => typeof options === 'string' ? options : options?.encoding;
  function decodeRead(bytes, options) {
    const buffer = Buffer.from(bytes);
    const encoding = fileEncoding(options);
    return encoding == null ? buffer : buffer.toString(encoding);
  }
  function fileBytes(data, options) {
    if (typeof data === 'string') return Buffer.from(data, fileEncoding(options));
    if (ArrayBuffer.isView(data)) return new Uint8Array(data.buffer, data.byteOffset, data.byteLength);
    throw invalidArgumentValue('data', 'of type string or an instance of Buffer, TypedArray, or DataView', data);
  }
  function filePath(value) {
    if (value instanceof URL) value = fileURLToPath(value);
    const buffer = Buffer.isBuffer(value);
    if (!buffer && typeof value !== 'string') throw invalidArgumentValue('path', 'of type string or an instance of Buffer or URL', value);
    if (value.includes(buffer ? 0 : '\0')) throw Object.assign(new TypeError('Path must be a string without null bytes'), { code: 'ERR_INVALID_ARG_VALUE' });
    return value;
  }
  function fileNumber(name, value, min = 0, max = Number.MAX_SAFE_INTEGER) {
    if (typeof value !== 'number') throw invalidArgumentValue(name, 'of type number', value);
    if (!Number.isSafeInteger(value) || value < min || value > max) {
      throw Object.assign(new RangeError('The value of "' + name + '" is out of range'), { code: 'ERR_OUT_OF_RANGE' });
    }
    return value;
  }
  const fileDescriptor = (fd) => fileNumber('fd', fd, 0, 0x7fffffff);
  const fileTarget = (value) => typeof value === 'number' ? fileDescriptor(value) : filePath(value);
  const [O_RDONLY, O_WRONLY, O_RDWR, O_CREAT, O_EXCL, O_TRUNC, O_APPEND, O_SYNC, O_NOATIME] = host('fs', 'constants');
  const constants = Object.freeze({
    F_OK: 0, X_OK: 1, W_OK: 2, R_OK: 4, O_RDONLY, O_WRONLY, O_RDWR, O_CREAT, O_EXCL, O_TRUNC, O_APPEND, O_SYNC,
    ...(O_NOATIME === undefined ? {} : { O_NOATIME }),
    COPYFILE_EXCL: 1, COPYFILE_FICLONE: 2, COPYFILE_FICLONE_FORCE: 4,
    S_IFMT: 0o170000, S_IFREG: 0o100000, S_IFDIR: 0o040000, S_IFLNK: 0o120000,
    S_IFBLK: 0o060000, S_IFCHR: 0o020000, S_IFIFO: 0o010000, S_IFSOCK: 0o140000,
    S_IRWXU: 0o700, S_IRWXG: 0o070, S_IRWXO: 0o007,
    S_IRUSR: 0o400, S_IWUSR: 0o200, S_IXUSR: 0o100, S_IRGRP: 0o040, S_IWGRP: 0o020, S_IXGRP: 0o010,
    S_IROTH: 0o004, S_IWOTH: 0o002, S_IXOTH: 0o001,
  });
  function fileFlags(value) {
    if (typeof value === 'number') return fileNumber('flags', value, 0, 0x7fffffff);
    const flags = {
      r: O_RDONLY, 'r+': O_RDWR, rs: O_RDONLY | O_SYNC, sr: O_RDONLY | O_SYNC,
      'rs+': O_RDWR | O_SYNC, 'sr+': O_RDWR | O_SYNC,
      w: O_WRONLY | O_CREAT | O_TRUNC, 'w+': O_RDWR | O_CREAT | O_TRUNC,
      a: O_WRONLY | O_CREAT | O_APPEND, 'a+': O_RDWR | O_CREAT | O_APPEND,
      as: O_WRONLY | O_CREAT | O_APPEND | O_SYNC, 'as+': O_RDWR | O_CREAT | O_APPEND | O_SYNC,
    };
    if (typeof value === 'string') {
      if (Object.hasOwn(flags, value)) return flags[value];
      if (/^(?:[wa]x|x[wa])\+?$/.test(value)) return flags[value.replace('x', '')] | O_EXCL;
    }
    throw Object.assign(new TypeError('Invalid file flags: ' + value), { code: 'ERR_INVALID_ARG_VALUE' });
  }
  function fileMode(mode, fallback) {
    if (mode == null && fallback !== undefined) return fallback;
    if (typeof mode === 'string' && /^[0-7]+$/.test(mode)) mode = Number.parseInt(mode, 8);
    return fileNumber('mode', mode, 0, 0xffffffff);
  }
  const activeFileRequests = new Set();
  function fsCall(op, async, ...args) {
    const result = host('fs', op, async, ...args);
    if (!async) return result;
    activeFileRequests.add(result);
    return result.finally(() => activeFileRequests.delete(result));
  }
  const mapFile = (async, value, map) => async ? value.then(map) : map(value);
  const fileKinds = new WeakMap();
  class Stats {
    constructor(fields = []) {
      const [size, kind, atimeMs, mtimeMs, birthtimeMs, mode, dev, ino, nlink, uid, gid, rdev, blksize, blocks, ctimeMs] = fields;
      Object.assign(this, { size, mode, dev, ino, nlink, uid, gid, rdev, blksize, blocks, atimeMs, mtimeMs, ctimeMs, birthtimeMs,
        atime: new Date(atimeMs), mtime: new Date(mtimeMs), ctime: new Date(ctimeMs), birthtime: new Date(birthtimeMs) });
      fileKinds.set(this, kind);
    }
  }
  class BigIntStats {
    constructor(fields) {
      const [size, kind, atimeNs, mtimeNs, birthtimeNs, mode, dev, ino, nlink, uid, gid, rdev, blksize, blocks, ctimeNs] = fields;
      const toMs = (ns) => ns / 1000000n;
      Object.assign(this, { dev, mode, nlink, uid, gid, rdev, blksize, ino, size, blocks,
        atimeMs: toMs(atimeNs), mtimeMs: toMs(mtimeNs), ctimeMs: toMs(ctimeNs), birthtimeMs: toMs(birthtimeNs),
        atimeNs, mtimeNs, ctimeNs, birthtimeNs });
      fileKinds.set(this, kind);
    }
    get atime() { return new Date(Number(this.atimeMs)); }
    get mtime() { return new Date(Number(this.mtimeMs)); }
    get ctime() { return new Date(Number(this.ctimeMs)); }
    get birthtime() { return new Date(Number(this.birthtimeMs)); }
  }
  class Dirent {
    constructor(name, type, path) {
      Object.assign(this, { name, parentPath: path, path });
      fileKinds.set(this, type);
    }
  }
  ['isFile', 'isDirectory', 'isSymbolicLink', 'isBlockDevice', 'isCharacterDevice', 'isFIFO', 'isSocket'].forEach((name, index) => {
    for (const proto of [Stats.prototype, BigIntStats.prototype, Dirent.prototype]) {
      Object.defineProperty(proto, name, { value() { return fileKinds.get(this) === index + 1; }, writable: true, configurable: true });
    }
  });
  class Dir {
    #entries;
    constructor(path, entries) { this.path = path; this.#entries = entries.values(); }
    #open() {
      if (!this.#entries) throw Object.assign(new Error('Directory handle was closed'), { code: 'ERR_DIR_CLOSED' });
      return this.#entries;
    }
    readSync() { return this.#open().next().value ?? null; }
    closeSync() { this.#open(); this.#entries = null; }
    read(cb) { return dirCallback(cb, () => this.readSync()); }
    close(cb) { return dirCallback(cb, () => this.closeSync()); }
    async *[Symbol.asyncIterator]() {
      try { for (let entry; (entry = this.readSync()) !== null;) yield entry; }
      finally { if (this.#entries) this.closeSync(); }
    }
  }
  function dirCallback(callback, operation) {
    if (callback !== undefined) checkFileCallback(callback);
    const promise = Promise.resolve().then(operation);
    if (callback === undefined) return promise;
    callFileCallback(promise, callback);
  }
  function encodedName(name, options) {
    const encoding = fileEncoding(options);
    if (!encoding || encoding === 'utf8') return name;
    if (encoding === 'buffer' && ArrayBuffer.isView(name)) return Buffer.from(name);
    const bytes = Buffer.from(name);
    return encoding === 'buffer' ? bytes : bytes.toString(encoding);
  }
  function fileDate(value) {
    return value instanceof Date ? value.getTime() / 1000 : Number(value);
  }
  function readBufferRange(buffer, offset = 0, length) {
    if (!ArrayBuffer.isView(buffer)) throw invalidArgumentValue('buffer', 'an instance of Buffer, TypedArray, or DataView', buffer);
    offset = fileNumber('offset', offset ?? 0, 0, buffer.byteLength);
    length = fileNumber('length', length ?? buffer.byteLength - offset, 0, buffer.byteLength - offset);
    return new Uint8Array(buffer.buffer, buffer.byteOffset + offset, length);
  }
  function filePosition(position) {
    return position == null || position === -1 ? null : fileNumber('position', position);
  }
  function readFd(async, fd, buffer, offset, length, position) {
    if (offset !== null && typeof offset === 'object') ({ offset, length, position } = offset);
    const view = readBufferRange(buffer, offset, length);
    return mapFile(async, fsCall('read', async, fileDescriptor(fd), null, null, view.byteLength, filePosition(position)),
      (data) => { view.set(data); return data.length; });
  }
  function writeFd(async, fd, buffer, offset, length, position) {
    let bytes;
    if (typeof buffer === 'string') {
      bytes = fileBytes(buffer, typeof offset === 'string' ? offset : length);
      position = typeof offset === 'string' ? null : offset;
    } else {
      if (offset !== null && typeof offset === 'object') ({ offset, length, position } = offset);
      bytes = readBufferRange(buffer, offset, length);
    }
    return fsCall('write', async, fileDescriptor(fd), null, null, bytes, filePosition(position));
  }
  function vectorFd(async, fd, buffers, position, write) {
    fileDescriptor(fd);
    if (!Array.isArray(buffers)) throw invalidArgumentValue('buffers', 'an Array', buffers);
    const views = buffers.map((buffer) => readBufferRange(buffer));
    if (write) return writeFd(async, fd, Buffer.concat(views), { position });
    const data = Buffer.alloc(views.reduce((sum, view) => sum + view.length, 0));
    return mapFile(async, readFd(async, fd, data, { position }), (count) => {
      let offset = 0;
      for (const view of views) {
        if (offset >= count) break;
        view.set(data.subarray(offset, Math.min(count, offset + view.length)));
        offset += view.length;
      }
      return count;
    });
  }
  function writeFile(async, operation, filename, data, options) {
    const flags = fileFlags(options?.flag ?? (operation === 'appendFile' ? 'a' : 'w'));
    return fsCall(operation, async, fileTarget(filename), flags, fileMode(options?.mode, 0o666), fileBytes(data, options));
  }
  async function writeFilePromise(filename, data, options) {
    if (filename instanceof FileHandle) return filename.writeFile(data, options);
    if (typeof data === 'string' || ArrayBuffer.isView(data) ||
        (typeof data?.[Symbol.asyncIterator] !== 'function' && typeof data?.[Symbol.iterator] !== 'function')) {
      return writeFile(true, 'writeFile', filename, data, options);
    }
    const target = fileTarget(filename);
    const owned = typeof target !== 'number';
    const requestedEncoding = fileEncoding(options);
    const encoding = encodingName(typeof requestedEncoding === 'string' && requestedEncoding ? requestedEncoding : 'utf8');
    const signal = options?.signal;
    const abort = () => {
      if (signal?.aborted) throw Object.assign(new Error('The operation was aborted', { cause: signal.reason }), {
        name: 'AbortError', code: 'ABORT_ERR',
      });
    };
    abort();
    const fd = owned ? await fileMethods.open(true, target, options?.flag ?? 'w', options?.mode) : target;
    try {
      abort();
      for await (const chunk of data) {
        abort();
        await writeFile(true, 'writeFile', fd, chunk, encoding);
      }
    } finally {
      if (owned) await fileMethods.close(true, fd);
    }
  }
  function fileStat(async, op, target, opts) {
    const bigint = opts?.bigint === true;
    try {
      return mapFile(async, fsCall(op, async, target, bigint), (fields) =>
        bigint ? new BigIntStats(fields) : new Stats(fields));
    } catch (error) {
      if (op !== 'fstat' && opts?.throwIfNoEntry === false && error.code === 'ENOENT') return;
      throw error;
    }
  }
  function makeDirectory(async, name, opts) {
    const target = filePath(name);
    const recursive = opts?.recursive;
    if (recursive !== undefined && typeof recursive !== 'boolean') {
      throw invalidArgumentValue('options.recursive', 'of type boolean', recursive);
    }
    return mapFile(async, fsCall('mkdir', async, target, null,
      fileMode(typeof opts === 'object' ? opts?.mode : opts, 0o777), null, null, recursive),
      (created) => created && path.isAbsolute(created) ? path.toNamespacedPath(created) : created);
  }
  function copyPath(async, source, dest, options) {
    const from = filePath(source);
    const to = filePath(dest);
    const { filter, recursive = false, force = true, errorOnExist = false } = options ?? {};
    const copy = (src, dst, shallow) =>
      fsCall('cp', async, src, dst, null, null, null, recursive, force, errorOnExist, shallow);
    if (filter === undefined) return copy(from, to, false);
    if (typeof filter !== 'function') throw invalidArgumentValue('options.filter', 'of type function', filter);
    const rawNames = path.sep === '/';
    const children = (dir) => fileMethods.readdir(async, dir, rawNames ? 'buffer' : undefined);
    const appendEntry = (parent, name) => {
      if (rawNames) {
        const prefix = Buffer.isBuffer(parent) ? parent : Buffer.from(parent);
        return Buffer.concat(prefix.at(-1) === 47 ? [prefix, name] : [prefix, Buffer.from('/'), name]);
      }
      const prefix = parent.toString();
      const needsSeparator = !prefix.endsWith(path.sep) &&
        !(path.sep === '\\' && (prefix.endsWith('/') || /^[a-z]:$/i.test(prefix)));
      return prefix + (needsSeparator ? path.sep : '') + name;
    };
    const visit = (src, dst, displaySrc, displayDst) => {
      const accepted = filter(displaySrc, displayDst);
      if (!async && accepted && typeof accepted.then === 'function') {
        throw Object.assign(new TypeError('The filter must return a boolean, not a Promise'), { code: 'ERR_INVALID_RETURN_VALUE' });
      }
      return mapFile(async, async ? Promise.resolve(accepted) : accepted, (accepted) => {
        if (!accepted) return;
        return mapFile(async, copy(src, dst, true), (directory) => {
          if (!directory) return;
          return mapFile(async, children(src), (entries) => {
            const next = (name) => visit(appendEntry(src, name), appendEntry(dst, name),
              path.join(displaySrc, name.toString()), path.join(displayDst, name.toString()));
            if (async) return (async () => { for (const name of entries) await next(name); })();
            for (const name of entries) next(name);
          });
        });
      });
    };
    return visit(from, to, from.toString(), to.toString());
  }
  const fileMethods = {
    open: (async, name, flags = 'r', mode) => fsCall('open', async, filePath(name), fileFlags(flags), fileMode(mode, 0o666)),
    close: (async, fd) => fsCall('close', async, fileDescriptor(fd)),
    read: readFd, write: writeFd,
    readv: (async, fd, buffers, position) => vectorFd(async, fd, buffers, position, false),
    writev: (async, fd, buffers, position) => vectorFd(async, fd, buffers, position, true),
    readFile: (async, name, opts) => mapFile(async, fsCall('readFile', async, fileTarget(name), fileFlags(opts?.flag ?? 'r'), 0o666), (bytes) => decodeRead(bytes, opts)),
    writeFile: (async, name, data, opts) => writeFile(async, 'writeFile', name, data, opts),
    appendFile: (async, name, data, opts) => writeFile(async, 'appendFile', name, data, opts),
    stat: (async, name, opts) => fileStat(async, 'stat', filePath(name), opts),
    lstat: (async, name, opts) => fileStat(async, 'lstat', filePath(name), opts),
    fstat: (async, fd, opts) => fileStat(async, 'fstat', fileDescriptor(fd), opts),
    mkdir: makeDirectory,
    rm: (async, name, opts) => fsCall('rm', async, filePath(name), null, null, null, null, opts?.recursive === true, opts?.force === true),
    rmdir: (async, name, opts) => fsCall('rmdir', async, filePath(name), null, null, null, null, opts?.recursive === true),
    readdir(async, name, opts) {
      const path = filePath(name);
      return mapFile(async, fsCall('readdir', async, path, fileEncoding(opts) === 'buffer'), (entries) => entries.map(([name, kind]) =>
        opts?.withFileTypes ? new Dirent(encodedName(name, opts), kind, path) : encodedName(name, opts)));
    },
    opendir(async, name, opts) {
      const path = filePath(name);
      return mapFile(async, fsCall('opendir', async, path, fileEncoding(opts) === 'buffer'), (entries) =>
        new Dir(path, entries.map(([name, kind]) => new Dirent(encodedName(name, opts), kind, path))));
    },
    unlink: (async, name) => fsCall('unlink', async, filePath(name)),
    rename: (async, old, name) => fsCall('rename', async, filePath(old), filePath(name)),
    copyFile: (async, old, name, mode = 0) => fsCall('copyfile', async, filePath(old), filePath(name), fileNumber('mode', mode, 0, 7)),
    cp: copyPath,
    symlink: (async, old, name, type) => fsCall('symlink', async, filePath(old), filePath(name), null, null, null, false, type === 'dir' || type === 'junction'),
    readlink: (async, name, opts) => mapFile(async, fsCall('readlink', async, filePath(name)), (text) => encodedName(text, opts)),
    realpath: (async, name, opts) => mapFile(async, fsCall('realpath', async, filePath(name)), (text) => encodedName(text, opts)),
    access: (async, name, mode = 0) => fsCall('access', async, filePath(name), null, fileNumber('mode', mode, 0, 7)),
    chmod: (async, name, mode) => fsCall('chmod', async, filePath(name), null, fileMode(mode)),
    utimes: (async, name, atime, mtime) => fsCall('utimes', async, filePath(name), null, null, fileDate(atime), fileDate(mtime)),
    truncate: (async, name, len = 0) => fsCall(typeof name === 'number' ? 'ftruncate' : 'truncate', async, fileTarget(name), null, null, Math.max(0, fileNumber('len', len, -Number.MAX_SAFE_INTEGER))),
    ftruncate: (async, fd, len = 0) => fsCall('ftruncate', async, fileDescriptor(fd), null, null, Math.max(0, fileNumber('len', len, -Number.MAX_SAFE_INTEGER))),
    fsync: (async, fd) => fsCall('fsync', async, fileDescriptor(fd)),
    fdatasync: (async, fd) => fsCall('fdatasync', async, fileDescriptor(fd)),
    mkdtemp: (async, name, opts) => mapFile(async, fsCall('mkdtemp', async, filePath(name)), (text) => encodedName(text, opts)),
  };
  class FileHandle extends EventEmitter {
    #fd;
    constructor(fd) { super(); this.#fd = fd; }
    get fd() { return this.#fd; }
    async close() {
      if (this.#fd < 0) return;
      const fd = this.#fd;
      this.#fd = -1;
      await fileMethods.close(true, fd);
      this.emit('close');
    }
    async read(buffer = {}, offset, length, position) {
      if (!ArrayBuffer.isView(buffer) && buffer !== null && typeof buffer === 'object') {
        const opts = buffer;
        buffer = opts.buffer ?? Buffer.alloc(16384);
        ({ offset, length, position } = opts);
      }
      return { bytesRead: await readFd(true, this.#fd, buffer, offset, length, position), buffer };
    }
    async write(buffer, ...args) {
      return { bytesWritten: await writeFd(true, this.#fd, buffer, ...args), buffer };
    }
    async readFile(options) { return fileMethods.readFile(true, this.#fd, options); }
    async writeFile(data, options) { return writeFilePromise(this.#fd, data, options); }
    async appendFile(data, options) { return fileMethods.appendFile(true, this.#fd, data, options); }
    async stat(options) { return fileMethods.fstat(true, this.#fd, options); }
    async truncate(len) { return fileMethods.ftruncate(true, this.#fd, len); }
    async sync() { return fileMethods.fsync(true, this.#fd); }
    async datasync() { return fileMethods.fdatasync(true, this.#fd); }
  }
  const promises = { constants, writeFile: writeFilePromise, async open(...args) { return new FileHandle(await fileMethods.open(true, ...args)); } };
  function existsSync(filename) {
    try {
      return fsCall('exists', false, filePath(filename));
    } catch {
      return false;
    }
  }
  const fs = {
    existsSync,
    exists(filename, callback) {
      checkFileCallback(callback);
      timers.setImmediate(() => callback(existsSync(filename)));
    },
    promises, constants, Stats, Dirent, Dir, F_OK: 0, X_OK: 1, W_OK: 2, R_OK: 4,
  };
  function checkFileCallback(callback, name = 'callback') {
    if (typeof callback !== 'function') throw invalidArgumentValue(name, 'of type function', callback);
  }
  function callFileCallback(promise, callback, trailing = []) {
    promise.then(
      (value) => nextTick(() => value === undefined ? callback(null) : callback(null, value, ...trailing)),
      (error) => nextTick(() => callback(error)),
    );
  }
  for (const [name, method] of Object.entries(fileMethods)) {
    fs[name + 'Sync'] = (...args) => method(false, ...args);
    fs[name] = (...args) => {
      if (['fsync', 'fdatasync'].includes(name)) fileDescriptor(args[0]);
      const callback = args.pop();
      checkFileCallback(callback, name === 'cp' ? 'cb' : 'callback');
      const trailing = ['read', 'write', 'readv', 'writev'].includes(name) ? [args[1]] : [];
      callFileCallback(name === 'cp' ? Promise.resolve().then(() => method(true, ...args)) : method(true, ...args),
        callback, trailing);
    };
    if (!Object.hasOwn(promises, name) && !['close', 'read', 'write', 'readv', 'writev', 'fstat', 'ftruncate', 'fsync', 'fdatasync'].includes(name)) {
      promises[name] = async (...args) => method(true, ...args);
    }
  }
  function* walkGlob(pattern, options) {
    const patterns = (value, name) => {
      const values = Array.isArray(value) ? value : [value];
      for (const item of values) {
        if (typeof item !== 'string') throw invalidArgumentValue(name, 'of type string', item);
      }
      return values;
    };
    if (options !== undefined && (options === null || typeof options !== 'object')) {
      throw invalidArgumentValue('options', 'of type object', options);
    }
    const { cwd = process.cwd(), exclude, withFileTypes = false } = options ?? {};
    const base = cwd instanceof URL ? fileURLToPath(cwd) : cwd;
    if (typeof base !== 'string') throw invalidArgumentValue('options.cwd', 'of type string or an instance of URL', cwd);
    if (typeof withFileTypes !== 'boolean') throw invalidArgumentValue('options.withFileTypes', 'of type boolean', withFileTypes);
    if (exclude !== undefined && typeof exclude !== 'function' && !Array.isArray(exclude)) {
      throw invalidArgumentValue('options.exclude', 'of type function or an Array', exclude);
    }
    const ignored = Array.isArray(exclude) ? patterns(exclude, 'options.exclude') : [];
    const results = new Set();
    const exclusions = new Map();
    const separators = path.sep === '/' ? /\/+/ : /[\\/]+/;
    for (const item of patterns(pattern, 'pattern')) {
      const root = path.parse(item).root;
      const start = root || base;
      const segments = item.slice(root.length).split(separators).filter(part => part && part !== '.');
      const directoryOnly = item.endsWith('/') || item.endsWith(path.sep);
      yield* visit(root, 0);

      function* visit(prefix, index) {
        if (index >= segments.length) return;
        const segment = segments[index];
        const recursive = segment === '**';
        const last = index === segments.length - 1;
        if (segment === '..') {
          yield* visit(path.join(prefix, '..'), index + 1);
          return;
        }
        if (recursive && !last) yield* visit(prefix, index + 1);
        const directory = path.isAbsolute(prefix) ? prefix : path.join(start, prefix);
        const entries = yield { directory };
        for (const entry of entries) {
          if (entry.name.startsWith('.') && !segment.startsWith('.')) continue;
          if (!recursive && !path.matchesGlob(entry.name, segment)) continue;
          const name = path.join(prefix, entry.name);
          if (!exclusions.has(name)) {
            exclusions.set(name, typeof exclude === 'function'
              ? Boolean(exclude(withFileTypes ? entry : name))
              : ignored.some(pattern => path.matchesGlob(name, pattern)));
          }
          if (exclusions.get(name)) continue;
          if (last && (!directoryOnly || entry.isDirectory()) && !results.has(name)) {
            results.add(name);
            yield { value: withFileTypes ? entry : name };
          }
          if (entry.isDirectory()) {
            if (recursive) yield* visit(name, index);
            else if (!last) yield* visit(name, index + 1);
          }
        }
      }
    }
  }
  const globEntries = (error) => {
    if (error.code === 'ENOENT' || error.code === 'ENOTDIR') return [];
    throw error;
  };
  function globSync(pattern, options) {
    const walk = walkGlob(pattern, options);
    const results = [];
    for (let step = walk.next(); !step.done;) {
      const { directory, value } = step.value;
      if (directory === undefined) {
        results.push(value);
        step = walk.next();
      } else {
        let entries;
        try { entries = fileMethods.readdir(false, directory, { withFileTypes: true }); }
        catch (error) { entries = globEntries(error); }
        step = walk.next(entries);
      }
    }
    return results;
  }
  const globPaths = async function* glob(pattern, options) {
    const walk = walkGlob(pattern, options);
    for (let step = walk.next(); !step.done;) {
      const { directory, value } = step.value;
      if (directory === undefined) {
        yield value;
        step = walk.next();
      } else {
        const entries = await fileMethods.readdir(true, directory, { withFileTypes: true }).catch(globEntries);
        step = walk.next(entries);
      }
    }
  };
  fs.globSync = globSync;
  fs.glob = function glob(pattern, options, callback) {
    if (typeof options === 'function') [callback, options] = [options, undefined];
    checkFileCallback(callback);
    callFileCallback(Array.fromAsync(globPaths(pattern, options)), callback);
  };
  promises.glob = globPaths;
  fs.watch = (name, options, listener) => {
    if (typeof options === 'function') [listener, options] = [options, undefined];
    if (typeof options === 'string') options = { encoding: options };
    const filename = filePath(name);
    const { encoding = 'utf8', persistent = true, recursive = false, signal } = options ?? {};
    const watcher = new EventEmitter();
    if (listener !== undefined) watcher.on('change', listener);
    function snapshot(target, info = fs.statSync(target)) {
      if (!info.isDirectory()) return new Map([[path.basename(target), info]]);
      const result = new Map();
      function scan(directory, prefix) {
        for (const entry of fs.readdirSync(directory, { withFileTypes: true })) {
          const name = prefix + entry.name;
          const child = path.join(directory, entry.name);
          try {
            result.set(name, fs.lstatSync(child));
            if (recursive && entry.isDirectory()) scan(child, name + path.sep);
          } catch (error) {
            if (error.code !== 'ENOENT') throw error;
          }
        }
      }
      scan(target, '');
      return result;
    }
    let previous = snapshot(filename);
    let closed = false;
    let abortCleanup;
    const timer = timers.setInterval(() => {
      let current;
      try { current = snapshot(filename); }
      catch (error) {
        if (error.code === 'ENOENT') current = new Map();
        else { watcher.emit('error', error); return; }
      }
      function emit(event, name) {
        if (!closed) watcher.emit('change', event, encoding === 'buffer' ? Buffer.from(name) : Buffer.from(name).toString(encoding));
      }
      for (const [name, info] of current) {
        const old = previous.get(name);
        if (!old || old.ino !== info.ino) emit('rename', name);
        else if (old.mtimeMs !== info.mtimeMs || old.size !== info.size || old.mode !== info.mode) emit('change', name);
      }
      for (const name of previous.keys()) if (!current.has(name)) emit('rename', name);
      previous = current;
    }, 100);
    timerRefs(watcher, timer);
    watcher.close = () => {
      if (closed) return;
      closed = true;
      timers.clearInterval(timer);
      abortCleanup?.();
      nextTick(() => watcher.emit('close'));
    };
    if (!persistent) watcher.unref();
    if (signal?.aborted) watcher.close();
    else if (signal) abortCleanup = webEvents.onAbort(signal, watcher.close);
    return watcher;
  };
  function timerRefs(watcher, timer) {
    watcher.ref = () => { timer.ref(); return watcher; };
    watcher.unref = () => { timer.unref(); return watcher; };
  }
  const statWatchers = new Map();
  const statWatchPath = (name) => path.resolve(filePath(name).toString());
  function watchedStat(filename, bigint) {
    try {
      return fsCall('stat', false, filename, bigint);
    } catch {
      return null;
    }
  }
  function watchStats(fields, bigint) {
    return bigint ? new BigIntStats(fields ?? Array(15).fill(0n)) : new Stats(fields ?? Array(15).fill(0));
  }
  fs.watchFile = (name, options, listener) => {
    if (typeof options === 'function') [listener, options] = [options, undefined];
    const filename = statWatchPath(name);
    checkFileCallback(listener);
    const { persistent = true, interval = 5007, bigint = false } = options ?? {};
    fileNumber('interval', interval);
    let entry = statWatchers.get(filename);
    if (entry === undefined) {
      const watcher = new EventEmitter();
      let previous = watchedStat(filename, bigint);
      let lastPresent = previous;
      const timer = timers.setInterval(() => {
        const current = watchedStat(filename, bigint);
        if (current === null ? previous !== null : previous === null ||
          current.some((value, index) => index !== 2 && value !== previous[index])) {
          const old = previous ?? lastPresent;
          previous = current;
          if (current !== null) lastPresent = current;
          watcher.emit('change', watchStats(current, bigint), watchStats(old, bigint));
        }
      }, interval);
      timerRefs(watcher, timer);
      watcher.stop = () => {
        if (statWatchers.get(filename)?.watcher !== watcher) return;
        timers.clearInterval(timer);
        statWatchers.delete(filename);
        nextTick(() => watcher.emit('stop'));
      };
      if (!persistent) watcher.unref();
      if (previous === null) nextTick(() => {
        if (statWatchers.get(filename)?.watcher === watcher) {
          const missing = watchStats(null, bigint);
          watcher.emit('change', missing, missing);
        }
      });
      entry = { watcher };
      statWatchers.set(filename, entry);
    }
    entry.watcher.on('change', listener);
    return entry.watcher;
  };
  fs.unwatchFile = (name, listener) => {
    const filename = statWatchPath(name);
    const entry = statWatchers.get(filename);
    if (entry === undefined) return;
    const { watcher } = entry;
    if (typeof listener === 'function') watcher.removeListener('change', listener);
    else watcher.removeAllListeners('change');
    if (!watcher.listenerCount('change')) watcher.stop();
  };
  fs.realpath.native = fs.realpath;
  fs.realpathSync.native = fs.realpathSync;

  function installFileStreams({ Readable, Writable }) {
    function makeStdioWritable(kind, fd) {
      const writable = new Writable({
        write(chunk, encoding, callback) {
          host(kind, fileBytes(chunk, encoding));
          callback();
        },
      });
      writable.fd = fd;
      writable.readable = false;
      if (tty.isatty(fd)) writable.isTTY = true;
      return writable;
    }
    process.stdout = makeStdioWritable('stdout', 1);
    process.stderr = makeStdioWritable('stderr', 2);

    function initialize(stream, name, options, flags) {
      stream.fd = options.fd ?? null;
      stream.path = stream.fd === null ? filePath(name) : name;
      stream.pending = stream.fd === null;
      stream.autoClose = options.autoClose !== false;
      stream._openFile = async () => {
        if (stream.fd === null) {
          stream.fd = await fileMethods.open(true, stream.path, options.flags ?? flags, options.mode);
          stream.pending = false;
          stream.emit('open', stream.fd);
        }
        stream.emit('ready');
      };
    }
    function construct(callback) {
      this._openFile().then(() => callback(), callback);
    }
    function destroy(error, callback) {
      const close = async () => {
        await this._fileOperation?.catch(() => {});
        if (this.autoClose && this.fd !== null) {
          const fd = this.fd;
          this.fd = null;
          await fileMethods.close(true, fd);
        }
      };
      close().then(() => callback(error), failure => callback(error || failure));
    }
    class ReadStream extends Readable {
      constructor(name, options = {}) {
        if (typeof options === 'string') options = { encoding: options };
        const start = options.start == null ? null : fileNumber('start', options.start);
        const end = options.end == null ? Infinity : fileNumber('end', options.end, start ?? 0);
        super({
          highWaterMark: options.highWaterMark ?? 64 * 1024,
          encoding: options.encoding, emitClose: options.emitClose,
          autoDestroy: options.autoClose !== false, construct, destroy,
        });
        initialize(this, name, options, 'r');
        this.bytesRead = 0;
        this._read = (size) => {
          const position = start === null ? null : start + this.bytesRead;
          const length = Math.min(Math.max(1, size), end - (position ?? this.bytesRead) + 1);
          if (length <= 0) return void this.push(null);
          const chunk = Buffer.alloc(length);
          this._fileOperation = readFd(true, this.fd, chunk, 0, length, position);
          this._fileOperation.then(read => {
            if (this.destroyed) return;
            this.bytesRead += read;
            this.push(read ? chunk.subarray(0, read) : null);
          }, error => this.destroy(error));
        };
      }
    }
    function writeStreamChunk(chunk) {
      return ArrayBuffer.isView(chunk) && !(chunk instanceof Uint8Array)
        ? Buffer.from(chunk.buffer, chunk.byteOffset, chunk.byteLength) : chunk;
    }
    class WriteStream extends Writable {
      write(chunk, encoding, callback) {
        return super.write(writeStreamChunk(chunk), encoding, callback);
      }
      end(chunk, encoding, callback) {
        return super.end(writeStreamChunk(chunk), encoding, callback);
      }
      constructor(name, options = {}) {
        if (typeof options === 'string') options = { encoding: options };
        const start = options.start === undefined ? null : fileNumber('start', options.start);
        super({
          highWaterMark: options.highWaterMark, defaultEncoding: options.encoding,
          emitClose: options.emitClose, autoDestroy: options.autoClose !== false, construct, destroy,
        });
        initialize(this, name, options, 'w');
        this.bytesWritten = 0;
        this._write = (bytes, encoding, callback) => {
          this._fileOperation = (async () => {
            for (let offset = 0; offset < bytes.length;) {
              const position = start === null ? null : start + this.bytesWritten;
              const written = await writeFd(true, this.fd, bytes, offset, bytes.length - offset, position);
              if (!written) throw new Error('Unable to write to file');
              offset += written;
              this.bytesWritten += written;
            }
          })();
          this._fileOperation.then(() => callback(), callback);
        };
      }
    }
    fs.ReadStream = ReadStream;
    fs.WriteStream = WriteStream;
    fs.createReadStream = (name, options) => new ReadStream(name, options);
    fs.createWriteStream = (name, options) => new WriteStream(name, options);
  }

  let defaultMaxListeners = 10;
  let webEvents;
  const targetMaxListeners = new WeakMap();
  const errorMonitor = Symbol('events.errorMonitor');
  const captureRejectionSymbol = Symbol.for('nodejs.rejection');
  const captureRejections = Symbol('captureRejections');
  function validateBooleanProperty(name, value) {
    if (typeof value !== 'boolean') {
      throw Object.assign(new TypeError('The "' + name + '" property must be of type boolean. Received ' +
        describeReceived(value)), { code: 'ERR_INVALID_ARG_TYPE' });
    }
  }
  function EventEmitter(options) {
    EventEmitter.init.call(this, options);
  }
  EventEmitter.init = function init(options) {
    if (!this._events || !Object.hasOwn(this, '_events')) {
      this._events = Object.create(null);
      this._eventsCount = 0;
    }
    const capture = options?.captureRejections;
    if (capture) validateBooleanProperty('options.captureRejections', capture);
    this[captureRejections] = capture || EventEmitter.prototype[captureRejections];
  };
  EventEmitter.prototype[captureRejections] = false;
  function captureListenerRejection(emitter, result, name, args) {
    try {
      const then = result.then;
      if (typeof then === 'function') {
        Reflect.apply(then, result, [undefined, (error) => {
          nextTick(() => {
            const handler = emitter[captureRejectionSymbol];
            if (typeof handler === 'function') {
              Reflect.apply(handler, emitter, [error, name, ...args]);
            } else {
              const capture = emitter[captureRejections];
              try {
                emitter[captureRejections] = false;
                emitter.emit('error', error);
              } finally {
                emitter[captureRejections] = capture;
              }
            }
          });
        }]);
      }
    } catch (error) {
      emitter.emit('error', error);
    }
  }
  function validateListener(listener) {
    if (typeof listener !== 'function') {
      throw invalidArgumentValue('listener', 'of type function', listener);
    }
  }
  function validateMaxListeners(count) {
    if (typeof count !== 'number') throw invalidArgumentValue('n', 'of type number', count);
    if (count < 0 || Number.isNaN(count)) {
      throw Object.assign(new RangeError('The value of "n" is out of range. It must be >= 0. Received ' + count),
        { code: 'ERR_OUT_OF_RANGE' });
    }
  }
  function addEventListener(emitter, name, fn, prepend) {
    validateListener(fn);
    if (!emitter._events || !Object.hasOwn(emitter, '_events')) {
      emitter._events = Object.create(null);
      emitter._eventsCount = 0;
    }
    if (emitter._events.newListener) emitter.emit('newListener', name, fn.listener || fn);
    const events = emitter._events || (emitter._events = Object.create(null));
    const current = events[name];
    if (current === undefined) {
      events[name] = fn;
      emitter._eventsCount++;
    }
    else {
      const listeners = events[name] = typeof current === 'function' ? [current] : current;
      if (prepend) listeners.unshift(fn);
      else listeners.push(fn);
      const max = getEmitterMaxListeners(emitter);
      if (max > 0 && listeners.length > max && !listeners.warned) {
        listeners.warned = true;
        const count = listeners.length;
        const emitterName = emitter.constructor?.name || 'Object';
        const warning = new Error('Possible EventEmitter memory leak detected. ' + count + ' ' +
          String(name) + ' listeners added to [' + emitterName + ']. MaxListeners is ' + max +
          '. Use emitter.setMaxListeners() to increase limit');
        process.emitWarning(Object.assign(warning, { name: 'MaxListenersExceededWarning', emitter, count, type: name }));
      }
    }
    return emitter;
  }
  function wrapOnce(emitter, name, fn) {
    validateListener(fn);
    let fired = false;
    const wrapped = (...args) => {
      if (fired) return;
      fired = true;
      emitter.removeListener(name, wrapped);
      return Reflect.apply(fn, emitter, args);
    };
    wrapped.listener = fn;
    return wrapped;
  }
  function getEmitterMaxListeners(emitter) {
    return emitter._maxListeners ?? defaultMaxListeners;
  }
  function rawEventListeners(emitter, name) {
    const current = emitter._events?.[name];
    return typeof current === 'function' ? [current] : current?.slice() ?? [];
  }
  Object.assign(EventEmitter.prototype, {
    addListener(name, fn) { return addEventListener(this, name, fn, false); },
    prependListener(name, fn) { return addEventListener(this, name, fn, true); },
    once(name, fn) { return this.on(name, wrapOnce(this, name, fn)); },
    prependOnceListener(name, fn) { return this.prependListener(name, wrapOnce(this, name, fn)); },
    removeListener(name, fn) {
      validateListener(fn);
      const current = this._events?.[name];
      if (current === undefined) return this;
      let removed;
      if (typeof current === 'function') {
        if (current !== fn && current.listener !== fn) return this;
        removed = current;
        if (--this._eventsCount === 0) this._events = Object.create(null);
        else delete this._events[name];
      } else {
        const index = current.findLastIndex((entry) => entry === fn || entry.listener === fn);
        if (index === -1) return this;
        [removed] = current.splice(index, 1);
        if (current.length === 1) this._events[name] = current[0];
      }
      if (this._events.removeListener) this.emit('removeListener', name, removed.listener || removed);
      return this;
    },
    removeAllListeners(name) {
      if (!this._events) return this;
      if (arguments.length === 0) {
        if (this._events.removeListener) {
          for (const key of Reflect.ownKeys(this._events)) {
            if (key !== 'removeListener') this.removeAllListeners(key);
          }
          this.removeAllListeners('removeListener');
        }
        this._events = Object.create(null);
        this._eventsCount = 0;
      } else if (!this._events.removeListener) {
        if (Object.hasOwn(this._events, name)) {
          delete this._events[name];
          this._eventsCount--;
        }
      }
      else {
        for (const fn of rawEventListeners(this, name).reverse()) this.removeListener(name, fn);
      }
      return this;
    },
    rawListeners(name) { return rawEventListeners(this, name); },
    listeners(name) { return rawEventListeners(this, name).map((fn) => fn.listener || fn); },
    eventNames() { return this._events ? Reflect.ownKeys(this._events) : []; },
    listenerCount(name, listener) {
      const current = this._events?.[name];
      if (current === undefined) return 0;
      if (listener === undefined) return typeof current === 'function' ? 1 : current.length;
      const matches = (fn) => fn === listener || fn.listener === listener;
      return typeof current === 'function' ? Number(matches(current)) : current.filter(matches).length;
    },
    getMaxListeners() { return getEmitterMaxListeners(this); },
    setMaxListeners(count) {
      validateMaxListeners(count);
      this._maxListeners = count;
      return this;
    },
    emit(name, ...args) {
      if (name === 'error' && this._events?.[errorMonitor]) this.emit(errorMonitor, ...args);
      const listeners = rawEventListeners(this, name);
      if (!listeners.length && name === 'error') {
        const context = args[0];
        if (context instanceof Error) throw context;
        let description;
        try { description = inspect(context); }
        catch { description = String(context); }
        throw Object.assign(new Error('Unhandled error. (' + description + ')'),
          { code: 'ERR_UNHANDLED_ERROR', context });
      }
      for (let i = 0; i < listeners.length; i++) {
        const fn = listeners[i];
        const result = Reflect.apply(fn, this, args);
        if (result != null && this[captureRejections]) captureListenerRejection(this, result, name, args);
      }
      return listeners.length > 0;
    },
  });
  EventEmitter.prototype.on = EventEmitter.prototype.addListener;
  EventEmitter.prototype.off = EventEmitter.prototype.removeListener;
  Object.assign(EventEmitter, {
    EventEmitter, errorMonitor, captureRejectionSymbol,
    addAbortListener(signal, listener) {
      if (!(signal instanceof AbortSignal)) {
        throw invalidArgumentValue('signal', 'an instance of AbortSignal', signal);
      }
      validateListener(listener);
      let remove;
      if (signal.aborted) queueMicrotask(listener);
      else {
        signal.addEventListener('abort', listener, { once: true, [webEvents.kResistStopPropagation]: true });
        remove = () => signal.removeEventListener('abort', listener);
      }
      return { __proto__: null, [Symbol.dispose]() { remove?.(); } };
    },
    listenerCount(emitter, name) {
      return typeof emitter.listenerCount === 'function' ? emitter.listenerCount(name) :
        EventEmitter.prototype.listenerCount.call(emitter, name);
    },
    getMaxListeners(emitter) {
      if (emitter instanceof EventTarget) {
        return targetMaxListeners.get(emitter) ?? (emitter instanceof AbortSignal ? 0 : defaultMaxListeners);
      }
      if (typeof emitter?.getMaxListeners !== 'function') {
        throw invalidArgumentValue('emitter', 'an instance of EventEmitter', emitter);
      }
      return emitter.getMaxListeners();
    },
    setMaxListeners(count = defaultMaxListeners, ...emitters) {
      validateMaxListeners(count);
      if (!emitters.length) defaultMaxListeners = count;
      for (const emitter of emitters) {
        if (emitter instanceof EventTarget) {
          targetMaxListeners.set(emitter, count);
          continue;
        }
        if (typeof emitter?.setMaxListeners !== 'function') {
          throw invalidArgumentValue('eventTargets', 'an instance of EventEmitter', emitter);
        }
        emitter.setMaxListeners(count);
      }
    },
    getEventListeners(emitter, name) {
      if (typeof emitter?.listeners === 'function') return emitter.listeners(name);
      if (emitter instanceof EventTarget) return webEvents.eventListeners(emitter, name);
      const error = invalidArgumentValue('emitter', 'an instance of EventEmitter or EventTarget', emitter);
      Object.defineProperty(error, 'toString', { configurable: true, writable: true,
        value() { return this.name + ' [' + this.code + ']: ' + this.message; },
      });
      throw error;
    },
  });
  Object.defineProperty(EventEmitter, 'captureRejections', {
    enumerable: true,
    get: () => EventEmitter.prototype[captureRejections],
    set(value) {
      validateBooleanProperty('EventEmitter.captureRejections', value);
      EventEmitter.prototype[captureRejections] = value;
    },
  });
  Object.defineProperty(EventEmitter, 'defaultMaxListeners', {
    enumerable: true,
    get: () => defaultMaxListeners,
    set(count) {
      validateMaxListeners(count);
      defaultMaxListeners = count;
    },
  });
  function validateAbortOptions(options) {
    if (options === null || typeof options !== 'object') {
      throw invalidArgumentValue('options', 'of type object', options);
    }
    const { signal } = options;
    if (signal !== undefined && !(signal instanceof AbortSignal)) {
      throw invalidArgumentValue('options.signal', 'an instance of AbortSignal', signal);
    }
    return signal;
  }
  function abortError(signal) {
    return Object.assign(new Error('The operation was aborted', { cause: signal.reason }),
      { name: 'AbortError', code: 'ABORT_ERR' });
  }
  function watchAbort(signal, listener) {
    signal.addEventListener('abort', listener);
    const remove = webEvents.onAbort(signal, listener);
    return () => {
      remove();
      signal.removeEventListener('abort', listener);
    };
  }
  function subscribe(emitter, name, listener) {
    if (typeof emitter?.on === 'function' && typeof emitter.removeListener === 'function') {
      emitter.on(name, listener);
      return () => emitter.removeListener(name, listener);
    }
    if (typeof emitter?.addEventListener === 'function' && typeof emitter.removeEventListener === 'function') {
      emitter.addEventListener(name, listener);
      return () => emitter.removeEventListener(name, listener);
    }
    throw invalidArgumentValue('emitter', 'an instance of EventEmitter or EventTarget', emitter);
  }
  EventEmitter.once = async (emitter, name, options = {}) => {
    const signal = validateAbortOptions(options);
    if (signal?.aborted) throw abortError(signal);
    return new Promise((resolve, reject) => {
      let unsubscribe, removeError, removeAbort;
      function cleanup() {
        unsubscribe?.();
        removeError?.();
        removeAbort?.();
      }
      const fail = (error) => { cleanup(); reject(error); };
      unsubscribe = subscribe(emitter, name, (...args) => { cleanup(); resolve(args); });
      if (typeof emitter.on === 'function' && typeof emitter.removeListener === 'function' && name !== 'error') {
        removeError = subscribe(emitter, 'error', fail);
      }
      if (signal?.aborted) fail(abortError(signal));
      else if (signal) removeAbort = watchAbort(signal, () => fail(abortError(signal)));
    });
  };
  EventEmitter.on = (emitter, name, options = {}) => {
    const signal = validateAbortOptions(options);
    if (signal?.aborted) throw abortError(signal);
    const queued = [];
    const waiting = [];
    let finished = false, failure, failed = false;
    const remove = [];
    function finish() {
      if (finished) return;
      finished = true;
      for (const off of remove.splice(0)) off();
      for (const waiter of waiting.splice(0)) waiter.resolve({ value: undefined, done: true });
    }
    function fail(error) {
      if (waiting.length) waiting.shift().reject(error);
      else { failure = error; failed = true; }
      finish();
    }
    remove.push(subscribe(emitter, name, (...args) => {
      if (waiting.length) waiting.shift().resolve({ value: args, done: false });
      else queued.push(args);
    }));
    if (typeof emitter.on === 'function' && typeof emitter.removeListener === 'function' && name !== 'error') {
      remove.push(subscribe(emitter, 'error', fail));
    }
    for (const event of options.close ?? []) remove.push(subscribe(emitter, event, finish));
    if (signal?.aborted) fail(abortError(signal));
    else if (signal) remove.push(watchAbort(signal, () => fail(abortError(signal))));
    return {
      [Symbol.asyncIterator]() { return this; },
      async next() {
        if (queued.length) return { value: queued.shift(), done: false };
        if (failed) { failed = false; throw failure; }
        if (finished) return { value: undefined, done: true };
        return new Promise((resolve, reject) => waiting.push({ resolve, reject }));
      },
      async return() { finish(); return { value: undefined, done: true }; },
      throw(error) {
        if (!(error instanceof Error)) {
          throw Object.assign(new TypeError('The "EventEmitter.AsyncIterator" property must be an instance of Error. Received ' +
            describeReceived(error)), { code: 'ERR_INVALID_ARG_TYPE' });
        }
        fail(error);
      },
    };
  };

  const omitInspectStack = Symbol('omitInspectStack');
  const inspectURLParts = Symbol();
  const arrayBufferDetached = Object.getOwnPropertyDescriptor(ArrayBuffer.prototype, 'detached').get;
  function inspectConstructor(item, nativeName) {
    const prototype = Object.getPrototypeOf(item);
    if (prototype === null) return '[' + (nativeName || 'Object') + ': null prototype]';
    const constructor = Object.getOwnPropertyDescriptor(prototype, 'constructor')?.value;
    return typeof constructor === 'function' && constructor !== Object ? constructor.name : '';
  }
  function inspectNumber(item, numericSeparator) {
    if (Object.is(item, -0)) return '-0';
    let text = String(item);
    if (numericSeparator && !text.includes('e')) {
      const [integer, fraction] = text.split('.');
      text = integer.replace(/\B(?=(?:\d{3})+(?!\d))/g, '_') +
        (fraction === undefined ? '' : '.' + fraction.replace(/\d{3}(?=\d)/g, '$&_'));
    }
    return typeof item === 'bigint' ? text + 'n' : text;
  }
  function inspectAdapter(op, item, limit, options, depth) {
    const { showHidden, getters, numericSeparator, customInspect, sorted } = options;
    const date = types.isDate(item);
    const regexp = types.isRegExp(item);
    const nativeLabel = () => {
      const constructor = inspectConstructor(item);
      const name = date ? 'Date' : 'RegExp';
      const value = date ? (Number.isNaN(Date.prototype.getTime.call(item)) ?
        'Invalid Date' : Date.prototype.toISOString.call(item)) : RegExp.prototype.toString.call(item);
      return constructor && constructor !== name ? constructor + ' ' + value : value;
    };
    const functionLabel = () => {
      const async = types.isAsyncFunction(item);
      const generator = types.isGeneratorFunction(item);
      const kind = (async ? 'Async' : '') + (generator ? 'Generator' : '') + 'Function';
      const prototype = Object.getPrototypeOf(item);
      const name = Object.getOwnPropertyDescriptor(item, 'name')?.value;
      const constructor = prototype && inspectConstructor(item);
      const tag = item[Symbol.toStringTag];
      return '[' + kind + (prototype === null ? ' (null prototype)' : '') +
        (name ? ': ' + name : ' (anonymous)') + ']' +
        (constructor && constructor !== kind && constructor !== 'Function' ? ' ' + constructor : '') +
        (typeof tag === 'string' && tag !== kind && tag !== constructor ? ' [' + tag + ']' : '');
    };
    const errorLabel = () => (!options[omitInspectStack] && item.stack) ||
      '[' + Error.prototype.toString.call(item) + ']';
    const error = item instanceof Error || types.isNativeError(item);
    if (op === 0) {
      if (typeof item === 'function') {
        if (!showHidden && Reflect.ownKeys(item).every((key) => !Object.prototype.propertyIsEnumerable.call(item, key))) {
          return functionLabel();
        }
        return;
      }
      if (typeof item === 'number' || typeof item === 'bigint') return inspectNumber(item, numericSeparator);
      if (item === null || typeof item !== 'object') return String(item);
      if (error && !Object.hasOwn(item, 'cause') &&
          !Object.keys(item).some((key) => !['name', 'message', 'stack'].includes(key))) {
        return errorLabel();
      }
      if ((date || regexp) && !showHidden && !Object.keys(item).length) return nativeLabel();
      return;
    }
    if (op === 1) {
      if (typeof item === 'function') return functionLabel();
      const name = typedArrayName.call(item);
      if (name) return '[' + (Buffer.isBuffer(item) ? 'Buffer' : name) + ']';
      const constructor = types.isArgumentsObject(item) ? '[Arguments]' : inspectConstructor(item, depth);
      if (types.isAnyArrayBuffer(item)) {
        const name = types.isSharedArrayBuffer(item) ? 'SharedArrayBuffer' : 'ArrayBuffer';
        return '[' + (constructor && constructor !== name ? constructor + ' [' + name + ']' : name) + ']';
      }
      const empty = !Reflect.ownKeys(item).some((key) =>
        (key !== 'length' || !Array.isArray(item)) && (showHidden || Object.prototype.propertyIsEnumerable.call(item, key)));
      if (Array.isArray(item)) {
        if (item.length || !empty || showHidden) return '[Array]';
        return constructor && constructor !== 'Array' ? constructor + '(0) []' : '[]';
      }
      if (item instanceof Map) return item.size || !empty ? '[Map]' : 'Map(0) {}';
      if (item instanceof Set) return item.size || !empty ? '[Set]' : 'Set(0) {}';
      if (empty && !error) return (constructor ? constructor + ' ' : '') + '{}';
      return constructor && constructor !== '[Object: null prototype]' ? '[' + constructor + ']' : '[Object]';
    }
    if (op === 5) {
      if (types.isArrayBuffer(item) && arrayBufferDetached.call(item)) return 'ArrayBuffer { (detached), byteLength: 0 }';
      if (types.isAnyArrayBuffer(item) && !showHidden) {
        const bytes = new Uint8Array(item);
        const contents = Array.from(bytes.subarray(0, limit), (b) => b.toString(16).padStart(2, '0')).join(' ');
        const omitted = Math.max(0, bytes.length - limit);
        return (types.isSharedArrayBuffer(item) ? 'SharedArrayBuffer' : 'ArrayBuffer') +
          ' { [Uint8Contents]: <' + contents +
          (omitted ? (contents ? ' ' : '') + '... ' + omitted + ' more byte' + (omitted === 1 ? '' : 's') : '') +
          '>, byteLength: ' + bytes.length + ' }';
      }
      return;
    }
    const array = Array.isArray(item);
    const typedArray = typedArrayName.call(item);
    const isBuffer = typedArray && Buffer.isBuffer(item);
    const buffer = isBuffer && customInspect;
    const size = typedArray ? typedArrayLength.call(item) : 0;
    const bytes = buffer ? bufferInspectBytes(item) : undefined;
    const map = item instanceof Map;
    const set = item instanceof Set;
    let keys = typedArray ? host('buffer', 'nonIndexKeys', item) : Reflect.ownKeys(item).filter((key) =>
      (!error || !['name', 'message', 'stack', 'cause'].includes(key)) &&
      (showHidden || Object.prototype.propertyIsEnumerable.call(item, key)));
    const indexKey = (key) => typeof key === 'string' && String(key >>> 0) === key && Number(key) < item.length;
    const compareKeys = (a, b) => a < b ? -1 : a > b ? 1 : 0;
    if (sorted) {
      const indexes = array ? keys.filter(indexKey) : [];
      const named = array ? keys.filter((key) => !indexKey(key)) : keys;
      const label = (key) => typeof key === 'symbol' ? '[' + String(key) + ']' : key;
      keys = indexes.concat(named.sort((a, b) => (typeof sorted === 'function' ? sorted : compareKeys)(label(a), label(b))));
    }
    const remaining = (count) => '... ' + count + ' more item' + (count === 1 ? '' : 's');
    const holes = (count) => '<' + count + ' empty item' + (count === 1 ? '' : 's') + '>';
    function property(key, label, owner = item) {
      const descriptor = Object.getOwnPropertyDescriptor(owner, key);
      const tag = typeof key === 'symbol' || label !== key || /^[a-z_$][\w$]*$/i.test(key) ? 3 : 4;
      const accessor = descriptor?.get ? (descriptor.set ? '[Getter/Setter]' : '[Getter]') :
        descriptor?.set ? '[Setter]' : null;
      const evaluate = descriptor?.get &&
        (getters === true || (getters === 'get' && !descriptor.set) || (getters === 'set' && descriptor.set));
      let value;
      if (evaluate) {
        try { value = Reflect.apply(descriptor.get, item, []); }
        catch (error) {
          const thrown = accessor.slice(0, -1) + ': <Inspection threw (' + String(error) + ')>]';
          return label === undefined ? [0, thrown] : [tag, label, thrown, true];
        }
      }
      if (evaluate) return [tag + 2, label, value, accessor];
      if (label === undefined) return accessor ? [0, accessor] : [1, descriptor?.value];
      return accessor ? [tag, label, accessor, true] : [tag, label, descriptor?.value];
    }
    const labelFor = (key, owner) => typeof key === 'symbol' || !Object.prototype.propertyIsEnumerable.call(owner, key)
      ? '[' + String(key) + ']' : key;
    function* entries() {
      if (options[inspectURLParts] && isURL(item)) {
        for (const key of ['href', 'origin', 'protocol', 'username', 'password', 'host', 'hostname', 'port', 'pathname', 'search', 'hash']) {
          yield [3, key, item[key]];
        }
      } else if (typedArray && !buffer) {
        let index = 0;
        for (; index < Math.min(size, limit); index++) yield [1, item[index]];
        if (index < size) yield [0, remaining(size - index)];
      } else if (array) {
        let next = 0;
        let count = 0;
        for (let i = 0; i < keys.length; i++) {
          const key = keys[i];
          if (!indexKey(key) || count >= limit) break;
          const index = Number(key);
          if (next < index) {
            yield [0, holes(index - next)];
            next = index;
            if (++count >= limit) break;
          }
          yield property(key);
          count++;
          next++;
        }
        if (next < item.length) yield [0, (count >= limit ? remaining : holes)(item.length - next)];
      } else if (map || set) {
        let count = 0;
        for (const member of item) {
          if (count >= limit) {
            yield [0, remaining(item.size - count)];
            break;
          }
          yield map ? [2, member[0], member[1]] : [1, member];
          count++;
        }
      }
      for (let i = 0; i < keys.length; i++) {
        const key = keys[i];
        if (!array || !indexKey(key)) yield property(key, labelFor(key, item));
      }
      if (error && Object.hasOwn(item, 'cause')) yield property('cause', '[cause]');
      if (showHidden && !array && !map && !set && !error && typeof item !== 'function') {
        const seen = new Set(Reflect.ownKeys(item));
        const prototype = Object.getPrototypeOf(item);
        if (prototype && prototype !== Object.prototype) {
          for (const key of Reflect.ownKeys(prototype)) {
            const descriptor = Object.getOwnPropertyDescriptor(prototype, key);
            if (!seen.has(key) && (descriptor.get || descriptor.set)) {
              yield property(key, labelFor(key, prototype), prototype);
            }
          }
        }
      }
    }
    const iterator = entries();
    const constructor = types.isArgumentsObject(item) ? '[Arguments]' :
      !map && !set && !error && typeof item !== 'function' ? inspectConstructor(item, depth) : '';
    return [() => iterator.next().value,
      () => buffer ? '<Buffer' + (bytes || keys.length === 0 ? ' ' + bytes : '') +
          (bytes && keys.length ? ',' : '') :
        typedArray ? (isBuffer ? 'Buffer(' + size + ') [Uint8Array]' : typedArray + '(' + size + ')') + ' [' :
        array ? (constructor && constructor !== 'Array' ? constructor + '(' + item.length + ') ' : '') + '[' :
        map ? 'Map(' + item.size + ') {' : set ? 'Set(' + item.size + ') {' :
        error ? errorLabel() + ' {' : date || regexp ? nativeLabel() + ' {' :
        typeof item === 'function' ? functionLabel() + ' {' :
        constructor ? constructor + ' {' : '{', buffer ? 62 : array || typedArray ? 93 : 125, error];
  }
  function inspect(value, options = {}) {
    return inspectValue(value, options);
  }
  function inspectValue(value, options, skipCustom) {
    const settings = { ...inspectDefaults, ...options };
    const { depth, maxArrayLength, breakLength, compact, colors, showProxy, customInspect } = settings;
    function stylize(text, style) {
      text = String(text);
      const color = colors && inspect.colors[inspect.styles[style]];
      return color ? '\x1b[' + color[0] + 'm' + text + '\x1b[' + color[1] + 'm' : text;
    }
    const adapter = (op, item, limit, detail) => {
      if (op === 2) {
        if (!customInspect || item === skipCustom) return;
        const hook = item[inspectCustom];
        if (typeof hook !== 'function' || hook === inspect || hook === bufferInspect ||
            Object.getOwnPropertyDescriptor(item, 'constructor')?.value?.prototype === item) return;
        const output = Reflect.apply(hook, detail, [depth === null ? null : limit, { ...settings, stylize }, inspect]);
        if (output !== item && output !== detail) return [output];
        return;
      }
      if (op === 4) return stylize(limit, item === null ? 'null' : typeof item);
      return inspectAdapter(op, item, limit, settings, detail);
    };
    return host('util', true, value, adapter, depth === null ? Infinity : depth,
      maxArrayLength === null ? Infinity : Math.max(0, maxArrayLength),
      compact === false ? 0 : breakLength, colors, showProxy, breakLength, compact !== true);
  }
  const inspectDefaults = { depth: 2, maxArrayLength: 100, breakLength: 80, compact: 3, colors: false,
    numericSeparator: false, showHidden: false, getters: false, showProxy: false, customInspect: true };
  inspect.custom = inspectCustom;
  Object.defineProperty(inspect, 'defaultOptions', {
    enumerable: true, get: () => inspectDefaults,
    set: (options) => Object.assign(inspectDefaults, options),
  });
  inspect.styles = { string: 'green', number: 'yellow', bigint: 'yellow',
    boolean: 'yellow', undefined: 'grey', null: 'bold', symbol: 'green' };
  inspect.colors = { bold: [1, 22], grey: [90, 39], green: [32, 39], yellow: [33, 39] };
  function formatValue(token, value, options) {
    switch (token) {
      case undefined: return typeof value === 'string' ? value : inspect(value, options);
      case 's': {
        if (typeof value === 'number' || typeof value === 'bigint') {
          return inspectNumber(value, options?.numericSeparator ?? inspectDefaults.numericSeparator);
        }
        if (types.isProxy(value)) return inspect(value, { ...options, depth: 0, colors: false });
        if (value !== null && typeof value === 'object') {
          const primitive = value[Symbol.toPrimitive];
          const toString = value.toString;
          if ((typeof primitive === 'function' && primitive !== Date.prototype[Symbol.toPrimitive]) ||
              (typeof toString === 'function' && ![Object, Date, Array, RegExp, Error, Map, Set, Number, String,
                Boolean, BigInt, Symbol].some((type) => type.prototype.toString === toString))) return String(value);
          return inspect(value, { ...options, depth: 0, colors: false });
        }
        return String(value);
      }
      case 'd': return inspect(typeof value === 'bigint' ? value : typeof value === 'symbol' ? NaN : Number(value), options);
      case 'i': return inspect(typeof value === 'bigint' ? value : typeof value === 'symbol' ? NaN : parseInt(value, 10), options);
      case 'f': return inspect(typeof value === 'symbol' ? NaN : parseFloat(value), options);
      case 'j': try { return String(JSON.stringify(value)); } catch (error) {
        if (error instanceof TypeError && error.message.startsWith('Converting circular structure to JSON')) return '[Circular]';
        throw error;
      }
      case 'c': return '';
      case 'o': return inspect(value, { showHidden: true, showProxy: true, depth: 4, ...options });
      default: return inspect(value, options);
    }
  }
  function format(...args) {
    return host('util', false, args, formatValue);
  }
  function formatWithOptions(options, ...args) {
    if (options === null || typeof options !== 'object') throw invalidArgumentValue('inspectOptions', 'of type object', options);
    return host('util', false, args, (token, value) => formatValue(token, value, options));
  }
  function stripVTControlCharacters(text) {
    if (typeof text !== 'string') throw invalidArgumentValue('str', 'of type string', text);
    return text.replace(/[\x1b\x9b][[\]()#;?]*(?:(?:(?:[a-zA-Z\d]*(?:;[-a-zA-Z\d/#&.:=?%@~_]+)*)?\x07)|(?:(?:\d{1,4}(?:;\d{0,4})*)?[\dA-PR-TZcf-nq-uy=><~]))/g, '');
  }
  function promisify(fn) {
    if (typeof fn !== 'function') throw new TypeError('Expected a function');
    if (fn[promisify.custom] !== undefined) {
      if (typeof fn[promisify.custom] !== 'function') throw new TypeError('Expected a custom promisify function');
      return fn[promisify.custom];
    }
    return function (...args) {
      return new Promise((resolve, reject) => {
        Reflect.apply(fn, this, [...args, (error, result) => error ? reject(error) : resolve(result)]);
      });
    };
  }
  promisify.custom = Symbol.for('nodejs.util.promisify.custom');
  const styleColors = {
    ...inspect.colors, reset: [0, 0], dim: [2, 22], italic: [3, 23], underline: [4, 24],
    blink: [5, 25], inverse: [7, 27], hidden: [8, 28], strikethrough: [9, 29],
    doubleunderline: [21, 24], framed: [51, 54], overlined: [53, 55],
  };
  for (const [index, color] of ['Black', 'Red', 'Green', 'Yellow', 'Blue', 'Magenta', 'Cyan', 'White'].entries()) {
    const lower = color.toLowerCase();
    styleColors[lower] = [30 + index, 39];
    styleColors[lower + 'Bright'] = [90 + index, 39];
    styleColors['bg' + color] = [40 + index, 49];
    styleColors['bg' + color + 'Bright'] = [100 + index, 49];
  }
  styleColors.gray = styleColors.grey;
  styleColors.bgGray = styleColors.bgGrey = styleColors.bgBlackBright;
  function styleText(styles, text, { validateStream = true, stream = process.stdout } = {}) {
    if (typeof text !== 'string') throw invalidArgumentValue('text', 'of type string', text);
    const colors = (Array.isArray(styles) ? styles : [styles]).map((style) => {
      if (!Object.hasOwn(styleColors, style)) throw Object.assign(new TypeError('Unknown style: ' + style),
        { code: 'ERR_INVALID_ARG_VALUE' });
      return styleColors[style];
    });
    if (validateStream && (process.env.FORCE_COLOR === '0' ||
        (!process.env.FORCE_COLOR && (!stream.isTTY || process.env.NO_COLOR !== undefined ||
          process.env.NODE_DISABLE_COLORS !== undefined || process.env.TERM === 'dumb')))) return text;
    for (const [open, close] of colors.reverse()) {
      const prefix = '\x1b[' + open + 'm';
      const suffix = '\x1b[' + close + 'm';
      text = prefix + text.replaceAll(suffix, prefix) + suffix;
    }
    return text;
  }
  function parseArgs(config = {}) {
    const check = (name, value, type) => {
      const valid = type === 'Array' ? Array.isArray(value) :
        type === 'object' ? value !== null && typeof value === type && !Array.isArray(value) : typeof value === type;
      if (!valid) throw Object.assign(new TypeError('The "' + name + '" property must be ' +
        (type === 'Array' ? 'an instance of Array' : 'of type ' + type) + '. Received ' + describeReceived(value)),
      { code: 'ERR_INVALID_ARG_TYPE' });
    };
    check('config', config, 'object');
    const args = config.args ?? process.argv.slice(2);
    const options = config.options ?? {};
    const strict = config.strict ?? true;
    const allowPositionals = config.allowPositionals ?? !strict;
    const allowNegative = config.allowNegative ?? false;
    const wantTokens = config.tokens ?? false;
    check('args', args, 'Array');
    check('options', options, 'object');
    for (const [name, value] of Object.entries({ strict, allowPositionals, allowNegative, tokens: wantTokens })) {
      check(name, value, 'boolean');
    }
    const values = Object.create(null), positionals = [], tokens = [];
    const defs = new Map(), shorts = new Map();
    for (const [name, option] of Object.entries(options)) {
      const prefix = 'options.' + name;
      check(prefix, option, 'object');
      const { type, short, multiple, default: initial } = option;
      if (type !== 'boolean' && type !== 'string') {
        throw Object.assign(new TypeError('The "' + prefix + '.type" property must be "string" or "boolean"'),
          { code: 'ERR_INVALID_ARG_TYPE' });
      }
      if (short !== undefined) {
        check(prefix + '.short', short, 'string');
        if (short.length !== 1) throw Object.assign(new TypeError('The "' + prefix + '.short" property must be a single character'),
          { code: 'ERR_INVALID_ARG_VALUE' });
        if (!shorts.has(short)) shorts.set(short, name);
      }
      if (multiple !== undefined) check(prefix + '.multiple', multiple, 'boolean');
      if (initial !== undefined) {
        if (multiple) {
          check(prefix + '.default', initial, 'Array');
          initial.forEach((value, index) => check(prefix + '.default[' + index + ']', value, type));
        } else check(prefix + '.default', initial, type);
      }
      defs.set(name, { type, short, multiple, initial });
    }
    const fail = (code, message) => { throw Object.assign(new TypeError(message), { code: 'ERR_PARSE_ARGS_' + code }); };
    const positional = (value, index) => {
      if (!allowPositionals) fail('UNEXPECTED_POSITIONAL', "Unexpected argument '" + value + "'. This command does not take positional arguments");
      positionals.push(value);
      if (wantTokens) tokens.push({ kind: 'positional', index, value });
    };
    let terminated = false;
    let i = 0;
    const option = (name, rawName, index, input, inlineValue) => {
      const negative = allowNegative && rawName.startsWith('--no-') &&
        (strict ? defs.get(name.slice(3))?.type === 'boolean' : input === undefined);
      if (negative) name = name.slice(3);
      const def = defs.get(name);
      if (!negative && input === undefined && def?.type === 'string' && i + 1 < args.length) {
        input = args[++i];
        check('args[' + i + ']', input, 'string');
        inlineValue = false;
      }
      if (strict) {
        if (!def) fail('UNKNOWN_OPTION', "Unknown option '" + rawName + "'" +
          (allowPositionals ? ". To specify a positional argument starting with a '-', place it at the end of the command after '--', as in '-- " + rawName + "'" : ''));
        if (def.type === 'boolean' && input !== undefined) fail('INVALID_OPTION_VALUE', "Option '--" + name + "' does not take an argument");
        if (def.type === 'string' && input === undefined) fail('INVALID_OPTION_VALUE', "Option '" + rawName + " <value>' argument missing");
        if (def.type === 'string' && inlineValue === false && input.length > 1 && input.startsWith('-')) {
          fail('INVALID_OPTION_VALUE', "Option '" + rawName + "' argument is ambiguous.\nDid you forget to specify the option argument for '" +
            rawName + "'?\nTo specify an option argument starting with a dash use '--" + name + "=-XYZ'" +
            (def.short ? " or '-" + def.short + "-XYZ'." : '.'));
        }
      }
      if (wantTokens) tokens.push({ kind: 'option', name, rawName, index, value: input, inlineValue });
      if (name === '__proto__') return;
      const value = input ?? !negative;
      if (def?.multiple) (values[name] ??= []).push(value);
      else values[name] = value;
    };
    for (; i < args.length; i++) {
      const arg = args[i], index = i;
      check('args[' + index + ']', arg, 'string');
      if (terminated || arg.length < 2 || !arg.startsWith('-')) positional(arg, index);
      else if (arg === '--') {
        terminated = true;
        if (wantTokens) tokens.push({ kind: 'option-terminator', index });
      } else if (arg.startsWith('--')) {
        const equal = arg.indexOf('=', 2);
        if (equal === -1) option(arg.slice(2), arg, index);
        else option(arg.slice(2, equal), arg.slice(0, equal), index, arg.slice(equal + 1), true);
      } else {
        for (let j = 1; j < arg.length; j++) {
          const short = arg[j], name = shorts.get(short) ?? short;
          const takesValue = defs.get(name)?.type === 'string';
          const inline = takesValue && j + 1 < arg.length;
          option(name, '-' + short, index, inline ? arg.slice(j + 1) : undefined, inline ? true : undefined);
          if (takesValue) break;
        }
      }
    }
    for (const [name, def] of defs) {
      if (name !== '__proto__' && !Object.hasOwn(values, name) && def.initial !== undefined) values[name] = def.initial;
    }
    return wantTokens ? { values, positionals, tokens } : { values, positionals };
  }

  const debugLoggers = new Map();
  let debugPattern;
  function debuglog(section, callback) {
    section = section.toUpperCase();
    let logger;
    const checkEnabled = () => {
      debugPattern ??= new RegExp('^(?:' + (process.env.NODE_DEBUG ?? '').split(',')
        .map((part) => part.replace(/[|\\{}()[\]^$+?.]/g, '\\$&').replaceAll('*', '.*')).join('|') + ')$', 'i');
      return section !== '' && debugPattern.test(section);
    };
    function debug(...args) {
      if (!logger) {
        logger = debugLoggers.get(section);
        if (!logger) {
          logger = checkEnabled() ? (...values) => process.stderr.write(section + ' ' + process.pid + ': ' + format(...values) + '\n')
            : () => {};
          debugLoggers.set(section, logger);
        }
        if (typeof callback === 'function') callback(logger);
      }
      logger(...args);
    }
    Object.defineProperty(debug, 'enabled', { get: checkEnabled, enumerable: true });
    return debug;
  }
  const types = Object.fromEntries([
    'isAnyArrayBuffer',
    'isArrayBuffer',
    'isArrayBufferView',
    'isArgumentsObject',
    'isAsyncFunction',
    'isBigInt64Array',
    'isBigIntObject',
    'isBigUint64Array',
    'isBooleanObject',
    'isBoxedPrimitive',
    'isDataView',
    'isDate',
    'isFloat16Array',
    'isFloat32Array',
    'isFloat64Array',
    'isGeneratorFunction',
    'isGeneratorObject',
    'isInt8Array',
    'isInt16Array',
    'isInt32Array',
    'isMap',
    'isMapIterator',
    'isModuleNamespaceObject',
    'isNativeError',
    'isNumberObject',
    'isPromise',
    'isProxy',
    'isRegExp',
    'isSet',
    'isSetIterator',
    'isSharedArrayBuffer',
    'isStringObject',
    'isSymbolObject',
    'isTypedArray',
    'isUint8Array',
    'isUint8ClampedArray',
    'isUint16Array',
    'isUint32Array',
    'isWeakMap',
    'isWeakSet',
    'isExternal',
  ].map((name) => [name, (value) => host('utilType', name, value)]));
  const util = {
    format, formatWithOptions, inspect, isDeepStrictEqual: (a, b) => deepStrict(a, b),
    types, debuglog, debug: debuglog, parseArgs,
    inherits(ctor, superCtor) {
      if (ctor == null) throw invalidArgumentValue('ctor', 'of type function', ctor);
      if (superCtor == null) throw invalidArgumentValue('superCtor', 'of type function', superCtor);
      const prototype = superCtor.prototype;
      if (prototype === undefined) {
        throw Object.assign(new TypeError('The "superCtor.prototype" property must be of type object. Received undefined'),
          { code: 'ERR_INVALID_ARG_TYPE' });
      }
      Object.defineProperty(ctor, 'super_', { value: superCtor, writable: true, configurable: true });
      Object.setPrototypeOf(ctor.prototype, prototype);
    },
    toUSVString: (value) => `${value}`.toWellFormed(),
    parseEnv(text) {
      if (typeof text !== 'string') throw invalidArgumentValue('content', 'of type string', text);
      return host('parseEnv', text);
    },
    promisify, stripVTControlCharacters, styleText,
  };

  function deepStrict(a, b) {
    return deepCompare(a, b, 'strict');
  }
  const typedArrayKind = Object.getOwnPropertyDescriptor(Object.getPrototypeOf(Uint8Array.prototype), Symbol.toStringTag).get;
  function orderedSubset(actual, expected, matches) {
    let next = 0;
    for (let i = 0; i < actual.length && next < expected.length; i++) {
      if (matches(actual, i, expected, next)) next++;
    }
    return next === expected.length;
  }
  function matchLooseEntries(actual, expected, matches) {
    let start = 0;
    let end = expected.length - 1;
    let fromStart = true;
    for (const item of actual) {
      let first = start;
      if (fromStart) {
        if (matches(item, expected[start])) {
          start++;
          continue;
        }
        if (start === end) return false;
        fromStart = false;
        first++;
      }
      if (!matches(item, expected[end])) {
        fromStart = true;
        let index = end - 1;
        while (index >= first && !matches(item, expected[index])) index--;
        if (index < first) return false;
        expected[index] = expected[end];
      }
      end--;
    }
    return true;
  }
  function deepCompare(a, b, mode, active = []) {
    if (Object.is(a, b)) return true;
    const partial = mode === 'partial';
    const loose = mode === 'loose';
    const aObject = a !== null && typeof a === 'object';
    const bObject = b !== null && typeof b === 'object';
    if (!aObject || !bObject) {
      return loose && !aObject && !bObject && typeof a !== 'function' && typeof b !== 'function' && a == b;
    }
    if (mode === 'strict' && Object.getPrototypeOf(a) !== Object.getPrototypeOf(b)) return false;
    const leftCycle = active.findLastIndex(([left]) => left === a);
    const rightCycle = active.findLastIndex(([, right]) => right === b);
    if (leftCycle !== -1 && rightCycle !== -1) return leftCycle === rightCycle;
    active.push([a, b]);
    try {
      const compare = (left, right) => deepCompare(left, right, mode, active);
      const tag = Object.prototype.toString.call(a);
      if (tag !== Object.prototype.toString.call(b)) return false;
      const date = types.isDate(a);
      if (date !== types.isDate(b) || (date && !Object.is(Date.prototype.getTime.call(a), Date.prototype.getTime.call(b)))) return false;
      const regexp = types.isRegExp(a);
      if (regexp !== types.isRegExp(b) || (regexp && (a.source !== b.source || a.flags !== b.flags || a.lastIndex !== b.lastIndex))) return false;
      if (types.isNativeError(a) !== types.isNativeError(b)) return false;
      const error = types.isNativeError(a) || a instanceof Error;
      if (error !== (types.isNativeError(b) || b instanceof Error)) return false;
      if (error) {
        if (a.name !== b.name) return false;
        for (const key of ['message', 'cause', 'errors']) {
          const expected = Object.hasOwn(b, key);
          if (partial && !expected) continue;
          if (key !== 'message' && Object.hasOwn(a, key) !== expected) return false;
          if (!compare(a[key], b[key])) return false;
        }
      }
      const array = Array.isArray(a);
      if (array !== Array.isArray(b) || (array && (partial ? a.length < b.length : a.length !== b.length))) return false;
      const elements = ArrayBuffer.isView(a);
      const buffer = types.isAnyArrayBuffer(a);
      if (elements !== ArrayBuffer.isView(b) || buffer !== types.isAnyArrayBuffer(b)) return false;
      if (elements || buffer) {
        const kind = typedArrayKind.call(a);
        if ((elements && kind !== typedArrayKind.call(b)) ||
            (buffer && types.isSharedArrayBuffer(a) !== types.isSharedArrayBuffer(b))) return false;
        const view = (item) => buffer ? new Uint8Array(item) :
          new Uint8Array(item.buffer, item.byteOffset, item.byteLength);
        const left = view(a);
        const right = view(b);
        if (partial && left.length !== right.length) {
          const match = (a, i, b, j) => Object.is(a[i], b[j]);
          if (!orderedSubset(kind ? a : left, kind ? b : right, match)) return false;
        } else if (loose && kind?.startsWith('Float')) {
          if (a.length !== b.length) return false;
          for (let i = 0; i < a.length; i++) if (a[i] !== b[i]) return false;
        } else if (host('buffer', 'compare', left, right) !== 0) {
          return false;
        }
      }
      const map = types.isMap(a);
      const set = types.isSet(a);
      if (map !== types.isMap(b) || set !== types.isSet(b)) return false;
      if (map || set) {
        if (partial ? a.size < b.size : a.size !== b.size) return false;
        const matches = (item, other) => map
          ? compare(item[0], other[0]) && compare(item[1], other[1]) : compare(item, other);
        if (loose) {
          const exact = new Set();
          const expected = [];
          for (const item of b) {
            const key = map ? item[0] : item;
            if (map && key !== null && typeof key === 'object') {
              expected.push(item);
              continue;
            }
            if (a.has(key) && (!map || compare(a.get(key), item[1]))) {
              exact.add(key);
              continue;
            }
            if (map) {
              if (key == null) {
                const alternate = key === null ? undefined : null;
                if (!a.has(alternate) || b.has(alternate) || !compare(a.get(alternate), item[1])) return false;
              } else if (typeof key === 'symbol' || Number.isNaN(key) ||
                  (typeof key === 'string' && Number.isNaN(+key))) return false;
            }
            expected.push(item);
          }
          const unmatched = [...a].filter((item) => !exact.has(map ? item[0] : item));
          if (!matchLooseEntries(unmatched, expected, matches)) return false;
        } else {
          const unmatched = [...a];
          for (const other of b) {
            const index = unmatched.findIndex((item) => matches(item, other));
            if (index === -1) return false;
            unmatched.splice(index, 1);
          }
        }
      }
      if (types.isPromise(a) || types.isWeakMap(a) || types.isWeakSet(a)) return false;
      const url = isURL(a);
      if (url !== isURL(b) || (url && a.href !== b.href)) return false;
      const boxed = types.isBoxedPrimitive(a);
      if (boxed !== types.isBoxedPrimitive(b)) return false;
      if (boxed) {
        for (const [test, type] of [['isNumberObject', Number], ['isStringObject', String], ['isBooleanObject', Boolean],
          ['isBigIntObject', BigInt], ['isSymbolObject', Symbol]]) {
          if (types[test](a) && (!types[test](b) ||
              !Object.is(type.prototype.valueOf.call(a), type.prototype.valueOf.call(b)))) return false;
        }
      }
      const indexKey = (key) => typeof key === 'string' && String(key >>> 0) === key && key >>> 0 < 0xffffffff;
      if (partial && array) {
        const indexed = (object) => Object.keys(object).filter(indexKey);
        const left = indexed(a);
        const right = indexed(b);
        if (!orderedSubset(left, right, (left, i, right, j) => compare(a[left[i]], b[right[j]]))) return false;
      }
      const keys = (object) => (loose || elements ? Object.keys(object).concat(loose ? [] :
        Object.getOwnPropertySymbols(object)) : Reflect.ownKeys(object)).filter((key) =>
        Object.prototype.propertyIsEnumerable.call(object, key) &&
        !((elements || (partial && array)) && indexKey(key) && key >>> 0 < object.length));
      const left = keys(a);
      const right = keys(b);
      const available = new Set(left);
      return (partial || left.length === right.length) &&
        right.every((key) => available.has(key) && compare(a[key], b[key]));
    } finally {
      active.pop();
    }
  }

  const comparisonHeaders = {
    strictEqual: 'Expected values to be strictly equal:',
    deepStrictEqual: 'Expected values to be strictly deep-equal:',
    partialDeepStrictEqual: 'Expected values to be partially and strictly deep-equal:',
  };
  const comparisonInspect = {
    compact: false, depth: Infinity, maxArrayLength: Infinity, customInspect: false, colors: false,
    getters: true, sorted: true, showProxy: false, showHidden: false,
    [omitInspectStack]: true,
  };
  const referenceValue = (value) => value !== null && (typeof value === 'object' || typeof value === 'function');
  function diffLines(actual, expected, ignoreComma) {
    const equal = (a, b) => a === b || (ignoreComma && (a === b + ',' || a + ',' === b));
    const limit = Math.min(actual.length + expected.length, 512);
    const origin = limit + 1;
    const furthest = new Int32Array(origin * 2 + 1);
    const trace = [];
    const previous = (row, diagonal, edits) => diagonal === -edits ||
      (diagonal !== edits && row[origin + diagonal - 1] < row[origin + diagonal + 1]) ?
      diagonal + 1 : diagonal - 1;
    for (let edits = 0; edits <= limit; edits++) {
      trace.push(furthest.slice());
      for (let diagonal = -edits; diagonal <= edits; diagonal += 2) {
        const parent = previous(furthest, diagonal, edits);
        let x = furthest[origin + parent] + (parent < diagonal ? 1 : 0);
        let y = x - diagonal;
        while (x < actual.length && y < expected.length && equal(actual[x], expected[y])) {
          x++;
          y++;
        }
        furthest[origin + diagonal] = x;
        if (x < actual.length || y < expected.length) continue;
        const lines = [];
        for (let distance = edits; distance >= 0; distance--) {
          const row = trace[distance];
          const prior = previous(row, x - y, distance);
          const startX = row[origin + prior];
          const startY = startX - prior;
          while (x > startX && y > startY) {
            const a = actual[--x];
            const b = expected[--y];
            lines.push(['  ', a.length >= b.length ? a : b]);
          }
          if (distance > 0) lines.push(x > startX ? ['+ ', actual[--x]] : ['- ', expected[--y]]);
        }
        return lines.reverse();
      }
    }
    return actual.map((line) => ['+ ', line]).concat(expected.map((line) => ['- ', line]));
  }
  function comparisonDiff(left, right, ignoreComma) {
    const lines = diffLines(left, right, ignoreComma);
    const output = [];
    let skipped = false;
    for (let i = 0; i < lines.length;) {
      let end = i;
      while (end < lines.length && lines[end][0] === '  ') end++;
      if (end < lines.length && end - i > 7) {
        output.push(...lines.slice(i, i + 5).map((line) => line.join('')), '...', lines[end - 1].join(''));
        skipped = true;
        i = end;
      } else {
        output.push(lines[i++].join(''));
      }
    }
    return '+ actual - expected\n' + (skipped ? '... Skipped lines\n' : '') + '\n' + output.join('\n');
  }
  function assertionMessage(actual, expected, operator, message) {
    const compares = Object.hasOwn(comparisonHeaders, operator);
    if (message != null && !compares) return String(message);
    const options = compares ? { ...comparisonInspect, [inspectURLParts]: true } : comparisonInspect;
    const a = inspect(actual, options);
    if (operator === 'notStrictEqual' || operator === 'notDeepStrictEqual') {
      const header = operator === 'notDeepStrictEqual' ? 'Expected "actual" not to be strictly deep-equal to:' :
        referenceValue(actual) ? 'Expected "actual" not to be reference-equal to "expected":' :
          'Expected "actual" to be strictly unequal to:';
      const lines = a.split('\n');
      if (lines.length > 50) return header + '\n\n' + lines.slice(0, 46).join('\n') + '\n...\n';
      return header + (a.length <= 5 ? ' ' : '\n\n') + a + (lines.length > 1 ? '\n' : '');
    }
    const b = inspect(expected, options);
    if (compares) {
      const bothReferences = referenceValue(actual) && referenceValue(expected);
      const header = message ?? (operator === 'strictEqual' && bothReferences ?
        'Expected "actual" to be reference-equal to "expected":' : comparisonHeaders[operator]);
      if (a === b && bothReferences && message == null) {
        const lines = a.split('\n');
        return 'Values have same structure but are not reference-equal:\n' +
          (lines.length > 50 ? '\n... Skipped lines\n' + lines.slice(0, 50).join('\n') + '\n...}' : '\n' + a) + '\n';
      }
      const shortLength = (value, text) => text.length - (typeof value === 'string' ? 2 : 0);
      if (!bothReferences && !a.includes('\n') && !b.includes('\n') &&
          shortLength(actual, a) + shortLength(expected, b) <= 12 && (actual !== 0 || expected !== 0)) {
        return header + '\n\n' + a + ' !== ' + b + '\n';
      }
      let diff = comparisonDiff(a.split('\n'), b.split('\n'), actual !== null && typeof actual === 'object');
      if (typeof actual === 'string' && typeof expected === 'string' && a.length + b.length <= 80) {
        let index = 0;
        while (index < a.length && a[index] === b[index]) index++;
        if (index >= 3) diff += '\n' + ' '.repeat(index + 2) + '^';
      }
      return header + '\n' + diff + '\n';
    }
    if (operator === 'deepEqual') return 'Expected values to be loosely deep-equal:\n\n' + a + '\n\nshould loosely deep-equal\n\n' + b;
    if (operator === 'notDeepEqual') return a === b ? 'Expected "actual" not to be loosely deep-equal to:\n\n' + a :
      'Expected values not to be loosely deep-equal:\n\n' + a + '\n\nshould not loosely deep-equal\n\n' + b;
    if (operator === 'fail') return 'Failed';
    const shorten = (text) => text.length > 512 ? text.slice(0, 509) + '...' : text;
    return shorten(inspect(actual, { customInspect: false })) + ' ' + operator +
      ' ' + shorten(inspect(expected, { customInspect: false }));
  }
  class AssertionError extends Error {
    constructor(options) {
      if (options === null || typeof options !== 'object') {
        throw invalidArgumentValue('options', 'of type object', options);
      }
      const { message, actual, expected, operator, stackStartFn, stackStartFunction } = options;
      super(assertionMessage(actual, expected, operator, message));
      this.name = 'AssertionError';
      this.code = 'ERR_ASSERTION';
      Object.assign(this, { actual, expected, operator, generatedMessage: message == null });
      Error.captureStackTrace(this, stackStartFn ?? stackStartFunction ?? AssertionError);
    }
    [inspectCustom](_depth, options) {
      const truncate = (value) => {
        if (typeof value !== 'string') return value;
        const lines = value.split('\n', 11);
        if (lines.length > 10) return lines.slice(0, 10).join('\n') + '\n...';
        return value.length > 512 ? value.slice(512) + '...' : value;
      };
      const copy = Object.create(Object.getPrototypeOf(this), Object.getOwnPropertyDescriptors(this));
      copy.actual = truncate(this.actual);
      copy.expected = truncate(this.expected);
      return inspect(copy, { ...options, customInspect: false, depth: 0 });
    }
  }
  function throwErrorMessage(message) {
    if (types.isNativeError(message) || message instanceof Error) throw message;
  }
  function assertion(actual, expected, operator, message) {
    throwErrorMessage(message);
    throw new AssertionError({ message, actual, expected, operator });
  }
  function assertionExpression() {
    const location = host('assertSource', 3);
    if (!location) return;
    const [source, column] = location;
    const line = source.split('\n', 1)[0];
    const prefix = line.slice(Math.max(0, column - 1024), column);
    let start = column - (prefix.match(/[$_\p{ID_Start}][$_\p{ID_Continue}]*(?:\??\.[\s]*[$_\p{ID_Start}][$_\p{ID_Continue}]*|\[(?:"[^"]*"|'[^']*')\])*(?:\??\.[\s]*)?$/u)?.[0].length ?? 0);
    if (line[start] === '.') start++;
    const text = source.slice(start);
    const opening = text.indexOf('(');
    if (opening < 0 || !/^[$_\p{ID_Start}]/u.test(text)) return;
    for (let end = text.indexOf(')', opening + 1), attempts = 0;
      end !== -1 && attempts < 32; end = text.indexOf(')', end + 1), attempts++) {
      const expression = text.slice(0, end + 1);
      if (host('isExpression', '(' + expression + ')')) {
        const lines = expression.split(/\r?\n/);
        const indent = line.match(/^\s*/)[0].length;
        return lines.map((line, index) => index === 0 ? line : '  ' + line.replace(new RegExp('^ {0,' + indent + '}'), ''))
          .join('\n').replace(/[\x00-\x08\x0b\x0c\x0e-\x1f]/g,
            (character) => '\\u' + character.charCodeAt(0).toString(16).padStart(4, '0'));
      }
    }
  }
  function checkOk(caller, count, value, message) {
    if (value) return;
    throwErrorMessage(message);
    const generated = message == null;
    if (count === 0) {
      message = 'No value argument passed to `assert.ok()`';
    } else if (generated) {
      const expression = assertionExpression();
      if (expression) message = 'The expression evaluated to a falsy value:\n\n  ' + expression + '\n';
    }
    const error = new AssertionError({ message, actual: value, expected: true, operator: '==' });
    error.generatedMessage = generated;
    Error.captureStackTrace(error, caller);
    throw error;
  }
  function ok(value, message) {
    checkOk(ok, arguments.length, value, message);
  }
  const looseEqual = (a, b) => a == b || Object.is(a, b);
  function equality(operator, compare, negate = false) {
    const name = operator === '==' ? 'equal' : operator === '!=' ? 'notEqual' : operator;
    return { [name](a, b, message) {
      if (arguments.length < 2) {
        throw Object.assign(new TypeError('The "actual" and "expected" arguments must be specified'),
          { code: 'ERR_MISSING_ARGS' });
      }
      if (compare(a, b) === negate) assertion(a, b, operator, message);
    } }[name];
  }
  const strictEqual = equality('strictEqual', Object.is);
  const notStrictEqual = equality('notStrictEqual', Object.is, true);
  const deepStrictEqual = equality('deepStrictEqual', deepStrict);
  const notDeepStrictEqual = equality('notDeepStrictEqual', deepStrict, true);
  const deepLoose = (a, b) => deepCompare(a, b, 'loose');
  const deepEqual = equality('deepEqual', deepLoose);
  const notDeepEqual = equality('notDeepEqual', deepLoose, true);
  const partialDeepStrictEqual = equality('partialDeepStrictEqual', (a, b) => deepCompare(a, b, 'partial'));
  function matchesErrorText(expected, error) {
    if (RegExp.prototype.test.call(expected, String(error))) return true;
    return error instanceof Error && typeof error.code === 'string' &&
      RegExp.prototype.test.call(expected, error.name + ' [' + error.code + ']: ' + error.message);
  }
  const noException = Symbol('no exception');
  function thrownValue(fn) {
    if (typeof fn !== 'function') throw invalidArgumentValue('fn', 'of type function', fn);
    try {
      fn();
    } catch (error) {
      return error;
    }
    return noException;
  }
  function throws(fn, expected, message) {
    const actual = thrownValue(fn);
    if (typeof expected === 'string' && message === undefined) {
      if (actual === expected || actual?.message === expected) {
        throw Object.assign(new TypeError('The "error/message" argument is ambiguous. The error' +
          (actual === expected ? '' : ' message') + ' "' + expected + '" is identical to the message.'),
          { code: 'ERR_AMBIGUOUS_ARGUMENT' });
      }
      [message, expected] = [expected, undefined];
    }
    if (expected != null && !referenceValue(expected)) {
      throw invalidArgumentValue('error', 'of type function or an instance of Error, RegExp, or Object', expected);
    }
    if (actual === noException) throw missingError('exception', 'throws', expected, message, throws);
    const { matched, validation, result, keys } = rejectionMatch(actual, expected);
    if (matched) return;
    const generated = message == null;
    if (generated) {
      if (types.isRegExp(expected)) {
        message = 'The input did not match the regular expression ' + expected +
          '. Input:\n\n' + inspect(String(actual)) + '\n';
      } else if (validation) {
        message = validationMessage(actual, expected, result);
      } else if (typeof expected === 'function') {
        const native = types.isNativeError(actual);
        const name = native ? actual.constructor?.name || actual.name : inspect(actual, { depth: -1 });
        message = 'The error is expected to be an instance of "' + expected.name + '". Received ' +
          (native && name === expected.name ? 'an error with identical name but a different prototype.' : '"' + name + '"') +
          (native && actual.message ? '\n\nError message:\n\n' + actual.message : '');
      } else if (keys && actual !== null && typeof actual === 'object') {
        message = assertionMessage(new Comparison(actual, keys), new Comparison(expected, keys, actual), 'deepStrictEqual');
      }
    }
    if (keys && (actual === null || typeof actual !== 'object')) {
      message = assertionMessage(actual, expected, 'deepStrictEqual', message);
    }
    const error = new AssertionError({ actual, expected, operator: 'throws', message, stackStartFn: throws });
    error.generatedMessage = generated;
    throw error;
  }
  function doesNotThrow(fn, expected, message) {
    const actual = thrownValue(fn);
    if (typeof expected === 'string' && message === undefined) [message, expected] = [expected, undefined];
    if (expected != null && typeof expected !== 'function' && !types.isRegExp(expected)) {
      throw invalidArgumentValue('expected', 'of type function or an instance of RegExp', expected);
    }
    if (actual === noException) return;
    if (!rejectionMatch(actual, expected).matched) throw actual;
    throw new AssertionError({ actual, expected, operator: 'doesNotThrow', stackStartFn: doesNotThrow,
      message: 'Got unwanted exception' + (message ? ': ' + message : '.') +
        '\nActual message: "' + actual?.message + '"' });
  }
  function missingError(what, operator, expected, message, caller) {
    const error = new AssertionError({ expected, operator,
      message: 'Missing expected ' + what + (expected?.name ? ' (' + expected.name + ')' : '') +
        (message ? ': ' + message : '.') });
    Error.captureStackTrace(error, caller);
    return error;
  }
  const noRejection = Symbol('no rejection');
  async function promiseRejection(promiseFn) {
    const callable = typeof promiseFn === 'function';
    const promise = callable ? promiseFn() : promiseFn;
    if (!(promise instanceof Promise) && !(promise && typeof promise === 'object' &&
        typeof promise.then === 'function' && typeof promise.catch === 'function')) {
      if (callable) {
        throw Object.assign(new TypeError('Expected instance of Promise to be returned from the "promiseFn" function but got ' +
          describeReceived(promise) + '.'), { code: 'ERR_INVALID_RETURN_VALUE' });
      }
      throw invalidArgumentValue('promiseFn', 'of type function or an instance of Promise', promiseFn);
    }
    try {
      await promise;
      return { actual: noRejection };
    } catch (actual) {
      return { actual };
    }
  }
  function matchesKey(actual, expected, key) {
    return expected[key] instanceof RegExp && typeof actual[key] === 'string'
      ? expected[key].test(actual[key]) : deepStrict(actual[key], expected[key]);
  }
  class Comparison {
    constructor(source, keys, actual) {
      for (const key of keys) {
        if (key in source) {
          Object.defineProperty(this, key, { enumerable: true, configurable: true, writable: true,
            value: actual && types.isRegExp(source[key]) && typeof actual[key] === 'string' &&
              matchesKey(actual, source, key) ? actual[key] : source[key] });
        }
      }
    }
  }
  function rejectionMatch(actual, expected) {
    if (expected == null) return { matched: true };
    if (types.isRegExp(expected)) return { matched: matchesErrorText(expected, actual) };
    if (typeof expected === 'function') {
      if (expected.prototype && actual instanceof expected) return { matched: true };
      if (expected === Error || Error.isPrototypeOf(expected)) return { matched: false };
      const result = Reflect.apply(expected, {}, [actual]);
      return { matched: result === true, validation: true, result };
    }
    if (typeof expected !== 'object') throw invalidArgumentValue('error', 'an object or function', expected);
    const keys = Object.keys(expected);
    if (types.isNativeError(expected)) keys.push('name', 'message');
    if (keys.length === 0 && actual !== null && typeof actual === 'object') {
      throw Object.assign(new TypeError("The argument 'error' may not be an empty object. Received " + inspect(expected)),
        { code: 'ERR_INVALID_ARG_VALUE' });
    }
    return { keys, matched: actual !== null && typeof actual === 'object' &&
      keys.every((key) => key in actual && matchesKey(actual, expected, key)) };
  }
  function validationMessage(actual, expected, result) {
    return 'The ' + (expected.name ? '"' + expected.name + '" ' : '') +
      'validation function is expected to return "true". Received ' + inspect(result) +
      (types.isNativeError(actual) ? '\n\nCaught error:\n\n' + actual : '');
  }
  async function rejects(promiseFn, expected, message) {
    const { actual } = await promiseRejection(promiseFn);
    if (typeof expected === 'string') [message, expected] = [expected, undefined];
    if (actual === noRejection) throw missingError('rejection', 'rejects', expected, message, rejects);
    const { matched, validation, result } = rejectionMatch(actual, expected);
    if (matched) return;
    const generated = message == null;
    if (generated && validation) {
      message = validationMessage(actual, expected, result);
    }
    const error = new AssertionError({ actual, expected, operator: 'rejects', message });
    error.generatedMessage = generated;
    throw error;
  }
  async function doesNotReject(promiseFn, expected, message) {
    const { actual } = await promiseRejection(promiseFn);
    if (actual === noRejection) return;
    if (typeof expected === 'string') [message, expected] = [expected, undefined];
    if (!rejectionMatch(actual, expected).matched) throw actual;
    const error = new AssertionError({ actual, expected, operator: 'doesNotReject',
      message: 'Got unwanted rejection' + (message ? ': ' + message : '.') +
        '\nActual message: "' + actual?.message + '"' });
    Error.captureStackTrace(error, doesNotReject);
    throw error;
  }
  function ifError(actual) {
    if (actual == null) return;
    const reason = typeof actual === 'object' && typeof actual.message === 'string'
      ? (actual.message || actual.constructor?.name || '') : inspect(actual);
    const error = new AssertionError({ actual, expected: null, operator: 'ifError',
      message: 'ifError got unwanted exception: ' + reason });
    Error.captureStackTrace(error, ifError);
    if (typeof actual.stack === 'string') {
      const original = actual.stack.split('\n').filter((frame) => frame.startsWith('    at '));
      const frames = error.stack.split('\n');
      const common = frames.findIndex((frame) => original.includes(frame));
      error.stack = [...(common < 0 ? frames : frames.slice(0, common)), ...original].join('\n');
    }
    throw error;
  }
  class CallTracker {
    #calls = new Map();
    #tracked(fn) {
      if (!this.#calls.has(fn)) {
        throw Object.assign(new TypeError("The argument 'tracked' is not a tracked function. Received " + inspect(fn)),
          { code: 'ERR_INVALID_ARG_VALUE' });
      }
      return this.#calls.get(fn);
    }
    calls(fn, expected = 1) {
      if (process._exiting) {
        throw Object.assign(new Error('The operation is unavailable during exit'), { code: 'ERR_UNAVAILABLE_DURING_EXIT' });
      }
      if (typeof fn === 'number') [fn, expected] = [undefined, fn];
      if (typeof expected !== 'number') throw invalidArgumentValue('expected', 'of type number', expected);
      if (!Number.isInteger(expected) || expected < 0 || expected > 0xffffffff) {
        throw Object.assign(new RangeError('Expected call count must be an unsigned 32-bit integer'),
          { code: 'ERR_OUT_OF_RANGE' });
      }
      if (fn === undefined) fn = Function.prototype;
      if (typeof fn !== 'function') throw invalidArgumentValue('fn', 'of type function', fn);
      const record = { expected, calls: [], name: fn.name || 'calls', stack: new Error() };
      const tracked = new Proxy(fn, {
        __proto__: null,
        apply(target, thisArg, args) {
          record.calls.push(Object.freeze({ thisArg, arguments: Object.freeze(args) }));
          return Reflect.apply(target, thisArg, args);
        },
      });
      this.#calls.set(tracked, record);
      return tracked;
    }
    getCalls(fn) { return Object.freeze(this.#tracked(fn).calls.slice()); }
    reset(fn) {
      if (fn === undefined) this.#calls.forEach((entry) => { entry.calls = []; });
      else this.#tracked(fn).calls = [];
    }
    report() {
      const errors = [];
      this.#calls.forEach(({ expected, calls, name, stack }) => {
        if (calls.length !== expected) {
          errors.push({ message: 'Expected the ' + name + ' function to be executed ' + expected +
            ' time(s) but was executed ' + calls.length + ' time(s).',
            actual: calls.length, expected, operator: name, stack });
        }
      });
      return errors;
    }
    verify() {
      const details = this.report();
      if (details.length === 0) return;
      const error = new AssertionError({ message: details.length === 1 ? details[0].message :
        'Functions were not called the expected number of times' });
      error.details = details;
      throw error;
    }
  }
  function matchString(value, regexp, message, negate) {
    if (!types.isRegExp(regexp)) {
      throw invalidArgumentValue('regexp', 'an instance of RegExp', regexp);
    }
    let generated;
    if (typeof value !== 'string') {
      generated = invalidArgument('string', 'of type string', 'type ' + typeof value + ' (' + inspect(value) + ')').message;
    } else if (RegExp.prototype.test.call(regexp, value) === negate) {
      generated = 'The input ' + (negate ? 'was expected to not match' : 'did not match') +
        ' the regular expression ' + inspect(regexp) + '. Input:\n\n' + inspect(value) + '\n';
    }
    if (generated === undefined) return;
    throwErrorMessage(message);
    const error = new AssertionError({ actual: value, expected: regexp,
      operator: negate ? 'doesNotMatch' : 'match', message: message ?? generated });
    error.generatedMessage = message == null;
    throw error;
  }
  const assert = Object.assign(ok, {
    ok, AssertionError, strictEqual, notStrictEqual, deepStrictEqual, notDeepStrictEqual, deepEqual, notDeepEqual,
    partialDeepStrictEqual, throws, doesNotThrow,
    rejects, doesNotReject, ifError, CallTracker,
    equal: equality('==', looseEqual), notEqual: equality('!=', looseEqual, true),
    match(value, regexp, message) { matchString(value, regexp, message, false); },
    doesNotMatch(value, regexp, message) { matchString(value, regexp, message, true); },
    fail(message) { assertion(undefined, undefined, 'fail', message); },
  });
  const assertStrict = Object.assign(function strict(value, message) {
    checkOk(strict, arguments.length, value, message);
  }, assert, {
    equal: strictEqual, notEqual: notStrictEqual, deepEqual: deepStrictEqual, notDeepEqual: notDeepStrictEqual,
  });
  assert.strict = assertStrict;
  assertStrict.strict = assertStrict;

  function stream(kind, fd) {
    return {
      fd,
      ...(tty.isatty(fd) ? { isTTY: true } : {}),
      write(data, encoding, callback) {
        if (typeof encoding === 'function') [callback, encoding] = [encoding, undefined];
        const result = host(kind, fileBytes(data, encoding));
        if (typeof callback === 'function') nextTick(callback);
        return result;
      },
    };
  }
  const tty = {
    ReadStream: class ReadStream extends EventEmitter {
      constructor() {
        super();
        throw Object.assign(new Error('TTY input streams are not supported'), { code: 'ERR_NOT_IMPLEMENTED' });
      }
    },
    isatty(fd) {
      return Number.isInteger(fd) && fd >= 0 && fd <= 0x7fffffff && host('isatty', fd);
    },
  };
  const readline = {
    createInterface(input) {
      const options = input?.input ? input : { input };
      const source = options.input;
      if (!source || typeof source.on !== 'function') throw invalidArgumentValue('input', 'an event emitter', source);
      const result = new EventEmitter();
      result.line = '';
      function data(chunk) {
        const lines = (result.line + chunk).split(/\r\n|\n|\r/);
        result.line = lines.pop();
        for (const line of lines) result.emit('line', line);
      }
      function ended() {
        if (result.line) result.emit('line', result.line);
        result.close();
      }
      function onError(error) { result.emit('error', error); }
      result.close = () => {
        source.off('data', data);
        source.off('end', ended);
        source.off('error', onError);
        if (!result.closed) { result.closed = true; result.emit('close'); }
      };
      result.prompt = () => { options.output?.write(options.prompt ?? '> '); };
      result.write = data;
      result[Symbol.asyncIterator] = async function* () {
        if (result.closed) return;
        for await (const [line] of EventEmitter.on(result, 'line', { close: ['close'] })) yield line;
      };
      source.on('error', onError);
      source.on('data', data);
      source.on('end', ended);
      return result;
    },
    cursorTo(stream, x, y, callback) {
      if (typeof y === 'function') [callback, y] = [y, undefined];
      return stream.write(y === undefined ? '\x1b[' + (x + 1) + 'G' : '\x1b[' + (y + 1) + ';' + (x + 1) + 'H', callback);
    },
    clearScreenDown(stream, callback) { return stream.write('\x1b[0J', callback); },
  };
  const platform = host('platform');
  const pendingDeprecation = execArgv.includes('--pending-deprecation');
  let warnedEnvCoercion = false;
  function setEnvironmentValue(object, key, value) {
    if (typeof key === 'symbol' || typeof value === 'symbol') {
      throw new TypeError('Cannot convert a Symbol value to a string');
    }
    if (pendingDeprecation && !warnedEnvCoercion && !['boolean', 'number', 'string'].includes(typeof value)) {
      warnedEnvCoercion = true;
      process.emitWarning('Assigning any value other than a string, number, or boolean to a ' +
        'process.env property is deprecated. Please make sure to convert the value ' +
        'to a string before setting process.env with it.', 'DeprecationWarning', 'DEP0104');
    }
    value = String(value).split('\0', 1)[0];
    key = key.split('\0', 1)[0];
    if (key && !key.includes('=')) {
      Object.defineProperty(object, key, { value, writable: true, enumerable: true, configurable: true });
      if (key === 'TZ' && mainThread) host('timeZone', value);
    }
    return true;
  }
  const env = new Proxy(Object.fromEntries(host('env')), {
    set(object, key, value) {
      return setEnvironmentValue(object, key, value);
    },
    deleteProperty(object, key) {
      if (key === 'TZ' && Object.hasOwn(object, key) && mainThread) host('timeZone');
      return delete object[key];
    },
    defineProperty(object, key, descriptor) {
      const invalidDescriptor = (reason) => Object.assign(new TypeError("'process.env' " + reason),
        { code: 'ERR_INVALID_OBJECT_DEFINE_PROPERTY' });
      if ('get' in descriptor || 'set' in descriptor) {
        throw invalidDescriptor('does not accept an accessor(getter/setter) descriptor');
      }
      if (!('value' in descriptor) || !descriptor.configurable || !descriptor.writable || !descriptor.enumerable) {
        throw invalidDescriptor('only accepts a configurable, writable, and enumerable data descriptor');
      }
      return setEnvironmentValue(object, key, descriptor.value);
    },
  });
  function createProcess() {
    function process() {
      return Object.setPrototypeOf(new EventEmitter(), process.prototype);
    }
    Object.setPrototypeOf(process.prototype, EventEmitter.prototype);
    return Object.defineProperty(new process(), Symbol.toStringTag, { value: 'process', writable: true });
  }
  const mainThread = host('workerThreads', 'isMainThread');
  const signals = Object.fromEntries(host('signals'));
  function credentialId(id, name) {
    if (typeof id === 'string') return id;
    if (typeof id !== 'number') throw invalidArgumentValue(name, 'one of type number or string', id);
    return fileNumber(name, id, 0, 0xffffffff);
  }
  function execve(execPath, args = [], env = process.env) {
    if (platform === 'win32') {
      throw Object.assign(new TypeError('process.execve is not supported on this platform'),
        { code: 'ERR_FEATURE_UNAVAILABLE_ON_PLATFORM' });
    }
    const validString = (value) => typeof value === 'string' && !value.includes('\0');
    const invalidValue = (name, expectation, value) =>
      Object.assign(new TypeError("The argument '" + name + "' must be " + expectation +
        '. Received ' + inspect(value)), { code: 'ERR_INVALID_ARG_VALUE' });
    if (typeof execPath !== 'string') throw invalidArgumentValue('execPath', 'of type string', execPath);
    if (!validString(execPath)) throw invalidValue('execPath', 'a string without null bytes', execPath);
    if (!Array.isArray(args)) throw invalidArgumentValue('args', 'an instance of Array', args);
    args = Array.from(args, (arg, index) => {
      if (!validString(arg)) throw invalidValue('args[' + index + ']', 'a string without null bytes', arg);
      return arg;
    });
    if (env === null || typeof env !== 'object' || Array.isArray(env)) {
      throw invalidArgumentValue('env', 'of type object', env);
    }
    const entries = Object.entries(env).map(([key, value]) => {
      if (!validString(key) || !validString(value)) {
        throw invalidValue('env', 'an object with string keys and values without null bytes', env);
      }
      return key + '=' + value;
    });
    const code = host('execve', execPath, args, entries);
    process.stderr.write('process.execve failed with error code ' + code + '\n');
    host('abort');
  }
  function hrtime(time) {
    if (time !== undefined) {
      if (!Array.isArray(time)) throw invalidArgumentValue('time', 'an instance of Array', time);
      if (time.length !== 2) {
        throw Object.assign(new RangeError('The value of "time" is out of range. It must be 2. Received ' + time.length),
          { code: 'ERR_OUT_OF_RANGE' });
      }
    }
    return host('hrtime', time);
  }
  hrtime.bigint = () => host('clockNs');
  function changeReference(target, method) {
    const callback = target?.[Symbol.for('nodejs.' + method)] || target?.[method];
    if (typeof callback === 'function') Reflect.apply(callback, target, []);
  }
  function cpuUsage(prevValue) {
    let previousUser = 0, previousSystem = 0;
    if (prevValue !== undefined) {
      if (prevValue === null || typeof prevValue !== 'object') throw invalidArgumentValue('prevValue', 'of type object', prevValue);
      const read = (key) => {
        const value = prevValue[key];
        const name = 'prevValue.' + key;
        if (typeof value !== 'number') throw Object.assign(new TypeError('The "' + name +
          '" property must be of type number. Received ' + describeReceived(value)), { code: 'ERR_INVALID_ARG_TYPE' });
        if (!(value >= 0 && value <= Number.MAX_SAFE_INTEGER)) {
          throw Object.assign(new RangeError("The property '" + name + "' is invalid. Received " + value),
            { code: 'ERR_INVALID_ARG_VALUE' });
        }
        return value;
      };
      previousUser = read('user');
      previousSystem = read('system');
    }
    const [user, system] = host('cpuUsage');
    return { user: user - previousUser, system: system - previousSystem };
  }
  function memoryUsage() {
    const rss = host('processRss');
    const [heapTotal, heapUsed, external, arrayBuffers] = host('heapStats');
    return { rss, heapTotal, heapUsed, external, arrayBuffers };
  }
  memoryUsage.rss = function rss() { return host('processRss'); };
  let reportSequence = 0;
  function diagnosticReport(error, event, trigger, filename) {
    if (error !== undefined && (error === null || typeof error !== 'object')) {
      throw invalidArgumentValue('err', 'of type object', error);
    }
    const [totalMemory, usedMemory, externalMemory, , executableMemory, totalCommittedMemory,
      availableMemory, memoryLimit, mallocedMemory, peakMallocedMemory, nativeContextCount,
      detachedContextCount, totalGlobalHandlesMemory, usedGlobalHandlesMemory] = host('heapStats');
    const now = new Date();
    const [message = 'No stack.', ...stack] = typeof error?.stack === 'string' ? error.stack.split('\n') : [];
    const { user, system } = cpuUsage();
    return {
      header: {
        reportVersion: 5, event, trigger, filename, dumpEventTime: now.toISOString(),
        dumpEventTimeStamp: String(now.getTime()), processId: process.pid,
        threadId: host('workerThreads', 'threadId'), cwd: process.cwd(),
        commandLine: [process.execPath, ...process.execArgv, ...process.argv.slice(1)],
        nodejsVersion: process.version, arch: process.arch, platform: process.platform,
        componentVersions: { ...process.versions }, release: { ...process.release },
        osName: os.type(), osRelease: os.release(), osVersion: os.version(), osMachine: os.machine(),
        cpus: os.cpus(), host: os.hostname(),
        ...(!processReport.excludeNetwork && { networkInterfaces: os.networkInterfaces() }),
      },
      javascriptStack: { message, stack: stack.map(line => line.trim()),
        errorProperties: Object.fromEntries(Object.entries(error ?? {}).map(([key, value]) => [key, String(value)])) },
      javascriptHeap: { totalMemory, executableMemory, totalCommittedMemory,
        availableMemory, totalGlobalHandlesMemory, usedGlobalHandlesMemory, usedMemory, memoryLimit,
        mallocedMemory, externalMemory, peakMallocedMemory, nativeContextCount, detachedContextCount },
      resourceUsage: {
        rss: memoryUsage.rss(), free_memory: os.freemem(), total_memory: os.totalmem(),
        constrained_memory: process.constrainedMemory(), available_memory: process.availableMemory(),
        userCpuSeconds: user / 1e6, kernelCpuSeconds: system / 1e6,
      },
      ...(!processReport.excludeEnv && { environmentVariables: { ...process.env } }),
    };
  }
  function writeDiagnosticReport(filename, error, event, trigger) {
    filename ||= processReport.filename ||
      'report.' + new Date().toISOString().replace(/\D/g, '').slice(0, 14) +
      '.' + process.pid + '.' + host('workerThreads', 'threadId') + '.' + ++reportSequence + '.json';
    const report = diagnosticReport(error, event, trigger, filename);
    const contents = JSON.stringify(report, null, processReport.compact ? 0 : 2) + '\n';
    if (filename === 'stdout' || filename === 'stderr') host(filename, contents);
    else fs.writeFileSync(path.resolve(processReport.directory, filename), contents);
    return filename;
  }
  function automaticReport(error, event, trigger) {
    try { writeDiagnosticReport('', error, event, trigger); }
    catch (error) { host('stderr', 'Unable to write diagnostic report: ' + error.message + '\n'); }
  }
  const processReport = {
    getReport(error = new Error('JavaScript CallStack')) {
      return diagnosticReport(error, 'JavaScript API', 'GetReport', null);
    },
    writeReport(filename, error) {
      if (filename !== null && typeof filename === 'object') [filename, error] = ['', filename];
      if (filename !== undefined && typeof filename !== 'string') {
        throw invalidArgumentValue('file', 'of type string', filename);
      }
      if (error === undefined) error = new Error('JavaScript CallStack');
      return writeDiagnosticReport(filename, error, 'JavaScript API', 'WriteReport');
    },
  };
  let reportSignal = 'SIGUSR2', reportOnSignal = false;
  const reportSignalListener = name => automaticReport(undefined, name, 'Signal');
  for (const [key, initial] of Object.entries({
    directory: '', filename: '', compact: false, excludeEnv: false, excludeNetwork: false,
    reportOnUncaughtException: false,
  })) {
    let value = initial;
    Object.defineProperty(processReport, key, {
      enumerable: true, configurable: true, get: () => value,
      set(next) {
        if (typeof next !== typeof initial) throw invalidArgumentValue(key, 'of type ' + typeof initial, next);
        value = next;
      },
    });
  }
  Object.defineProperties(processReport, {
    signal: {
      enumerable: true, configurable: true, get: () => reportSignal,
      set(next) {
        if (typeof next !== 'string') throw invalidArgumentValue('signal', 'of type string', next);
        if (!Object.hasOwn(os.constants.signals, next)) {
          throw Object.assign(new TypeError('Unknown signal: ' + next), { code: 'ERR_UNKNOWN_SIGNAL' });
        }
        if (reportOnSignal) process.removeListener(reportSignal, reportSignalListener);
        reportSignal = next;
        if (reportOnSignal) process.on(reportSignal, reportSignalListener);
      },
    },
    reportOnSignal: {
      enumerable: true, configurable: true, get: () => reportOnSignal,
      set(enabled) {
        if (typeof enabled !== 'boolean') throw invalidArgumentValue('reportOnSignal', 'of type boolean', enabled);
        if (enabled === reportOnSignal) return;
        if (enabled) process.on(reportSignal, reportSignalListener);
        else process.removeListener(reportSignal, reportSignalListener);
        reportOnSignal = enabled;
      },
    },
  });
  const nodeVersion = host('processVersion');
  const nodeModuleVersion = host('nodeModuleVersion');
  const nodeRelease = 'https://nodejs.org/download/release/v' + nodeVersion + '/node-v' + nodeVersion;
  let warnedProcessAssert = false;
  let warningFileFlag, processTitle;
  for (let i = 0; i < execArgv.length; i++) {
    const arg = execArgv[i];
    if (arg === '--redirect-warnings') warningFileFlag = execArgv[++i];
    else if (arg.startsWith('--redirect-warnings=')) warningFileFlag = arg.slice('--redirect-warnings='.length);
    else if (arg === '--title') processTitle = execArgv[++i];
    else if (arg.startsWith('--title=')) processTitle = arg.slice('--title='.length);
    else if (['-e', '--eval', '-pe', '--input-type', '--max-old-space-size', '--max-semi-space-size'].includes(arg)) i++;
  }
  const utilBinding = Object.fromEntries([
    'isAnyArrayBuffer', 'isArrayBuffer', 'isArrayBufferView', 'isAsyncFunction', 'isDataView',
    'isDate', 'isExternal', 'isMap', 'isMapIterator', 'isNativeError', 'isPromise', 'isRegExp',
    'isSet', 'isSetIterator', 'isTypedArray', 'isUint8Array',
  ].map((name) => [name, types[name]]));
  const process = Object.assign(createProcess(), {
    argv, execArgv, env, platform, arch: host('arch'), execPath: argv[0], argv0: host('argv0'), pid: host('pid'), nextTick,
    ppid: host('ppid'),
    title: processTitle ?? host('argv0'),
    version: 'v' + nodeVersion, versions: { node: nodeVersion, modules: String(nodeModuleVersion) },
    config: Object.freeze({ target_defaults: Object.freeze({}),
      variables: Object.freeze({ node_module_version: nodeModuleVersion,
        host_arch: host('arch'), target_arch: host('arch') }) }),
    release: {
      name: 'node', lts: 'Jod',
      sourceUrl: nodeRelease + '.tar.gz', headersUrl: nodeRelease + '-headers.tar.gz',
    },
    features: { inspector: false, debug: false, uv: false, ipv6: true,
      tls_alpn: true, tls_sni: true, tls_ocsp: false, tls: true, openssl_is_boringssl: false,
      cached_builtins: false, require_module: false, typescript: 'strip' },
    cpuUsage, memoryUsage, report: processReport, availableMemory: () => host('memory', 'available'),
    constrainedMemory: () => host('memory', 'constrained'),
    _getActiveRequests: () => [...activeFileRequests],
    _rawDebug(...args) { host('stderr', format(...args) + os.EOL); },
    assert(value, message) {
      if (!warnedProcessAssert) {
        warnedProcessAssert = true;
        process.emitWarning('process.assert() is deprecated. Please use the `assert` module instead.',
          'DeprecationWarning', 'DEP0100');
      }
      if (!value) throw Object.assign(new Error(message || 'assertion error'), { code: 'ERR_ASSERTION' });
    },
    binding(name) {
      if (String(name) === 'util') return utilBinding;
      throw new Error('No such module: ' + String(name));
    },
    _kill(pid, signal) {
      return host('killProcess', pid, signal);
    },
    kill(pid, signal) {
      if ((typeof pid !== 'number' && typeof pid !== 'string') || (pid | 0) != pid) {
        throw invalidArgumentValue('pid', 'of type number', pid);
      }
      if (!signal && signal !== 0) signal = 'SIGTERM';
      if (!Number.isInteger(signal)) {
        if (typeof signal !== 'string' || !Object.hasOwn(signals, signal)) {
          throw Object.assign(new TypeError('Unknown signal: ' + String(signal)), { code: 'ERR_UNKNOWN_SIGNAL' });
        }
        signal = signals[signal];
      }
      const code = process._kill(pid | 0, signal);
      if (code) throw Object.assign(new Error('kill ' + code), { code, syscall: 'kill' });
      return true;
    },
    cwd: () => host('cwd'),
    chdir(directory) {
      if (!mainThread) {
        throw Object.assign(new Error('process.chdir is not supported in workers'),
          { code: 'ERR_WORKER_UNSUPPORTED_OPERATION' });
      }
      if (typeof directory !== 'string') throw invalidArgumentValue('directory', 'of type string', directory);
      host('chdir', directory);
    },
    umask(mask) {
      if (mask !== undefined && !mainThread) {
        throw Object.assign(new Error('Setting process.umask is not supported in workers'),
          { code: 'ERR_WORKER_UNSUPPORTED_OPERATION' });
      }
      if (typeof mask === 'string' && !/^[0-7]+$/.test(mask)) {
        throw Object.assign(new TypeError("The argument 'mask' must be a 32-bit unsigned integer or an octal string. Received " + inspect(mask)),
          { code: 'ERR_INVALID_ARG_VALUE' });
      }
      if (mask !== undefined && typeof mask !== 'string' && typeof mask !== 'number') {
        if (typeof mask === 'function') throw invalidArgument('mask', 'of type number', 'function ' + mask.name);
        throw invalidArgumentValue('mask', 'of type number', mask);
      }
      return host('umask', mask === undefined ? mask : fileMode(mask));
    },
    hrtime, uptime: () => host('uptime'),
    ref: (target) => changeReference(target, 'ref'),
    unref: (target) => changeReference(target, 'unref'),
    stdin: Object.assign(new EventEmitter(), { fd: 0, ...(tty.isatty(0) ? { isTTY: true } : {}) }),
    stdout: stream('stdout', 1), stderr: stream('stderr', 2),
    _exiting: false,
    execve: mainThread ? execve : function execve() {
      throw Object.assign(new TypeError('process.execve is not supported in workers'),
        { code: 'ERR_WORKER_UNSUPPORTED_OPERATION' });
    },
    ...(mainThread ? {
      abort() {
        host('abort');
      },
    } : {}),
    ...(platform !== 'win32' ? {
      getuid: () => host('getuid'), geteuid: () => host('geteuid'),
      getgid: () => host('getgid'), getegid: () => host('getegid'),
      getgroups: () => host('getgroups'),
      ...(mainThread ? {
        setuid: (id) => host('setuid', credentialId(id, 'id')),
        seteuid: (id) => host('seteuid', credentialId(id, 'id')),
        setgid: (id) => host('setgid', credentialId(id, 'id')),
        setegid: (id) => host('setegid', credentialId(id, 'id')),
        setgroups(groups) {
          if (!Array.isArray(groups)) throw invalidArgumentValue('groups', 'an instance of Array', groups);
          host('setgroups', Array.from(groups, (id, i) => credentialId(id, 'groups[' + i + ']')));
        },
        initgroups(user, extraGroup) {
          host('initgroups', credentialId(user, 'user'), credentialId(extraGroup, 'extraGroup'));
        },
      } : {}),
    } : {}),
    reallyExit(code) {
      host('exit', code);
    },
    exit(code) {
      if (arguments.length !== 0) process.exitCode = code;
      process.reallyExit(finishExit());
    },
    emitWarning(warning, type, code, constructor) {
      if (!(warning instanceof Error)) {
        if (typeof warning !== 'string') throw invalidArgument('warning', 'a string or Error', typeof warning);
        let detail;
        if (type && typeof type === 'object' && !Array.isArray(type)) {
          ({ type, code, detail, ctor: constructor } = type);
        } else if (typeof type === 'function') {
          constructor = type;
          type = undefined;
        }
        if (typeof code === 'function') {
          constructor = code;
          code = undefined;
        }
        if (type !== undefined && typeof type !== 'string') throw invalidArgument('type', 'a string', typeof type);
        if (code !== undefined && typeof code !== 'string') throw invalidArgument('code', 'a string', typeof code);
        warning = new Error(warning);
        warning.name = type || 'Warning';
        if (code !== undefined) warning.code = code;
        if (typeof detail === 'string') warning.detail = detail;
        Error.captureStackTrace(warning, constructor || process.emitWarning);
      }
      if (warning.name === 'DeprecationWarning' && process.noDeprecation) return;
      if (warning.name === 'DeprecationWarning' && process.throwDeprecation) {
        nextTick(() => { throw warning; });
        return;
      }
      nextTick(() => {
        const suppressed = execArgv.includes('--no-warnings');
        const filename = warningFileFlag ?? process.env.NODE_REDIRECT_WARNINGS;
        const formatWarning = () => '(node:' + process.pid + ') ' + (warning.code ? '[' + warning.code + '] ' : '') +
          warning.name + ': ' + warning.message + (warning.detail ? '\n' + warning.detail : '') + '\n';
        let redirected = false;
        if (!suppressed && filename) {
          try {
            fs.appendFileSync(filename, formatWarning());
            redirected = true;
          } catch {}
        }
        if (!process.emit('warning', warning) && !suppressed && !redirected) {
          process.stderr.write(formatWarning());
        }
      });
    },
  });
  let exitCode;
  Object.defineProperty(process, 'exitCode', {
    enumerable: true,
    get: () => exitCode,
    set(code) {
      if (code == null) { exitCode = undefined; return; }
      if (typeof code === 'string' && code.length && !Number.isNaN(Number(code))) code = Number(code);
      if (typeof code !== 'number') throw invalidArgumentValue('code', 'of type number', code);
      if (!Number.isInteger(code)) throw bufferRange('code', 'an integer', code);
      if (!Number.isSafeInteger(code)) {
        throw bufferRange('code', '>= -9007199254740991 && <= 9007199254740991', code);
      }
      exitCode = code;
    },
  });
  if (execArgv.includes('--no-deprecation')) process.noDeprecation = true;
  const environmentFlags = [
    '--abort-on-uncaught-exception', '--enable-source-maps', '--env-file', '--max-old-space-size',
    '--max-semi-space-size', '--no-deprecation', '--no-use-env-proxy', '--no-warnings', '--pending-deprecation',
    '--perf-basic-prof', '--preserve-symlinks', '--redirect-warnings', '--require', '-r', '--stack-trace-limit',
    '--title', '--use-env-proxy',
  ];
  class NodeEnvironmentFlagsSet extends Set {
    #flags;
    constructor(flags) {
      super();
      this.#flags = new Set(flags);
    }
    add() { return this; }
    delete() { return false; }
    clear() {}
    has(key) {
      if (typeof key !== 'string') return false;
      const [, dashes, name] = /^(-*)(.*)$/s.exec(key.split('=', 1)[0]);
      const normalized = name.replaceAll('_', '-');
      if (dashes) return this.#flags.has(dashes + normalized);
      return this.#flags.has('-' + normalized) || this.#flags.has('--' + normalized);
    }
    get size() { return this.#flags.size; }
    entries() { return this.#flags.entries(); }
    keys() { return this.#flags.keys(); }
    values() { return this.#flags.values(); }
    [Symbol.iterator]() { return this.#flags.values(); }
    forEach(callback, thisArg) {
      for (const flag of this.#flags) Reflect.apply(callback, thisArg, [flag, flag, this]);
    }
  }
  let allowedNodeEnvironmentFlags;
  Object.defineProperty(process, 'allowedNodeEnvironmentFlags', {
    enumerable: true,
    configurable: true,
    get: () => allowedNodeEnvironmentFlags ??= Object.freeze(new NodeEnvironmentFlagsSet(environmentFlags)),
    set(value) {
      Object.defineProperty(process, 'allowedNodeEnvironmentFlags', { value, writable: true, enumerable: true, configurable: true });
    },
  });
  function finishExit() {
    if (!process._exiting) {
      process._exiting = true;
      process.emit('exit', process.exitCode ?? 0);
    }
    return process.exitCode ?? 0;
  }
  let groupDepth = 0;
  const counts = new Map();
  const clocks = new Map();
  const clockNow = () => host('uptime') * 1000;
  function print(stream, text) {
    const indent = '  '.repeat(groupDepth);
    stream.write(indent + text.replaceAll('\n', '\n' + indent) + '\n');
  }
  const log = (...args) => { if (args.length) print(process.stdout, format(...args)); };
  const error = (...args) => { if (args.length) print(process.stderr, format(...args)); };
  function group(...args) {
    log(...args);
    groupDepth++;
  }
  function timeLog(label, end, args) {
    label = String(label);
    if (!clocks.has(label)) return error('Timer \'' + label + '\' does not exist');
    const elapsed = clockNow() - clocks.get(label);
    if (end) clocks.delete(label);
    print(process.stdout, label + ': ' + elapsed.toFixed(3) + 'ms' + (args.length ? ' ' + format(...args) : ''));
  }
  function table(data = undefined, properties = undefined) {
    if (data === null || typeof data !== 'object') return log(data);
    const entries = data instanceof Map ? [...data].map(([key, value], index) => [index, { Key: key, Values: value }])
      : data instanceof Set ? [...data].map((value, index) => [index, { Values: value }]) : Object.entries(data);
    const rows = entries.map(([key, value]) => [key,
      value !== null && typeof value === 'object' ? value : { Values: value }]);
    const columns = properties === undefined ? [...new Set(rows.flatMap(([, row]) => Object.keys(row)))]
      : Array.from(properties, String);
    const cells = [['(index)', ...columns], ...rows.map(([key, row]) => [String(key),
      ...columns.map((column) => Object.hasOwn(row, column) ? inspect(row[column]) : '')])];
    const widths = cells[0].map((cell, index) => cells.reduce((width, row) => Math.max(width, row[index].length), cell.length));
    const rule = widths.map((width) => '─'.repeat(width + 2));
    const lines = cells.map((row) => '│ ' + row.map((cell, index) => cell.padEnd(widths[index])).join(' │ ') + ' │');
    lines.unshift('┌' + rule.join('┬') + '┐');
    lines.splice(2, 0, '├' + rule.join('┼') + '┤');
    lines.push('└' + rule.join('┴') + '┘');
    print(process.stdout, lines.join('\n'));
  }
  const console = {
    __proto__: {},
    log, info: log, debug: log, error, warn: error, dirxml: log, table,
    assert(condition = false, ...args) {
      if (condition) return;
      if (typeof args[0] === 'string') error('Assertion failed: ' + args[0], ...args.slice(1));
      else if (args.length) error('Assertion failed:', ...args);
      else error('Assertion failed');
    },
    clear() {
      groupDepth = 0;
      if (process.stdout.isTTY) process.stdout.write('\x1b[1;1H\x1b[0J');
    },
    trace(...args) {
      const trace = new Error(format(...args));
      trace.name = 'Trace';
      let text = Error.prototype.toString.call(trace);
      try {
        Error.captureStackTrace(trace, console.trace);
        const stack = trace.stack;
        if (typeof stack === 'string') text = stack;
        else if (stack != null) text += '\n' + String(stack);
      } catch {}
      print(process.stderr, text);
    },
    dir(value = undefined, options = undefined) {
      print(process.stdout, inspect(value, { customInspect: false, ...options }));
    },
    count(label = 'default') {
      label = String(label);
      const count = (counts.get(label) ?? 0) + 1;
      counts.set(label, count);
      log(label + ': ' + count);
    },
    countReset(label = 'default') {
      label = String(label);
      if (!counts.delete(label)) error('Count for \'' + label + '\' does not exist');
    },
    group, groupCollapsed: group,
    groupEnd() { if (groupDepth) groupDepth--; },
    time(label = 'default') {
      label = String(label);
      if (clocks.has(label)) return error('Timer \'' + label + '\' already exists');
      clocks.set(label, clockNow());
    },
    timeLog(label = 'default', ...args) { timeLog(label, false, args); },
    timeEnd(label = 'default') { timeLog(label, true, []); },
  };
  Object.defineProperty(console, Symbol.toStringTag, { value: 'console', configurable: true });
  const priority = Object.assign(Object.create(null), {
    PRIORITY_LOW: 19, PRIORITY_BELOW_NORMAL: 10, PRIORITY_NORMAL: 0,
    PRIORITY_ABOVE_NORMAL: -7, PRIORITY_HIGH: -14, PRIORITY_HIGHEST: -20,
  });
  function osInteger(name, value, minimum, maximum) {
    bufferInteger(value, name);
    if (value < minimum || value > maximum) throw bufferRange(name, '>= ' + minimum + ' && <= ' + maximum, value);
    return value;
  }
  const osBinding = {
    getHomeDirectory() {
      const home = process.env[platform === 'win32' ? 'USERPROFILE' : 'HOME'];
      return home ?? host('home');
    },
  };
  function homedir() {
    const info = {};
    const value = osBinding.getHomeDirectory(info);
    if (value !== undefined) return value;
    const error = new Error(`A system error occurred: ${info.syscall} returned ${info.code} (${info.message})`);
    Object.defineProperty(error, 'name', { value: 'SystemError', configurable: true, writable: true });
    throw Object.assign(error, { code: 'ERR_SYSTEM_ERROR', info, errno: info.errno, syscall: info.syscall });
  }
  function tmpdir() {
    const env = process.env;
    if (platform === 'win32') {
      const path = env.TEMP || env.TMP || (env.SystemRoot || env.windir) + '\\temp';
      return path.length > 1 && path.endsWith('\\') && path.at(-2) !== ':' ? path.slice(0, -1) : path;
    }
    const path = env.TMPDIR || env.TMP || env.TEMP || '/tmp';
    return path.length > 1 && path.endsWith('/') ? path.slice(0, -1) : path;
  }
  function userInfo(options) {
    const requested = typeof options === 'object' ? options?.encoding : undefined;
    const encoding = typeof requested === 'string' ? requested.toLowerCase() : 'utf8';
    const [uid, gid, name, home, shell] = host('userInfo');
    const encode = (bytes) => {
      const buffer = Buffer.from(bytes);
      return encoding === 'buffer' ? buffer : buffer.toString(Buffer.isEncoding(encoding) ? encoding : 'utf8');
    };
    return Object.assign(Object.create(null), {
      uid, gid, username: encode(name), homedir: encode(home), shell: shell === null ? null : encode(shell),
    });
  }
  function cpus() {
    return host('osCpus').map(([model, speed, [user, nice, sys, idle, irq]]) => ({
      model, speed, times: { user, nice, sys, idle, irq },
    }));
  }
  const os = {
    platform: function platform() { return process.platform; },
    arch: function arch() { return process.arch; },
    hostname: function hostname() { return host('hostname'); },
    homedir, tmpdir, userInfo, cpus,
    release: function release() { return host('osRelease'); },
    version: function version() { return host('osVersion'); },
    machine: function machine() { return host('osMachine'); },
    uptime: function uptime() { return host('osUptime'); },
    loadavg: () => host('osLoadAvg'),
    type: function type() { return host('osType'); },
    availableParallelism: function availableParallelism() { return host('parallelism'); },
    networkInterfaces: () => host('networkInterfaces'),
    endianness: function endianness() { return host('endianness'); },
    freemem: function freemem() { return host('memory', 'free'); },
    totalmem: function totalmem() { return host('memory', 'total'); },
    constants: Object.assign(Object.create(null), { priority, signals: Object.assign(Object.create(null), signals) }),
    getPriority(pid = 0) { return host('priority', osInteger('pid', pid, -(2 ** 31), 2 ** 31 - 1)); },
    setPriority(pid, priority) {
      if (priority === undefined) { priority = pid; pid = 0; }
      host('priority', osInteger('pid', pid, -(2 ** 31), 2 ** 31 - 1),
        osInteger('priority', priority, -20, 19));
    },
  };
  for (const key of ['arch', 'availableParallelism', 'endianness', 'freemem', 'homedir',
    'hostname', 'platform', 'release', 'tmpdir', 'totalmem', 'type', 'uptime', 'version', 'machine']) {
    const fn = os[key];
    fn[Symbol.toPrimitive] = () => fn();
  }
  Object.defineProperties(os, {
    EOL: { value: host('osEol'), enumerable: true, configurable: true },
    devNull: { value: platform === 'win32' ? '\\\\.\\nul' : '/dev/null', enumerable: true, configurable: true },
  });
  const kStringMaxLength = host('buffer', 'maxStringLength');
  const bufferConstants = Object.freeze({ MAX_LENGTH: kMaxLength, MAX_STRING_LENGTH: kStringMaxLength });
  const builtins = {
    console, process, path, 'path/posix': posix, 'path/win32': win32, fs, 'fs/promises': promises, timers,
    querystring, url, tty, readline, perf_hooks: {},
    v8: {
      startupSnapshot: { isBuildingSnapshot: () => false },
      setFlagsFromString(flags) {
        if (typeof flags !== 'string') throw invalidArgumentValue('flags', 'of type string', flags);
        for (const flag of flags.trim().split(/\s+/)) {
          const normalized = flag.replaceAll('_', '-');
          if (normalized === '--abort-on-uncaught-exception') host('setAbortOnUncaught', true);
          else if (normalized === '--no-abort-on-uncaught-exception') host('setAbortOnUncaught', false);
        }
      },
    },
    events: EventEmitter, util, 'util/types': types, os, buffer: {
      Buffer, SlowBuffer, kMaxLength, kStringMaxLength, constants: bufferConstants,
      get INSPECT_MAX_BYTES() { return inspectMaxBytes; },
      set INSPECT_MAX_BYTES(value) {
        if (typeof value !== 'number') throw invalidArgumentValue('INSPECT_MAX_BYTES', 'of type number', value);
        if (!(value >= 0)) throw bufferRange('INSPECT_MAX_BYTES', '>= 0', value);
        inspectMaxBytes = value;
      },
      isAscii: input => checkBufferEncoding('isAscii', input),
      isUtf8: input => checkBufferEncoding('isUtf8', input),
    }, assert, 'assert/strict': assertStrict,
  };
  const bufferBinding = { fill(buffer, value, start, end, encoding) {
    bufferOffset(start, 'start');
    bufferOffset(end, 'end');
    return bufferFill(buffer, value, start, end, encoding);
  } };
  return { builtins, path, process, Buffer, finishExit, invalidArgumentValue, ERR_OUT_OF_RANGE, bufferBinding,
    validateAbortOptions, abortError, automaticReport, installFileStreams, osBinding, setWebEvents: (web) => { webEvents = web; } };
})
