(function (host, DOMException, QuotaExceededError) {
  'use strict';

  const call = Function.prototype.call.bind(Function.prototype.call);
  const U8 = Uint8Array;
  const TypedArray = Object.getPrototypeOf(U8.prototype);
  const getter = (prototype, name) => Object.getOwnPropertyDescriptor(prototype, name).get;
  const typedBuffer = getter(TypedArray, 'buffer');
  const typedOffset = getter(TypedArray, 'byteOffset');
  const typedLength = getter(TypedArray, 'byteLength');
  const typedTag = getter(TypedArray, Symbol.toStringTag);
  const dataBuffer = getter(DataView.prototype, 'buffer');
  const dataOffset = getter(DataView.prototype, 'byteOffset');
  const dataLength = getter(DataView.prototype, 'byteLength');
  const bufferLength = getter(ArrayBuffer.prototype, 'byteLength');
  const detached = getter(ArrayBuffer.prototype, 'detached');
  const assignBytes = U8.prototype.set;
  const isView = ArrayBuffer.isView;
  const define = Object.defineProperty;
  const from = Array.from;
  const parse = JSON.parse;
  const stringify = JSON.stringify;
  const isArray = Array.isArray;
  const own = Object.hasOwn;
  const nameUpper = String.prototype.toUpperCase;
  const charCodeAt = String.prototype.charCodeAt;
  const string = String;
  const ceil = Math.ceil;
  const trunc = Math.trunc;
  const empty = new U8();
  const token = {};
  const enc = ['encrypt', 'decrypt', 'wrapKey', 'unwrapKey'];
  const kw = ['wrapKey', 'unwrapKey'];
  const signing = ['sign', 'verify'];
  const deriving = ['deriveKey', 'deriveBits'];
  const hashes = ['SHA-1', 'SHA-256', 'SHA-384', 'SHA-512'];
  const ciphers = ['AES-CBC', 'AES-CTR', 'AES-GCM'];
  const aes = ['AES-CBC', 'AES-CTR', 'AES-GCM', 'AES-KW'];
  const secret = ['AES-CBC', 'AES-CTR', 'AES-GCM', 'AES-KW', 'HMAC'];
  const kdfs = ['HKDF', 'PBKDF2'];
  const rsa = ['RSA-OAEP', 'RSA-PSS', 'RSASSA-PKCS1-V1_5'];
  const ec = ['ECDSA', 'ECDH'];
  const ed = ['ED25519', 'ED448'];
  const agreement = ['ECDH', 'X25519', 'X448'];
  const kem = ['ML-KEM-512', 'ML-KEM-768', 'ML-KEM-1024'];
  const dsa = ['ML-DSA-44', 'ML-DSA-65', 'ML-DSA-87'];
  const pqc = [...kem, ...dsa];
  const asymmetric = [...rsa, ...ec, ...ed, 'X25519', 'X448', ...pqc];
  const generateAlgs = [...secret, ...asymmetric];
  const importable = [...generateAlgs, ...kdfs];
  const cipherAlgs = [...ciphers, 'RSA-OAEP'];
  const wrapAlgs = [...aes, 'RSA-OAEP'];
  const signAlgs = ['HMAC', 'RSA-PSS', 'RSASSA-PKCS1-V1_5', 'ECDSA', ...ed, ...dsa];
  const deriveAlgs = [...kdfs, ...agreement];
  const formats = ['raw', 'raw-public', 'raw-private', 'raw-seed', 'raw-secret', 'pkcs8', 'spki', 'jwk'];
  const allUsages = ['encrypt', 'decrypt', 'sign', 'verify', 'deriveKey', 'deriveBits', 'wrapKey', 'unwrapKey',
    'encapsulateKey', 'encapsulateBits', 'decapsulateKey', 'decapsulateBits'];

  function includes(list, value) {
    for (let i = 0; i < list.length; i++) if (list[i] === value) return true;
    return false;
  }
  function fail(name, message) { throw new DOMException(message, name); }
  function required(args, count) {
    if (args.length < count) throw new TypeError('Not enough arguments');
  }
  function object(value) { return value !== null && (typeof value === 'object' || typeof value === 'function'); }
  function domString(value) {
    if (typeof value === 'symbol') throw new TypeError('Cannot convert a Symbol value to a string');
    return string(value);
  }
  function uint(value, max) {
    const n = trunc(+value);
    if (!(n >= 0 && n <= max)) throw new TypeError('Value is outside the valid range');
    return n;
  }
  function member(dict, name) {
    const value = dict?.[name];
    if (value === undefined) throw new TypeError(`${name} is required`);
    return value;
  }
  function bufferView(source) {
    if (isView(source)) {
      const typed = call(typedTag, source) !== undefined;
      const buffer = call(typed ? typedBuffer : dataBuffer, source);
      call(bufferLength, buffer);
      if (call(detached, buffer)) return empty;
      return new U8(buffer, call(typed ? typedOffset : dataOffset, source),
        call(typed ? typedLength : dataLength, source));
    }
    call(bufferLength, source);
    return call(detached, source) ? empty : new U8(source);
  }
  function bytes(source) { return host('crypto', 'subtleCopy', bufferView(source)); }
  function algorithm(input, names) {
    const dict = object(input) ? input : null;
    const value = domString(dict ? member(dict, 'name') : input);
    for (let i = 0; i < value.length; i++) {
      if (call(charCodeAt, value, i) > 127) fail('NotSupportedError', 'Unrecognized algorithm');
    }
    const name = call(nameUpper, value);
    if (!includes(names, name)) fail('NotSupportedError', 'Unrecognized algorithm');
    return { name, dict };
  }
  function hash(dict) { return algorithm(member(dict, 'hash'), hashes).name; }
  function keyFormat(value) {
    const format = domString(value);
    if (!includes(formats, format)) throw new TypeError('Invalid key format');
    return format;
  }
  function usages(value) {
    if (!object(value)) throw new TypeError('Expected a key usage sequence');
    return sequence(value, entry => {
      const usage = domString(entry);
      if (!includes(allUsages, usage)) throw new TypeError('Invalid key usage');
      return usage;
    });
  }
  function sequence(value, convert) {
    const iterator = value[Symbol.iterator];
    if (typeof iterator !== 'function') throw new TypeError('Expected an iterable sequence');
    return from({ [Symbol.iterator]: () => call(iterator, value) }, convert);
  }
  function keyUsages(name, requested) {
    const valid = name === 'AES-KW' ? kw : name === 'HMAC' ? signing : includes(aes, name) ? enc : deriving;
    for (let i = 0; i < requested.length; i++) {
      if (!includes(valid, requested[i])) fail('SyntaxError', 'Invalid key usage');
    }
    return requested;
  }
  function copyList(list) {
    const out = [];
    for (let i = 0; i < list.length; i++) define(out, i, {
      __proto__: null, value: list[i], writable: true, enumerable: true, configurable: true,
    });
    return out;
  }
  function normalizedUsages(requested) {
    const out = [];
    for (let i = 0; i < allUsages.length; i++) {
      const usage = allUsages[i];
      if (includes(requested, usage)) define(out, out.length, {
        __proto__: null, value: usage, writable: true, enumerable: true, configurable: true,
      });
    }
    return out;
  }
  function aesLength(length, errorName) {
    if (length !== 128 && length !== 192 && length !== 256) fail(errorName, 'Invalid AES key length');
    return length;
  }
  function hmacBlock(name) { return name === 'SHA-384' || name === 'SHA-512' ? 1024 : 512; }
  function keyAlgorithm(input, operation) {
    const { name, dict } = algorithm(input, operation === 'import' ? importable :
      operation === 'generate' ? generateAlgs : secret);
    if (includes(rsa, name)) {
      const digest = hash(dict);
      const modulusLength = operation === 'generate' ? uint(member(dict, 'modulusLength'), 0xffffffff) : undefined;
      const exponent = operation === 'generate' ? member(dict, 'publicExponent') : undefined;
      if (exponent !== undefined && call(typedTag, exponent) !== 'Uint8Array') throw new TypeError('Expected a Uint8Array public exponent');
      return { name, digest, modulusLength, exponent: exponent === undefined ? undefined : bytes(exponent) };
    }
    if (includes(ec, name)) return { name, curve: domString(member(dict, 'namedCurve')) };
    if (includes(asymmetric, name)) return { name };
    if (name === 'HMAC') {
      const digest = hash(dict);
      const length = dict.length;
      return { name, digest, length: length === undefined ? undefined : uint(length, 0xffffffff) };
    }
    return { name, length: operation === 'import' ? undefined : uint(member(dict, 'length'), 65535) };
  }

  let recordOf;
  function canonicalName(name) {
    if (name === 'ED25519') return 'Ed25519';
    if (name === 'ED448') return 'Ed448';
    if (name === 'RSASSA-PKCS1-V1_5') return 'RSASSA-PKCS1-v1_5';
    return name;
  }
  class CryptoKey {
    #key;
    #algorithm;
    #usages;
    constructor(brand, key) {
      if (brand !== token) throw new TypeError('Illegal constructor');
      this.#key = key;
      host('web', 'registerClone', this, () => new CryptoKey(token, key));
    }
    get type() { return this.#key.type; }
    get extractable() { return this.#key.extractable; }
    get usages() { return this.#usages ??= copyList(this.#key.usages); }
    get algorithm() {
      const { name, length, digest, exponent, modulusLength, curve } = this.#key;
      if (this.#algorithm !== undefined) return this.#algorithm;
      const result = { name: canonicalName(name) };
      if (modulusLength !== undefined) {
        define(result, 'modulusLength', { __proto__: null, value: modulusLength, enumerable: true, writable: true, configurable: true });
        define(result, 'publicExponent', { __proto__: null, value: host('crypto', 'subtleCopy', exponent), enumerable: true, writable: true, configurable: true });
      }
      if (curve !== undefined) define(result, 'namedCurve', { __proto__: null, value: curve, enumerable: true, writable: true, configurable: true });
      if (length !== undefined) define(result, 'length', { __proto__: null, value: length, enumerable: true, writable: true, configurable: true });
      if (digest !== undefined) define(result, 'hash', { __proto__: null, value: { name: digest }, enumerable: true, writable: true, configurable: true });
      return this.#algorithm = result;
    }
    static {
      recordOf = value => {
        if (!object(value) || !(#key in value)) throw new TypeError('Expected a CryptoKey');
        return value.#key;
      };
    }
  }
  function keyFor(key, name, usage) {
    const record = recordOf(key);
    if (record.name !== name || !includes(record.usages, usage)) fail('InvalidAccessError', 'Key does not allow this operation');
    return record;
  }
  function extracted(key) {
    const record = recordOf(key);
    if (includes(kdfs, record.name)) fail('NotSupportedError', 'KDF keys cannot be exported');
    if (!record.extractable) fail('InvalidAccessError', 'Key is not extractable');
    return record;
  }
  function create(alg, material, extractable, requested, type = 'secret') {
    if (type !== 'public' && !requested.length) fail('SyntaxError', 'Secret and private keys require at least one usage');
    return new CryptoKey(token, { __proto__: null, ...alg, type, bytes: material, usages: normalizedUsages(requested), extractable });
  }

  function jwkAlgorithm(alg, length) {
    const { name, digest, curve } = alg;
    const hashBits = digest === 'SHA-256' ? '256' : digest === 'SHA-384' ? '384' : '512';
    if (name === 'HMAC') return digest === 'SHA-1' ? 'HS1' : digest === 'SHA-256' ? 'HS256' : digest === 'SHA-384' ? 'HS384' : 'HS512';
    if (name === 'RSA-OAEP') return digest === 'SHA-1' ? 'RSA-OAEP' : `RSA-OAEP-${hashBits}`;
    if (name === 'RSA-PSS') return digest === 'SHA-1' ? 'PS1' : `PS${hashBits}`;
    if (name === 'RSASSA-PKCS1-V1_5') return digest === 'SHA-1' ? 'RS1' : `RS${hashBits}`;
    if (name === 'ECDSA') return curve === 'P-256' ? 'ES256' : curve === 'P-384' ? 'ES384' : 'ES512';
    if (includes(ed, name)) return canonicalName(name);
    if (includes(agreement, name)) return undefined;
    return `A${length}${name === 'AES-GCM' ? 'GCM' : name === 'AES-KW' ? 'KW' : name === 'AES-CBC' ? 'CBC' : 'CTR'}`;
  }
  function readJwk(value, parsed = false) {
    if (!object(value)) throw new TypeError('Expected a JSON Web Key');
    const fields = ['alg', 'crv', 'd', 'dp', 'dq', 'e', 'ext', 'k', 'key_ops', 'kty', 'n', 'oth', 'p', 'priv', 'pub', 'q', 'qi', 'use', 'x', 'y'];
    const jwk = { __proto__: null };
    for (let i = 0; i < fields.length; i++) {
      const field = fields[i];
      if (parsed && !own(value, field)) continue;
      const entry = value[field];
      if (entry === undefined) continue;
      if (field === 'key_ops' && !object(entry)) throw new TypeError('Expected a key_ops sequence');
      jwk[field] = field === 'key_ops' ? sequence(entry, domString) : field === 'ext' ? !!entry :
        field === 'oth' ? entry : domString(entry);
    }
    return jwk;
  }
  function validateJwk(jwk, extractable, requested, use, alg) {
    if (jwk.ext === false && extractable) fail('DataError', 'JWK is not extractable');
    if (requested.length !== 0 && jwk.use !== undefined && jwk.use !== use) fail('DataError', 'Inconsistent JWK use');
    if (jwk.alg !== undefined && alg !== undefined && jwk.alg !== alg &&
        !((alg === 'Ed25519' || alg === 'Ed448') && jwk.alg === 'EdDSA')) fail('DataError', 'Inconsistent JWK algorithm');
    const ops = jwk.key_ops;
    if (ops !== undefined) {
      for (let i = 0; i < ops.length; i++) {
        for (let j = 0; j < i; j++) if (ops[i] === ops[j]) fail('DataError', 'Duplicate JWK key_ops');
      }
      for (let i = 0; i < requested.length; i++) {
        if (!includes(ops, requested[i])) fail('DataError', 'Inconsistent JWK key_ops');
      }
    }
  }
  function decode(text) {
    if (text === undefined) fail('DataError', 'Missing JWK key data');
    const out = host('crypto', 'subtleBase64Decode', text);
    if (out === undefined) fail('DataError', 'Invalid base64url key data');
    return out;
  }
  function encode(data) { return host('crypto', 'subtleBase64Encode', data); }
  function importSecret(format, input, alg, extractable, requested) {
    if (format === 'raw-secret') format = 'raw';
    const { name } = alg;
    if (includes(kdfs, name) && format !== 'raw') fail('NotSupportedError', 'Unsupported KDF key format');
    if (format !== 'raw' && format !== 'jwk') fail('NotSupportedError', 'Unsupported secret key format');
    keyUsages(name, requested);
    if (includes(kdfs, name) && extractable) fail('SyntaxError', 'KDF keys cannot be extractable');
    let material = input;
    if (format === 'jwk') {
      if (input.kty !== 'oct') fail('DataError', 'Expected an octet sequence key');
      material = decode(input.k);
      validateJwk(input, extractable, requested, name === 'HMAC' ? 'sig' : 'enc', jwkAlgorithm(alg, call(typedLength, material) * 8));
    }
    const bits = call(typedLength, material) * 8;
    if (includes(aes, name)) alg.length = aesLength(bits, 'DataError');
    if (name === 'HMAC') {
      if (bits === 0 || (alg.length !== undefined && (alg.length <= bits - 8 || alg.length > bits))) {
        fail('DataError', 'Invalid HMAC key length');
      }
      alg.length ??= bits;
      if (alg.length % 8) material[bits / 8 - 1] &= 255 << (8 - alg.length % 8);
    }
    return create(alg, material, extractable, requested);
  }
  function exportSecret(format, record) {
    if (format === 'raw' || format === 'raw-secret') return call(typedBuffer, host('crypto', 'subtleCopy', record.bytes));
    if (format !== 'jwk') fail('NotSupportedError', 'Unsupported secret key format');
    return { key_ops: copyList(record.usages), ext: record.extractable, kty: 'oct',
      k: encode(record.bytes), alg: jwkAlgorithm(record, record.length) };
  }

  const oaepPublic = ['encrypt', 'wrapKey'];
  const oaepPrivate = ['decrypt', 'unwrapKey'];
  const kemPublic = ['encapsulateKey', 'encapsulateBits'];
  const kemPrivate = ['decapsulateKey', 'decapsulateBits'];
  const rsaPublicFields = ['n', 'e'];
  const rsaPrivateFields = ['n', 'e', 'd', 'p', 'q', 'dp', 'dq', 'qi'];
  const ecPublicFields = ['x', 'y'];
  const ecPrivateFields = ['x', 'y', 'd'];
  const okpPublicFields = ['x'];
  const okpPrivateFields = ['x', 'd'];
  function pairUsages(name, type) {
    if (name === 'RSA-OAEP') return type === 'public' ? oaepPublic : oaepPrivate;
    if (includes(agreement, name)) return type === 'public' ? empty : deriving;
    if (includes(kem, name)) return type === 'public' ? kemPublic : kemPrivate;
    return type === 'public' ? ['verify'] : ['sign'];
  }
  function validatePairUsages(name, type, requested) {
    const allowed = pairUsages(name, type);
    for (let i = 0; i < requested.length; i++) {
      if (!includes(allowed, requested[i])) fail('SyntaxError', 'Invalid key usage');
    }
  }
  function validatePairAlgorithm(alg) {
    if (includes(ec, alg.name) && !includes(['P-256', 'P-384', 'P-521'], alg.curve)) {
      fail('NotSupportedError', 'Unsupported named curve');
    }
  }
  function transform(alg, operation, material, error) {
    const data = host('crypto', 'subtleTransformKey', alg.name, alg.curve ?? '', operation, material);
    if (data === undefined) fail(error, 'Invalid or unsupported key data');
    if (data === null) fail('NotSupportedError', 'Expanded private keys without a seed are not supported');
    return data;
  }
  function rsaMetadata(alg, material, type) {
    const result = host('crypto', 'subtleRsaMetadata', material, type === 'private');
    if (result === undefined) fail('DataError', 'Invalid RSA key data');
    alg.modulusLength = result[0] * 0x1000000 + result[1] * 0x10000 + result[2] * 0x100 + result[3];
    alg.exponent = new U8(call(typedBuffer, result), 4);
  }
  function jwkFields(name, type) {
    const privateKey = type === 'private';
    if (includes(rsa, name)) return privateKey ? rsaPrivateFields : rsaPublicFields;
    if (includes(ec, name)) return privateKey ? ecPrivateFields : ecPublicFields;
    return privateKey ? okpPrivateFields : okpPublicFields;
  }
  function importPair(format, input, alg, extractable, requested) {
    const { name, curve } = alg;
    if (format === 'raw-public') format = 'raw';
    const rsaKey = includes(rsa, name);
    const ecKey = includes(ec, name);
    if (format === 'raw' && rsaKey) fail('NotSupportedError', 'RSA has no raw key format');
    const type = format === 'pkcs8' || (format === 'jwk' && input.d !== undefined) ? 'private' : 'public';
    validatePairUsages(name, type, requested);
    validatePairAlgorithm(alg);
    let material;
    if (format === 'jwk') {
      if (input.kty !== (rsaKey ? 'RSA' : ecKey ? 'EC' : 'OKP')) fail('DataError', 'Invalid JWK kty');
      if (!rsaKey && input.crv !== (ecKey ? curve : canonicalName(name))) fail('DataError', 'Invalid JWK curve');
      if (rsaKey && input.oth !== undefined) fail('DataError', 'Multi-prime RSA is not supported');
      validateJwk(input, extractable, requested, name === 'RSA-OAEP' || includes(agreement, name) ? 'enc' : 'sig', jwkAlgorithm(alg));
      const fields = jwkFields(name, type);
      const parts = [];
      for (let i = 0; i < fields.length; i++) {
        const part = decode(input[fields[i]]);
        if (rsaKey && (call(typedLength, part) === 0 || part[0] === 0)) fail('DataError', 'Invalid JWK RSA integer');
        define(parts, i, { __proto__: null, value: part });
      }
      material = host('crypto', 'subtleImportJwk', name, curve ?? '', type === 'private', parts);
      if (material === undefined) fail('DataError', 'Invalid JWK key data');
    } else material = transform(alg, `import-${format}`, input, 'DataError');
    if (rsaKey) rsaMetadata(alg, material, type);
    return create(alg, material, extractable, requested, type);
  }
  function exportPair(format, record) {
    const { name, curve, type } = record;
    if (format === 'raw-public') format = 'raw';
    if (format === 'jwk') {
      const parts = host('crypto', 'subtleExportJwk', name, curve ?? '', type === 'private', record.bytes);
      if (parts === undefined) fail('OperationError', 'Key export failed');
      const jwk = { key_ops: copyList(record.usages), ext: record.extractable,
        kty: includes(rsa, name) ? 'RSA' : includes(ec, name) ? 'EC' : 'OKP' };
      const alg = jwkAlgorithm(record);
      if (alg !== undefined) define(jwk, 'alg', { __proto__: null, value: alg, writable: true, enumerable: true, configurable: true });
      if (!includes(rsa, name)) define(jwk, 'crv', { __proto__: null, value: curve ?? canonicalName(name),
        writable: true, enumerable: true, configurable: true });
      const fields = jwkFields(name, type);
      for (let i = 0; i < fields.length; i++) define(jwk, fields[i], {
        __proto__: null, value: parts[i], writable: true, enumerable: true, configurable: true,
      });
      return jwk;
    }
    if (format === 'raw' && !includes(rsa, name) && type === 'public') {
      return call(typedBuffer, transform(record, 'export-raw', record.bytes, 'OperationError'));
    }
    if ((format === 'spki' && type === 'public') || (format === 'pkcs8' && type === 'private')) {
      return call(typedBuffer, host('crypto', 'subtleCopy', record.bytes));
    }
    fail(format === 'raw' && includes(rsa, name) ? 'NotSupportedError' : 'InvalidAccessError', 'Invalid key export format');
  }
  function pqcFormat(format) {
    if (format === 'pkcs8' || format === 'raw-seed') return 'private';
    if (format === 'spki' || format === 'raw-public') return 'public';
    fail('NotSupportedError', 'Unsupported PQC key format');
  }
  function importPqc(format, input, alg, extractable, requested) {
    const type = format === 'jwk' ? (input.priv === undefined ? 'public' : 'private') : pqcFormat(format);
    validatePairUsages(alg.name, type, requested);
    let material;
    if (format === 'jwk') {
      if (input.kty !== 'AKP' || input.alg !== alg.name) fail('DataError', 'Invalid PQC JWK type or algorithm');
      validateJwk(input, extractable, requested, includes(kem, alg.name) ? 'enc' : 'sig', alg.name);
      const pub = decode(input.pub);
      if (type === 'private') {
        material = transform(alg, 'import-raw-seed', decode(input.priv), 'DataError');
        const spki = transform(alg, 'public-spki', material, 'DataError');
        const expected = transform(alg, 'export-raw-public', spki, 'DataError');
        if (encode(pub) !== encode(expected)) fail('DataError', 'Inconsistent PQC JWK public key');
      } else material = transform(alg, 'import-raw-public', pub, 'DataError');
    } else material = transform(alg, `import-${format}`, input, 'DataError');
    return create(alg, material, extractable, requested, type);
  }
  function exportPqc(format, record) {
    const { name, type, bytes: material } = record;
    if (format === 'jwk') {
      const spki = type === 'private' ? transform(record, 'public-spki', material, 'OperationError') : material;
      const pub = encode(transform(record, 'export-raw-public', spki, 'OperationError'));
      const alg = { kty: 'AKP', alg: name, pub, key_ops: copyList(record.usages), ext: record.extractable };
      return type === 'public' ? alg : { ...alg, priv: encode(transform(record, 'export-raw-seed', material, 'OperationError')) };
    }
    if (type !== pqcFormat(format)) fail('InvalidAccessError', 'Invalid key export format');
    const data = format === 'spki' || format === 'pkcs8'
      ? host('crypto', 'subtleCopy', material) : transform(record, `export-${format}`, material, 'OperationError');
    return call(typedBuffer, data);
  }
  function importKeyData(format, data, alg, extractable, requested) {
    if (includes(pqc, alg.name)) return importPqc(format, data, alg, extractable, requested);
    return includes(asymmetric, alg.name) ? importPair(format, data, alg, extractable, requested) :
      importSecret(format, data, alg, extractable, requested);
  }
  function exportKeyData(format, record) {
    if (includes(pqc, record.name)) return exportPqc(format, record);
    return record.type === 'secret' ? exportSecret(format, record) : exportPair(format, record);
  }
  async function generatePair(alg, extractable, requested) {
    const { name, curve, modulusLength, exponent } = alg;
    const publicAllowed = pairUsages(name, 'public');
    const privateAllowed = pairUsages(name, 'private');
    const publicUsages = [], privateUsages = [];
    for (let i = 0; i < requested.length; i++) {
      const usage = requested[i];
      const target = includes(publicAllowed, usage) ? publicUsages :
        includes(privateAllowed, usage) ? privateUsages : null;
      if (target === null) fail('SyntaxError', 'Invalid key usage');
      define(target, target.length, { __proto__: null, value: usage, writable: true, enumerable: true, configurable: true });
    }
    validatePairAlgorithm(alg);
    if (exponent !== undefined) {
      const size = call(typedLength, exponent);
      let first = 0;
      while (first < size && exponent[first] === 0) first++;
      if (size === 0 || !(exponent[size - 1] & 1) || (size - first === 1 && exponent[first] === 1)) {
        fail('OperationError', 'Invalid RSA public exponent');
      }
    }
    if (!privateUsages.length) fail('SyntaxError', 'Private keys require at least one usage');
    let material;
    try {
      const output = await host('crypto', 'subtleGeneratePair', name, curve ?? '', modulusLength ?? 0, exponent ?? empty);
      material = takeMaterial(output);
    } catch { fail('OperationError', 'Key generation failed'); }
    const publicMaterial = transform(alg, 'public-spki', material, 'OperationError');
    if (includes(rsa, name)) rsaMetadata(alg, material, 'private');
    return { publicKey: create(alg, publicMaterial, true, publicUsages, 'public'),
      privateKey: create(alg, material, extractable, privateUsages, 'private') };
  }

  function cipherAlgorithm(input, wrapping) {
    const { name, dict } = algorithm(input, wrapping ? wrapAlgs : cipherAlgs);
    let iv = empty, aad = empty, length = 0;
    if (name === 'RSA-OAEP') {
      const label = dict?.label;
      if (label !== undefined) aad = bytes(label);
    } else if (name === 'AES-CTR') {
      iv = bytes(member(dict, 'counter'));
      length = uint(member(dict, 'length'), 255);
    } else if (name !== 'AES-KW') {
      if (name === 'AES-GCM') {
        const extra = dict?.additionalData;
        if (extra !== undefined) aad = bytes(extra);
      }
      iv = bytes(member(dict, 'iv'));
      if (name === 'AES-GCM') {
        const tag = dict.tagLength;
        length = tag === undefined ? 128 : uint(tag, 255);
      }
    }
    return { name, iv, aad, length };
  }
  async function crypt(operation, params, record, data) {
    const { name, iv, aad, length } = params;
    if (name === 'AES-GCM' && !includes([32, 64, 96, 104, 112, 120, 128], length)) {
      fail('OperationError', 'Invalid AES-GCM tag length');
    }
    try {
      const encrypt = operation === 'encrypt' || operation === 'wrapKey';
      const output = name === 'RSA-OAEP'
        ? await host('crypto', 'subtleOaep', encrypt, record.digest, record.bytes, aad, data)
        : await host('crypto', 'subtleAes', encrypt, record.bytes, iv, aad, data,
          name, name === 'AES-GCM' ? length / 8 : length);
      return output;
    } catch { fail('OperationError', `${name} operation failed`); }
  }
  function takeMaterial(output) {
    return host('crypto', 'subtleMaterial', output);
  }
  function kdfAlgorithm(input) {
    const { name, dict } = algorithm(input, deriveAlgs);
    if (includes(agreement, name)) return { name, peer: recordOf(member(dict, 'public')) };
    const digest = hash(dict);
    const iterations = name === 'PBKDF2' ? uint(member(dict, 'iterations'), 0xffffffff) : 0;
    const info = name === 'HKDF' ? bytes(member(dict, 'info')) : empty;
    const salt = bytes(member(dict, 'salt'));
    return { name, digest, iterations, info, salt };
  }
  async function derive(params, record, length) {
    if (params.peer !== undefined) {
      const { peer } = params;
      if (peer.type !== 'public' || peer.name !== record.name || peer.curve !== record.curve) {
        fail('InvalidAccessError', 'Invalid agreement public key');
      }
      try { return await host('crypto', 'subtleAgree', record.name, record.bytes, peer.bytes); }
      catch { fail('OperationError', 'Key agreement failed'); }
    }
    if (length === null || length % 8 !== 0 || (params.name === 'PBKDF2' && params.iterations === 0)) {
      fail('OperationError', 'Invalid derivation length');
    }
    if (length === 0) return null;
    try {
      return await host('crypto', 'subtleKdf', params.name, params.digest, record.bytes,
        params.salt, params.info, params.iterations, length / 8);
    } catch { fail('OperationError', 'Key derivation failed'); }
  }
  function derivedMaterial(output, params, length) {
    if (output === null) return new U8();
    const data = takeMaterial(output);
    if (params.peer === undefined || length === null) return data;
    if (length > call(typedLength, data) * 8) fail('OperationError', 'Invalid derivation length');
    const truncated = host('crypto', 'subtleCopy', new U8(call(typedBuffer, data), 0, ceil(length / 8)));
    if (length % 8) truncated[ceil(length / 8) - 1] &= 255 << (8 - length % 8);
    return truncated;
  }
  function signatureAlgorithm(input) {
    const { name, dict } = algorithm(input, signAlgs);
    const context = name === 'ED448' || includes(dsa, name) ? dict?.context : undefined;
    return { name, digest: name === 'ECDSA' ? hash(dict) : '',
      saltLength: name === 'RSA-PSS' ? uint(member(dict, 'saltLength'), 0xffffffff) : 0,
      context: context === undefined ? empty : bytes(context) };
  }
  async function runSignature(params, record, data, sig) {
    try {
      return params.name === 'HMAC'
        ? await host('crypto', 'subtleHmac', record.digest, record.bytes, data, sig)
        : await host('crypto', 'subtleAsymmetricSign', params.name, record.curve ?? '',
          record.digest ?? params.digest, params.saltLength, record.bytes, data, sig, params.context);
    } catch { fail('OperationError', 'Signature operation failed'); }
  }

  async function runKem(record, ciphertext) {
    try {
      return await host('crypto', 'subtleKem', record.name, record.bytes, ciphertext);
    } catch { fail('OperationError', 'Key encapsulation operation failed'); }
  }
  function splitEncapsulation(output) {
    const data = takeMaterial(output);
    const buffer = call(typedBuffer, data);
    return { sharedKey: host('crypto', 'subtleCopy', new U8(buffer, 0, 32)),
      ciphertext: call(typedBuffer, host('crypto', 'subtleCopy', new U8(buffer, 32))) };
  }

  class SubtleCrypto {
    constructor(brand) { if (brand !== token) throw new TypeError('Illegal constructor'); }
    #check() {}
    async digest(algorithmId, data) {
      this.#check();
      required(arguments, 2);
      bufferView(data);
      const { name } = algorithm(algorithmId, hashes);
      const source = bytes(data);
      return call(typedBuffer, await host('crypto', 'subtleDigest', name, source));
    }
    async generateKey(algorithmId, extractable, keyUsage) {
      this.#check();
      required(arguments, 3);
      const requested = usages(keyUsage);
      const alg = keyAlgorithm(algorithmId, 'generate');
      if (includes(asymmetric, alg.name)) return generatePair(alg, !!extractable, requested);
      keyUsages(alg.name, requested);
      if (alg.name === 'HMAC') {
        alg.length ??= hmacBlock(alg.digest);
        if (alg.length === 0) fail('OperationError', 'Invalid HMAC key length');
      } else aesLength(alg.length, 'OperationError');
      let material;
      try {
        material = host('crypto', 'random', ceil(alg.length / 8), false);
      } catch { fail('OperationError', 'Key generation failed'); }
      if (alg.length % 8 !== 0) material[call(typedLength, material) - 1] &= 255 << (8 - alg.length % 8);
      return create(alg, material, !!extractable, requested);
    }
    async importKey(format, keyData, algorithmId, extractable, keyUsage) {
      this.#check();
      required(arguments, 5);
      format = keyFormat(format);
      const requested = usages(keyUsage);
      if (format !== 'jwk') bufferView(keyData);
      const jwk = format === 'jwk' ? readJwk(keyData) : undefined;
      const alg = keyAlgorithm(algorithmId, 'import');
      const input = format === 'jwk' ? jwk : bytes(keyData);
      return importKeyData(format, input, alg, !!extractable, requested);
    }
    async exportKey(format, key) {
      this.#check();
      required(arguments, 2);
      format = keyFormat(format);
      return exportKeyData(format, extracted(key));
    }
    async encrypt(algorithmId, key, data) {
      this.#check();
      required(arguments, 3);
      recordOf(key);
      bufferView(data);
      const params = cipherAlgorithm(algorithmId, false);
      const input = bytes(data);
      const output = await crypt('encrypt', params, keyFor(key, params.name, 'encrypt'), input);
      return call(typedBuffer, takeMaterial(output));
    }
    async decrypt(algorithmId, key, data) {
      this.#check();
      required(arguments, 3);
      recordOf(key);
      bufferView(data);
      const params = cipherAlgorithm(algorithmId, false);
      const input = bytes(data);
      const output = await crypt('decrypt', params, keyFor(key, params.name, 'decrypt'), input);
      return call(typedBuffer, takeMaterial(output));
    }
    async sign(algorithmId, key, data) {
      this.#check();
      required(arguments, 3);
      recordOf(key);
      bufferView(data);
      const params = signatureAlgorithm(algorithmId);
      const input = bytes(data);
      return call(typedBuffer, await runSignature(params, keyFor(key, params.name, 'sign'), input));
    }
    async verify(algorithmId, key, signature, data) {
      this.#check();
      required(arguments, 4);
      recordOf(key);
      bufferView(signature);
      bufferView(data);
      const params = signatureAlgorithm(algorithmId);
      const sig = bytes(signature);
      const input = bytes(data);
      return (await runSignature(params, keyFor(key, params.name, 'verify'), input, sig))[0] !== 0;
    }
    async deriveBits(algorithmId, baseKey, length = null) {
      this.#check();
      required(arguments, 2);
      recordOf(baseKey);
      length = length == null ? null : uint(length, 0xffffffff);
      const params = kdfAlgorithm(algorithmId);
      const output = await derive(params, keyFor(baseKey, params.name, 'deriveBits'), length);
      return call(typedBuffer, derivedMaterial(output, params, length));
    }
    async deriveKey(algorithmId, baseKey, derivedKeyType, extractable, keyUsage) {
      this.#check();
      required(arguments, 5);
      recordOf(baseKey);
      const requested = usages(keyUsage);
      const params = kdfAlgorithm(algorithmId);
      const target = keyAlgorithm(derivedKeyType, 'derive');
      const record = keyFor(baseKey, params.name, 'deriveKey');
      const length = target.name === 'HMAC' ? (target.length ?? hmacBlock(target.digest)) : aesLength(target.length, 'OperationError');
      if (target.name === 'HMAC' && length === 0) fail('TypeError', 'Invalid HMAC key length');
      const output = await derive(params, record, length);
      const material = derivedMaterial(output, params, length);
      return importSecret('raw', material, target, !!extractable, requested);
    }
    async encapsulateBits(algorithmId, key) {
      this.#check();
      required(arguments, 2);
      recordOf(key);
      const { name } = algorithm(algorithmId, kem);
      const output = await runKem(keyFor(key, name, 'encapsulateBits'));
      const { sharedKey, ciphertext } = splitEncapsulation(output);
      return { ciphertext, sharedKey: call(typedBuffer, sharedKey) };
    }
    async encapsulateKey(algorithmId, key, sharedKeyAlgorithm, extractable, keyUsage) {
      this.#check();
      required(arguments, 5);
      recordOf(key);
      const requested = usages(keyUsage);
      const { name } = algorithm(algorithmId, kem);
      const target = keyAlgorithm(sharedKeyAlgorithm, 'import');
      const output = await runKem(keyFor(key, name, 'encapsulateKey'));
      const { sharedKey, ciphertext } = splitEncapsulation(output);
      return { ciphertext, sharedKey: importKeyData('raw-secret', sharedKey, target, !!extractable, requested) };
    }
    async decapsulateBits(algorithmId, key, ciphertext) {
      this.#check();
      required(arguments, 3);
      recordOf(key);
      const input = bytes(ciphertext);
      const { name } = algorithm(algorithmId, kem);
      const output = await runKem(keyFor(key, name, 'decapsulateBits'), input);
      return call(typedBuffer, takeMaterial(output));
    }
    async decapsulateKey(algorithmId, key, ciphertext, sharedKeyAlgorithm, extractable, keyUsage) {
      this.#check();
      required(arguments, 6);
      recordOf(key);
      bufferView(ciphertext);
      const requested = usages(keyUsage);
      const input = bytes(ciphertext);
      const { name } = algorithm(algorithmId, kem);
      const target = keyAlgorithm(sharedKeyAlgorithm, 'import');
      const output = await runKem(keyFor(key, name, 'decapsulateKey'), input);
      return importKeyData('raw-secret', takeMaterial(output), target, !!extractable, requested);
    }
    async getPublicKey(key, keyUsage) {
      this.#check();
      required(arguments, 2);
      const record = recordOf(key);
      const requested = usages(keyUsage);
      if (!includes(asymmetric, record.name)) fail('NotSupportedError', 'Unsupported public key algorithm');
      if (record.type !== 'private') fail('InvalidAccessError', 'Expected a private key');
      validatePairUsages(record.name, 'public', requested);
      const material = transform(record, 'public-spki', record.bytes, 'OperationError');
      const { bytes: privateMaterial, ...algorithm } = record;
      return create(algorithm, material, true, requested, 'public');
    }
    async wrapKey(format, key, wrappingKey, algorithmId) {
      this.#check();
      required(arguments, 4);
      format = keyFormat(format);
      recordOf(key);
      recordOf(wrappingKey);
      const params = cipherAlgorithm(algorithmId, true);
      const wrapping = keyFor(wrappingKey, params.name, 'wrapKey');
      const record = extracted(key);
      let data;
      if (format === 'jwk') {
        const jwk = exportKeyData(format, record);
        const safe = { __proto__: null, ...jwk };
        define(safe.key_ops, 'toJSON', { __proto__: null, value: undefined });
        data = ascii(stringify(safe));
      } else data = new U8(exportKeyData(format, record));
      const output = await crypt('wrapKey', params, wrapping, data);
      return call(typedBuffer, takeMaterial(output));
    }
    async unwrapKey(format, wrappedKey, unwrappingKey, algorithmId, unwrappedKeyAlgorithm, extractable, keyUsage) {
      this.#check();
      required(arguments, 7);
      format = keyFormat(format);
      bufferView(wrappedKey);
      recordOf(unwrappingKey);
      const requested = usages(keyUsage);
      const params = cipherAlgorithm(algorithmId, true);
      const alg = keyAlgorithm(unwrappedKeyAlgorithm, 'import');
      const wrapped = bytes(wrappedKey);
      const record = keyFor(unwrappingKey, params.name, 'unwrapKey');
      let material = takeMaterial(await crypt('unwrapKey', params, record, wrapped));
      if (format === 'jwk') {
        const json = host('crypto', 'subtleDecodeJson', material);
        try {
          const parsed = parse(json);
          if (!object(parsed) || isArray(parsed)) throw new TypeError('Expected a JWK object');
          material = readJwk(parsed, true);
        } catch { fail('DataError', 'Invalid wrapped JWK'); }
      }
      return importKeyData(format, material, alg, !!extractable, requested);
    }
  }
  function ascii(text) {
    const out = new U8(text.length);
    for (let i = 0; i < text.length; i++) out[i] = call(charCodeAt, text, i);
    return out;
  }

  class Crypto {
    #subtle;
    constructor(brand, subtle) {
      if (brand !== token) throw new TypeError('Illegal constructor');
      this.#subtle = subtle;
    }
    get subtle() { return this.#subtle; }
    getRandomValues(array) {
      void this.#subtle;
      required(arguments, 1);
      if (!includes(['Uint8Array', 'Uint8ClampedArray', 'Int8Array', 'Uint16Array', 'Int16Array',
        'Uint32Array', 'Int32Array', 'BigInt64Array', 'BigUint64Array'], call(typedTag, array))) {
        fail('TypeMismatchError', 'Expected an integer typed array');
      }
      const output = bufferView(array);
      const length = call(typedLength, output);
      if (length > 65536) throw new QuotaExceededError('Requested more than 65536 bytes');
      call(assignBytes, output, host('web', 'random', length));
      return array;
    }
    randomUUID() {
      void this.#subtle;
      const data = host('web', 'random', 16);
      data[6] = (data[6] & 15) | 64;
      data[8] = (data[8] & 63) | 128;
      const digits = '0123456789abcdef';
      let uuid = '';
      for (let i = 0; i < 16; i++) {
        if (i === 4 || i === 6 || i === 8 || i === 10) uuid += '-';
        uuid += digits[data[i] >> 4] + digits[data[i] & 15];
      }
      return uuid;
    }
  }
  for (const iface of [Crypto, CryptoKey, SubtleCrypto]) {
    define(iface, 'length', { value: 0 });
    define(iface.prototype, Symbol.toStringTag, { value: iface.name, configurable: true });
    for (const name of Object.getOwnPropertyNames(iface.prototype)) {
      if (name !== 'constructor') define(iface.prototype, name, { enumerable: true });
    }
  }
  return { crypto: new Crypto(token, new SubtleCrypto(token)), Crypto, CryptoKey, SubtleCrypto };
})
