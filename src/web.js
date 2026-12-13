(function (host, timers, Buffer) {
  'use strict';

  const usv = (value) => String(value).toWellFormed();
  const utf8 = (value) => new Uint8Array(Buffer.from(usv(value)));
  function view(value) {
    if (ArrayBuffer.isView(value)) return new Uint8Array(value.buffer, value.byteOffset, value.byteLength);
    if (value instanceof ArrayBuffer || value instanceof SharedArrayBuffer) return new Uint8Array(value);
    throw new TypeError('Expected a BufferSource');
  }
  function join(parts) {
    const result = new Uint8Array(parts.reduce((size, part) => size + part.byteLength, 0));
    let offset = 0;
    for (const part of parts) { result.set(part, offset); offset += part.byteLength; }
    return result;
  }

  const kResistStopPropagation = Symbol('kResistStopPropagation');
  let dispatchEvent, trustEvent, abortSignal, onAbort, eventListeners, bindSearchParams, blobBytes;
  const names = ['IndexSizeError', 'DOMStringSizeError', 'HierarchyRequestError', 'WrongDocumentError',
    'InvalidCharacterError', 'NoDataAllowedError', 'NoModificationAllowedError', 'NotFoundError',
    'NotSupportedError', 'InUseAttributeError', 'InvalidStateError', 'SyntaxError',
    'InvalidModificationError', 'NamespaceError', 'InvalidAccessError', 'ValidationError',
    'TypeMismatchError', 'SecurityError', 'NetworkError', 'AbortError', 'URLMismatchError',
    'QuotaExceededError', 'TimeoutError', 'InvalidNodeTypeError', 'DataCloneError'];
  class DOMException extends Error {
    constructor(message = '', name = 'Error') { super(String(message)); this.name = String(name); }
    get code() { return names.indexOf(this.name) + 1; }
  }
  class Event {
    #type;
    #target = null;
    #currentTarget = null;
    #stopped = false;
    #prevented = false;
    #trusted = false;
    constructor(type, init = {}) {
      if (arguments.length === 0) throw new TypeError('Event type is required');
      this.#type = String(type);
      this.bubbles = Boolean(init.bubbles);
      this.cancelable = Boolean(init.cancelable);
      this.composed = Boolean(init.composed);
      this.timeStamp = performanceNow();
    }
    get type() { return this.#type; }
    get target() { return this.#target; }
    get currentTarget() { return this.#currentTarget; }
    get eventPhase() { return this.#currentTarget === null ? 0 : 2; }
    get defaultPrevented() { return this.#prevented; }
    get isTrusted() { return this.#trusted; }
    composedPath() { return this.#currentTarget === null ? [] : [this.#currentTarget]; }
    preventDefault() { if (this.cancelable) this.#prevented = true; }
    stopPropagation() {}
    stopImmediatePropagation() { this.#stopped = true; }
    static {
      trustEvent = (event) => { event.#trusted = true; };
      dispatchEvent = (event, target, records) => {
        if (event.#currentTarget !== null) throw new DOMException('Event already being dispatched', 'InvalidStateError');
        event.#target = event.#currentTarget = target;
        try {
          for (const record of records.slice()) {
            if (event.#stopped && !record.resistStop) continue;
            if (record.removed) continue;
            if (record.once) target.removeEventListener(event.type, record.callback, record.capture);
            try {
              if (typeof record.callback === 'function') record.callback.call(target, event);
              else record.callback.handleEvent?.(event);
            } catch (error) {
              timers.setTimeout(() => { throw error; }, 0);
            }
          }
        } finally {
          event.#currentTarget = null;
          event.#stopped = false;
        }
        return !event.defaultPrevented;
      };
    }
  }
  for (const [name, value] of Object.entries({ NONE: 0, CAPTURING_PHASE: 1, AT_TARGET: 2, BUBBLING_PHASE: 3 })) {
    Object.defineProperty(Event, name, { value, enumerable: true });
    Object.defineProperty(Event.prototype, name, { value, enumerable: true });
  }
  class CustomEvent extends Event {
    #detail;
    constructor(type, init = {}) {
      if (arguments.length === 0) throw new TypeError('Event type is required');
      super(type, init ?? {});
      this.#detail = init?.detail ?? null;
    }
    get detail() { return this.#detail; }
  }
  function performanceNow() { return host('uptime') * 1000; }
  class EventTarget {
    #listeners = new Map();
    static {
      eventListeners = (target, type) => (target.#listeners.get(String(type)) ?? []).map(record => record.callback);
    }
    addEventListener(type, callback, options = {}) {
      if (callback == null) return;
      type = String(type);
      const capture = typeof options === 'boolean' ? options : Boolean(options?.capture);
      const signal = options?.signal;
      if (signal != null && !(signal instanceof AbortSignal)) throw new TypeError('Expected an AbortSignal');
      if (signal?.aborted) return;
      let records = this.#listeners.get(type);
      if (!records) this.#listeners.set(type, records = []);
      if (records.some((record) => record.callback === callback && record.capture === capture)) return;
      const remove = () => this.removeEventListener(type, callback, capture);
      records.push({ callback, capture, once: Boolean(options?.once),
        resistStop: Boolean(options?.[kResistStopPropagation]), off: signal ? onAbort(signal, remove) : null });
    }
    removeEventListener(type, callback, options = {}) {
      const records = this.#listeners.get(String(type));
      const capture = typeof options === 'boolean' ? options : Boolean(options?.capture);
      const index = records?.findIndex((record) => record.callback === callback && record.capture === capture) ?? -1;
      if (index < 0) return;
      const [record] = records.splice(index, 1);
      record.removed = true;
      record.off?.();
    }
    dispatchEvent(event) {
      if (!(event instanceof Event)) throw new TypeError('Expected an Event');
      return dispatchEvent(event, this, this.#listeners.get(event.type) ?? []);
    }
  }
  const signalToken = Symbol();
  const dependentSignals = new FinalizationRegistry((remove) => { for (const off of remove) off(); });
  class AbortSignal extends EventTarget {
    #aborted = false;
    #reason;
    #onabort = null;
    #handler = (event) => this.#onabort?.call(this, event);
    #steps = new Set();
    #sources = null;
    #dependents = new Set();
    constructor(token) {
      super();
      if (token !== signalToken) throw new TypeError('Illegal constructor');
    }
    get aborted() { return this.#aborted; }
    get reason() { return this.#reason; }
    get onabort() { return this.#onabort; }
    set onabort(value) {
      const listener = typeof value === 'function' ? value : null;
      if (!this.#onabort && listener) this.addEventListener('abort', this.#handler);
      if (this.#onabort && !listener) this.removeEventListener('abort', this.#handler);
      this.#onabort = listener;
    }
    throwIfAborted() { if (this.#aborted) throw this.#reason; }
    static abort(reason) {
      const signal = new AbortSignal(signalToken);
      abortSignal(signal, reason);
      return signal;
    }
    static timeout(delay) {
      delay = Math.trunc(Number(delay));
      if (!Number.isSafeInteger(delay) || delay < 0) throw new TypeError('Invalid timeout');
      const signal = new AbortSignal(signalToken);
      function schedule() {
        const interval = Math.min(delay, 0x7fffffff);
        timers.setTimeout(() => {
          delay -= interval;
          if (delay > 0) schedule();
          else abortSignal(signal, new DOMException('The operation timed out', 'TimeoutError'));
        }, interval).unref();
      }
      schedule();
      return signal;
    }
    static any(signals) {
      const inputs = Array.from(signals);
      if (!inputs.every((input) => input instanceof AbortSignal)) throw new TypeError('Expected AbortSignal');
      const signal = new AbortSignal(signalToken);
      const aborted = inputs.find((input) => input.aborted);
      if (aborted) abortSignal(signal, aborted.reason);
      else {
        const sources = new Set();
        for (const input of inputs) {
          for (const source of input.#sources ?? [input]) sources.add(source);
        }
        signal.#sources = sources;
        const weak = new WeakRef(signal);
        const remove = Array.from(sources, (source) => {
          source.#dependents.add(weak);
          return () => source.#dependents.delete(weak);
        });
        const key = {};
        dependentSignals.register(signal, remove, key);
        onAbort(signal, () => {
          dependentSignals.unregister(key);
          for (const off of remove) off();
          sources.clear();
        });
      }
      return signal;
    }
    static {
      abortSignal = (signal, reason = new DOMException('This operation was aborted', 'AbortError')) => {
        if (signal.#aborted) return;
        const pending = [signal];
        for (const weak of signal.#dependents) {
          const dependent = weak.deref();
          if (dependent && !dependent.#aborted) pending.push(dependent);
        }
        for (const affected of pending) {
          affected.#aborted = true;
          affected.#reason = reason;
        }
        for (const affected of pending) {
          for (const step of affected.#steps) step();
          affected.#steps.clear();
          const event = new Event('abort');
          trustEvent(event);
          affected.dispatchEvent(event);
        }
      };
      onAbort = (signal, step) => {
        signal.#steps.add(step);
        return () => signal.#steps.delete(step);
      };
    }
  }
  class AbortController {
    #signal = new AbortSignal(signalToken);
    get signal() { return this.#signal; }
    abort(reason) { abortSignal(this.#signal, reason); }
  }

  function atob(value) {
    let text = String(value).replace(/[\t\n\f\r ]/g, '');
    if (text.length % 4 === 0) text = text.replace(/={1,2}$/, '');
    if (text.length % 4 === 1 || /[^a-zA-Z0-9+/]/.test(text)) throw new DOMException('Invalid base64', 'InvalidCharacterError');
    return Buffer.from(text, 'base64').toString('latin1');
  }
  function btoa(value) {
    const text = String(value);
    if (/[^\x00-\xff]/.test(text)) throw new DOMException('The string contains characters outside Latin1', 'InvalidCharacterError');
    return Buffer.from(text, 'latin1').toString('base64');
  }
  class TextEncoder {
    get encoding() { return 'utf-8'; }
    encode(value = '') { return utf8(value); }
    encodeInto(value, destination) {
      if (!(destination instanceof Uint8Array)) throw new TypeError('Expected a Uint8Array');
      let read = 0, written = 0;
      for (const char of usv(value)) {
        const bytes = utf8(char);
        if (written + bytes.length > destination.length) break;
        destination.set(bytes, written);
        written += bytes.length;
        read += char.length;
      }
      return { read, written };
    }
  }
  const decoders = new FinalizationRegistry((id) => host('web', 'forgetDecoder', id));
  class TextDecoder {
    #id;
    #encoding;
    #fatal;
    #ignoreBOM;
    constructor(label = 'utf-8', options = {}) {
      this.#encoding = host('web', 'encoding', String(label));
      if (this.#encoding === null) throw new RangeError('Unknown text encoding');
      this.#fatal = Boolean(options.fatal);
      this.#ignoreBOM = Boolean(options.ignoreBOM);
      this.#id = host('web', 'decoderId');
      decoders.register(this, this.#id);
    }
    get encoding() { return this.#encoding; }
    get fatal() { return this.#fatal; }
    get ignoreBOM() { return this.#ignoreBOM; }
    decode(input = new Uint8Array(), options = {}) {
      const result = host('web', 'decode', this.#id, view(input), this.#encoding, this.#fatal, this.#ignoreBOM, Boolean(options.stream));
      if (result === null) throw new TypeError('Invalid encoded data');
      return result;
    }
  }
  const transferBuffer = ArrayBuffer.prototype.transfer;
  function structuredClone(value, options = {}) {
    const transfer = options?.transfer === undefined ? [] : [...options.transfer];
    if (new Set(transfer).size !== transfer.length) throw new DOMException('Duplicate transferable', 'DataCloneError');
    return host('web', 'clone', value, DOMException, transfer, transferBuffer);
  }
  const cryptoToken = {};
  let keyData;
  class CryptoKey {
    #key;
    constructor(token, key) {
      if (token !== cryptoToken) throw new TypeError('Illegal constructor');
      this.#key = key;
      host('web', 'registerCryptoKey', this, () => new CryptoKey(cryptoToken, key));
    }
    get type() { void this.#key; return 'secret'; }
    get algorithm() { return { name: 'AES-GCM', length: this.#key.length }; }
    get extractable() { return this.#key.extractable; }
    get usages() { return [...this.#key.usages]; }
    get [Symbol.toStringTag]() { return 'CryptoKey'; }
    static {
      keyData = (key, operation) => {
        if (!key || typeof key !== 'object' || !(#key in key)) throw new TypeError('Expected a CryptoKey');
        const record = key.#key;
        const allowed = operation === 'exportKey' ? record.extractable :
          operation === 'encrypt' ? record.canEncrypt : record.canDecrypt;
        if (!allowed) throw new DOMException('Key does not allow this operation', 'InvalidAccessError');
        return record.bytes;
      };
    }
  }

  function createAesKey(bytes, length, extractable, usages) {
    const validUsages = [];
    let canEncrypt = false, canDecrypt = false;
    for (const input of usages) {
      const usage = String(input);
      switch (usage) {
        case 'encrypt': canEncrypt = true; break;
        case 'decrypt': canDecrypt = true; break;
        case 'wrapKey': case 'unwrapKey': break;
        case 'sign': case 'verify': case 'deriveKey': case 'deriveBits':
          throw new DOMException('Invalid AES-GCM key usage', 'SyntaxError');
        default: throw new TypeError('Invalid key usage');
      }
      validUsages.push(usage);
    }
    if (!validUsages.length) throw new DOMException('Secret keys require at least one usage', 'SyntaxError');
    return new CryptoKey(cryptoToken, { bytes, length, extractable, usages: validUsages, canEncrypt, canDecrypt });
  }

  function cryptoAlgorithm(algorithm, supported) {
    const name = typeof algorithm === 'string' ? algorithm : algorithm?.name;
    if (name === undefined) throw new TypeError('Algorithm name is required');
    const normalized = String(name).toUpperCase();
    if (!supported.includes(normalized)) throw new DOMException('Unrecognized algorithm', 'NotSupportedError');
    return normalized;
  }
  function cryptoBytes(source) {
    const bytes = view(source);
    if (bytes.buffer instanceof SharedArrayBuffer) throw new TypeError('Expected a non-shared BufferSource');
    return bytes;
  }
  function aesKeyLength(length, errorName) {
    if (length !== 128 && length !== 192 && length !== 256) {
      throw new DOMException('Invalid AES key length', errorName);
    }
    return length;
  }
  function rawKeyFormat(format) {
    switch (String(format)) {
      case 'raw': return;
      case 'jwk': case 'pkcs8': case 'spki':
        throw new DOMException('Unsupported key format', 'NotSupportedError');
      default: throw new TypeError('Invalid key format');
    }
  }
  async function aesOperation(operation, algorithm, key, source) {
    cryptoAlgorithm(algorithm, ['AES-GCM']);
    const iv = cryptoBytes(algorithm.iv);
    const additionalData = algorithm.additionalData;
    const aad = additionalData === undefined ? new Uint8Array() : cryptoBytes(additionalData);
    const tagLength = algorithm.tagLength;
    const data = cryptoBytes(source);
    const bytes = keyData(key, operation);
    if (iv.byteLength !== 12 || (tagLength !== undefined && Number(tagLength) !== 128)) {
      throw new DOMException('AES-GCM requires a 12-byte IV and a 128-bit tag', 'OperationError');
    }
    try {
      return (await host('crypto', 'subtleAesGcm', operation === 'encrypt', bytes, iv, aad, data)).buffer;
    } catch {
      throw new DOMException('AES-GCM operation failed', 'OperationError');
    }
  }
  class SubtleCrypto {
    constructor(token) {
      if (token !== cryptoToken) throw new TypeError('Illegal constructor');
    }
    #check() {}
    async digest(algorithm, data) {
      this.#check();
      const name = cryptoAlgorithm(algorithm, ['SHA-1', 'SHA-256', 'SHA-384', 'SHA-512']);
      return (await host('crypto', 'subtleDigest', name, cryptoBytes(data))).buffer;
    }
    async generateKey(algorithm, extractable, usages) {
      this.#check();
      cryptoAlgorithm(algorithm, ['AES-GCM']);
      const value = typeof algorithm === 'string' ? undefined : algorithm.length;
      if (value === undefined) throw new TypeError('AES key length is required');
      const length = aesKeyLength(Number(value), 'OperationError');
      let bytes;
      try {
        bytes = host('crypto', 'random', length / 8, false);
      } catch {
        throw new DOMException('Key generation failed', 'OperationError');
      }
      return createAesKey(bytes, length, Boolean(extractable), usages);
    }
    async importKey(format, keyData, algorithm, extractable, usages) {
      this.#check();
      rawKeyFormat(format);
      cryptoAlgorithm(algorithm, ['AES-GCM']);
      const data = cryptoBytes(keyData);
      const length = aesKeyLength(data.byteLength * 8, 'DataError');
      return createAesKey(host('crypto', 'subtleCopy', data), length, Boolean(extractable), usages);
    }
    async exportKey(format, key) {
      this.#check();
      rawKeyFormat(format);
      return host('crypto', 'subtleCopy', keyData(key, 'exportKey')).buffer;
    }
    async encrypt(algorithm, key, data) {
      this.#check();
      return aesOperation('encrypt', algorithm, key, data);
    }
    async decrypt(algorithm, key, data) {
      this.#check();
      return aesOperation('decrypt', algorithm, key, data);
    }
    get [Symbol.toStringTag]() { return 'SubtleCrypto'; }
  }
  const subtle = new SubtleCrypto(cryptoToken);
  const crypto = {
    get subtle() { return subtle; },
    getRandomValues(array) {
      if (![Uint8Array, Uint8ClampedArray, Int8Array, Uint16Array, Int16Array,
        Uint32Array, Int32Array, BigInt64Array, BigUint64Array].some((kind) => array instanceof kind)) {
        throw new DOMException('Expected an integer typed array', 'TypeMismatchError');
      }
      if (array.byteLength > 65536) throw new DOMException('Requested more than 65536 bytes', 'QuotaExceededError');
      view(array).set(host('web', 'random', array.byteLength));
      return array;
    },
    randomUUID() {
      const bytes = crypto.getRandomValues(new Uint8Array(16));
      bytes[6] = (bytes[6] & 15) | 64;
      bytes[8] = (bytes[8] & 63) | 128;
      const hex = Buffer.from(bytes).toString('hex');
      return [hex.slice(0, 8), hex.slice(8, 12), hex.slice(12, 16), hex.slice(16, 20), hex.slice(20)].join('-');
    },
  };

  function percentDecode(text) {
    const input = utf8(text);
    let length = 0;
    for (let index = 0; index < input.length; index++) {
      const first = input[index];
      if (first === 37 && index + 2 < input.length) {
        const hex = String.fromCharCode(input[index + 1], input[index + 2]);
        if (/^[\da-f]{2}$/i.test(hex)) {
          input[length++] = parseInt(hex, 16);
          index += 2;
          continue;
        }
      }
      input[length++] = first;
    }
    return input.slice(0, length);
  }
  const formEncode = (text) => encodeURIComponent(text).replace(/[!'()~]/g, (char) => '%' + char.charCodeAt(0).toString(16).toUpperCase()).replace(/%20/g, '+');
  const formDecode = (text) => Buffer.from(percentDecode(text.replace(/\+/g, ' '))).toString();
  class URLSearchParams {
    #entries = [];
    #update;
    constructor(input = '') {
      if (typeof input === 'object' && input !== null && input[Symbol.iterator]) {
        for (const pair of input) {
          const items = [...pair];
          if (items.length !== 2) throw new TypeError('Expected name/value pair');
          this.append(items[0], items[1]);
        }
      } else if (input !== null && typeof input === 'object') {
        for (const [key, value] of Object.entries(input)) this.append(key, value);
      } else {
        for (const pair of usv(input).replace(/^\?/, '').split('&')) {
          if (!pair) continue;
          const equals = pair.indexOf('=');
          this.#entries.push([formDecode(equals < 0 ? pair : pair.slice(0, equals)), equals < 0 ? '' : formDecode(pair.slice(equals + 1))]);
        }
      }
    }
    get size() { return this.#entries.length; }
    append(name, value) { this.#entries.push([usv(name), usv(value)]); this.#update?.(this.toString()); }
    delete(name, value) {
      name = usv(name);
      if (value !== undefined) value = usv(value);
      this.#entries = this.#entries.filter(([key, text]) => key !== name || value !== undefined && text !== value);
      this.#update?.(this.toString());
    }
    get(name) { return this.getAll(name)[0] ?? null; }
    getAll(name) { name = usv(name); return this.#entries.filter(([key]) => key === name).map(([, text]) => text); }
    has(name, value) { const all = this.getAll(name); return value === undefined ? all.length !== 0 : all.includes(usv(value)); }
    set(name, value) {
      name = usv(name); value = usv(value);
      const index = this.#entries.findIndex(([key]) => key === name);
      if (index < 0) this.#entries.push([name, value]);
      else {
        this.#entries = this.#entries.filter(([key], offset) => key !== name || offset === index);
        this.#entries[index][1] = value;
      }
      this.#update?.(this.toString());
    }
    sort() {
      this.#entries.sort(([a], [b]) => a < b ? -1 : a > b ? 1 : 0);
      this.#update?.(this.toString());
    }
    *entries() { for (let index = 0; index < this.#entries.length; index++) yield [...this.#entries[index]]; }
    *keys() { for (const [key] of this) yield key; }
    *values() { for (const [, value] of this) yield value; }
    [Symbol.iterator]() { return this.entries(); }
    forEach(callback, thisArg) { for (const [key, value] of this) callback.call(thisArg, value, key, this); }
    toString() { return this.#entries.map(([key, value]) => formEncode(key) + '=' + formEncode(value)).join('&'); }
    static {
      bindSearchParams = (params, update) => {
        params.#update = update;
        return (value) => { params.#entries = new URLSearchParams(value).#entries; };
      };
    }
  }
  class Blob {
    #bytes;
    #type;
    constructor(parts = [], options = {}) {
      this.#bytes = join(Array.from(parts, (part) => {
        if (part instanceof Blob) return part.#bytes;
        if (ArrayBuffer.isView(part) || part instanceof ArrayBuffer) return view(part);
        return utf8(part);
      }));
      const type = String(options.type ?? '');
      this.#type = /[^\x20-\x7e]/.test(type) ? '' : type.toLowerCase();
    }
    get size() { return this.#bytes.length; }
    get type() { return this.#type; }
    slice(start = 0, end = this.size, type = '') { return new Blob([this.#bytes.subarray(start, end)], { type }); }
    async bytes() { return this.#bytes.slice(); }
    async arrayBuffer() { return (await this.bytes()).buffer; }
    async text() { return new TextDecoder().decode(this.#bytes); }
    stream() {
      return new ReadableStream({ type: 'bytes', start: (controller) => {
        if (this.#bytes.length) controller.enqueue(this.#bytes.slice());
        controller.close();
      } });
    }
    static { blobBytes = (blob) => blob.#bytes.slice(); }
  }
  class File extends Blob {
    constructor(parts, name, options = {}) {
      super(parts, options);
      this.name = usv(name);
      this.lastModified = Number(options.lastModified ?? Date.now());
    }
  }
  class FormData {
    #entries = [];
    #value(value, filename) {
      if (value instanceof Blob) {
        return filename === undefined && value instanceof File ? value
          : new File([value], filename ?? 'blob', { type: value.type, lastModified: value.lastModified });
      }
      if (filename !== undefined) throw new TypeError('Expected a Blob');
      return usv(value);
    }
    append(name, value, filename) { this.#entries.push([usv(name), this.#value(value, filename)]); }
    delete(name) { name = usv(name); this.#entries = this.#entries.filter(([key]) => key !== name); }
    get(name) { return this.getAll(name)[0] ?? null; }
    getAll(name) { name = usv(name); return this.#entries.filter(([key]) => key === name).map(([, value]) => value); }
    has(name) { return this.getAll(name).length !== 0; }
    set(name, value, filename) {
      name = usv(name); value = this.#value(value, filename);
      const index = this.#entries.findIndex(([key]) => key === name);
      if (index < 0) this.#entries.push([name, value]);
      else {
        this.#entries = this.#entries.filter(([key], offset) => key !== name || offset === index);
        this.#entries[index][1] = value;
      }
    }
    *entries() { for (let index = 0; index < this.#entries.length; index++) yield [...this.#entries[index]]; }
    *keys() { for (const [key] of this) yield key; }
    *values() { for (const [, value] of this) yield value; }
    [Symbol.iterator]() { return this.entries(); }
    forEach(callback, thisArg) { for (const [key, value] of this) callback.call(thisArg, value, key, this); }
  }

  return {
    globals: { DOMException, Event, CustomEvent, EventTarget, AbortSignal, AbortController, atob, btoa,
      TextEncoder, TextDecoder, structuredClone, crypto, URLSearchParams, Blob, File, FormData },
    cryptoClasses: { CryptoKey, SubtleCrypto },
    onAbort, eventListeners, kResistStopPropagation, bindSearchParams, blobBytes, percentDecode, join, view, utf8,
  };
})
