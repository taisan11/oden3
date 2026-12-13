(function (host, builtins, kResistStopPropagation) {
  'use strict';

  const { Buffer } = builtins.buffer;
  const { EventEmitter } = builtins.events;
  const process = builtins.process;
  const { AsyncResource } = builtins.async_hooks;
  const customPromisify = builtins.util.promisify.custom;

  function codeError(Type, code, message, extra) {
    const err = new Type(message);
    err.code = code;
    if (extra) Object.assign(err, extra);
    return err;
  }

  function makeAbortError(cause) {
    return codeError(Error, 'ABORT_ERR', 'The operation was aborted',
      cause !== undefined ? { name: 'AbortError', cause } : { name: 'AbortError' });
  }

  // --- node:string_decoder (native Rust backed) ---

  const ENC_MAP = {
    utf8: ['utf8', 0], 'utf-8': ['utf8', 0],
    utf16le: ['utf16le', 1], 'utf-16le': ['utf16le', 1],
    ucs2: ['utf16le', 1], 'ucs-2': ['utf16le', 1],
    base64: ['base64', 2],
    base64url: ['base64url', 3],
    hex: ['hex', 4],
    latin1: ['latin1', 5], binary: ['latin1', 5],
    ascii: ['ascii', 6],
  };

  function normalizeEncoding(enc) {
    if (enc === undefined || enc === '') return ['utf8', 0];
    const key = String(enc).toLowerCase();
    const entry = ENC_MAP[key];
    if (!entry) {
      throw codeError(TypeError, 'ERR_UNKNOWN_ENCODING', 'Unknown encoding: ' + enc);
    }
    return entry;
  }

  function asBufferView(buf) {
    if (Buffer.isBuffer(buf) || ArrayBuffer.isView(buf)) return buf;
    const received = buf === null || buf === undefined ? String(buf) : typeof buf;
    throw codeError(TypeError, 'ERR_INVALID_ARG_TYPE',
      'The "buf" argument must be an instance of Buffer, TypedArray, or DataView. Received ' + received);
  }

  function StringDecoder(encoding) {
    if (!(this instanceof StringDecoder)) return new StringDecoder(encoding);
    const [name, id] = normalizeEncoding(encoding);
    this.encoding = name;
    this._encId = id;
    this._state = Buffer.alloc(6);
    this.lastChar = this._state.subarray(0, 4);
  }

  Object.defineProperties(StringDecoder.prototype, {
    lastNeed: {
      get() { return this._state ? Math.max(0, this._state[5] - this._state[4]) : 0; },
      set(v) { if (this._state) this._state[4] = Math.max(0, this._state[5] - (v | 0)); },
      configurable: true,
    },
    lastTotal: {
      get() { return this._state ? this._state[5] : 0; },
      set(v) { if (this._state) this._state[5] = v | 0; },
      configurable: true,
    },
  });

  StringDecoder.prototype.write = function write(buf) {
    if (!this._state) throw codeError(TypeError, 'ERR_INVALID_THIS', 'Invalid StringDecoder receiver');
    if (typeof buf === 'string') return buf;
    const view = asBufferView(buf);
    if (view.byteLength === 0) return '';
    return host('stringDecoder', false, this._encId, this._state, view);
  };

  StringDecoder.prototype.end = function end(buf) {
    if (!this._state) throw codeError(TypeError, 'ERR_INVALID_THIS', 'Invalid StringDecoder receiver');
    if (buf === undefined) {
      return host('stringDecoder', true, this._encId, this._state, undefined);
    }
    if (typeof buf === 'string') {
      return host('stringDecoder', true, this._encId, this._state, undefined) + buf;
    }
    const view = asBufferView(buf);
    return host('stringDecoder', true, this._encId, this._state, view);
  };

  builtins.string_decoder = { StringDecoder };

  // --- Chunk queue (native Rust concat/take for multi-chunk byte reads) ---

  class ChunkQueue {
    constructor() {
      this.items = [];
      this.head = 0;
      this.length = 0;
    }
    get count() { return this.items.length - this.head; }
    push(chunk) {
      this.items.push(chunk);
      this.length++;
    }
    unshift(chunk) {
      if (this.head > 0) {
        this.items[--this.head] = chunk;
      } else {
        this.items.unshift(chunk);
      }
      this.length++;
    }
    shift() {
      if (this.length === 0) return undefined;
      const item = this.items[this.head];
      this.items[this.head++] = undefined;
      this.length--;
      if (this.head > 64 && this.head * 2 >= this.items.length) {
        this.items = this.items.slice(this.head);
        this.head = 0;
      } else if (this.length === 0) {
        this.items.length = 0;
        this.head = 0;
      }
      return item;
    }
    peek() {
      return this.length > 0 ? this.items[this.head] : undefined;
    }
    clear() {
      this.items.length = 0;
      this.head = 0;
      this.length = 0;
    }
    concat(totalBytes) {
      if (this.length === 0) return Buffer.alloc(0);
      if (this.length === 1) {
        const only = this.items[this.head];
        return Buffer.isBuffer(only) ? only : Buffer.from(only.buffer, only.byteOffset, only.byteLength);
      }
      const raw = host('stream', 'concat', this.items, this.head, this.length, totalBytes);
      return Buffer.from(raw.buffer, raw.byteOffset, raw.byteLength);
    }
    concatBytes(totalBytes) {
      if (this.length === 0) return Buffer.alloc(0);
      if (this.length === 1) {
        const only = this.shift();
        return Buffer.isBuffer(only) ? only : Buffer.from(only.buffer, only.byteOffset, only.byteLength);
      }
      const raw = host('stream', 'concat', this.items, this.head, this.length, totalBytes);
      this.clear();
      return Buffer.from(raw.buffer, raw.byteOffset, raw.byteLength);
    }
    takeBytes(n) {
      const first = this.items[this.head];
      if (n === first.byteLength) {
        this.shift();
        return Buffer.isBuffer(first) ? first : Buffer.from(first.buffer, first.byteOffset, first.byteLength);
      }
      if (n < first.byteLength) {
        const out = first.subarray(0, n);
        this.items[this.head] = first.subarray(n);
        return Buffer.isBuffer(out) ? out : Buffer.from(out.buffer, out.byteOffset, out.byteLength);
      }
      const raw = host('stream', 'take', this.items, this.head, n);
      let rem = n;
      while (rem > 0 && this.length > 0) {
        const cur = this.items[this.head];
        if (cur.byteLength <= rem) {
          rem -= cur.byteLength;
          this.shift();
        } else {
          this.items[this.head] = cur.subarray(rem);
          rem = 0;
        }
      }
      return Buffer.from(raw.buffer, raw.byteOffset, raw.byteLength);
    }
    concatStrings() {
      if (this.length === 0) return '';
      if (this.length === 1) return this.shift();
      let res = '';
      while (this.length > 0) res += this.shift();
      return res;
    }
    takeStrings(n) {
      const first = this.items[this.head];
      if (n === first.length) return this.shift();
      if (n < first.length) {
        this.items[this.head] = first.slice(n);
        return first.slice(0, n);
      }
      let res = '';
      let rem = n;
      while (rem > 0 && this.length > 0) {
        const cur = this.items[this.head];
        if (cur.length <= rem) {
          res += this.shift();
          rem -= cur.length;
        } else {
          res += cur.slice(0, rem);
          this.items[this.head] = cur.slice(rem);
          rem = 0;
        }
      }
      return res;
    }
  }

  // --- HighWaterMark defaults ---

  let defaultHighWaterMarkBytes = 16 * 1024;
  let defaultHighWaterMarkObjectMode = 16;

  function getDefaultHighWaterMark(objectMode) {
    return objectMode ? defaultHighWaterMarkObjectMode : defaultHighWaterMarkBytes;
  }

  function setDefaultHighWaterMark(objectMode, value) {
    if (typeof value !== 'number' || value < 0 || Number.isNaN(value)) {
      throw codeError(RangeError, 'ERR_INVALID_ARG_VALUE', 'The property "value" is invalid');
    }
    if (objectMode) defaultHighWaterMarkObjectMode = value;
    else defaultHighWaterMarkBytes = value;
  }

  function resolveHwm(options, isDuplex, key, objectMode) {
    let hwm = options ? options[key] : undefined;
    if (hwm == null && options) hwm = options.highWaterMark;
    if (hwm == null) return getDefaultHighWaterMark(objectMode);
    if (typeof hwm !== 'number' || hwm < 0 || Number.isNaN(hwm)) {
      throw codeError(RangeError, 'ERR_INVALID_ARG_VALUE', 'Invalid highWaterMark: ' + hwm);
    }
    return Math.floor(hwm);
  }

  function validateAbortSignal(signal, name) {
    if (signal !== undefined && (signal === null || typeof signal !== 'object' || !('aborted' in signal))) {
      throw codeError(TypeError, 'ERR_INVALID_ARG_TYPE', `The "${name}" argument must be an instance of AbortSignal`);
    }
  }

  function addAbortListener(signal, listener) {
    if (signal === undefined) {
      throw codeError(TypeError, 'ERR_INVALID_ARG_TYPE', 'The "signal" argument must be an instance of AbortSignal');
    }
    validateAbortSignal(signal, 'signal');
    if (signal.aborted) {
      queueMicrotask(() => listener());
      return { [Symbol.dispose]() {} };
    }
    const opts = { once: true, [kResistStopPropagation]: true };
    signal.addEventListener('abort', listener, opts);
    return {
      [Symbol.dispose]() {
        signal.removeEventListener('abort', listener);
      },
    };
  }

  function addAbortSignal(signal, stream) {
    validateAbortSignal(signal, 'signal');
    if (signal === undefined) {
      throw codeError(TypeError, 'ERR_INVALID_ARG_TYPE', 'The "signal" argument must be an instance of AbortSignal');
    }
    return addAbortSignalNoValidate(signal, stream);
  }

  function addAbortSignalNoValidate(signal, stream) {
    if (typeof stream !== 'object' || stream === null) return stream;
    const onAbort = () => {
      stream.destroy(makeAbortError(signal.reason));
    };
    if (signal.aborted) {
      onAbort();
    } else {
      const disposable = addAbortListener(signal, onAbort);
      const cleanup = () => disposable[Symbol.dispose]();
      if (typeof stream.once === 'function') {
        stream.once('close', cleanup);
        stream.once('end', cleanup);
        stream.once('finish', cleanup);
      }
    }
    return stream;
  }

  // --- Base Stream ---

  function Stream(opts) {
    if (!(this instanceof Stream)) return new Stream(opts);
    EventEmitter.call(this, opts);
  }
  Object.setPrototypeOf(Stream.prototype, EventEmitter.prototype);
  Object.setPrototypeOf(Stream, EventEmitter);

  Stream.prototype.pipe = function pipe(dest, options) {
    const source = this;
    function ondata(chunk) {
      if (dest.writable && dest.write(chunk) === false && source.pause) {
        source.pause();
      }
    }
    function ondrain() {
      if (source.readable && source.resume) source.resume();
    }
    let didOnEnd = false;
    function onend() {
      if (didOnEnd) return;
      didOnEnd = true;
      dest.end();
    }
    function onclose() {
      if (didOnEnd) return;
      didOnEnd = true;
      if (typeof dest.destroy === 'function') dest.destroy();
    }
    function onerror(er) {
      cleanup();
      if (EventEmitter.listenerCount(this, 'error') === 0) throw er;
    }
    function cleanup() {
      source.removeListener('data', ondata);
      dest.removeListener('drain', ondrain);
      source.removeListener('end', onend);
      source.removeListener('close', onclose);
      source.removeListener('error', onerror);
      dest.removeListener('error', onerror);
      source.removeListener('end', cleanup);
      source.removeListener('close', cleanup);
      dest.removeListener('close', cleanup);
    }
    source.on('data', ondata);
    dest.on('drain', ondrain);
    if (!dest._isStdio && (!options || options.end !== false)) {
      source.on('end', onend);
      source.on('close', onclose);
    }
    source.on('error', onerror);
    dest.on('error', onerror);
    source.on('end', cleanup);
    source.on('close', cleanup);
    dest.on('close', cleanup);
    dest.emit('pipe', source);
    return dest;
  };

  // --- Shared construct / destroy helpers ---

  function runConstruct(stream) {
    if (typeof stream._construct !== 'function') return;
    const r = stream._readableState;
    const w = stream._writableState;
    if (r) r.constructed = false;
    if (w) w.constructed = false;
    let called = false;
    process.nextTick(() => {
      if (stream.destroyed) {
        if (r) r.constructed = true;
        if (w) w.constructed = true;
        if (stream._pendingDestroy) {
          const run = stream._pendingDestroy;
          stream._pendingDestroy = null;
          run(null);
        }
        return;
      }
      try {
        stream._construct((err) => {
          if (called) return;
          called = true;
          if (r) r.constructed = true;
          if (w) w.constructed = true;
          if (stream._pendingDestroy) {
            const run = stream._pendingDestroy;
            stream._pendingDestroy = null;
            run(err || null);
            return;
          }
          if (err) {
            stream.destroy(err);
            return;
          }
          if (w && w.buffered.length > 0 && !w.writing && !w.corked) {
            clearWriteBuffer(stream, w);
          }
          if (w && w.ending && !w.finished) {
            maybeFinish(stream, w);
          }
          if (r && (r.flowing || r.needReadable) && !r.ended) {
            if (r.flowing) flow(stream);
            else maybeReadMore(stream, r);
          }
        });
      } catch (err) {
        if (!called) {
          called = true;
          if (r) r.constructed = true;
          if (w) w.constructed = true;
          if (stream._pendingDestroy) {
            const run = stream._pendingDestroy;
            stream._pendingDestroy = null;
            run(err);
          } else {
            stream.destroy(err);
          }
        }
      }
    });
  }

  function emitErrorAndClose(stream, err) {
    const r = stream._readableState;
    const w = stream._writableState;
    const emitClose = (r ? r.emitClose : true) && (w ? w.emitClose : true);
    if (err) {
      if (r) r.errored = r.errored || err;
      if (w) w.errored = w.errored || err;
      if ((r && !r.errorEmitted) || (w && !w.errorEmitted)) {
        if (r) r.errorEmitted = true;
        if (w) w.errorEmitted = true;
        stream.emit('error', err);
      }
    }
    if (emitClose && !((r && r.closeEmitted) || (w && w.closeEmitted))) {
      if (r) { r.closed = true; r.closeEmitted = true; }
      if (w) { w.closed = true; w.closeEmitted = true; }
      stream.emit('close');
    } else {
      if (r) r.closed = true;
      if (w) w.closed = true;
      if (stream._eosCloseCallbacks) {
        const cbs = stream._eosCloseCallbacks.splice(0);
        for (const cb of cbs) cb();
      }
    }
  }

  function destroyStream(stream, err, cb) {
    const r = stream._readableState;
    const w = stream._writableState;
    const alreadyDestroyed = (r && r.destroyed) || (w && w.destroyed);
    if (alreadyDestroyed) {
      if (cb) {
        const e = err || (r && r.errored) || (w && w.errored) || null;
        process.nextTick(cb, e);
      }
      return stream;
    }
    if (r) {
      r.destroyed = true;
      r.errored = r.errored || err || null;
      r.buffer.clear();
      r.length = 0;
    }
    if (w) {
      w.destroyed = true;
      w.errored = w.errored || err || null;
      const pending = w.buffered.splice(0);
      w.length = 0;
      const destroyErr = err || codeError(Error, 'ERR_STREAM_DESTROYED', 'Cannot call write after a stream was destroyed');
      for (const entry of pending) {
        if (entry.callback) process.nextTick(entry.callback, destroyErr);
      }
      const finCbs = w.finishCallbacks.splice(0);
      for (const fcb of finCbs) {
        process.nextTick(fcb, err || null);
      }
    }
    let doneCalled = false;
    const done = (destroyErr) => {
      if (doneCalled) return;
      doneCalled = true;
      const finalErr = destroyErr || err || null;
      if (r) r.closed = true;
      if (w) w.closed = true;
      if (cb) cb(finalErr);
      process.nextTick(emitErrorAndClose, stream, finalErr);
    };
    const runDestroy = (constructErr) => {
      const destroyInput = err || constructErr || null;
      if (typeof stream._destroy === 'function') {
        try {
          stream._destroy(destroyInput, done);
        } catch (syncErr) {
          done(syncErr);
        }
      } else {
        done(destroyInput);
      }
    };
    if ((r && !r.constructed) || (w && !w.constructed)) {
      stream._pendingDestroy = runDestroy;
    } else {
      runDestroy(null);
    }
    return stream;
  }

  function maybeAutoDestroy(stream) {
    const r = stream._readableState;
    const w = stream._writableState;
    if (r && w) {
      if (!r.autoDestroy || !w.autoDestroy) return;
      if (r.endEmitted && w.finished && !r.destroyed) {
        stream.destroy();
      }
    } else if (r) {
      if (r.autoDestroy && r.endEmitted && !r.destroyed) {
        stream.destroy();
      }
    } else if (w) {
      if (w.autoDestroy && w.finished && !w.destroyed) {
        stream.destroy();
      }
    }
  }

  // --- Readable ---

  function ReadableState(options, stream, isDuplex) {
    options = options || {};
    this.objectMode = Boolean(options.objectMode || (isDuplex && options.readableObjectMode));
    this.highWaterMark = resolveHwm(options, isDuplex, 'readableHighWaterMark', this.objectMode);
    this.buffer = new ChunkQueue();
    this.length = 0;
    this.pipes = [];
    this.flowing = null;
    this.ended = false;
    this.endEmitted = false;
    this.reading = false;
    this.constructed = true;
    this.sync = true;
    this.needReadable = false;
    this.emittedReadable = false;
    this.readableListening = false;
    this.resumeScheduled = false;
    this.readingMore = false;
    this.dataEmitted = false;
    this.destroyed = false;
    this.closed = false;
    this.closeEmitted = false;
    this.errored = null;
    this.errorEmitted = false;
    this.autoDestroy = options.autoDestroy !== false;
    this.emitClose = options.emitClose !== false;
    this.defaultEncoding = options.defaultEncoding || 'utf8';
    this.awaitDrainWriters = null;
    this.decoder = null;
    this.encoding = null;
    if (options.encoding) {
      this.decoder = new StringDecoder(options.encoding);
      this.encoding = this.decoder.encoding;
    }
  }

  function Readable(options) {
    if (!(this instanceof Readable)) return new Readable(options);
    const isDuplex = this instanceof Duplex;
    this._readableState = new ReadableState(options, this, isDuplex);
    if (options) {
      if (typeof options.read === 'function') this._read = options.read;
      if (typeof options.destroy === 'function') this._destroy = options.destroy;
      if (typeof options.construct === 'function') this._construct = options.construct;
      if (options.signal && !isDuplex) addAbortSignal(options.signal, this);
    }
    Stream.call(this, options);
    if (!isDuplex) runConstruct(this);
  }
  Object.setPrototypeOf(Readable.prototype, Stream.prototype);
  Object.setPrototypeOf(Readable, Stream);

  function chunkLength(chunk, objectMode) {
    if (objectMode) return 1;
    if (typeof chunk === 'string') return chunk.length;
    return chunk.byteLength;
  }

  function emitReadable(stream) {
    const state = stream._readableState;
    state.needReadable = false;
    if (!state.emittedReadable) {
      state.emittedReadable = true;
      process.nextTick(emitReadable_, stream);
    }
  }

  function emitReadable_(stream) {
    const state = stream._readableState;
    if (!state.destroyed && !state.errored && (state.length > 0 || state.ended)) {
      stream.emit('readable');
      state.emittedReadable = false;
    }
    if (!state.flowing && !state.ended && state.length <= state.highWaterMark) {
      maybeReadMore(stream, state);
    }
  }

  function endReadable(stream) {
    const state = stream._readableState;
    if (!state.endEmitted && !state.destroyed) {
      state.ended = true;
      process.nextTick(endReadableNT, state, stream);
    }
  }

  function endReadableNT(state, stream) {
    if (!state.endEmitted && state.length === 0 && !state.destroyed) {
      state.endEmitted = true;
      state.flowing = false;
      stream.emit('end');
      maybeAutoDestroy(stream);
    }
  }

  function maybeReadMore(stream, state) {
    if (!state.readingMore && state.constructed) {
      state.readingMore = true;
      process.nextTick(maybeReadMore_, stream, state);
    }
  }

  function maybeReadMore_(stream, state) {
    while (
      !state.reading &&
      !state.ended &&
      !state.destroyed &&
      (state.length < state.highWaterMark || (state.flowing && state.length === 0))
    ) {
      const len = state.length;
      stream.read(0);
      if (len === state.length) break;
    }
    state.readingMore = false;
  }

  function flow(stream) {
    const state = stream._readableState;
    while (state.flowing && !state.destroyed) {
      if (stream.read() === null) break;
    }
  }

  function resume_(stream, state) {
    state.resumeScheduled = false;
    if (state.destroyed) return;
    if (!state.reading) {
      stream.read(0);
    }
    stream.emit('resume');
    flow(stream);
    if (state.flowing && !state.reading && !state.ended) {
      stream.read(0);
    }
  }

  function readableAddChunk(stream, chunk, encoding, addToFront) {
    const state = stream._readableState;
    if (state.destroyed) return false;
    if (chunk === null) {
      state.reading = false;
      if (state.ended) return false;
      if (state.decoder) {
        const trailing = state.decoder.end();
        if (trailing && trailing.length > 0) {
          state.buffer.push(trailing);
          state.length += state.objectMode ? 1 : trailing.length;
        }
      }
      state.ended = true;
      if (state.length === 0 && state.flowing) {
        endReadable(stream);
      } else if (state.sync) {
        emitReadable(stream);
      } else if (state.length === 0) {
        endReadable(stream);
      } else if (state.flowing) {
        flow(stream);
      } else {
        emitReadable(stream);
      }
      return false;
    }

    if (!state.objectMode) {
      if (typeof chunk === 'string') {
        encoding = encoding || state.defaultEncoding;
        if (state.encoding !== encoding) {
          if (state.decoder) {
            chunk = state.decoder.write(Buffer.from(chunk, encoding));
          } else {
            chunk = Buffer.from(chunk, encoding);
          }
        }
      } else if (chunk instanceof Uint8Array) {
        if (!Buffer.isBuffer(chunk)) {
          chunk = Buffer.from(chunk.buffer, chunk.byteOffset, chunk.byteLength);
        }
        if (state.decoder) chunk = state.decoder.write(chunk);
      } else if (ArrayBuffer.isView(chunk)) {
        chunk = Buffer.from(chunk.buffer, chunk.byteOffset, chunk.byteLength);
        if (state.decoder) chunk = state.decoder.write(chunk);
      } else {
        stream.destroy(codeError(TypeError, 'ERR_INVALID_ARG_TYPE',
          'The "chunk" argument must be of type string or an instance of Buffer or Uint8Array'));
        return false;
      }
      if (chunk.length === 0) {
        if (!addToFront) {
          state.reading = false;
          maybeReadMore(stream, state);
        }
        return !state.ended && state.length < state.highWaterMark;
      }
    }

    if (state.ended && !addToFront) {
      stream.destroy(codeError(Error, 'ERR_STREAM_PUSH_AFTER_EOF', 'stream.push() after EOF'));
      return false;
    }

    if (!addToFront) state.reading = false;

    if (state.flowing && state.length === 0 && !state.sync && !addToFront) {
      state.dataEmitted = true;
      stream.emit('data', chunk);
      maybeReadMore(stream, state);
    } else {
      const len = chunkLength(chunk, state.objectMode);
      state.length += len;
      if (addToFront) state.buffer.unshift(chunk);
      else state.buffer.push(chunk);
      if (state.needReadable) emitReadable(stream);
      if (!addToFront) maybeReadMore(stream, state);
    }

    return !state.ended && (state.length < state.highWaterMark || state.length === 0);
  }

  Readable.prototype.push = function push(chunk, encoding) {
    return readableAddChunk(this, chunk, encoding, false);
  };

  Readable.prototype.unshift = function unshift(chunk, encoding) {
    return readableAddChunk(this, chunk, encoding, true);
  };

  Readable.prototype._read = function _read() {
    this.destroy(codeError(Error, 'ERR_METHOD_NOT_IMPLEMENTED', 'The _read() method is not implemented'));
  };

  Readable.prototype.read = function read(n) {
    const state = this._readableState;
    if (state.destroyed) return null;
    if (n !== 0) state.emittedReadable = false;

    const origN = n;
    if (
      n === 0 &&
      state.needReadable &&
      ((state.highWaterMark !== 0 ? state.length >= state.highWaterMark : state.length > 0) || state.ended)
    ) {
      if (state.length === 0 && state.ended) endReadable(this);
      else emitReadable(this);
      return null;
    }

    let howMuch;
    if (n === 0 || (state.length === 0 && state.ended)) {
      howMuch = 0;
    } else if (state.objectMode) {
      howMuch = 1;
    } else if (n === undefined || n === null || Number.isNaN(n)) {
      if (state.flowing && state.buffer.length > 0) {
        howMuch = state.buffer.peek().length;
      } else {
        howMuch = state.length;
      }
    } else if (n <= 0) {
      howMuch = 0;
    } else {
      if (n > state.highWaterMark) {
        state.highWaterMark = Math.min(0x40000000, Math.pow(2, Math.ceil(Math.log2(n))));
      }
      if (n <= state.length) {
        howMuch = n;
      } else if (state.ended) {
        howMuch = state.length;
      } else {
        state.needReadable = true;
        howMuch = 0;
      }
    }

    if (howMuch === 0 && state.ended) {
      if (state.length === 0) endReadable(this);
      return null;
    }

    let doRead = state.needReadable;
    if (state.length === 0 || state.length - howMuch < state.highWaterMark) {
      doRead = true;
    }
    if (state.ended || state.reading || state.destroyed || state.errored || !state.constructed) {
      doRead = false;
    }
    if (doRead) {
      state.reading = true;
      state.sync = true;
      if (state.length === 0) state.needReadable = true;
      try {
        this._read(state.highWaterMark);
      } catch (err) {
        this.destroy(err);
      }
      state.sync = false;
      if (!state.reading) {
        // Recompute howMuch if _read pushed synchronously
        if (origN === 0) howMuch = 0;
        else if (state.objectMode) howMuch = state.length > 0 ? 1 : 0;
        else if (origN === undefined || origN === null || Number.isNaN(origN)) {
          howMuch = state.flowing && state.buffer.length > 0 ? state.buffer.peek().length : state.length;
        } else if (origN > 0) {
          howMuch = origN <= state.length ? origN : (state.ended ? state.length : 0);
        }
      }
    }

    let ret = null;
    if (howMuch > 0 && state.length > 0) {
      if (state.objectMode) {
        ret = state.buffer.shift();
        state.length -= 1;
      } else if (state.decoder) {
        ret = howMuch >= state.length ? state.buffer.concatStrings() : state.buffer.takeStrings(howMuch);
        state.length -= ret.length;
      } else {
        ret = howMuch >= state.length ? state.buffer.concatBytes(state.length) : state.buffer.takeBytes(howMuch);
        state.length -= ret.byteLength;
      }
    }

    if (state.length === 0) {
      if (!state.ended) state.needReadable = true;
      if (origN !== howMuch && state.ended) endReadable(this);
    }

    if (ret !== null) {
      state.dataEmitted = true;
      this.emit('data', ret);
    }

    if (state.length === 0 && state.ended) {
      endReadable(this);
    }

    return ret;
  };

  Readable.prototype.setEncoding = function setEncoding(enc) {
    const state = this._readableState;
    const decoder = new StringDecoder(enc);
    state.decoder = decoder;
    state.encoding = decoder.encoding;
    if (state.buffer.length > 0 && !state.objectMode) {
      let str = '';
      while (state.buffer.length > 0) {
        const chunk = state.buffer.shift();
        str += typeof chunk === 'string' ? chunk : decoder.write(chunk);
      }
      state.length = 0;
      if (str.length > 0) {
        state.buffer.push(str);
        state.length = str.length;
      }
    }
    return this;
  };

  Readable.prototype.resume = function resume() {
    const state = this._readableState;
    if (!state.flowing) {
      state.flowing = !state.readableListening;
      if (!state.resumeScheduled) {
        state.resumeScheduled = true;
        process.nextTick(resume_, this, state);
      }
    }
    return this;
  };

  Readable.prototype.pause = function pause() {
    const state = this._readableState;
    if (state.flowing !== false) {
      state.flowing = false;
      this.emit('pause');
    }
    return this;
  };

  Readable.prototype.isPaused = function isPaused() {
    return this._readableState.flowing === false;
  };

  Readable.prototype.on = function on(ev, fn) {
    const res = EventEmitter.prototype.on.call(this, ev, fn);
    const state = this._readableState;
    if (ev === 'data') {
      state.readableListening = this.listenerCount('readable') > 0;
      if (state.flowing !== false) this.resume();
    } else if (ev === 'readable') {
      if (!state.endEmitted && !state.readableListening) {
        state.readableListening = true;
        state.needReadable = true;
        state.flowing = false;
        state.emittedReadable = false;
        if (state.length > 0 || state.ended) {
          emitReadable(this);
        } else if (!state.reading) {
          process.nextTick(() => {
            if (!state.destroyed && !state.reading && !state.ended) this.read(0);
          });
        }
      }
    }
    return res;
  };
  Readable.prototype.addListener = Readable.prototype.on;

  Readable.prototype.removeListener = function removeListener(ev, fn) {
    const res = EventEmitter.prototype.removeListener.call(this, ev, fn);
    if (ev === 'readable') {
      process.nextTick(() => {
        const state = this._readableState;
        state.readableListening = this.listenerCount('readable') > 0;
        if (state.readableListening) {
          state.flowing = false;
        } else if (this.listenerCount('data') > 0) {
          this.resume();
        }
      });
    }
    return res;
  };
  Readable.prototype.off = Readable.prototype.removeListener;

  Readable.prototype.pipe = function pipe(dest, pipeOpts) {
    const src = this;
    const state = this._readableState;
    const doEnd = (!pipeOpts || pipeOpts.end !== false) && dest !== process.stdout && dest !== process.stderr;

    const ondrain = () => {
      if (state.awaitDrainWriters) {
        state.awaitDrainWriters.delete(dest);
        if (state.awaitDrainWriters.size === 0 && src.listenerCount('data') > 0) {
          src.resume();
        }
      }
    };

    const ondata = (chunk) => {
      const ret = dest.write(chunk);
      if (ret === false) {
        if (!state.awaitDrainWriters) state.awaitDrainWriters = new Set();
        state.awaitDrainWriters.add(dest);
        src.pause();
      }
    };

    const onend = () => {
      if (doEnd) dest.end();
    };

    let cleanedUp = false;
    const cleanup = () => {
      if (cleanedUp) return;
      cleanedUp = true;
      dest.removeListener('drain', ondrain);
      dest.removeListener('close', onclose);
      dest.removeListener('finish', onfinish);
      dest.removeListener('error', onerror);
      dest.removeListener('unpipe', onunpipe);
      src.removeListener('end', onend);
      src.removeListener('end', cleanup);
      src.removeListener('data', ondata);
      const idx = state.pipes.indexOf(dest);
      if (idx !== -1) state.pipes.splice(idx, 1);
      if (state.awaitDrainWriters && state.awaitDrainWriters.delete(dest)) {
        if (state.awaitDrainWriters.size === 0 && state.pipes.length > 0 && src.listenerCount('data') > 0) {
          src.resume();
        }
      }
    };

    const onunpipe = (readable) => {
      if (readable === src) {
        cleanup();
      }
    };
    const onclose = () => {
      dest.removeListener('finish', onfinish);
      src.unpipe(dest);
    };
    const onfinish = () => {
      dest.removeListener('close', onclose);
      src.unpipe(dest);
    };
    const onerror = (er) => {
      src.unpipe(dest);
      if (dest.listenerCount('error') === 0) {
        dest.emit('error', er);
      }
    };

    state.pipes.push(dest);
    dest.on('drain', ondrain);
    dest.on('unpipe', onunpipe);
    dest.once('close', onclose);
    dest.once('finish', onfinish);
    dest.on('error', onerror);
    if (doEnd) src.on('end', onend);
    src.on('end', cleanup);
    dest.emit('pipe', src);
    src.on('data', ondata);
    return dest;
  };

  Readable.prototype.unpipe = function unpipe(dest) {
    const state = this._readableState;
    if (state.pipes.length === 0) return this;
    if (!dest) {
      const list = state.pipes.slice();
      state.pipes.length = 0;
      this.pause();
      for (const d of list) d.emit('unpipe', this, { hasUnpiped: false });
      return this;
    }
    const idx = state.pipes.indexOf(dest);
    if (idx === -1) return this;
    state.pipes.splice(idx, 1);
    if (state.pipes.length === 0) this.pause();
    dest.emit('unpipe', this, { hasUnpiped: true });
    return this;
  };

  Readable.prototype.destroy = function destroy(err, cb) {
    return destroyStream(this, err, cb);
  };

  Readable.prototype[Symbol.asyncIterator] = async function* asyncIterator() {
    const stream = this;
    let error = null;
    let ended = false;
    let closed = false;
    let resolveNext = null;

    const wake = () => {
      if (resolveNext) {
        const r = resolveNext;
        resolveNext = null;
        r();
      }
    };
    const onReadable = () => wake();
    const onEnd = () => { ended = true; wake(); };
    const onClose = () => { closed = true; wake(); };
    const onError = (err) => { error = err; wake(); };

    stream.on('readable', onReadable);
    stream.on('end', onEnd);
    stream.on('close', onClose);
    stream.on('error', onError);

    try {
      while (true) {
        const chunk = stream.read();
        if (chunk !== null) {
          yield chunk;
          continue;
        }
        if (error) throw error;
        if (ended || stream._readableState.endEmitted) return;
        if (closed || stream.destroyed) {
          if (stream._readableState.errored) throw stream._readableState.errored;
          return;
        }
        await new Promise((resolve) => { resolveNext = resolve; });
      }
    } finally {
      stream.removeListener('readable', onReadable);
      stream.removeListener('end', onEnd);
      stream.removeListener('close', onClose);
      stream.removeListener('error', onError);
      if (!ended && !stream._readableState.endEmitted && !stream.destroyed) {
        stream.destroy();
      }
    }
  };

  Readable.from = function from(iterable, opts) {
    const options = Object.assign({ objectMode: true }, opts);
    if (iterable === null || iterable === undefined) {
      throw codeError(TypeError, 'ERR_INVALID_ARG_TYPE', 'The "iterable" argument must be an iterable');
    }
    let iterator;
    if (typeof iterable === 'string' || Buffer.isBuffer(iterable)) {
      const single = iterable;
      let done = false;
      return new Readable(Object.assign({}, options, {
        read() {
          if (!done) {
            done = true;
            this.push(single);
            this.push(null);
          }
        },
      }));
    }
    const asyncIter = iterable[Symbol.asyncIterator];
    const syncIter = iterable[Symbol.iterator];
    let isAsync = false;
    if (typeof asyncIter === 'function') {
      iterator = asyncIter.call(iterable);
      isAsync = true;
    } else if (typeof syncIter === 'function') {
      iterator = syncIter.call(iterable);
    } else {
      throw codeError(TypeError, 'ERR_INVALID_ARG_TYPE', 'The "iterable" argument must be an iterable');
    }

    let reading = false;
    const readable = new Readable(Object.assign({}, options, {
      read() {
        if (reading) return;
        reading = true;
        (async () => {
          try {
            while (true) {
              const res = isAsync ? await iterator.next() : iterator.next();
              if (readable.destroyed) return;
              if (res.done) {
                readable.push(null);
                return;
              }
              const value = isAsync ? res.value : await res.value;
              if (readable.destroyed) return;
              if (value === null) {
                reading = false;
                readable.destroy(codeError(Error, 'ERR_STREAM_NULL_VALUES', 'May not write null values to stream'));
                return;
              }
              if (!readable.push(value)) {
                reading = false;
                return;
              }
            }
          } catch (err) {
            reading = false;
            readable.destroy(err);
          }
        })();
      },
      destroy(err, cb) {
        if (iterator && typeof iterator.return === 'function') {
          Promise.resolve().then(() => iterator.return()).then(() => cb(err), (e) => cb(err || e));
        } else {
          cb(err);
        }
      },
    }));
    return readable;
  };

  Object.defineProperties(Readable.prototype, {
    readable: {
      get() {
        const s = this._readableState;
        return Boolean(s && !s.destroyed && !s.errored && !s.endEmitted);
      },
      configurable: true,
    },
    readableHighWaterMark: { get() { return this._readableState.highWaterMark; }, configurable: true },
    readableLength: { get() { return this._readableState.length; }, configurable: true },
    readableObjectMode: { get() { return this._readableState.objectMode; }, configurable: true },
    readableEncoding: { get() { return this._readableState.encoding; }, configurable: true },
    readableEnded: { get() { return this._readableState.endEmitted; }, configurable: true },
    readableFlowing: {
      get() { return this._readableState.flowing; },
      set(v) { if (this._readableState) this._readableState.flowing = v; },
      configurable: true,
    },
    readableDidRead: { get() { return this._readableState.dataEmitted; }, configurable: true },
    readableAborted: {
      get() {
        const s = this._readableState;
        return Boolean((s.destroyed || s.errored) && !s.endEmitted);
      },
      configurable: true,
    },
    destroyed: {
      get() {
        const r = this._readableState;
        const w = this._writableState;
        return Boolean((r && r.destroyed) || (w && w.destroyed));
      },
      set(v) {
        if (this._readableState) this._readableState.destroyed = Boolean(v);
        if (this._writableState) this._writableState.destroyed = Boolean(v);
      },
      configurable: true,
    },
    closed: {
      get() {
        const r = this._readableState;
        const w = this._writableState;
        return Boolean((r && r.closed) || (w && w.closed));
      },
      configurable: true,
    },
    errored: {
      get() {
        const r = this._readableState;
        const w = this._writableState;
        return (r && r.errored) || (w && w.errored) || null;
      },
      configurable: true,
    },
  });

  // --- Writable ---

  function WritableState(options, stream, isDuplex) {
    options = options || {};
    this.objectMode = Boolean(options.objectMode || (isDuplex && options.writableObjectMode));
    this.highWaterMark = resolveHwm(options, isDuplex, 'writableHighWaterMark', this.objectMode);
    this.decodeStrings = options.decodeStrings !== false;
    this.defaultEncoding = options.defaultEncoding || 'utf8';
    this.length = 0;
    this.writing = false;
    this.corked = 0;
    this.sync = false;
    this.bufferProcessing = false;
    this.needDrain = false;
    this.ending = false;
    this.ended = false;
    this.prefinished = false;
    this.finished = false;
    this.finalCalled = false;
    this.constructed = true;
    this.destroyed = false;
    this.closed = false;
    this.closeEmitted = false;
    this.errored = null;
    this.errorEmitted = false;
    this.autoDestroy = options.autoDestroy !== false;
    this.emitClose = options.emitClose !== false;
    this.buffered = [];
    this.finishCallbacks = [];
    this.idleCallbacks = [];
    this.pendingcb = 0;
  }

  function Writable(options) {
    const isDuplex = this instanceof Duplex;
    if (!isDuplex && !(this instanceof Writable)) return new Writable(options);
    this._writableState = new WritableState(options, this, isDuplex);
    if (options) {
      if (typeof options.write === 'function') this._write = options.write;
      if (typeof options.writev === 'function') this._writev = options.writev;
      if (typeof options.destroy === 'function') this._destroy = options.destroy;
      if (typeof options.final === 'function') this._final = options.final;
      if (typeof options.construct === 'function') this._construct = options.construct;
      if (options.signal && !isDuplex) addAbortSignal(options.signal, this);
    }
    if (!isDuplex) {
      Stream.call(this, options);
      runConstruct(this);
    }
  }
  Object.setPrototypeOf(Writable.prototype, Stream.prototype);
  Object.setPrototypeOf(Writable, Stream);

  Object.defineProperty(Writable, Symbol.hasInstance, {
    value(object) {
      if (Function.prototype[Symbol.hasInstance].call(this, object)) return true;
      if (this !== Writable) return false;
      return object && object._writableState instanceof WritableState;
    },
  });

  function onwrite(stream, state, len, err) {
    state.writing = false;
    state.length -= len;
    state.pendingcb--;
    if (err) {
      stream.destroy(err);
      return;
    }
    if (!state.destroyed) {
      if (state.buffered.length > 0 && !state.corked && !state.bufferProcessing) {
        clearWriteBuffer(stream, state);
      }
      if (state.length === 0 && state.needDrain && !state.ending && !state.destroyed) {
        if (state.sync) {
          process.nextTick(() => {
            if (state.length === 0 && state.needDrain && !state.ending && !state.destroyed) {
              state.needDrain = false;
              stream.emit('drain');
            }
          });
        } else {
          state.needDrain = false;
          stream.emit('drain');
        }
      }
      if (!state.writing && state.buffered.length === 0 && state.idleCallbacks.length > 0 && !state.destroyed) {
        const cbs = state.idleCallbacks.splice(0);
        for (const cb of cbs) cb();
      }
      maybeFinish(stream, state);
    }
  }

  function doWrite(stream, state, entry) {
    state.writing = true;
    state.sync = true;
    let called = false;
    const cb = (err) => {
      if (called) return;
      called = true;
      if (entry.callback) {
        if (state.sync) process.nextTick(entry.callback, err || null);
        else entry.callback(err || null);
      }
      onwrite(stream, state, entry.len, err);
    };
    try {
      stream._write(entry.chunk, entry.encoding, cb);
    } catch (err) {
      cb(err);
    }
    state.sync = false;
  }

  function clearWriteBuffer(stream, state) {
    if (state.bufferProcessing || state.writing || state.corked || !state.constructed || state.destroyed) return;
    state.bufferProcessing = true;
    while (state.buffered.length > 0 && !state.writing && !state.corked && !state.destroyed) {
      if (typeof stream._writev === 'function' && state.buffered.length > 1) {
        const batch = state.buffered.splice(0);
        let totalLen = 0;
        for (const e of batch) totalLen += e.len;
        state.writing = true;
        state.sync = true;
        let called = false;
        const cb = (err) => {
          if (called) return;
          called = true;
          for (const e of batch) {
            if (e.callback) {
              if (state.sync) process.nextTick(e.callback, err || null);
              else e.callback(err || null);
            }
          }
          state.pendingcb -= batch.length - 1;
          onwrite(stream, state, totalLen, err);
        };
        try {
          stream._writev(batch, cb);
        } catch (err) {
          cb(err);
        }
        state.sync = false;
      } else {
        const entry = state.buffered.shift();
        doWrite(stream, state, entry);
      }
    }
    state.bufferProcessing = false;
  }

  function maybeFinish(stream, state, sync) {
    if (!state.ending || state.finished || state.destroyed || !state.constructed) return;
    if (state.length > 0 || state.writing || state.buffered.length > 0 || state.pendingcb > 0) return;

    const scheduleFinish = (defer) => {
      if (defer) {
        state.pendingcb++;
        process.nextTick(() => {
          state.pendingcb--;
          finishWritable(stream, state);
        });
      } else {
        finishWritable(stream, state);
      }
    };

    if (!state.prefinished) {
      if (typeof stream._final === 'function' && !state.finalCalled) {
        state.finalCalled = true;
        state.pendingcb++;
        let called = false;
        let inSync = Boolean(sync);
        const done = (err) => {
          if (called) return;
          called = true;
          state.pendingcb--;
          if (err) {
            stream.destroy(err);
            return;
          }
          if (!state.destroyed) {
            state.prefinished = true;
            stream.emit('prefinish');
            scheduleFinish(inSync);
          }
        };
        try {
          stream._final(done);
        } catch (err) {
          done(err);
        }
        inSync = false;
        return;
      }
      state.prefinished = true;
      stream.emit('prefinish');
    }
    scheduleFinish(Boolean(sync));
  }

  function finishWritable(stream, state) {
    if (state.finished || state.destroyed) return;
    state.finished = true;
    const cbs = state.finishCallbacks.splice(0);
    for (const cb of cbs) cb(null);
    stream.emit('finish');
    maybeAutoDestroy(stream);
  }

  Writable.prototype._write = function _write(chunk, encoding, cb) {
    cb(codeError(Error, 'ERR_METHOD_NOT_IMPLEMENTED', 'The _write() method is not implemented'));
  };

  Writable.prototype.write = function write(chunk, encoding, cb) {
    const state = this._writableState;
    if (typeof encoding === 'function') {
      cb = encoding;
      encoding = state.defaultEncoding;
    } else if (!encoding) {
      encoding = state.defaultEncoding;
    }

    if (chunk === null) {
      const err = codeError(TypeError, 'ERR_STREAM_NULL_VALUES', 'May not write null values to stream');
      if (cb) process.nextTick(cb, err);
      else this.destroy(err);
      return false;
    }

    if (state.destroyed) {
      const err = codeError(Error, 'ERR_STREAM_DESTROYED', 'Cannot call write after a stream was destroyed');
      if (cb) process.nextTick(cb, err);
      else process.nextTick(() => this.emit('error', err));
      return false;
    }

    if (state.ending || state.ended) {
      const err = codeError(Error, 'ERR_STREAM_WRITE_AFTER_END', 'write after end');
      if (cb) process.nextTick(cb, err);
      else process.nextTick(() => this.emit('error', err));
      return false;
    }

    if (!state.objectMode) {
      if (typeof chunk === 'string') {
        if (state.decodeStrings) {
          chunk = Buffer.from(chunk, encoding);
          encoding = 'buffer';
        }
      } else if (Buffer.isBuffer(chunk)) {
        encoding = 'buffer';
      } else if (ArrayBuffer.isView(chunk)) {
        chunk = Buffer.from(chunk.buffer, chunk.byteOffset, chunk.byteLength);
        encoding = 'buffer';
      } else {
        const err = codeError(TypeError, 'ERR_INVALID_ARG_TYPE',
          'The "chunk" argument must be of type string or an instance of Buffer or Uint8Array');
        if (cb) process.nextTick(cb, err);
        else this.destroy(err);
        return false;
      }
    }

    const len = state.objectMode ? 1 : (typeof chunk === 'string' ? chunk.length : chunk.byteLength);
    state.length += len;
    state.pendingcb++;

    const ret = state.length < state.highWaterMark;
    if (!ret) state.needDrain = true;

    const entry = { chunk, encoding, callback: cb || null, len };
    if (state.writing || state.corked || !state.constructed) {
      state.buffered.push(entry);
    } else {
      doWrite(this, state, entry);
    }

    return ret;
  };

  Writable.prototype.end = function end(chunk, encoding, cb) {
    const state = this._writableState;
    if (typeof chunk === 'function') {
      cb = chunk;
      chunk = undefined;
      encoding = undefined;
    } else if (typeof encoding === 'function') {
      cb = encoding;
      encoding = undefined;
    }

    if (chunk !== undefined && chunk !== null) {
      this.write(chunk, encoding);
    }
    if (state.corked) {
      state.corked = 1;
      this.uncork();
    }

    if (cb) {
      if (state.finished) process.nextTick(cb);
      else if (state.destroyed) process.nextTick(cb, state.errored || codeError(Error, 'ERR_STREAM_DESTROYED', 'Stream was destroyed'));
      else state.finishCallbacks.push(cb);
    }

    if (!state.ending && !state.destroyed) {
      state.ending = true;
      state.ended = true;
      maybeFinish(this, state, true);
    }
    return this;
  };

  Writable.prototype.cork = function cork() {
    this._writableState.corked++;
  };

  Writable.prototype.uncork = function uncork() {
    const state = this._writableState;
    if (state.corked > 0) {
      state.corked--;
      if (state.corked === 0 && !state.writing && state.buffered.length > 0) {
        clearWriteBuffer(this, state);
      }
    }
  };

  Writable.prototype.setDefaultEncoding = function setDefaultEncoding(enc) {
    const [name] = normalizeEncoding(enc);
    this._writableState.defaultEncoding = name;
    return this;
  };

  Writable.prototype.destroy = function destroy(err, cb) {
    return destroyStream(this, err, cb);
  };

  const writableProps = {
    writable: {
      get() {
        const s = this._writableState;
        return Boolean(s && !s.destroyed && !s.errored && !s.ending && !s.ended);
      },
      configurable: true,
    },
    writableEnded: { get() { return this._writableState.ending; }, configurable: true },
    writableFinished: { get() { return this._writableState.finished; }, configurable: true },
    writableHighWaterMark: { get() { return this._writableState.highWaterMark; }, configurable: true },
    writableLength: { get() { return this._writableState.length; }, configurable: true },
    writableObjectMode: { get() { return this._writableState.objectMode; }, configurable: true },
    writableCorked: { get() { return this._writableState.corked; }, configurable: true },
    writableNeedDrain: { get() { return this._writableState.needDrain; }, configurable: true },
    writableAborted: {
      get() {
        const s = this._writableState;
        return Boolean((s.destroyed || s.errored) && !s.finished);
      },
      configurable: true,
    },
    destroyed: {
      get() { return this._writableState.destroyed; },
      set(v) { this._writableState.destroyed = Boolean(v); },
      configurable: true,
    },
    closed: { get() { return this._writableState.closed; }, configurable: true },
    errored: { get() { return this._writableState.errored; }, configurable: true },
  };
  Object.defineProperties(Writable.prototype, writableProps);

  // --- Duplex ---

  function Duplex(options) {
    if (!(this instanceof Duplex)) return new Duplex(options);
    Readable.call(this, options);
    Writable.call(this, options);
    this.allowHalfOpen = true;
    if (options) {
      if (options.readable === false) this._readableState.ended = this._readableState.endEmitted = true;
      if (options.writable === false) this._writableState.ending = this._writableState.ended = this._writableState.finished = true;
      if (options.allowHalfOpen === false) {
        this.allowHalfOpen = false;
        this.once('end', () => {
          if (!this._writableState.ending && !this._writableState.destroyed) {
            process.nextTick(() => {
              if (!this._writableState.ending && !this._writableState.destroyed) this.end();
            });
          }
        });
      }
      if (options.signal) addAbortSignal(options.signal, this);
    }
    runConstruct(this);
  }
  Object.setPrototypeOf(Duplex.prototype, Readable.prototype);
  Object.setPrototypeOf(Duplex, Readable);

  for (const key of Object.getOwnPropertyNames(Writable.prototype)) {
    if (key === 'constructor' || key === 'destroyed' || key === 'closed' || key === 'errored') continue;
    if (!Object.hasOwn(Duplex.prototype, key)) {
      Object.defineProperty(Duplex.prototype, key, Object.getOwnPropertyDescriptor(Writable.prototype, key));
    }
  }

  // --- Transform ---

  function Transform(options) {
    if (!(this instanceof Transform)) return new Transform(options);
    Duplex.call(this, options);
    this._transformCallback = null;
    if (options) {
      if (typeof options.transform === 'function') this._transform = options.transform;
      if (typeof options.flush === 'function') this._flush = options.flush;
    }
    if (this._final !== Transform.prototype._final) {
      const userFinal = this._final;
      this._final = function transformFinal(cb) {
        userFinal.call(this, (err) => {
          if (err) {
            cb(err);
            return;
          }
          Transform.prototype._final.call(this, cb);
        });
      };
    }
  }
  Object.setPrototypeOf(Transform.prototype, Duplex.prototype);
  Object.setPrototypeOf(Transform, Duplex);

  Transform.prototype._transform = function _transform(chunk, encoding, cb) {
    cb(codeError(Error, 'ERR_METHOD_NOT_IMPLEMENTED', 'The _transform() method is not implemented'));
  };

  Transform.prototype._write = function _write(chunk, encoding, callback) {
    const rState = this._readableState;
    const wState = this._writableState;
    const length = rState.length;
    this._transform(chunk, encoding, (err, val) => {
      if (err) {
        callback(err);
        return;
      }
      if (val != null) {
        this.push(val);
      }
      if (
        wState.ended ||
        rState.ended ||
        length === rState.length ||
        rState.length < rState.highWaterMark
      ) {
        callback();
      } else {
        this._transformCallback = callback;
      }
    });
  };

  Transform.prototype._read = function _read() {
    if (this._transformCallback) {
      const cb = this._transformCallback;
      this._transformCallback = null;
      cb();
    }
  };

  Transform.prototype._final = function _final(cb) {
    if (typeof this._flush === 'function') {
      this._flush((err, data) => {
        if (err) {
          cb(err);
          return;
        }
        if (data != null) this.push(data);
        this.push(null);
        cb();
      });
    } else {
      this.push(null);
      cb();
    }
  };

  // --- PassThrough ---

  function PassThrough(options) {
    if (!(this instanceof PassThrough)) return new PassThrough(options);
    Transform.call(this, options);
  }
  Object.setPrototypeOf(PassThrough.prototype, Transform.prototype);
  Object.setPrototypeOf(PassThrough, Transform);

  PassThrough.prototype._transform = function _transform(chunk, encoding, cb) {
    cb(null, chunk);
  };

  // --- finished ---

  function eos(stream, opts, callback) {
    if (arguments.length === 2) {
      callback = opts;
      opts = {};
    } else if (opts == null) {
      opts = {};
    }
    if (typeof callback !== 'function') {
      throw codeError(TypeError, 'ERR_INVALID_ARG_TYPE', 'The "callback" argument must be of type function');
    }
    const bound = AsyncResource.bind(callback, 'STREAM_END_OF_STREAM');
    let done = false;
    let cleanup = () => {};
    const finish = (err) => {
      if (done) return;
      done = true;
      cleanup();
      bound(err || null);
    };

    const rState = stream._readableState;
    const wState = stream._writableState;
    const checkReadable = opts.readable ?? Boolean(rState);
    const checkWritable = opts.writable ?? Boolean(wState);

    let readableEnded = !checkReadable || Boolean(rState && rState.endEmitted);
    let writableFinished = !checkWritable || Boolean(wState && wState.finished);

    if (opts.signal) {
      validateAbortSignal(opts.signal, 'options.signal');
      if (opts.signal.aborted) {
        process.nextTick(finish, makeAbortError(opts.signal.reason));
        return () => {};
      }
    }

    const errored = (rState && rState.errored) || (wState && wState.errored);
    if (errored) {
      process.nextTick(finish, errored);
      return () => {};
    }
    const isClosed = (rState ? (rState.closeEmitted || (rState.closed && !rState.emitClose)) : true) &&
                     (wState ? (wState.closeEmitted || (wState.closed && !wState.emitClose)) : true);
    if (stream.destroyed && isClosed) {
      if (readableEnded && writableFinished) process.nextTick(finish, null);
      else process.nextTick(finish, codeError(Error, 'ERR_STREAM_PREMATURE_CLOSE', 'Premature close'));
      return () => {};
    }
    if (readableEnded && writableFinished && (!rState || rState.closed || !rState.emitClose) && (!wState || wState.closed || !wState.emitClose)) {
      process.nextTick(finish, null);
      return () => {};
    }

    const abortDisp = opts.signal
      ? addAbortListener(opts.signal, () => finish(makeAbortError(opts.signal.reason)))
      : null;

    const onend = () => {
      readableEnded = true;
      if (writableFinished) finish(null);
    };
    const onfinish = () => {
      writableFinished = true;
      if (readableEnded) finish(null);
    };
    const onerror = (err) => {
      if (opts.error !== false) finish(err);
    };
    const onclose = () => {
      if (readableEnded && writableFinished) finish(null);
      else finish(codeError(Error, 'ERR_STREAM_PREMATURE_CLOSE', 'Premature close'));
    };

    const willEmitClose = (rState ? rState.emitClose : true) && (wState ? wState.emitClose : true);
    cleanup = () => {
      if (abortDisp) abortDisp[Symbol.dispose]();
      stream.removeListener('end', onend);
      stream.removeListener('finish', onfinish);
      stream.removeListener('error', onerror);
      stream.removeListener('close', onclose);
      if (stream._eosCloseCallbacks) {
        const idx = stream._eosCloseCallbacks.indexOf(onclose);
        if (idx !== -1) stream._eosCloseCallbacks.splice(idx, 1);
      }
    };

    if (checkReadable) stream.on('end', onend);
    if (checkWritable) stream.on('finish', onfinish);
    if (opts.error !== false) stream.on('error', onerror);
    stream.on('close', onclose);
    if (!willEmitClose) {
      if (!stream._eosCloseCallbacks) stream._eosCloseCallbacks = [];
      stream._eosCloseCallbacks.push(onclose);
    }

    return cleanup;
  }

  function finishedPromise(stream, opts) {
    return new Promise((resolve, reject) => {
      eos(stream, opts || {}, (err) => (err ? reject(err) : resolve()));
    });
  }

  Object.defineProperty(eos, customPromisify, { value: finishedPromise, configurable: true });

  // --- pipeline ---

  function normalizePipelineStream(item, isFirst) {
    if (item && (typeof item.pipe === 'function' || typeof item.write === 'function')) {
      return item;
    }
    if (isFirst && item != null && (typeof item[Symbol.asyncIterator] === 'function' || typeof item[Symbol.iterator] === 'function')) {
      return Readable.from(item);
    }
    return item;
  }

  function pipeline(...args) {
    const callback = args.pop();
    if (typeof callback !== 'function') {
      throw codeError(TypeError, 'ERR_INVALID_ARG_TYPE', 'The "callback" argument must be of type function');
    }
    const isPipelineOptions = (v) => Boolean(
      v && typeof v === 'object' && !Array.isArray(v) &&
      typeof v.pipe !== 'function' && typeof v.write !== 'function' &&
      !v[Symbol.iterator] && !v[Symbol.asyncIterator]
    );
    let options = {};
    let streams;
    if (Array.isArray(args[0]) && (args.length === 1 || (args.length === 2 && isPipelineOptions(args[1])))) {
      streams = args[0].slice();
      if (args.length === 2) options = args[1];
    } else {
      streams = args;
      if (streams.length > 0 && isPipelineOptions(streams[streams.length - 1])) {
        options = streams.pop();
      }
    }
    streams = streams.map((s, i) => normalizePipelineStream(s, i === 0));

    let error = null;
    let finishedCount = 0;
    let settled = false;
    let abortDisp = null;

    const destroyAll = (err) => {
      for (const s of streams) {
        if (s && typeof s.destroy === 'function' && !s.destroyed) {
          s.destroy(err);
        }
      }
    };

    const cleanups = [];
    const done = (err) => {
      if (settled) return;
      settled = true;
      if (abortDisp) abortDisp[Symbol.dispose]();
      if (!err) {
        for (const c of cleanups) c();
        cleanups.length = 0;
      }
      callback(err || null);
    };

    if (options.signal) {
      validateAbortSignal(options.signal, 'options.signal');
      if (options.signal.aborted) {
        const err = makeAbortError(options.signal.reason);
        const noop = () => {};
        for (const s of streams) {
          if (s && typeof s.on === 'function' && s.listenerCount('error') === 0) {
            s.on('error', noop);
          }
        }
        destroyAll(err);
        process.nextTick(done, err);
        return streams[streams.length - 1];
      }
      abortDisp = addAbortListener(options.signal, () => {
        const err = makeAbortError(options.signal.reason);
        error = error || err;
        destroyAll(err);
        done(error);
      });
    }

    for (let i = 0; i < streams.length - 1; i++) {
      streams[i].pipe(streams[i + 1], options.end === false && i === streams.length - 2 ? { end: false } : undefined);
    }

    const total = streams.length;
    const expectedFinished = options.end === false ? total - 1 : total;
    streams.forEach((s, idx) => {
      const isLastUnended = options.end === false && idx === total - 1;
      cleanups.push(eos(s, {
        readable: idx < total - 1,
        writable: idx > 0,
      }, (err) => {
        if (err) {
          error = error || err;
          destroyAll(error);
          done(error);
          return;
        }
        if (!isLastUnended) {
          finishedCount++;
          if (finishedCount === expectedFinished) {
            if (options.end === false) {
              const dest = streams[total - 1];
              const w = dest && dest._writableState;
              if (w && (w.writing || w.buffered.length > 0) && !w.destroyed) {
                w.idleCallbacks.push(() => done(error));
                return;
              }
            }
            done(error);
          }
        }
      }));
    });

    return streams[streams.length - 1];
  }

  function pipelinePromise(...args) {
    return new Promise((resolve, reject) => {
      pipeline(...args, (err, val) => (err ? reject(err) : resolve(val)));
    });
  }

  Object.defineProperty(pipeline, customPromisify, { value: pipelinePromise, configurable: true });

  // --- compose ---

  function compose(...streams) {
    if (streams.length === 0) {
      throw codeError(TypeError, 'ERR_MISSING_ARGS', 'The "streams" argument must be specified');
    }
    if (streams.length === 1) return streams[0];
    const head = normalizePipelineStream(streams[0], true);
    const tail = streams[streams.length - 1];
    const duplex = new Duplex({
      readableObjectMode: Boolean(tail._readableState?.objectMode),
      writableObjectMode: Boolean(head._writableState?.objectMode),
      write(chunk, enc, cb) { head.write(chunk, enc, cb); },
      final(cb) { head.end(cb); },
      read() { tail.resume(); },
      destroy(err, cb) {
        for (const s of streams) if (typeof s.destroy === 'function') s.destroy(err);
        cb(err);
      },
    });
    tail.on('data', (chunk) => { if (!duplex.push(chunk)) tail.pause(); });
    tail.on('end', () => duplex.push(null));
    pipeline(...streams, (err) => { if (err) duplex.destroy(err); });
    return duplex;
  }

  // --- Helpers & exports ---

  const promises = { finished: finishedPromise, pipeline: pipelinePromise };

  Object.assign(Stream, {
    Stream,
    Readable,
    Writable,
    Duplex,
    Transform,
    PassThrough,
    ReadableState,
    WritableState,
    finished: eos,
    pipeline,
    compose,
    addAbortSignal,
    promises,
    getDefaultHighWaterMark,
    setDefaultHighWaterMark,
    isErrored(stream) { return Boolean(stream && (stream.errored || stream._readableState?.errored || stream._writableState?.errored)); },
    isReadable(stream) { return Boolean(stream && stream._readableState && !stream._readableState.destroyed && !stream._readableState.endEmitted); },
    isWritable(stream) { return Boolean(stream && stream._writableState && !stream._writableState.destroyed && !stream._writableState.ending); },
    isDestroyed(stream) { return Boolean(stream && stream.destroyed); },
    isDisturbed(stream) { return Boolean(stream && (stream._readableState?.dataEmitted || stream._readableState?.endEmitted)); },
  });

  builtins.stream = Stream;
  builtins['stream/promises'] = promises;
})
