(function (host, argv, timers, nextTick) {
  'use strict';

  function str(value) {
    if (typeof value !== 'string') throw new TypeError('Expected a string');
    return value;
  }
  function normalizeParts(value, allowAboveRoot) {
    const parts = [];
    for (const part of value.split('/')) {
      if (part === '' || part === '.') continue;
      if (part === '..') {
        if (parts.length && parts.at(-1) !== '..') parts.pop();
        else if (allowAboveRoot) parts.push('..');
      } else parts.push(part);
    }
    return parts.join('/');
  }
  function normalize(value) {
    str(value);
    const absolute = value.startsWith('/');
    let normalized = normalizeParts(value, !absolute);
    if (!normalized && !absolute) normalized = '.';
    if (normalized && value.endsWith('/')) normalized += '/';
    return (absolute ? '/' : '') + normalized;
  }
  function resolve(...values) {
    let joined = '';
    for (let i = values.length - 1; i >= -1; i--) {
      const value = i < 0 ? host('cwd') : str(values[i]);
      if (!value) continue;
      joined = value + '/' + joined;
      if (value.startsWith('/')) break;
    }
    return '/' + normalizeParts(joined, false);
  }
  function dirname(value) {
    str(value);
    let end = value.length;
    while (end > 0 && value[end - 1] === '/') end--;
    const sep = end ? value.lastIndexOf('/', end - 1) : -1;
    if (sep === 1 && value.startsWith('//')) return '//';
    if (sep <= 0) return value.startsWith('/') ? '/' : '.';
    return value.slice(0, sep);
  }
  function basename(value, suffix) {
    str(value);
    const base = /[^/]+(?=\/*$)/.exec(value)?.[0] ?? '';
    if (suffix === undefined) return base;
    str(suffix);
    if (value === suffix) return '';
    return suffix && suffix !== base && base.endsWith(suffix) ? base.slice(0, -suffix.length) : base;
  }
  function extname(value) {
    const base = basename(value);
    const dot = base.lastIndexOf('.');
    return dot <= 0 || base === '..' ? '' : base.slice(dot);
  }
  const path = {
    sep: '/', delimiter: ':', normalize, resolve, dirname, basename, extname,
    isAbsolute: (value) => str(value).startsWith('/'),
    join: (...values) => normalize(values.map(str).filter(Boolean).join('/')),
    relative(from, to) {
      const a = resolve(from).slice(1).split('/').filter(Boolean);
      const b = resolve(to).slice(1).split('/').filter(Boolean);
      let i = 0;
      while (i < a.length && i < b.length && a[i] === b[i]) i++;
      return a.slice(i).map(() => '..').concat(b.slice(i)).join('/');
    },
    parse(value) {
      str(value);
      const base = basename(value);
      const root = value.startsWith('/') ? '/' : '';
      const end = value.lastIndexOf(base) - 1;
      const dir = end > 0 ? value.slice(0, end) : root;
      const ext = value === '/..' ? '.' : extname(base);
      return { root, dir, base, ext, name: base.slice(0, base.length - ext.length) };
    },
    format({ root = '', dir = '', base, name = '', ext = '' }) {
      const folder = dir || root;
      const file = base || name + (ext && !ext.startsWith('.') ? '.' : '') + ext;
      return folder ? folder + (folder === root ? '' : '/') + file : file;
    },
  };
  path.posix = path;
  path.toNamespacedPath = (value) => value;

  function windowsParts(value) {
    value = str(value).replaceAll('/', '\\');
    const unc = /^\\\\[^\\]+\\+[^\\]+/.exec(value);
    const drive = /^[A-Za-z]:/.exec(value);
    const device = (unc?.[0] || drive?.[0] || '').replace(/\\{2,}/g, (slashes, offset) => offset === 0 ? '\\\\' : '\\');
    const rest = value.slice((unc || drive)?.[0].length ?? 0);
    const absolute = unc !== null || rest.startsWith('\\');
    return { device, absolute, root: device + (absolute ? '\\' : ''), rest };
  }
  const win32 = {
    sep: '\\', delimiter: ';', posix: path,
    isAbsolute: (value) => windowsParts(value).absolute,
    normalize(value) {
      const { device, absolute, root, rest } = windowsParts(value);
      let body = normalizeParts(rest.replaceAll('\\', '/'), !absolute).replaceAll('/', '\\');
      if (!body && !absolute) body = '.';
      if (body && /[\\/]$/.test(value)) body += '\\';
      if (!device && !absolute && /^[A-Za-z]:/.test(body)) body = '.\\' + body;
      return root + body;
    },
    join(...values) {
      const parts = values.map(str).filter(Boolean);
      const joined = parts.join('\\');
      return win32.normalize(/^[\\/]{2}[^\\/]/.test(parts[0]) ? joined : joined.replace(/^[\\/]{2,}/, '\\'));
    },
    resolve(...values) {
      let device = '';
      let absolute = false;
      let rest = '';
      for (let i = values.length - 1; i >= -1; i--) {
        const { device: candidate, absolute: rooted, rest: tail } = windowsParts(i < 0 ? host('cwd') : values[i]);
        if (candidate && device && candidate.toLowerCase() !== device.toLowerCase()) continue;
        if (candidate && !device) device = candidate;
        if (!absolute) {
          rest = tail + '\\' + rest;
          absolute = rooted;
        }
        if (absolute && device) break;
      }
      return device + (absolute || device ? '\\' : '') +
        normalizeParts(rest.replaceAll('\\', '/'), !(absolute || device)).replaceAll('/', '\\');
    },
    basename(value, suffix) {
      return basename(windowsParts(value).rest.replaceAll('\\', '/'), suffix);
    },
    extname(value) { return extname(win32.basename(value)); },
    dirname(value) {
      const parsed = win32.parse(value);
      return parsed.dir || '.';
    },
    parse(value) {
      const { root, rest } = windowsParts(value);
      const body = rest.replace(/^\\/, '').replace(/\\+$/, '');
      const index = body.lastIndexOf('\\');
      const base = body.slice(index + 1);
      const ext = extname(base);
      const pathStart = value.slice(0, value.length - rest.length + (rest.startsWith('\\') ? 1 : 0));
      const dir = index < 0 ? root : pathStart + value.slice(pathStart.length, pathStart.length + index);
      return { root: root && (pathStart || root), dir, base, ext, name: base.slice(0, base.length - ext.length) };
    },
    format({ root = '', dir = '', base, name = '', ext = '' }) {
      const folder = dir || root;
      return folder + (folder && folder !== root ? '\\' : '') +
        (base || name + (ext && !ext.startsWith('.') ? '.' : '') + ext);
    },
    relative(from, to) {
      const a = win32.resolve(from).split('\\');
      const b = win32.resolve(to).split('\\');
      let i = 0;
      while (i < a.length && i < b.length && a[i].toLowerCase() === b[i].toLowerCase()) i++;
      return i === 0 ? b.join('\\') : a.slice(i).filter(Boolean).map(() => '..').concat(b.slice(i).filter(Boolean)).join('\\');
    },
    toNamespacedPath(value) {
      if (typeof value !== 'string' || !value) return value;
      const resolved = win32.resolve(value);
      if (/^\\\\[^?.]/.test(resolved)) return '\\\\?\\UNC\\' + resolved.slice(2);
      if (/^[A-Za-z]:\\/.test(resolved)) return '\\\\?\\' + resolved;
      return value;
    },
  };
  path.win32 = win32.win32 = win32;

  function unescapeQuery(value) {
    try { return decodeURIComponent(value); } catch {
      const bytes = [];
      for (const part of value.match(/%[0-9a-f]{2}|[^%]+|%/gi) || []) {
        if (/^%[0-9a-f]{2}$/i.test(part)) bytes.push(parseInt(part.slice(1), 16));
        else for (const byte of host('encode', part)) bytes.push(byte);
      }
      return host('decode', Uint8Array.from(bytes));
    }
  }
  function parseQuery(value, separator = '&', equals = '=', options) {
    const result = Object.create(null);
    if (typeof value !== 'string' || !value) return result;
    separator = separator || '&';
    equals = equals || '=';
    const max = typeof options?.maxKeys === 'number' ? options.maxKeys : 1000;
    const decode = options?.decodeURIComponent || querystring.unescape;
    const decodePart = (encoded) => {
      encoded = encoded.replaceAll('+', '%20');
      try { return decode(encoded); } catch { return unescapeQuery(encoded); }
    };
    const limit = Number.isFinite(max) && max > 0 && max < 0xffffffff ? Math.ceil(max) : undefined;
    for (const part of value.split(separator, limit)) {
      if (!part) continue;
      const index = part.indexOf(equals);
      const key = decodePart(index < 0 ? part : part.slice(0, index));
      const decoded = decodePart(index < 0 ? '' : part.slice(index + equals.length));
      if (!Object.hasOwn(result, key)) result[key] = decoded;
      else if (Array.isArray(result[key])) result[key].push(decoded);
      else result[key] = [result[key], decoded];
    }
    return result;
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
    escape: encodeURIComponent, unescape: unescapeQuery,
  };

  class URL {
    #parts;
    constructor(input, base) {
      if (arguments.length === 0) throw Object.assign(new TypeError('The "url" argument must be specified'), { code: 'ERR_MISSING_ARGS' });
      const parts = host('url', String(input), base === undefined ? undefined : String(base));
      if (!parts) throw Object.assign(new TypeError('Invalid URL'), { code: 'ERR_INVALID_URL', input: String(input) });
      this.#parts = parts;
    }
    static canParse(input, base) {
      if (arguments.length === 0) throw Object.assign(new TypeError('The "url" argument must be specified'), { code: 'ERR_MISSING_ARGS' });
      return host('url', String(input), base === undefined ? undefined : String(base)) !== null;
    }
    static parse(input, base) {
      if (arguments.length === 0) throw Object.assign(new TypeError('The "url" argument must be specified'), { code: 'ERR_MISSING_ARGS' });
      const text = String(input);
      const parent = base === undefined ? undefined : String(base);
      return URL.canParse(text, parent) ? new URL(text, parent) : null;
    }
    get href() { return this.#parts[0]; }
    get origin() { return this.#parts[1]; }
    get protocol() { return this.#parts[2] + ':'; }
    get username() { return this.#parts[3]; }
    get password() { return this.#parts[4]; }
    get hostname() { return this.#parts[5]; }
    get port() { return this.#parts[6]; }
    get host() { return this.hostname + (this.port ? ':' + this.port : ''); }
    get pathname() { return this.#parts[7]; }
    get search() { return this.#parts[8] ? '?' + this.#parts[8] : ''; }
    get hash() { return this.#parts[9] ? '#' + this.#parts[9] : ''; }
    toString() { return this.href; }
    toJSON() { return this.href; }
  }
  function fileURLToPath(input) {
    const url = typeof input === 'string' ? new URL(input) : input;
    if (!(url instanceof URL)) throw invalidArgument('path', 'a string or URL', typeof url);
    if (url.protocol !== 'file:') throw Object.assign(new TypeError('The URL must be of scheme file'), { code: 'ERR_INVALID_URL_SCHEME' });
    if (url.hostname) throw Object.assign(new TypeError('File URL host must be "localhost" or empty'), { code: 'ERR_INVALID_FILE_URL_HOST' });
    if (/%2f/i.test(url.pathname)) throw Object.assign(new TypeError('File URL path must not include encoded / characters'), { code: 'ERR_INVALID_FILE_URL_PATH' });
    return decodeURIComponent(url.pathname);
  }
  function pathToFileURL(filename) {
    const resolved = path.resolve(filename);
    return new URL('file://' + resolved.split('/').map(encodeURIComponent).join('/') +
      (filename.endsWith('/') && resolved !== '/' ? '/' : ''));
  }
  const url = { URL, fileURLToPath, pathToFileURL };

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
  const base64 = Uint8Array.prototype.toBase64;
  const fromBase64 = Uint8Array.fromBase64;
  function decodeBase64(value) {
    let clean = value.split('=', 1)[0].replace(/[^A-Za-z0-9+/_-]/g, '')
      .replace(/-/g, '+').replace(/_/g, '/');
    if (clean.length % 4 === 1) clean = clean.slice(0, -1);
    return fromBase64(clean);
  }
  function invalidArgument(name, expectation, received) {
    return Object.assign(new TypeError('The "' + name + '" argument must be ' + expectation +
      '. Received ' + received), { code: 'ERR_INVALID_ARG_TYPE' });
  }
  function invalidArgumentValue(name, expectation, value) {
    const received = value == null ? String(value) :
      typeof value === 'object' && typeof value.constructor?.name === 'string'
        ? 'an instance of ' + value.constructor.name
        : 'type ' + typeof value + ' (' + inspect(value) + ')';
    return invalidArgument(name, expectation, received);
  }
  function bufferRange(name, range, value) {
    let received = String(value);
    if ((typeof value === 'bigint' || Number.isInteger(value)) &&
        (value > 2 ** 32 || value < -(2 ** 32))) {
      received = received.replace(/(\d)(?=(?:\d{3})+$)/g, '$1_');
    }
    if (typeof value === 'bigint') received += 'n';
    return Object.assign(new RangeError('The value of "' + name + '" is out of range. It must be ' +
      range + '. Received ' + received), { code: 'ERR_OUT_OF_RANGE' });
  }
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
  function allocateBuffer(size) {
    if (typeof size !== 'number') throw invalidArgumentValue('size', 'of type number', size);
    if (!(size >= 0 && size <= kMaxLength)) throw bufferRange('size', '>= 0 and <= ' + kMaxLength, size);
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
    for (let start = 0; start < buffer.length; start += width) {
      for (let i = 0; i < width / 2; i++) {
        const a = start + i;
        const b = start + width - i - 1;
        const byte = buffer[a];
        buffer[a] = buffer[b];
        buffer[b] = byte;
      }
    }
    return buffer;
  }
  function writeBuffer(buffer, value, offset, length, encoding) {
    if (typeof value !== 'string') throw invalidArgumentValue('string', 'of type string', value);
    const kind = encodingName(encoding || 'utf8');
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
    const size = needle.length - needle.length % width;
    if (size === 0) return -1;
    const end = buffer.length - buffer.length % width - size;
    const start = forward ? Math.max(0, offset) : Math.min(offset, end);
    if (start < 0) return -1;
    for (let i = start - start % width; i >= 0 && i <= end; i += forward ? width : -width) {
      let j = 0;
      while (j < size && buffer[i + j] === needle[j]) j++;
      if (j === size) return i;
    }
    return -1;
  }
  class Buffer extends Uint8Array {
    static from(value, encodingOrOffset, length) {
      if (typeof value === 'string') {
        const encoding = encodingName(typeof encodingOrOffset === 'string' && encodingOrOffset ? encodingOrOffset : 'utf8');
        if (encoding === 'hex') {
          const pairs = /^(?:[0-9a-f]{2})*/i.exec(value)[0].match(/../g) || [];
          return super.from(pairs.map((pair) => parseInt(pair, 16)));
        }
        if (encoding === 'base64' || encoding === 'base64url') return super.from(decodeBase64(value));
        if (encoding === 'latin1' || encoding === 'ascii') {
          const bytes = new Buffer(value.length);
          for (let i = 0; i < value.length; i++) bytes[i] = value.charCodeAt(i);
          return bytes;
        }
        if (encoding === 'utf16le') {
          const bytes = new Buffer(2 * value.length);
          const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
          for (let i = 0; i < value.length; i++) view.setUint16(i * 2, value.charCodeAt(i), true);
          return bytes;
        }
        return super.from(host('encode', value));
      }
      if (value instanceof ArrayBuffer || value instanceof SharedArrayBuffer) return new Buffer(value, encodingOrOffset, length);
      if (value === null || typeof value !== 'object') throw new TypeError('Invalid Buffer input');
      if (value.type === 'Buffer' && Array.isArray(value.data)) value = value.data;
      return super.from(value);
    }
    static alloc(size, fill = 0, encoding) {
      if (!Number.isSafeInteger(size) || size < 0) throw new RangeError('Invalid Buffer size');
      const buffer = new Buffer(size);
      if (typeof fill === 'string' || fill instanceof Uint8Array) {
        const pattern = typeof fill === 'string' ? Buffer.from(fill, encoding) : fill;
        if (!pattern.length && fill !== '' && size) throw new TypeError('Invalid empty fill');
        for (let i = 0; i < size; ++i) buffer[i] = pattern[i % pattern.length];
      } else buffer.fill(fill);
      return buffer;
    }
    static allocUnsafe(size) { return allocateBuffer(size); }
    static allocUnsafeSlow(size) { return allocateBuffer(size); }
    static isBuffer(value) { return value instanceof Buffer; }
    static isEncoding(encoding) {
      return typeof encoding === 'string' && encoding !== '' && encodingName(encoding, false) !== undefined;
    }
    static byteLength(value, encoding) {
      if (ArrayBuffer.isView(value) || value instanceof ArrayBuffer || value instanceof SharedArrayBuffer) return value.byteLength;
      if (typeof value !== 'string') throw new TypeError('Expected a string or buffer');
      return Buffer.from(value, encodingName(encoding, false) ?? 'utf8').length;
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
      for (let i = 0; i < Math.min(a.length, b.length); i++) {
        if (a[i] !== b[i]) return Math.sign(a[i] - b[i]);
      }
      return Math.sign(a.length - b.length);
    }
    equals(other) {
      if (!(other instanceof Uint8Array)) throw invalidArgumentValue('otherBuffer', 'an instance of Buffer or Uint8Array', other);
      return Buffer.compare(this, other) === 0;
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
      }
      bufferInteger(offset, 'offset');
      bufferInteger(end, 'end');
      if (offset < 0 || offset > kMaxLength) throw bufferRange('offset', '>= 0 && <= ' + kMaxLength, offset);
      if (end < 0 || end > this.length) throw bufferRange('end', '>= 0 && <= ' + this.length, end);
      if (end <= offset) return this;
      if (value === '') return super.fill(0, offset, end);
      if (typeof value !== 'string' && !(value instanceof Uint8Array)) return super.fill(value, offset, end);
      const pattern = Buffer.from(value, encoding);
      if (!pattern.length) {
        throw Object.assign(new TypeError("The argument 'value' is invalid. Received " + inspect(value)),
          { code: 'ERR_INVALID_ARG_VALUE' });
      }
      for (let i = offset; i < end; i++) this[i] = pattern[(i - offset) % pattern.length];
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
      const kind = encodingName(encoding);
      if (kind === 'hex') {
        return Array.from(bytes, (byte) => byte.toString(16).padStart(2, '0')).join('');
      }
      if (kind === 'base64' || kind === 'base64url') {
        return base64.call(bytes, kind === 'base64url' ? { alphabet: 'base64url', omitPadding: true } : undefined);
      }
      if (kind === 'latin1' || kind === 'ascii') {
        const mask = kind === 'ascii' ? 127 : 255;
        return Array.from(bytes, (byte) => String.fromCharCode(byte & mask)).join('');
      }
      if (kind === 'utf16le') {
        const words = new Uint16Array(Math.floor(bytes.length / 2));
        const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
        for (let i = 0; i < words.length; i++) words[i] = view.getUint16(i * 2, true);
        return Array.from(words, (word) => String.fromCharCode(word)).join('');
      }
      return host('decode', bytes);
    }
    slice(start, end) { return this.subarray(start, end); }
    toJSON() { return { type: 'Buffer', data: Array.from(this) }; }
  }
  defineBufferMethod('indexOf', function (value, offset, encoding) {
    return bufferIndexOf(this, value, offset, encoding, true);
  });
  defineBufferMethod('lastIndexOf', function (value, offset, encoding) {
    return bufferIndexOf(this, value, offset, encoding, false);
  });
  for (const name of ['ascii', 'latin1', 'utf8']) {
    defineBufferMethod(name + 'Write', function (value, offset = 0, length = this.length - offset) {
      if (offset < 0 || length < 0 || offset > this.length) {
        throw Object.assign(new RangeError('Attempt to access memory outside buffer bounds'),
          { code: 'ERR_BUFFER_OUT_OF_BOUNDS' });
      }
      return writeBuffer(this, value, offset, Math.min(length, this.length - offset), name);
    });
  }
  function SlowBuffer(size) { return allocateBuffer(size); }
  function addNumericPair(suffix, method, width, little, type, alias) {
    const view = (buffer) => new DataView(buffer.buffer, buffer.byteOffset, buffer.byteLength);
    const get = DataView.prototype['get' + method];
    const set = DataView.prototype['set' + method];
    const read = function (offset = 0) {
      bufferBounds(this, offset, width);
      return get.call(view(this), offset, little);
    };
    const write = function (value, offset = 0) {
      if (type === 'bigint') {
        if (typeof value !== 'bigint') throw invalidArgumentValue('value', 'of type bigint', value);
        bufferValue(value, width, method === 'BigInt64', true);
      } else {
        value = +value;
        if (type === 'integer') bufferValue(value, width, method.startsWith('Int'));
      }
      bufferBounds(this, offset, width);
      set.call(view(this), offset, value, little);
      return offset + width;
    };
    defineBufferMethod('read' + suffix, read, alias && 'read' + alias);
    defineBufferMethod('write' + suffix, write, alias && 'write' + alias);
  }
  function defineBufferMethod(name, fn, alias) {
    Object.defineProperty(fn, 'name', { value: name, configurable: true });
    const descriptor = { value: fn, writable: true, configurable: true };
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
      const byte = (i, width) => little ? i : width - 1 - i;
      defineBufferMethod('read' + suffix, function (offset, width) {
        bufferWidth(width);
        bufferBounds(this, offset, width);
        let value = 0;
        for (let i = width - 1; i >= 0; i--) value = value * 256 + this[offset + byte(i, width)];
        const limit = 2 ** (width * 8);
        return signed && value >= limit / 2 ? value - limit : value;
      }, !signed && 'readUint' + endian);
      defineBufferMethod('write' + suffix, function (value, offset, width) {
        value = +value;
        bufferWidth(width);
        bufferValue(value, width, signed);
        bufferBounds(this, offset, width);
        value = Math.trunc(value);
        if (value < 0) value += 2 ** (width * 8);
        for (let i = 0; i < width; i++) {
          this[offset + byte(i, width)] = value % 256;
          value = Math.floor(value / 256);
        }
        return offset + width;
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
    if (data instanceof Uint8Array) return data;
    throw new TypeError('data must be a string or Uint8Array');
  }
  const promises = {
    async readFile(filename, options) {
      return decodeRead(await host('readAsync', str(filename)), options);
    },
    async writeFile(filename, data, options) {
      await host('writeAsync', str(filename), fileBytes(data, options));
    },
  };
  function existsSync(filename) {
    try {
      if (filename instanceof URL) filename = fileURLToPath(filename);
      return typeof filename === 'string' && host('exists', filename);
    } catch {
      return false;
    }
  }
  const fs = {
    readFileSync: (filename, options) => decodeRead(host('read', str(filename)), options),
    writeFileSync: (filename, data, options) => host('write', str(filename), fileBytes(data, options)),
    existsSync,
    exists(filename, callback) {
      if (typeof callback !== 'function') throw invalidArgument('callback', 'a function', typeof callback);
      timers.setImmediate(() => callback(existsSync(filename)));
    },
    readdirSync: (filename) => host('readdir', str(filename)),
    mkdirSync: (filename, options) => host('mkdir', str(filename), options?.recursive === true),
    statSync(filename) {
      const [size, file, directory, mtimeMs] = host('stat', str(filename));
      return { size, mtimeMs, mtime: new Date(mtimeMs), isFile: () => file, isDirectory: () => directory };
    },
    promises,
  };

  let defaultMaxListeners = 10;
  const errorMonitor = Symbol('events.errorMonitor');
  function EventEmitter() {
    if (!this._events || !Object.hasOwn(this, '_events')) this._events = Object.create(null);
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
    if (!emitter._events || !Object.hasOwn(emitter, '_events')) EventEmitter.call(emitter);
    if (emitter._events.newListener) emitter.emit('newListener', name, fn.listener || fn);
    const events = emitter._events || (emitter._events = Object.create(null));
    const current = events[name];
    if (current === undefined) events[name] = fn;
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
        delete this._events[name];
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
      } else if (!this._events.removeListener) delete this._events[name];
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
        throw new Error('Unhandled error: ' + context);
      }
      for (const fn of listeners) Reflect.apply(fn, this, args);
      return listeners.length > 0;
    },
  });
  EventEmitter.prototype.on = EventEmitter.prototype.addListener;
  EventEmitter.prototype.off = EventEmitter.prototype.removeListener;
  Object.assign(EventEmitter, {
    EventEmitter, errorMonitor,
    listenerCount(emitter, name) {
      return typeof emitter.listenerCount === 'function' ? emitter.listenerCount(name) :
        EventEmitter.prototype.listenerCount.call(emitter, name);
    },
    getMaxListeners(emitter) {
      if (typeof emitter?.getMaxListeners !== 'function') {
        throw invalidArgumentValue('emitter', 'an instance of EventEmitter', emitter);
      }
      return emitter.getMaxListeners();
    },
    setMaxListeners(count = defaultMaxListeners, ...emitters) {
      validateMaxListeners(count);
      if (!emitters.length) defaultMaxListeners = count;
      for (const emitter of emitters) {
        if (typeof emitter?.setMaxListeners !== 'function') {
          throw invalidArgumentValue('eventTargets', 'an instance of EventEmitter', emitter);
        }
        emitter.setMaxListeners(count);
      }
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

  function inspect(value, options = {}) {
    const seen = new Set();
    const refs = new Map();
    const depth = options?.depth === null ? Infinity : options?.depth ?? 2;
    const limit = options?.maxArrayLength === null ? Infinity : Math.max(0, options?.maxArrayLength ?? 100);
    const breakLength = options?.breakLength ?? 80;
    function collection(open, close, entries, level) {
      if (!entries.length) return open + close;
      const single = open + ' ' + entries.join(', ') + ' ' + close;
      if (!single.includes('\n') && single.length + level * 2 <= breakLength) return single;
      return open + '\n' + entries.map((entry) => '  '.repeat(level + 1) + entry).join(',\n') +
        '\n' + '  '.repeat(level) + close;
    }
    function repr(item, level) {
      if (typeof item === 'string') {
        const backtick = String.fromCharCode(96);
        const quote = !item.includes("'") ? "'" : !item.includes('"') ? '"' :
          !item.includes(backtick) && !item.includes('$' + '{') ? backtick : "'";
        return quote + item.replace(/[\x00-\x1f\x60\x7f\\'"]/g, (char) =>
          char === quote || char === '\\' ? '\\' + char : ({
            '\b': '\\b', '\f': '\\f', '\n': '\\n', '\r': '\\r', '\t': '\\t', '\v': '\\v',
          })[char] ?? (char.charCodeAt(0) < 32 || char === '\x7f'
            ? '\\x' + char.charCodeAt(0).toString(16).padStart(2, '0') : char)) + quote;
      }
      if (typeof item === 'function') return '[Function' + (item.name ? ': ' + item.name : '') + ']';
      if (typeof item === 'bigint') return String(item) + 'n';
      if (typeof item === 'number' && Object.is(item, -0)) return '-0';
      if (item === null || typeof item !== 'object') return String(item);
      if (item instanceof Error) return item.stack || String(item);
      if (item instanceof RegExp) return String(item);
      if (item instanceof Date) return Number.isNaN(item.getTime()) ? 'Invalid Date' : item.toISOString();
      if (seen.has(item)) {
        if (!refs.has(item)) refs.set(item, refs.size + 1);
        return '[Circular *' + refs.get(item) + ']';
      }
      const array = Array.isArray(item);
      const map = item instanceof Map;
      const set = item instanceof Set;
      if (level > depth) return array ? '[Array]' : map ? '[Map]' : set ? '[Set]' : '[Object]';
      if (Buffer.isBuffer(item)) return '<Buffer' + (item.length ? ' ' + Array.from(item.subarray(0, 50), (b) => b.toString(16).padStart(2, '0')).join(' ') : '') + (item.length > 50 ? ' ...' : '') + '>';
      seen.add(item);
      const entries = [];
      const keys = Reflect.ownKeys(item).filter((key) => Object.prototype.propertyIsEnumerable.call(item, key));
      const indexKey = (key) => typeof key === 'string' && String(key >>> 0) === key && Number(key) < item.length;
      const remaining = (count) => '... ' + count + ' more item' + (count === 1 ? '' : 's');
      const holes = (count) => '<' + count + ' empty item' + (count === 1 ? '' : 's') + '>';
      function property(key) {
        const descriptor = Object.getOwnPropertyDescriptor(item, key);
        return descriptor?.get ? (descriptor.set ? '[Getter/Setter]' : '[Getter]') :
          descriptor?.set ? '[Setter]' : repr(descriptor?.value, level + 1);
      }
      if (array) {
        let next = 0;
        for (const key of keys) {
          if (!indexKey(key) || entries.length >= limit) break;
          const index = Number(key);
          if (next < index) {
            entries.push(holes(index - next));
            next = index;
            if (entries.length >= limit) break;
          }
          entries.push(property(key));
          next++;
        }
        if (next < item.length) entries.push((entries.length >= limit ? remaining : holes)(item.length - next));
      } else if (map || set) {
        for (const member of item) {
          if (entries.length >= limit) {
            entries.push(remaining(item.size - entries.length));
            break;
          }
          entries.push(map ? repr(member[0], level + 1) + ' => ' + repr(member[1], level + 1) : repr(member, level + 1));
        }
      }
      for (const key of keys) {
        if (array && indexKey(key)) continue;
        const label = typeof key === 'symbol' ? String(key) : /^[a-z_$][\w$]*$/i.test(key) ? key : repr(key, 0);
        entries.push(label + ': ' + property(key));
      }
      seen.delete(item);
      const prefix = refs.has(item) ? '<ref *' + refs.get(item) + '> ' : '';
      const open = array ? '[' : map ? 'Map(' + item.size + ') {' : set ? 'Set(' + item.size + ') {' : '{';
      return collection(prefix + open, array ? ']' : '}', entries, level);
    }
    return repr(value, 0);
  }
  function format(...args) {
    if (!args.length) return '';
    const display = (value) => typeof value === 'string' ? value : inspect(value);
    if (typeof args[0] !== 'string' || args.length === 1) return args.map(display).join(' ');
    let index = 1;
    const first = args[0].replace(/%[sdifjoOc%]/g, (token) => {
      if (token === '%%') return '%';
      if (index >= args.length) return token;
      const value = args[index++];
      switch (token) {
        case '%s': return value !== null && typeof value === 'object' ? inspect(value, { depth: 0 }) : String(value);
        case '%d': return inspect(typeof value === 'bigint' ? value : typeof value === 'symbol' ? NaN : Number(value));
        case '%i': return inspect(typeof value === 'bigint' ? value : typeof value === 'symbol' ? NaN : parseInt(value, 10));
        case '%f': return inspect(typeof value === 'symbol' ? NaN : parseFloat(value));
        case '%j': try { return String(JSON.stringify(value)); } catch { return '[Circular]'; }
        case '%c': return '';
        case '%o': return inspect(value, { depth: 4 });
        default: return inspect(value);
      }
    });
    return [first, ...args.slice(index).map(display)].join(' ');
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
  const util = { format, inspect, promisify };

  function deepStrict(a, b, active = new Map()) {
    if (Object.is(a, b)) return true;
    if (typeof a !== 'object' || a === null || typeof b !== 'object' || b === null ||
        Object.getPrototypeOf(a) !== Object.getPrototypeOf(b)) return false;
    if (active.has(a)) return active.get(a) === b;
    if ([...active.values()].includes(b)) return false;
    active.set(a, b);
    try {
      if (a instanceof Date && !Object.is(a.getTime(), b.getTime())) return false;
      if (a instanceof RegExp && (a.source !== b.source || a.flags !== b.flags || a.lastIndex !== b.lastIndex)) return false;
      if (a instanceof Error && (a.name !== b.name || a.message !== b.message || !deepStrict(a.cause, b.cause, active))) return false;
      if (Array.isArray(a) && a.length !== b.length) return false;
      if (ArrayBuffer.isView(a) || a instanceof ArrayBuffer) {
        const view = (item) => item instanceof ArrayBuffer ? new Uint8Array(item) :
          new Uint8Array(item.buffer, item.byteOffset, item.byteLength);
        if (Buffer.compare(view(a), view(b)) !== 0) return false;
      }
      if (a instanceof Map || a instanceof Set) {
        if (a.size !== b.size) return false;
        const map = a instanceof Map;
        const unmatched = [...b];
        for (const item of a) {
          const index = unmatched.findIndex((other) => map
            ? deepStrict(item[0], other[0], active) && deepStrict(item[1], other[1], active)
            : deepStrict(item, other, active));
          if (index === -1) return false;
          unmatched.splice(index, 1);
        }
      }
      if (a instanceof Promise || a instanceof WeakMap || a instanceof WeakSet) return false;
      for (const type of [Number, String, Boolean, BigInt, Symbol]) {
        if (a instanceof type && !Object.is(type.prototype.valueOf.call(a), type.prototype.valueOf.call(b))) return false;
      }
      const keys = (object) => Reflect.ownKeys(object).filter((key) => Object.prototype.propertyIsEnumerable.call(object, key));
      const left = keys(a);
      const right = keys(b);
      return left.length === right.length &&
        left.every((key) => right.includes(key) && deepStrict(a[key], b[key], active));
    } finally {
      active.delete(a);
    }
  }

  class AssertionError extends Error {
    constructor({ message, actual, expected, operator } = {}) {
      super(message ?? (inspect(actual) + ' ' + operator + ' ' + inspect(expected)));
      this.name = 'AssertionError';
      this.code = 'ERR_ASSERTION';
      Object.assign(this, { actual, expected, operator, generatedMessage: message == null });
    }
  }
  function assertion(actual, expected, operator, message) {
    if (message instanceof Error) throw message;
    throw new AssertionError({ message, actual, expected, operator });
  }
  function ok(value, message) {
    if (!value) assertion(value, true, '==', message);
  }
  const strictEqual = (a, b, message) => { if (!Object.is(a, b)) assertion(a, b, 'strictEqual', message); };
  const notStrictEqual = (a, b, message) => { if (Object.is(a, b)) assertion(a, b, 'notStrictEqual', message); };
  const deepStrictEqual = (a, b, message) => { if (!deepStrict(a, b)) assertion(a, b, 'deepStrictEqual', message); };
  const notDeepStrictEqual = (a, b, message) => { if (deepStrict(a, b)) assertion(a, b, 'notDeepStrictEqual', message); };
  function throws(fn, expected, message) {
    if (typeof fn !== 'function') throw new TypeError('Expected a function');
    if (typeof expected === 'string') [message, expected] = [expected, undefined];
    try {
      fn();
    } catch (error) {
      if (expected == null) return;
      if (expected instanceof RegExp && expected.test(String(error))) return;
      if (typeof expected === 'function') {
        if ((expected.prototype && error instanceof expected) ||
            (!(expected === Error || expected.prototype instanceof Error) && expected(error) === true)) return;
      }
      if (typeof expected === 'object' && !(expected instanceof RegExp) && error != null &&
          Object.keys(expected).every((key) => expected[key] instanceof RegExp && typeof error[key] === 'string'
            ? expected[key].test(error[key]) : deepStrict(error[key], expected[key]))) return;
      assertion(error, expected, 'throws', message);
    }
    const error = new AssertionError({ expected, operator: 'throws',
      message: 'Missing expected exception' + (expected?.name ? ' (' + expected.name + ')' : '') +
        (message ? ': ' + message : '.') });
    Error.captureStackTrace(error, throws);
    throw error;
  }
  const noRejection = Symbol('no rejection');
  async function promiseRejection(promiseFn) {
    const callable = typeof promiseFn === 'function';
    const promise = callable ? promiseFn() : promiseFn;
    if (!(promise instanceof Promise) && !(promise && typeof promise === 'object' &&
        typeof promise.then === 'function' && typeof promise.catch === 'function')) {
      if (callable) {
        const type = promise == null ? String(promise) : typeof promise === 'object' && promise.constructor ?
          'an instance of ' + promise.constructor.name : 'type ' + typeof promise + ' (' + inspect(promise) + ')';
        throw Object.assign(new TypeError('Expected instance of Promise to be returned from the "promiseFn" function but got ' +
          type + '.'), { code: 'ERR_INVALID_RETURN_VALUE' });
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
  function rejectionMatch(actual, expected) {
    if (expected == null) return { matched: true };
    if (expected instanceof RegExp) return { matched: expected.test(String(actual)) };
    if (typeof expected === 'function') {
      if (expected.prototype && actual instanceof expected) return { matched: true };
      if (expected === Error || Error.isPrototypeOf(expected)) return { matched: false };
      const result = Reflect.apply(expected, {}, [actual]);
      return { matched: result === true, validation: true, result };
    }
    if (typeof expected !== 'object') throw invalidArgumentValue('error', 'an object or function', expected);
    const keys = Object.keys(expected);
    if (expected instanceof Error) keys.push('name', 'message');
    if (keys.length === 0 && actual !== null && typeof actual === 'object') {
      throw Object.assign(new TypeError("The argument 'error' may not be an empty object. Received " + inspect(expected)),
        { code: 'ERR_INVALID_ARG_VALUE' });
    }
    return { matched: actual !== null && typeof actual === 'object' &&
      keys.every((key) => key in actual && (expected[key] instanceof RegExp && typeof actual[key] === 'string'
        ? expected[key].test(actual[key]) : deepStrict(actual[key], expected[key]))) };
  }
  async function rejects(promiseFn, expected, message) {
    const { actual } = await promiseRejection(promiseFn);
    if (typeof expected === 'string') [message, expected] = [expected, undefined];
    if (actual === noRejection) {
      const error = new AssertionError({ expected, operator: 'rejects',
        message: 'Missing expected rejection' + (expected?.name ? ' (' + expected.name + ')' : '') +
          (message ? ': ' + message : '.') });
      Error.captureStackTrace(error, rejects);
      throw error;
    }
    const { matched, validation, result } = rejectionMatch(actual, expected);
    if (matched) return;
    const generated = message == null;
    if (generated && validation) {
      message = 'The ' + (expected.name ? '"' + expected.name + '" ' : '') +
        'validation function is expected to return "true". Received ' + inspect(result) +
        (actual instanceof Error ? '\n\nCaught error:\n\n' + actual : '');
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
    if (!(regexp instanceof RegExp)) {
      throw invalidArgument('regexp', 'an instance of RegExp', 'type ' + typeof regexp + ' (' + inspect(regexp) + ')');
    }
    if (typeof value !== 'string') {
      throw invalidArgument('string', 'of type string', 'type ' + typeof value + ' (' + inspect(value) + ')');
    }
    if (regexp.test(value) === negate) assertion(value, regexp, negate ? 'doesNotMatch' : 'match', message);
  }
  const assert = Object.assign(ok, {
    ok, AssertionError, strictEqual, notStrictEqual, deepStrictEqual, notDeepStrictEqual, throws,
    rejects, doesNotReject, ifError, CallTracker,
    equal(a, b, message) { if (a != b) assertion(a, b, '==', message); },
    notEqual(a, b, message) { if (a == b) assertion(a, b, '!=', message); },
    match(value, regexp, message) { matchString(value, regexp, message, false); },
    doesNotMatch(value, regexp, message) { matchString(value, regexp, message, true); },
    fail(message = 'Failed') { assertion(undefined, undefined, 'fail', message); },
  });
  const assertStrict = Object.assign((value, message) => ok(value, message), assert, {
    equal: strictEqual, notEqual: notStrictEqual, deepEqual: deepStrictEqual, notDeepEqual: notDeepStrictEqual,
  });
  assert.strict = assertStrict;
  assertStrict.strict = assertStrict;

  function stream(kind) {
    return {
      write(data, encoding, callback) {
        if (typeof encoding === 'function') [callback, encoding] = [encoding, undefined];
        const result = host(kind, fileBytes(data, encoding));
        if (typeof callback === 'function') nextTick(callback);
        return result;
      },
    };
  }
  const platform = host('platform');
  const env = new Proxy(Object.assign(Object.create(null), Object.fromEntries(host('env'))), {
    set(object, key, value) {
      object[key] = String(value);
      return true;
    },
  });
  function Process() {
    return Object.setPrototypeOf(new EventEmitter(), Process.prototype);
  }
  Object.setPrototypeOf(Process.prototype, EventEmitter.prototype);
  function hrtime(time) {
    const now = hrtime.bigint();
    let sec = Number(now / 1000000000n);
    let nsec = Number(now % 1000000000n);
    if (time !== undefined) {
      if (!Array.isArray(time)) throw invalidArgumentValue('time', 'an instance of Array', time);
      if (time.length !== 2) {
        throw Object.assign(new RangeError('The value of "time" is out of range. It must be 2. Received ' + time.length),
          { code: 'ERR_OUT_OF_RANGE' });
      }
      sec -= time[0];
      nsec -= time[1];
      if (nsec < 0) { sec--; nsec += 1000000000; }
    }
    return [sec, nsec];
  }
  hrtime.bigint = () => host('clockNs');
  function changeReference(target, method) {
    const callback = target?.[Symbol.for('nodejs.' + method)] || target?.[method];
    if (typeof callback === 'function') Reflect.apply(callback, target, []);
  }
  const process = Object.assign(new Process(), {
    argv, env, platform, arch: host('arch'), execPath: argv[0], argv0: host('argv0'), pid: host('pid'), nextTick,
    ppid: host('ppid'),
    cwd: () => host('cwd'),
    hrtime, uptime: () => host('clock') / 1000,
    ref: (target) => changeReference(target, 'ref'),
    unref: (target) => changeReference(target, 'unref'),
    stdout: stream('stdout'), stderr: stream('stderr'),
    _exiting: false,
    exit(code = process.exitCode ?? 0) {
      process.exitCode = code;
      host('exit', finishExit());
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
        } else if (typeof code === 'function') {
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
      nextTick(() => {
        if (!process.emit('warning', warning)) {
          process.stderr.write((warning.code ? '[' + warning.code + '] ' : '') +
            warning.name + ': ' + warning.message + (warning.detail ? '\n' + warning.detail : '') + '\n');
        }
      });
    },
  });
  function finishExit() {
    if (!process._exiting) {
      process._exiting = true;
      process.emit('exit', process.exitCode ?? 0);
    }
    return process.exitCode ?? 0;
  }
  const log = (...args) => { process.stdout.write(format(...args) + '\n'); };
  const error = (...args) => { process.stderr.write(format(...args) + '\n'); };
  const console = { log, info: log, error, warn: error };
  const os = {
    platform: () => platform, arch: () => process.arch,
    hostname: () => host('hostname'), homedir: () => host('home'), tmpdir: () => host('tmpdir'),
    type: () => ({ linux: 'Linux', darwin: 'Darwin', win32: 'Windows_NT' })[platform] || platform,
    availableParallelism: () => host('parallelism'),
    EOL: platform === 'win32' ? '\r\n' : '\n',
  };
  const builtins = {
    console, process, path, 'path/posix': path, 'path/win32': win32, fs, 'fs/promises': promises, timers,
    querystring, url,
    events: EventEmitter, util, os, buffer: { Buffer, SlowBuffer, kMaxLength }, assert, 'assert/strict': assertStrict,
  };
  return { builtins, path, process, Buffer, finishExit, invalidArgumentValue };
})
