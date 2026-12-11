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

  function encodingName(encoding = 'utf8') {
    switch (String(encoding || 'utf8').toLowerCase()) {
      case 'utf-8': case 'utf8': return 'utf8';
      case 'hex': return 'hex';
      default: throw new TypeError('Unsupported encoding: ' + encoding);
    }
  }
  class Buffer extends Uint8Array {
    static from(value, encodingOrOffset, length) {
      if (typeof value === 'string') {
        if (encodingName(encodingOrOffset) === 'hex') {
          const pairs = /^(?:[0-9a-f]{2})*/i.exec(value)[0].match(/../g) || [];
          return super.from(pairs.map((pair) => parseInt(pair, 16)));
        }
        return super.from(host('encode', value));
      }
      if (value instanceof ArrayBuffer) return new Buffer(value, encodingOrOffset, length);
      if (value === null || typeof value !== 'object') throw new TypeError('Invalid Buffer input');
      if (value.type === 'Buffer' && Array.isArray(value.data)) value = value.data;
      return super.from(value);
    }
    static alloc(size, fill = 0, encoding) {
      if (!Number.isSafeInteger(size) || size < 0) throw new RangeError('Invalid Buffer size');
      const buffer = new Buffer(size);
      if (typeof fill === 'string') {
        const pattern = Buffer.from(fill, encoding);
        for (let i = 0; i < size; ++i) buffer[i] = pattern[i % pattern.length];
      } else buffer.fill(fill);
      return buffer;
    }
    static isBuffer(value) { return value instanceof Buffer; }
    static isEncoding(encoding) {
      return typeof encoding === 'string' && /^(utf-?8|hex)$/i.test(encoding);
    }
    static byteLength(value, encoding) {
      return value instanceof Uint8Array ? value.byteLength : Buffer.from(value, encoding).length;
    }
    static concat(list, length = list.reduce((sum, bytes) => sum + bytes.length, 0)) {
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
    toString(encoding, start = 0, end = this.length) {
      const bytes = this.subarray(Math.max(0, start), Math.max(0, end));
      if (encodingName(encoding) === 'hex') {
        return Array.from(bytes, (byte) => byte.toString(16).padStart(2, '0')).join('');
      }
      return host('decode', bytes);
    }
    slice(start, end) { return this.subarray(start, end); }
    toJSON() { return { type: 'Buffer', data: Array.from(this) }; }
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
  const fs = {
    readFileSync: (filename, options) => decodeRead(host('read', str(filename)), options),
    writeFileSync: (filename, data, options) => host('write', str(filename), fileBytes(data, options)),
    existsSync: (filename) => typeof filename === 'string' && host('exists', filename),
    readdirSync: (filename) => host('readdir', str(filename)),
    mkdirSync: (filename, options) => host('mkdir', str(filename), options?.recursive === true),
    statSync(filename) {
      const [size, file, directory, mtimeMs] = host('stat', str(filename));
      return { size, mtimeMs, mtime: new Date(mtimeMs), isFile: () => file, isDirectory: () => directory };
    },
    promises,
  };

  class EventEmitter {
    #events = new Map();
    #add(name, fn, prepend) {
      if (typeof fn !== 'function') throw new TypeError('listener must be a function');
      const listeners = this.#events.get(name) || [];
      if (prepend) listeners.unshift(fn);
      else listeners.push(fn);
      this.#events.set(name, listeners);
      return this;
    }
    #once(name, fn, prepend) {
      if (typeof fn !== 'function') throw new TypeError('listener must be a function');
      let fired = false;
      const wrapped = (...args) => {
        if (fired) return;
        fired = true;
        this.removeListener(name, wrapped);
        Reflect.apply(fn, this, args);
      };
      wrapped.listener = fn;
      return this.#add(name, wrapped, prepend);
    }
    on(name, fn) { return this.#add(name, fn, false); }
    addListener(name, fn) { return this.on(name, fn); }
    prependListener(name, fn) { return this.#add(name, fn, true); }
    once(name, fn) { return this.#once(name, fn, false); }
    prependOnceListener(name, fn) { return this.#once(name, fn, true); }
    removeListener(name, fn) {
      if (typeof fn !== 'function') throw new TypeError('listener must be a function');
      const listeners = this.#events.get(name);
      const index = listeners?.findLastIndex((entry) => entry === fn || entry.listener === fn) ?? -1;
      if (index !== -1) listeners.splice(index, 1);
      if (listeners?.length === 0) this.#events.delete(name);
      return this;
    }
    off(name, fn) { return this.removeListener(name, fn); }
    removeAllListeners(name) {
      if (arguments.length) this.#events.delete(name);
      else this.#events.clear();
      return this;
    }
    rawListeners(name) { return [...(this.#events.get(name) || [])]; }
    listeners(name) { return this.rawListeners(name).map((fn) => fn.listener || fn); }
    eventNames() { return [...this.#events.keys()]; }
    listenerCount(name, listener) {
      const listeners = this.listeners(name);
      return listener === undefined ? listeners.length : listeners.filter((fn) => fn === listener).length;
    }
    emit(name, ...args) {
      const listeners = this.rawListeners(name);
      if (!listeners.length && name === 'error') {
        throw args[0] instanceof Error ? args[0] : new Error('Unhandled error: ' + args[0]);
      }
      for (const fn of listeners) Reflect.apply(fn, this, args);
      return listeners.length > 0;
    }
  }
  EventEmitter.EventEmitter = EventEmitter;

  function inspect(value, options = {}) {
    const seen = new Set();
    const depth = options?.depth === null ? Infinity : options?.depth ?? 2;
    function repr(item, level) {
      if (typeof item === 'string') return "'" + item.replace(/['\\\r\n\t]/g, (char) => ({
        "'": "\\'", '\\': '\\\\', '\r': '\\r', '\n': '\\n', '\t': '\\t',
      })[char]) + "'";
      if (typeof item === 'function') return '[Function' + (item.name ? ': ' + item.name : '') + ']';
      if (typeof item === 'bigint') return String(item) + 'n';
      if (typeof item === 'number' && Object.is(item, -0)) return '-0';
      if (item === null || typeof item !== 'object') return String(item);
      if (item instanceof Error) return item.stack || String(item);
      if (item instanceof RegExp) return String(item);
      if (item instanceof Date) return Number.isNaN(item.getTime()) ? 'Invalid Date' : item.toISOString();
      if (seen.has(item)) return '[Circular]';
      const array = Array.isArray(item);
      if (level > depth) return array ? '[Array]' : '[Object]';
      if (Buffer.isBuffer(item)) return '<Buffer' + (item.length ? ' ' + Array.from(item.subarray(0, 50), (b) => b.toString(16).padStart(2, '0')).join(' ') : '') + (item.length > 50 ? ' ...' : '') + '>';
      seen.add(item);
      const entries = Object.keys(item).map((key) => {
        const descriptor = Object.getOwnPropertyDescriptor(item, key);
        const value = descriptor?.get ? '[Getter]' : repr(descriptor?.value, level + 1);
        return array && /^\d+$/.test(key) ? value : (/^[\w$]+$/.test(key) ? key : repr(key, 0)) + ': ' + value;
      });
      seen.delete(item);
      return (array ? '[' : '{') + (entries.length ? ' ' + entries.join(', ') + ' ' : '') + (array ? ']' : '}');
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
        case '%d': return typeof value === 'bigint' ? inspect(value) : String(typeof value === 'symbol' ? NaN : Number(value));
        case '%i': return typeof value === 'bigint' ? inspect(value) : String(typeof value === 'symbol' ? NaN : parseInt(value, 10));
        case '%f': return String(typeof value === 'symbol' ? NaN : parseFloat(value));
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
  const process = {
    argv, env, platform, arch: host('arch'), execPath: argv[0], nextTick,
    cwd: () => host('cwd'),
    stdout: stream('stdout'), stderr: stream('stderr'),
    exit(code = process.exitCode ?? 0) { host('exit', code); },
  };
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
    console, process, path, 'path/posix': path, fs, 'fs/promises': promises, timers,
    events: EventEmitter, util, os, buffer: { Buffer },
  };
  return { builtins, path, process, Buffer };
})
