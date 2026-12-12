(function (host, builtins, webcrypto, invalidArgumentValue) {
  'use strict';

  const { Buffer } = builtins.buffer;
  const { Transform } = builtins.stream;
  const empty = Buffer.alloc(0);
  const sizeLimit = 0x7fffffff;
  const codeError = (kind, code, message) => Object.assign(new kind(message), { code });
  function integer(value, name, min, max) {
    if (typeof value !== 'number') throw invalidArgumentValue(name, 'of type number', value);
    if (!Number.isSafeInteger(value) || value < min || value > max) {
      throw codeError(RangeError, 'ERR_OUT_OF_RANGE', 'The "' + name + '" argument must be an integer between ' + min + ' and ' + max);
    }
    return value;
  }
  function bytes(value, name, encoding, allowString = true) {
    if (typeof value === 'string' && allowString) return Buffer.from(value, encoding);
    if (ArrayBuffer.isView(value)) return new Uint8Array(value.buffer, value.byteOffset, value.byteLength);
    if (value instanceof ArrayBuffer || value instanceof SharedArrayBuffer) return new Uint8Array(value);
    throw invalidArgumentValue(name, allowString ? 'a string or a binary buffer' : 'a binary buffer', value);
  }
  function validateCallback(callback) {
    if (typeof callback !== 'function') throw invalidArgumentValue('callback', 'of type function', callback);
  }
  function deliver(result, callback, convert = Buffer.from.bind(Buffer)) {
    if (callback === undefined) return convert(result);
    result.then(value => callback(null, convert(value)), error => callback(error))
      .catch(error => builtins.process.nextTick(() => { throw error; }));
  }
  const cryptoCall = (...args) => host('crypto', ...args);
  const hashCleanup = new FinalizationRegistry(id => cryptoCall('drop', id));
  const algorithms = ['md5', 'sha1', 'sha256', 'sha512'];
  function algorithm(name) {
    if (typeof name !== 'string') throw invalidArgumentValue('algorithm', 'of type string', name);
    return name.toLowerCase().replace(/^sha-(1|256|512)$/, 'sha$1');
  }
  class Hash extends Transform {
    #id;
    #hmac;
    constructor(name, options, key) {
      super(options);
      if (this.destroyed) return;
      this.#hmac = key !== undefined;
      this.#id = cryptoCall('new', algorithm(name), key);
      if (this.#id === null) throw codeError(Error, 'ERR_CRYPTO_INVALID_DIGEST', 'Digest method not supported');
      hashCleanup.register(this, this.#id, this);
    }
    update(data, encoding) {
      if (this.#id === undefined) throw codeError(Error, 'ERR_CRYPTO_HASH_FINALIZED', 'Digest already called');
      if (data instanceof ArrayBuffer || data instanceof SharedArrayBuffer) {
        throw invalidArgumentValue('data', 'a string or an ArrayBufferView', data);
      }
      cryptoCall('update', this.#id, bytes(data, 'data', encoding));
      return this;
    }
    digest(encoding) {
      if (this.#id === undefined && !this.#hmac) throw codeError(Error, 'ERR_CRYPTO_HASH_FINALIZED', 'Digest already called');
      const result = this.#id === undefined ? empty : Buffer.from(cryptoCall('digest', this.#id));
      this.#dispose();
      return typeof encoding === 'string' && encoding !== 'buffer' ? result.toString(encoding) : result;
    }
    #dispose() {
      if (this.#id !== undefined) cryptoCall('drop', this.#id);
      this.#id = undefined;
      hashCleanup.unregister(this);
    }
    _transform(chunk, encoding, callback) {
      try { this.update(chunk, encoding); } catch (error) { return callback(error); }
      callback();
    }
    _flush(callback) {
      if (this.#id === undefined) return callback();
      let value;
      try { value = this.digest(); } catch (error) { return callback(error); }
      callback(null, value);
    }
    _destroy(error, callback) {
      if (#id in this) this.#dispose();
      callback(error);
    }
  }
  function randomBytes(size, callback) {
    integer(size, 'size', 0, sizeLimit);
    if (callback !== undefined) validateCallback(callback);
    return deliver(cryptoCall('random', size, callback !== undefined), callback);
  }
  function randomInt(min, max, callback) {
    if (max === undefined || typeof max === 'function') [min, max, callback] = [0, min, max];
    integer(min, 'min', Number.MIN_SAFE_INTEGER, Number.MAX_SAFE_INTEGER);
    integer(max, 'max', Number.MIN_SAFE_INTEGER, Number.MAX_SAFE_INTEGER);
    if (callback !== undefined) validateCallback(callback);
    const range = integer(max - min, 'max - min', 1, 2 ** 48 - 1);
    const limit = 2 ** 48 - (2 ** 48 % range);
    if (callback === undefined) {
      for (;;) {
        const value = randomBytes(6).readUIntBE(0, 6);
        if (value < limit) return min + value % range;
      }
    }
    const sample = () => randomBytes(6, (error, data) => {
      if (error) return callback(error);
      const value = data.readUIntBE(0, 6);
      if (value < limit) callback(null, min + value % range);
      else sample();
    });
    sample();
  }
  function pbkdf(password, salt, iterations, length, digest, callback) {
    return deliver(cryptoCall('pbkdf2', callback !== undefined, bytes(password, 'password'), bytes(salt, 'salt'),
      integer(length, 'keylen', 0, sizeLimit), integer(iterations, 'iterations', 1, sizeLimit), algorithm(digest)), callback);
  }
  function deriveScrypt(password, salt, length, options, callback) {
    if (options !== undefined && (options === null || typeof options !== 'object')) {
      throw invalidArgumentValue('options', 'of type object', options);
    }
    const { N = options?.cost ?? 16384, r = options?.blockSize ?? 8,
      p = options?.parallelization ?? 1, maxmem = 32 * 1024 * 1024 } = options ?? {};
    const log = Math.log2(integer(N, 'N', 2, 0xffffffff));
    integer(r, 'r', 1, 0xffffffff);
    integer(p, 'p', 1, 0xffffffff);
    integer(maxmem, 'maxmem', 0, Number.MAX_SAFE_INTEGER);
    if (!Number.isInteger(log) || 128 * r * (N + p + 2) > (maxmem || 32 * 1024 * 1024)) {
      throw codeError(RangeError, 'ERR_CRYPTO_INVALID_SCRYPT_PARAMS', 'Invalid scrypt params');
    }
    return deliver(cryptoCall('scrypt', callback !== undefined, bytes(password, 'password'), bytes(salt, 'salt'),
      integer(length, 'keylen', 0, sizeLimit), log, r, p), callback);
  }
  builtins.crypto = {
    createHash: (name, options) => new Hash(name, options),
    createHmac: (name, key, options) => new Hash(name, options, bytes(key, 'key', options?.encoding)),
    getHashes: () => algorithms.slice(),
    randomBytes, randomInt,
    randomUUID: () => webcrypto.randomUUID(),
    webcrypto,
    getRandomValues: array => webcrypto.getRandomValues(array),
    timingSafeEqual(a, b) {
      const left = bytes(a, 'a', undefined, false), right = bytes(b, 'b', undefined, false);
      if (left.byteLength !== right.byteLength) {
        throw codeError(RangeError, 'ERR_CRYPTO_TIMING_SAFE_EQUAL_LENGTH', 'Input buffers must have the same byte length');
      }
      return cryptoCall('equal', left, right);
    },
    pbkdf2Sync: (password, salt, iterations, length, digest) => pbkdf(password, salt, iterations, length, digest),
    pbkdf2(password, salt, iterations, length, digest, callback) {
      validateCallback(callback);
      return pbkdf(password, salt, iterations, length, digest, callback);
    },
    scryptSync: (password, salt, length, options) => deriveScrypt(password, salt, length, options),
    scrypt(password, salt, length, options, callback) {
      if (typeof options === 'function') [options, callback] = [undefined, options];
      validateCallback(callback);
      return deriveScrypt(password, salt, length, options, callback);
    },
  };

  const zlibCall = (...args) => host('zlib', ...args);
  const zlibCleanup = new FinalizationRegistry(id => zlibCall('drop', id));
  function level(options) { return integer(options?.level ?? -1, 'level', -1, 9); }
  function outputLimit(options) {
    return integer(options?.maxOutputLength ?? sizeLimit, 'maxOutputLength', 1, sizeLimit);
  }
  const flushChunk = Symbol('zlib flush');
  class Zlib extends Transform {
    #id;
    #ended = false;
    constructor(kind, options) {
      super(options);
      if (this.destroyed) return;
      this.#id = zlibCall('new', kind, level(options), outputLimit(options));
      zlibCleanup.register(this, this.#id, this);
    }
    #process(chunk, finish, callback) {
      let output;
      try {
        const flush = chunk[flushChunk] === true;
        const [bytes, ended] = zlibCall('process', this.#id, chunk, finish, flush);
        output = Buffer.from(bytes);
        this.#ended = ended;
      } catch (error) {
        return callback(error);
      }
      callback(null, output.length ? output : undefined);
    }
    _write(chunk, encoding, callback) {
      if (this.#ended) return callback();
      super._write(chunk, encoding, error => {
        if (!error && this.#ended) this.push(null);
        callback(error);
      });
    }
    _transform(chunk, encoding, callback) { this.#process(chunk, false, callback); }
    _flush(callback) {
      if (this.#ended) return callback();
      this.#process(empty, true, callback);
    }
    _destroy(error, callback) {
      if (#id in this && this.#id !== undefined) {
        zlibCall('drop', this.#id);
        zlibCleanup.unregister(this);
      }
      callback(error);
    }
    flush(kind, callback) {
      if (typeof kind === 'function') callback = kind;
      const chunk = Buffer.alloc(0);
      chunk[flushChunk] = true;
      this.write(chunk, callback);
    }
  }
  const zlib = { constants: Object.freeze({
    Z_NO_FLUSH: 0, Z_PARTIAL_FLUSH: 1, Z_SYNC_FLUSH: 2, Z_FULL_FLUSH: 3,
    Z_FINISH: 4, Z_BLOCK: 5, Z_DEFAULT_COMPRESSION: -1, Z_NO_COMPRESSION: 0,
    Z_BEST_SPEED: 1, Z_BEST_COMPRESSION: 9, Z_OK: 0, Z_STREAM_END: 1, Z_DATA_ERROR: -3, Z_BUF_ERROR: -5,
  }) };
  for (const [kind, type] of ['Deflate', 'Inflate', 'Gzip', 'Gunzip', 'DeflateRaw', 'InflateRaw'].entries()) {
    const name = type[0].toLowerCase() + type.slice(1);
    const Codec = class extends Zlib { constructor(options) { super(kind, options); } };
    Object.defineProperty(Codec, 'name', { value: type });
    zlib[type] = Codec;
    zlib['create' + type] = options => new Codec(options);
    zlib[name + 'Sync'] = (data, options) => Buffer.from(zlibCall('run', kind, level(options), outputLimit(options), bytes(data, 'buffer'), false));
    zlib[name] = (data, options, callback) => {
      if (typeof options === 'function') [options, callback] = [undefined, options];
      validateCallback(callback);
      deliver(zlibCall('run', kind, level(options), outputLimit(options), bytes(data, 'buffer'), true), callback);
    };
  }
  Object.assign(zlib, zlib.constants);
  builtins.zlib = zlib;
})
