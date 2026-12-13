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
    hash(name, data, outputEncoding = 'hex') {
      if (typeof outputEncoding !== 'string') throw invalidArgumentValue('outputEncoding', 'of type string', outputEncoding);
      return new Hash(name).update(data).digest(outputEncoding);
    },
    createHmac: (name, key, options) => new Hash(name, options, bytes(key, 'key', options?.encoding)),
    getHashes: () => algorithms.slice(),
    randomBytes, randomInt,
    randomUUID: () => webcrypto.randomUUID(),
    webcrypto,
    subtle: webcrypto.subtle,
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
  let zlibOutputLimit;
  function level(options) { return integer(options?.level ?? -1, 'level', -1, 9); }
  function outputLimit(options) {
    return integer(options?.maxOutputLength ?? zlibOutputLimit, 'maxOutputLength', 1, zlibOutputLimit);
  }
  function brotliOptions(kind, options) {
    if (kind < 6) return;
    for (const [name, fallback] of [['flush', 0], ['finishFlush', 2]]) {
      const value = options?.[name] ?? fallback;
      if (typeof value !== 'number') throw invalidArgumentValue('options.' + name, 'of type number', value);
      if (!Number.isInteger(value) || value < 0 || value > 3) {
        throw codeError(RangeError, 'ERR_OUT_OF_RANGE',
          'The value of "options.' + name + '" is out of range. It must be >= 0 and <= 3. Received ' + value);
      }
      if (value !== fallback && !(name === 'flush' && value === 1)) {
        throw codeError(Error, 'ERR_INVALID_ARG_VALUE', 'Unsupported Brotli ' + name + ' operation: ' + value);
      }
    }
    const values = [0, 11, 22, 0, 0, 0];
    const bounds = [[0, 2], [0, 11], [10, 24], [0, 24], [0, 1], [0, 0xffffffff]];
    for (const [key, value] of Object.entries(options?.params ?? {})) {
      const id = Number(key);
      if (kind !== 6 || !Number.isInteger(id) || String(id) !== key || id < 0 || id >= bounds.length) {
        throw codeError(RangeError, 'ERR_BROTLI_INVALID_PARAM', key + ' is not a valid Brotli parameter');
      }
      if (typeof value !== 'number' && typeof value !== 'boolean') {
        throw invalidArgumentValue('options.params[' + key + ']', 'of type number or boolean', value);
      }
      const [min, max] = bounds[id];
      const n = Number(value);
      if (!Number.isInteger(n) || n < min || n > max || (id === 3 && n !== 0 && n < 16)) {
        throw codeError(Error, 'ERR_ZLIB_INITIALIZATION_FAILED', 'Initialization failed');
      }
      values[id] = n;
    }
    return values;
  }
  const flushChunk = Symbol('zlib flush');
  class Zlib extends Transform {
    #id;
    #ended = false;
    #brotli;
    #flushWrites;
    constructor(kind, options, consumed) {
      super(consumed !== undefined ? { ...options, signal: undefined, encoding: undefined }
        : options?.encoding === undefined ? options : { ...options, encoding: undefined });
      this.bytesWritten = consumed ?? 0;
      this.#brotli = kind >= 6;
      if (consumed !== undefined) {
        this.#ended = true;
        return;
      }
      if (this.destroyed) return;
      this.#flushWrites = this.#brotli && options?.flush === 1;
      this.#id = zlibCall('new', kind, this.#brotli ? -1 : level(options), outputLimit(options), brotliOptions(kind, options));
      zlibCleanup.register(this, this.#id, this);
    }
    #process(chunk, finish, callback) {
      let output;
      try {
        const flush = chunk[flushChunk] ?? this.#flushWrites;
        const [bytes, ended, consumed] = zlibCall('process', this.#id, chunk, finish, flush);
        this.bytesWritten += consumed;
        if (finish) this.#release();
        output = Buffer.from(bytes);
        this.#ended = ended;
      } catch (error) {
        return callback(error);
      }
      if (this.#ended) {
        if (output.length) this.push(output);
        this.push(null);
        return callback();
      }
      callback(null, output.length ? output : undefined);
    }
    _transform(chunk, encoding, callback) {
      if (this.#ended) return callback();
      this.#process(chunk, false, callback);
    }
    _flush(callback) {
      if (this.#ended) return callback();
      this.#process(empty, true, callback);
    }
    #release() {
      if (#id in this && this.#id !== undefined) {
        zlibCall('drop', this.#id);
        zlibCleanup.unregister(this);
        this.#id = undefined;
      }
    }
    get _closed() { return this.#id === undefined; }
    _destroy(error, callback) {
      if (#id in this) this.#release();
      callback(error);
    }
    flush(kind, callback) {
      if (typeof kind === 'function') [kind, callback] = [undefined, kind];
      if (this.#brotli && kind !== undefined && kind !== 0 && kind !== 1) {
        throw codeError(Error, 'ERR_INVALID_ARG_VALUE', 'Unsupported Brotli flush operation: ' + kind);
      }
      const chunk = Buffer.alloc(0);
      chunk[flushChunk] = !this.#brotli || kind !== 0;
      this.write(chunk, callback);
    }
  }
  const zlib = { constants: Object.freeze({
    Z_NO_FLUSH: 0, Z_PARTIAL_FLUSH: 1, Z_SYNC_FLUSH: 2, Z_FULL_FLUSH: 3,
    Z_FINISH: 4, Z_BLOCK: 5, Z_DEFAULT_COMPRESSION: -1, Z_NO_COMPRESSION: 0,
    Z_BEST_SPEED: 1, Z_BEST_COMPRESSION: 9, Z_OK: 0, Z_STREAM_END: 1, Z_DATA_ERROR: -3, Z_BUF_ERROR: -5,
    BROTLI_DECODE: 8, BROTLI_ENCODE: 9,
    BROTLI_OPERATION_PROCESS: 0, BROTLI_OPERATION_FLUSH: 1, BROTLI_OPERATION_FINISH: 2, BROTLI_OPERATION_EMIT_METADATA: 3,
    BROTLI_PARAM_MODE: 0, BROTLI_PARAM_QUALITY: 1, BROTLI_PARAM_LGWIN: 2, BROTLI_PARAM_LGBLOCK: 3,
    BROTLI_PARAM_DISABLE_LITERAL_CONTEXT_MODELING: 4, BROTLI_PARAM_SIZE_HINT: 5,
    BROTLI_PARAM_LARGE_WINDOW: 6, BROTLI_PARAM_NPOSTFIX: 7, BROTLI_PARAM_NDIRECT: 8,
    BROTLI_MODE_GENERIC: 0, BROTLI_MODE_TEXT: 1, BROTLI_MODE_FONT: 2, BROTLI_DEFAULT_MODE: 0,
    BROTLI_MIN_QUALITY: 0, BROTLI_MAX_QUALITY: 11, BROTLI_DEFAULT_QUALITY: 11,
    BROTLI_MIN_WINDOW_BITS: 10, BROTLI_MAX_WINDOW_BITS: 24, BROTLI_LARGE_MAX_WINDOW_BITS: 30, BROTLI_DEFAULT_WINDOW: 22,
    BROTLI_MIN_INPUT_BLOCK_BITS: 16, BROTLI_MAX_INPUT_BLOCK_BITS: 24,
    BROTLI_DECODER_PARAM_DISABLE_RING_BUFFER_REALLOCATION: 0, BROTLI_DECODER_PARAM_LARGE_WINDOW: 1,
    BROTLI_DECODER_RESULT_ERROR: 0, BROTLI_DECODER_RESULT_SUCCESS: 1,
    BROTLI_DECODER_RESULT_NEEDS_MORE_INPUT: 2, BROTLI_DECODER_RESULT_NEEDS_MORE_OUTPUT: 3,
    BROTLI_DECODER_NO_ERROR: 0, BROTLI_DECODER_SUCCESS: 1,
    BROTLI_DECODER_NEEDS_MORE_INPUT: 2, BROTLI_DECODER_NEEDS_MORE_OUTPUT: 3,
    ...Object.fromEntries(Object.entries({
      FORMAT_EXUBERANT_NIBBLE: -1, FORMAT_RESERVED: -2, FORMAT_EXUBERANT_META_NIBBLE: -3,
      FORMAT_SIMPLE_HUFFMAN_ALPHABET: -4, FORMAT_SIMPLE_HUFFMAN_SAME: -5, FORMAT_CL_SPACE: -6,
      FORMAT_HUFFMAN_SPACE: -7, FORMAT_CONTEXT_MAP_REPEAT: -8, FORMAT_BLOCK_LENGTH_1: -9,
      FORMAT_BLOCK_LENGTH_2: -10, FORMAT_TRANSFORM: -11, FORMAT_DICTIONARY: -12,
      FORMAT_WINDOW_BITS: -13, FORMAT_PADDING_1: -14, FORMAT_PADDING_2: -15,
      FORMAT_DISTANCE: -16, FORMAT_BLOCK_SWITCH: -17, COMPOUND_DICTIONARY: -18,
      DICTIONARY_NOT_SET: -19, INVALID_ARGUMENTS: -20, ALLOC_CONTEXT_MODES: -21,
      ALLOC_TREE_GROUPS: -22, ALLOC_CONTEXT_MAP: -25, ALLOC_RING_BUFFER_1: -26,
      ALLOC_RING_BUFFER_2: -27, ALLOC_BLOCK_TYPE_TREES: -30, UNREACHABLE: -31,
    }).map(([name, value]) => ['BROTLI_DECODER_ERROR_' + name, value])),
  }) };
  for (const [kind, type] of ['Deflate', 'Inflate', 'Gzip', 'Gunzip', 'DeflateRaw', 'InflateRaw', 'BrotliCompress', 'BrotliDecompress'].entries()) {
    const name = type[0].toLowerCase() + type.slice(1);
    const Codec = class extends Zlib { constructor(options) { super(kind, options); } };
    const brotli = kind >= 6;
    const Constructor = brotli ? function (options) {
      return Reflect.construct(Codec, [options], new.target || Constructor);
    } : Codec;
    if (brotli) {
      Object.setPrototypeOf(Constructor, Zlib);
      Constructor.prototype = Codec.prototype;
      Object.defineProperty(Constructor.prototype, 'constructor', { value: Constructor });
    }
    Object.defineProperty(Constructor, 'name', { value: type });
    zlib[type] = Constructor;
    zlib['create' + type] = options => new Constructor(options);
    const run = (data, options, async) => {
      const compressionLevel = brotli ? -1 : level(options);
      const limit = outputLimit(options);
      const input = bytes(data, 'buffer');
      const result = zlibCall('run', kind, compressionLevel, limit, input, async, brotliOptions(kind, options));
      return [result, input.byteLength];
    };
    const convert = ([output, consumed], options) => {
      const buffer = Buffer.from(output);
      if (!options?.info) return buffer;
      const engine = Reflect.construct(Zlib, [kind, options, consumed], Constructor);
      return { buffer, engine };
    };
    const complete = (value, options, inputLength, callback) => {
      const result = convert(value, options);
      const engine = result.engine;
      if (!engine || engine.destroyed) return callback(null, result);
      const earlyEnd = engine.bytesWritten < inputLength;
      const onDone = () => {
        if (!engine.readableEnded || (!earlyEnd && !engine.writableFinished)) return;
        engine.destroy();
        callback(null, result);
      };
      engine.once('error', error => {
        engine.removeListener('end', onDone);
        engine.removeListener('finish', onDone);
        callback(error);
      });
      engine.once('end', onDone);
      if (!earlyEnd) engine.once('finish', onDone);
      engine.resume();
      engine.end();
    };
    zlib[name + 'Sync'] = (data, options) => {
      const [result] = run(data, options, false);
      return convert(result, options);
    };
    zlib[name] = (data, options, callback) => {
      if (typeof options === 'function') [options, callback] = [undefined, options];
      if (!brotli || callback !== undefined) validateCallback(callback);
      const [result, inputLength] = run(data, options, true);
      if (callback === undefined) {
        return result.then(value => new Promise((resolve, reject) => {
          complete(value, options, inputLength, (error, output) => error ? reject(error) : resolve(output));
        }));
      }
      const report = (...args) => {
        try { callback(...args); }
        catch (error) { builtins.process.nextTick(() => { throw error; }); }
      };
      result.then(value => complete(value, options, inputLength, report)).catch(report);
    };
  }
  Object.assign(zlib, zlib.constants);
  Object.defineProperty(builtins, 'zlib', {
    enumerable: true,
    get() {
      zlibOutputLimit ??= Math.min(builtins.buffer.kMaxLength, sizeLimit);
      return zlib;
    },
  });
})
