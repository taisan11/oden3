(function () {
  'use strict';

  const readableSlots = new WeakMap();
  const writableSlots = new WeakMap();
  const readerSlots = new WeakMap();
  const writerSlots = new WeakMap();
  const controllerSlots = new WeakMap();
  const requestSlots = new WeakMap();
  const transformSlots = new WeakMap();
  const secret = {};
  const resolved = Promise.resolve();
  const noop = () => {};
  const single = () => 1;
  const then = Function.call.bind(Promise.prototype.then);
  const transfer = Function.call.bind(ArrayBuffer.prototype.transfer);
  const copy = Function.call.bind(Uint8Array.prototype.set);
  const typedArray = Object.getPrototypeOf(Uint8Array.prototype);
  const typedArrayName = Object.getOwnPropertyDescriptor(typedArray, Symbol.toStringTag).get;
  const views = { Int8Array, Uint8Array, Uint8ClampedArray, Int16Array, Uint16Array, Int32Array, Uint32Array,
    Float16Array, Float32Array, Float64Array, BigInt64Array, BigUint64Array };

  function slots(map, object, kind) {
    const state = map.get(object);
    if (!state || (kind !== undefined && state.kind !== kind)) throw new TypeError('Invalid stream receiver');
    return state;
  }

  function dictionary(value, name) {
    if (value == null) return {};
    if (typeof value !== 'object' && typeof value !== 'function') throw new TypeError(name + ' must be an object');
    return value;
  }

  function callback(object, key) {
    const fn = object[key];
    if (fn !== undefined && typeof fn !== 'function') throw new TypeError(key + ' must be a function');
    return fn?.bind(object);
  }

  function invoke(fn, ...args) {
    if (!fn) return resolved;
    try { return Promise.resolve(fn(...args)); }
    catch (error) { return Promise.reject(error); }
  }

  function startStream(start, controller, onReady, onError) {
    const result = start?.(controller);
    then(new Promise((resolve) => resolve(result)), onReady, onError);
  }

  function observe(promise) { then(promise, undefined, noop); }

  function status() {
    const result = Promise.withResolvers();
    observe(result.promise);
    return result;
  }

  function rejectStatus(state, name, error) {
    if (state[name].settled) state[name] = status();
    state[name].settled = true;
    state[name].reject(error);
  }

  function resolveStatus(state, name) {
    state[name].settled = true;
    state[name].resolve();
  }

  function highWaterMark(value, fallback) {
    if (value === undefined) return fallback;
    const number = +value;
    if (!(number >= 0)) throw new RangeError('Invalid highWaterMark');
    return number;
  }

  function strategy(input, fallback, bytes = false) {
    const size = input.size;
    if (size !== undefined && typeof size !== 'function') throw new TypeError('size must be a function');
    const mark = input.highWaterMark;
    if (bytes && size) throw new RangeError('Byte streams cannot use a size algorithm');
    return { size: size ? (chunk) => {
      const length = +size(chunk);
      if (!(length >= 0 && length < Infinity)) throw new RangeError('Invalid chunk size');
      return length;
    } : single, mark: highWaterMark(mark, fallback) };
  }

  class Queue {
    items = [];
    head = 0;
    total = 0;
    get length() { return this.items.length - this.head; }
    get first() { return this.items[this.head]; }
    push(value, size) {
      this.items.push({ value, size });
      this.total += size;
    }
    shift() {
      const item = this.first;
      this.items[this.head++] = undefined;
      this.total = Math.max(0, this.total - item.size);
      if (this.head === this.items.length) { this.items = []; this.head = 0; }
      else if (this.head >= 64 && this.head * 2 >= this.items.length) {
        this.items = this.items.slice(this.head);
        this.head = 0;
      }
      return item.value;
    }
    clear() {
      this.items = [];
      this.head = this.total = 0;
    }
  }

  function readableDesired(s) {
    return s.state === 'errored' ? null : s.state === 'closed' ? 0 : s.mark - s.queue.total;
  }

  function pull(s) {
    if (!s.started || s.state !== 'readable' || s.closing ||
        (!s.pending.length && !(readableDesired(s) > 0))) return;
    if (s.pulling) { s.pullAgain = true; return; }
    s.pulling = true;
    then(invoke(s.pull, s.controller), () => {
      s.pulling = false;
      if (s.pullAgain) { s.pullAgain = false; pull(s); }
    }, (error) => errorReadable(s, error));
  }

  function invalidateRequest(s) {
    if (s.request) {
      const request = requestSlots.get(s.request);
      request.stream = request.view = null;
      s.request = null;
    }
  }

  function releaseSource(s) {
    s.pull = s.cancel = undefined;
  }

  function closeReadable(s) {
    s.state = 'closed';
    releaseSource(s);
    if (s.reader) resolveStatus(readerSlots.get(s.reader), 'closed');
    if (s.kind === 'default') {
      for (const request of s.pending.splice(0)) resolveRead(request, undefined, true);
    }
  }

  function errorReadable(s, error) {
    if (s.state !== 'readable') return;
    s.state = 'errored';
    s.error = error;
    s.queue.clear();
    releaseSource(s);
    invalidateRequest(s);
    if (s.reader) rejectStatus(readerSlots.get(s.reader), 'closed', error);
    for (const request of s.pending.splice(0)) request.reject(error);
  }

  function cancelReadable(s, reason) {
    s.disturbed = true;
    if (s.state === 'closed') return Promise.resolve();
    if (s.state === 'errored') return Promise.reject(s.error);
    const { cancel } = s;
    s.queue.clear();
    invalidateRequest(s);
    closeReadable(s);
    for (const request of s.pending.splice(0)) resolveRead(request, undefined, true);
    return then(invoke(cancel, reason), noop);
  }

  function result(value, done, internal) {
    return internal ? { __proto__: null, value, done } : { value, done };
  }

  function resolveRead(request, value, done) {
    request.resolve(result(value, done, request.internal));
  }

  function requestView(record) {
    const { View, buffer, offset, element, filled } = record;
    return new View(buffer, offset, filled / element);
  }

  function finishBytes(s, throwing = false) {
    if (!s.closing || s.queue.length || s.state !== 'readable') return;
    const record = s.pending[0]?.record;
    if (record && record.filled % record.element) {
      const error = new TypeError('Incomplete element at end of byte stream');
      errorReadable(s, error);
      if (throwing) throw error;
      return;
    }
    closeReadable(s);
    if (!s.reader || readerSlots.get(s.reader).kind === 'default') {
      s.pending = s.pending.filter((request) => {
        resolveRead(request, undefined, true);
        return !!request.record;
      });
    }
  }

  function consumeBytes(s, record) {
    const n = Math.min(record.length - record.filled, s.queue.total);
    const aligned = record.filled + n - (record.filled + n) % record.element;
    let remaining = aligned >= record.minimum ? aligned - record.filled : n;
    while (remaining > 0) {
      const entry = s.queue.first;
      const chunk = entry.value;
      const count = Math.min(remaining, chunk.byteLength);
      copy(new Uint8Array(record.buffer, record.offset + record.filled, count), chunk.subarray(0, count));
      record.filled += count;
      remaining -= count;
      if (count === chunk.byteLength) s.queue.shift();
      else {
        entry.value = chunk.subarray(count);
        entry.size -= count;
        s.queue.total -= count;
      }
    }
    return record.filled >= record.minimum;
  }

  function drainBytes(s, rejectShortRead = false) {
    const ready = [];
    while (s.pending.length && s.queue.length) {
      const request = s.pending[0];
      if (request.record && !request.record.auto && !consumeBytes(s, request.record)) {
        if (rejectShortRead) errorReadable(s, new TypeError('Insufficient bytes for a BYOB read'));
        break;
      }
      s.pending.shift();
      ready.push([request, request.record && !request.record.auto ? requestView(request.record) : s.queue.shift()]);
    }
    for (const [request, value] of ready) resolveRead(request, value, false);
    finishBytes(s);
  }

  function checkEnqueue(s) {
    if (s.state !== 'readable' || s.closing) throw new TypeError('Stream cannot accept more chunks');
  }

  function read(s, record, internal = false) {
    s.disturbed = true;
    if (s.state === 'errored') return Promise.reject(s.error);
    if (s.state === 'closed') return Promise.resolve(result(record ? requestView(record) : undefined, true, internal));
    if (s.queue.length && !record) {
      const value = s.queue.shift();
      if (s.kind === 'bytes') finishBytes(s);
      else if (s.closing && !s.queue.length) closeReadable(s);
      pull(s);
      return Promise.resolve(result(value, false, internal));
    }
    const request = Promise.withResolvers();
    if (!record && s.auto) {
      try {
        record = { buffer: new ArrayBuffer(s.auto), capacity: s.auto, offset: 0, length: s.auto, element: 1,
          View: Uint8Array, minimum: 1, filled: 0, auto: true };
      } catch (error) { return Promise.reject(error); }
    }
    request.record = record;
    request.internal = internal;
    const rejectShortRead = s.closing && !s.pending.length;
    s.pending.push(request);
    if (record && s.queue.length) drainBytes(s, rejectShortRead);
    pull(s);
    return request.promise;
  }

  function attachReader(reader, stream, kind) {
    const s = slots(readableSlots, stream);
    if (s.reader || (kind === 'byob' && s.kind !== 'bytes')) throw new TypeError('Stream cannot be locked by this reader');
    const state = { stream: s, kind, closed: status() };
    readerSlots.set(reader, state);
    s.reader = reader;
    if (s.state === 'closed') resolveStatus(state, 'closed');
    if (s.state === 'errored') rejectStatus(state, 'closed', s.error);
  }

  function releaseReader(state) {
    const s = state.stream;
    if (!s) return;
    const error = new TypeError('Reader has been released');
    rejectStatus(state, 'closed', error);
    state.stream = s.reader = null;
    const record = s.pending[0]?.record;
    if (record) {
      record.orphan = true;
      const request = s.pending.shift();
      request.reject(error);
      s.pending.unshift({ record, resolve: noop, reject: noop });
      for (const pending of s.pending.splice(1)) pending.reject(error);
    } else {
      for (const pending of s.pending.splice(0)) pending.reject(error);
    }
  }

  function readerStream(object, kind) {
    const s = slots(readerSlots, object, kind).stream;
    if (!s) throw new TypeError('Reader has been released');
    return s;
  }

  class ReadableStreamDefaultReader {
    constructor(stream) { attachReader(this, stream, 'default'); }
    get closed() {
      try { return slots(readerSlots, this, 'default').closed.promise; }
      catch (error) { return Promise.reject(error); }
    }
    read() {
      try { return read(readerStream(this, 'default')); }
      catch (error) { return Promise.reject(error); }
    }
    cancel(reason = undefined) {
      try { return cancelReadable(readerStream(this, 'default'), reason); }
      catch (error) { return Promise.reject(error); }
    }
    releaseLock() { releaseReader(slots(readerSlots, this, 'default')); }
  }

  class ReadableStreamBYOBReader {
    constructor(stream) { attachReader(this, stream, 'byob'); }
    get closed() {
      try { return slots(readerSlots, this, 'byob').closed.promise; }
      catch (error) { return Promise.reject(error); }
    }
    read(view, options = {}) {
      try { return readBYOB(this, view, options); }
      catch (error) { return Promise.reject(error); }
    }
    cancel(reason = undefined) {
      try { return cancelReadable(readerStream(this, 'byob'), reason); }
      catch (error) { return Promise.reject(error); }
    }
    releaseLock() { releaseReader(slots(readerSlots, this, 'byob')); }
  }

  function readBYOB(reader, view, options, internal) {
    if (!ArrayBuffer.isView(view) || !view.byteLength || !view.buffer.byteLength) throw new TypeError('Expected a non-empty view');
    const View = views[typedArrayName.call(view)] ?? DataView;
    const element = View.BYTES_PER_ELEMENT ?? 1;
    const length = view.byteLength;
    const offset = view.byteOffset;
    const value = options === undefined ? undefined : dictionary(options, 'options').min;
    const min = value === undefined ? 1 : Math.trunc(+value);
    if (!(min > 0 && min < 2 ** 64)) throw new TypeError('Invalid min');
    if (min > length / element) throw new RangeError('Invalid min');
    const s = readerStream(reader, 'byob');
    if (s.state === 'errored') { s.disturbed = true; return Promise.reject(s.error); }
    return read(s, { View, element, length, offset, capacity: view.buffer.byteLength, minimum: min * element, filled: 0,
      buffer: transfer(view.buffer) }, internal);
  }

  class ReadableStreamDefaultController {
    constructor() { if (arguments[0] !== secret) throw new TypeError('Illegal constructor'); }
    get desiredSize() { return readableDesired(slots(controllerSlots, this, 'default')); }
    enqueue(chunk = undefined) {
      const s = slots(controllerSlots, this, 'default');
      checkEnqueue(s);
      if (s.pending.length) resolveRead(s.pending.shift(), chunk, false);
      else {
        try { s.queue.push(chunk, s.size(chunk)); }
        catch (error) { errorReadable(s, error); throw error; }
      }
      pull(s);
    }
    close() {
      const s = slots(controllerSlots, this, 'default');
      checkEnqueue(s);
      s.closing = true;
      if (!s.queue.length) closeReadable(s);
    }
    error(error = undefined) { errorReadable(slots(controllerSlots, this, 'default'), error); }
  }

  class ReadableByteStreamController {
    constructor() { if (arguments[0] !== secret) throw new TypeError('Illegal constructor'); }
    get desiredSize() { return readableDesired(slots(controllerSlots, this, 'bytes')); }
    get byobRequest() {
      const s = slots(controllerSlots, this, 'bytes');
      const record = s.pending[0]?.record;
      if (!record) return null;
      if (!s.request) {
        s.request = new ReadableStreamBYOBRequest(secret);
        requestSlots.set(s.request, {
          stream: s, view: new Uint8Array(record.buffer, record.offset + record.filled, record.length - record.filled),
        });
      }
      return s.request;
    }
    enqueue(chunk) {
      const s = slots(controllerSlots, this, 'bytes');
      if (!ArrayBuffer.isView(chunk) || !chunk.byteLength || !chunk.buffer.byteLength) {
        throw new TypeError('Expected a non-empty view');
      }
      checkEnqueue(s);
      const { byteOffset, byteLength } = chunk;
      const record = s.pending[0]?.record;
      const value = new Uint8Array(transfer(chunk.buffer), byteOffset, byteLength);
      if (record) {
        record.buffer = transfer(record.buffer);
        invalidateRequest(s);
        if (record.orphan) {
          s.pending.shift();
          if (record.filled) s.queue.push(new Uint8Array(record.buffer, record.offset, record.filled).slice(), record.filled);
        }
      }
      s.queue.push(value, byteLength);
      drainBytes(s);
      pull(s);
    }
    close() {
      const s = slots(controllerSlots, this, 'bytes');
      checkEnqueue(s);
      s.closing = true;
      finishBytes(s, true);
    }
    error(error = undefined) { errorReadable(slots(controllerSlots, this, 'bytes'), error); }
  }

  function respond(s, buffer, written) {
    const record = s.pending[0].record;
    record.buffer = transfer(buffer);
    invalidateRequest(s);
    if (s.state === 'closed') {
      for (const request of s.pending.splice(0)) {
        resolveRead(request, request.record && !request.record.auto ? requestView(request.record) : undefined, true);
      }
      return;
    }
    record.filled += written;
    if (record.orphan || record.filled >= record.minimum) {
      const request = s.pending.shift();
      const tail = record.orphan ? record.filled : record.filled % record.element;
      record.filled -= tail;
      if (tail) {
        const bytes = new Uint8Array(record.buffer, record.offset + record.filled, tail);
        const chunk = record.orphan ? bytes : bytes.slice();
        s.queue.push(chunk, tail);
      }
      if (!record.orphan) resolveRead(request, requestView(record), false);
      drainBytes(s);
    }
    pull(s);
  }

  function responseRecord(s, length) {
    if (!s) throw new TypeError('BYOB request is no longer active');
    if ((s.state === 'closed') !== (length === 0)) throw new TypeError('Invalid BYOB response length');
    const record = s.pending[0].record;
    if (record.filled + length > record.length) throw new RangeError('BYOB response exceeds the view');
    return record;
  }

  class ReadableStreamBYOBRequest {
    constructor() { if (arguments[0] !== secret) throw new TypeError('Illegal constructor'); }
    get view() { return slots(requestSlots, this).view; }
    respond(bytesWritten) {
      if (arguments.length === 0) throw new TypeError('bytesWritten is required');
      const s = slots(requestSlots, this).stream;
      const number = +bytesWritten;
      if (!Number.isFinite(number) || number <= -1 || number >= 2 ** 64) throw new TypeError('Invalid bytesWritten');
      const length = Math.trunc(number);
      respond(s, responseRecord(s, length).buffer, length);
    }
    respondWithNewView(view) {
      const s = slots(requestSlots, this).stream;
      if (!ArrayBuffer.isView(view) || view.buffer.detached) throw new TypeError('Invalid BYOB view');
      const record = responseRecord(s, view.byteLength);
      if (view.byteOffset !== record.offset + record.filled || view.buffer.byteLength !== record.capacity) {
        throw new RangeError('Invalid BYOB view range');
      }
      respond(s, view.buffer, view.byteLength);
    }
  }

  class ReadableStream {
    constructor(underlyingSource = {}, queuingStrategy = {}) {
      if (underlyingSource === null) throw new TypeError('Invalid underlying source');
      const source = dictionary(underlyingSource, 'underlyingSource');
      const input = dictionary(queuingStrategy, 'strategy');
      const size = input.size;
      const mark = input.highWaterMark;
      const auto = source.autoAllocateChunkSize;
      const cancel = callback(source, 'cancel');
      const pullSource = callback(source, 'pull');
      const start = callback(source, 'start');
      const type = source.type;
      const bytes = type !== undefined;
      if (bytes && `${type}` !== 'bytes') throw new TypeError('Invalid readable stream type');
      const config = strategy({ size, highWaterMark: mark }, bytes ? 0 : 1, bytes);
      let autoSize;
      if (bytes && auto !== undefined) {
        autoSize = Math.trunc(+auto);
        if (!(autoSize >= 0 && autoSize < 2 ** 64)) throw new TypeError('Invalid autoAllocateChunkSize');
        if (!autoSize) throw new TypeError('autoAllocateChunkSize must be positive');
      }
      const controller = bytes ? new ReadableByteStreamController(secret) : new ReadableStreamDefaultController(secret);
      const s = { ...config, kind: bytes ? 'bytes' : 'default', state: 'readable', controller,
        auto: autoSize, queue: new Queue(), pending: [], pull: pullSource, cancel, reader: null, request: null };
      readableSlots.set(this, s);
      controllerSlots.set(controller, s);
      startStream(start, controller, () => { s.started = true; pull(s); }, (error) => errorReadable(s, error));
    }
    get locked() { return !!slots(readableSlots, this).reader; }
    cancel(reason = undefined) {
      try {
        const s = slots(readableSlots, this);
        if (s.reader) throw new TypeError('Stream is locked');
        return cancelReadable(s, reason);
      } catch (error) { return Promise.reject(error); }
    }
    getReader(options = {}) {
      slots(readableSlots, this);
      const mode = dictionary(options, 'options').mode;
      if (mode === undefined) return new ReadableStreamDefaultReader(this);
      if (`${mode}` === 'byob') return new ReadableStreamBYOBReader(this);
      throw new TypeError('Invalid reader mode');
    }
    pipeTo(destination, options = {}) {
      try { return pipe(this, destination, pipeOptions(options)); }
      catch (error) { return Promise.reject(error); }
    }
    pipeThrough(transform, options = {}) {
      const pair = dictionary(transform, 'transform');
      const readable = pair.readable;
      slots(readableSlots, readable);
      const writable = pair.writable;
      slots(writableSlots, writable);
      observe(pipe(this, writable, pipeOptions(options)));
      return readable;
    }
    tee() { return tee(this); }
    values(options = {}) {
      const preventCancel = !!dictionary(options, 'options').preventCancel;
      return iterate(this, preventCancel);
    }
    static from(iterable) { return from(iterable); }
  }

  const iteratorSlots = new WeakMap();
  const asyncIterator = Object.getPrototypeOf(Object.getPrototypeOf(Object.getPrototypeOf((async function* () {})())));
  const iteratorPrototype = {
    __proto__: asyncIterator,
    async next() {
      const i = slots(iteratorSlots, this);
      return serialize(i, async () => {
        const reader = readerSlots.get(i.reader);
        if (!reader.stream) return { value: undefined, done: true };
        try {
          const { value, done } = await read(reader.stream, undefined, true);
          if (done) releaseReader(reader);
          return { value, done };
        } catch (error) {
          releaseReader(reader);
          throw error;
        }
      });
    },
    async return(value) {
      const i = slots(iteratorSlots, this);
      return serialize(i, async () => {
        const reader = readerSlots.get(i.reader);
        if (reader.stream) {
          const cancel = !i.preventCancel && cancelReadable(reader.stream, value);
          releaseReader(reader);
          if (cancel) await cancel;
        }
        return { value, done: true };
      });
    },
  };
  function serialize(iterator, fn) {
    const task = iterator.pending ? then(iterator.pending, fn, fn) : fn();
    iterator.pending = task;
    const clear = () => { if (task === iterator.pending) iterator.pending = null; };
    then(task, clear, clear);
    return task;
  }

  function iterate(stream, preventCancel) {
    const iterator = Object.create(iteratorPrototype);
    iteratorSlots.set(iterator, { reader: new ReadableStreamDefaultReader(stream), preventCancel });
    return iterator;
  }

  function from(iterable) {
    if (iterable === null || (typeof iterable !== 'object' && typeof iterable !== 'function')) throw new TypeError('Value is not iterable');
    const async = iterable?.[Symbol.asyncIterator];
    const sync = async == null;
    const method = sync ? iterable?.[Symbol.iterator] : async;
    if (typeof method !== 'function') throw new TypeError('Value is not iterable');
    const iterator = method.call(iterable);
    if (!iterator || (typeof iterator !== 'object' && typeof iterator !== 'function')) throw new TypeError('Invalid iterator');
    const next = iterator.next;
    return new ReadableStream({
      async pull(controller) {
        const result = sync ? next.call(iterator) : await next.call(iterator);
        if (!result || (typeof result !== 'object' && typeof result !== 'function')) throw new TypeError('Invalid iterator result');
        const done = !!result.done;
        const value = sync ? await result.value : result.value;
        if (done) controller.close();
        else controller.enqueue(value);
      },
      async cancel(reason) {
        const close = iterator.return;
        if (close == null) return;
        const result = await close.call(iterator, reason);
        if (!result || (typeof result !== 'object' && typeof result !== 'function')) throw new TypeError('Invalid iterator result');
        if (sync) await result.value;
      },
    }, { highWaterMark: 0 });
  }

  function tee(stream) {
    const s = slots(readableSlots, stream);
    const bytes = s.kind === 'bytes';
    let reader = new ReadableStreamDefaultReader(stream);
    const controllers = [];
    const canceled = [];
    const reasons = [];
    const cancellation = Promise.withResolvers();
    let reading = false;
    let readAgain = -1;
    let finished = false;
    let deferredError;

    function fail(error) {
      if (finished) return;
      finished = true;
      for (const controller of controllers) controller.error(error);
      cancellation.resolve();
    }
    function watch() {
      const current = reader;
      then(readerSlots.get(current).closed.promise, undefined, (error) => {
        if (current !== reader) return;
        if (reading) deferredError = { error };
        else fail(error);
      });
    }
    watch();

    async function readBranch(index) {
      if (finished) return;
      if (reading) { readAgain = index; return; }
      reading = true;
      const request = bytes ? controllers[index].byobRequest : null;
      const kind = request ? ReadableStreamBYOBReader : ReadableStreamDefaultReader;
      if (!(reader instanceof kind)) {
        releaseReader(readerSlots.get(reader));
        reader = new kind(stream);
        watch();
      }
      try {
        const result = await (request ? readBYOB(reader, request.view, undefined, true) : read(s, undefined, true));
        if (finished) return;
        readAgain = -1;
        const other = 1 - index;
        const value = result.value;
        if (result.done) {
          for (const controller of controllers) {
            const branch = controllerSlots.get(controller);
            if (branch.state !== 'readable') continue;
            if (bytes) {
              branch.closing = true;
              finishBytes(branch);
            } else controller.close();
          }
          if (bytes) {
            if (request && requestSlots.get(request).stream) request.respondWithNewView(value);
            for (const controller of controllers) {
              if (controllerSlots.get(controller).state === 'closed') controller.byobRequest?.respond(0);
            }
          }
          finished = true;
          cancellation.resolve();
        } else if (bytes) {
          const fallback = !canceled[other] ? value.slice() : undefined;
          if (!canceled[index]) {
            if (request) request.respondWithNewView(value);
            else controllers[index].enqueue(value);
          }
          if (fallback) controllers[other].enqueue(fallback);
        } else {
          for (let j = 0; j < 2; j++) if (!canceled[j]) controllers[j].enqueue(value);
        }
      } catch (error) {
        fail(error);
        observe(cancelReadable(s, error));
      } finally {
        reading = false;
        if (deferredError) fail(deferredError.error);
        else if (readAgain !== -1) void readBranch(readAgain);
      }
    }

    return [0, 1].map((index) => new ReadableStream({
      __proto__: null,
      type: bytes ? 'bytes' : undefined,
      start(controller) { controllers[index] = controller; },
      pull() {
        const task = readBranch(index);
        if (!bytes) return task;
      },
      cancel(reason) {
        canceled[index] = true;
        reasons[index] = reason;
        if (canceled[1 - index] && !finished) {
          finished = true;
          cancellation.resolve(cancelReadable(s, reasons));
        }
        return cancellation.promise;
      },
    }, { __proto__: null }));
  }

  function writableDesired(s) {
    return s.state === 'errored' || s.state === 'erroring' ? null : s.state === 'closed' ? 0 : s.mark - s.queue.total;
  }

  function backpressure(s, pressure) {
    if (s.pressure === pressure) return;
    s.pressure = pressure;
    if (!s.writer) return;
    const w = writerSlots.get(s.writer);
    if (pressure) w.ready = status();
    else resolveStatus(w, 'ready');
  }

  function finishWritableError(s) {
    if (!s.started || s.running || s.state !== 'erroring') return;
    s.state = 'errored';
    while (s.queue.length) {
      const job = s.queue.shift();
      if (!job.close) job.reject(s.error);
    }
    const abort = s.aborting;
    const sinkAbort = s.abort;
    s.write = s.close = s.abort = undefined;
    const finish = () => {
      s.closing?.reject(s.error);
      if (s.writer) rejectStatus(writerSlots.get(s.writer), 'closed', s.error);
    };
    if (abort && !abort.alreadyErroring) {
      then(invoke(sinkAbort, abort.reason), () => { abort.resolve(); finish(); }, (error) => { abort.reject(error); finish(); });
    } else {
      abort?.reject(s.error);
      finish();
    }
    s.aborting = undefined;
  }

  function errorWritable(s, error) {
    if (s.state !== 'writable') return;
    s.state = 'erroring';
    s.error = error;
    if (s.writer) rejectStatus(writerSlots.get(s.writer), 'ready', error);
    finishWritableError(s);
  }

  function advance(s) {
    if (!s.started || s.running) return;
    if (s.state === 'erroring') { finishWritableError(s); return; }
    if (!s.queue.length) return;
    const job = s.queue.first.value;
    s.running = true;
    const result = job.close ? invoke(s.close) : invoke(s.write, job.chunk, s.controller);
    then(result, () => {
      s.queue.shift();
      s.running = false;
      job.resolve();
      if (job.close) {
        s.state = 'closed';
        s.write = s.close = s.abort = undefined;
        s.aborting?.resolve();
        s.aborting = undefined;
        if (s.writer) resolveStatus(writerSlots.get(s.writer), 'closed');
      } else {
        if (!s.closing && s.state === 'writable') backpressure(s, writableDesired(s) <= 0);
        advance(s);
      }
    }, (error) => {
      s.queue.shift();
      s.running = false;
      job.reject(error);
      if (job.close && s.aborting) {
        s.aborting.reject(error);
        s.aborting = undefined;
      }
      if (s.state === 'writable') errorWritable(s, error);
      else finishWritableError(s);
    });
  }

  function closeWritable(s) {
    if (s.closing || s.state === 'closed' || s.state === 'errored') throw new TypeError('Stream cannot be closed');
    const job = Promise.withResolvers();
    s.closing = job;
    job.close = true;
    s.queue.push(job, 0);
    if (s.state === 'writable') backpressure(s, false);
    advance(s);
    return job.promise;
  }

  function abortWritable(s, reason) {
    if (s.state === 'closed' || s.state === 'errored') return Promise.resolve();
    s.abortController.abort(reason);
    if (s.state === 'closed' || s.state === 'errored') return Promise.resolve();
    if (s.aborting) return s.aborting.promise;
    const job = Promise.withResolvers();
    const alreadyErroring = s.state === 'erroring';
    s.aborting = { ...job, alreadyErroring, reason };
    if (!alreadyErroring) errorWritable(s, reason);
    return job.promise;
  }

  function writerStream(writer) {
    const w = slots(writerSlots, writer);
    if (!w.stream) throw new TypeError('Writer has been released');
    return w.stream;
  }

  function write(w, chunk, job) {
    try {
      const s = writerStream(w);
      let size;
      try { size = s.size(chunk); }
      catch (error) { errorWritable(s, error); }
      if (writerStream(w) !== s) throw new TypeError('Writer has been released');
      if (s.state === 'errored') throw s.error;
      if (s.closing || s.state === 'closed') throw new TypeError('Stream cannot accept more chunks');
      if (s.state === 'erroring') throw s.error;
      job.chunk = chunk;
      s.queue.push(job, size);
      backpressure(s, writableDesired(s) <= 0);
      advance(s);
    } catch (error) { job.reject(error); }
  }

  class WritableStreamDefaultWriter {
    constructor(stream) {
      const s = slots(writableSlots, stream);
      if (s.writer) throw new TypeError('Stream is locked');
      const w = { stream: s, ready: status(), closed: status() };
      s.writer = this;
      writerSlots.set(this, w);
      if (s.state === 'closed') resolveStatus(w, 'closed');
      if (s.state === 'errored') rejectStatus(w, 'closed', s.error);
      if (s.state === 'erroring' || s.state === 'errored') rejectStatus(w, 'ready', s.error);
      else if (!s.pressure || s.closing) resolveStatus(w, 'ready');
    }
    get closed() {
      try { return slots(writerSlots, this).closed.promise; }
      catch (error) { return Promise.reject(error); }
    }
    get ready() {
      try { return slots(writerSlots, this).ready.promise; }
      catch (error) { return Promise.reject(error); }
    }
    get desiredSize() { return writableDesired(writerStream(this)); }
    write(chunk = undefined) {
      const job = Promise.withResolvers();
      write(this, chunk, job);
      return job.promise;
    }
    close() {
      try { return closeWritable(writerStream(this)); }
      catch (error) { return Promise.reject(error); }
    }
    abort(reason = undefined) {
      try { return abortWritable(writerStream(this), reason); }
      catch (error) { return Promise.reject(error); }
    }
    releaseLock() {
      releaseWriter(slots(writerSlots, this));
    }
  }

  function releaseWriter(w) {
    if (!w.stream) return;
    const error = new TypeError('Writer has been released');
    rejectStatus(w, 'ready', error);
    rejectStatus(w, 'closed', error);
    w.stream.writer = w.stream = null;
  }

  class WritableStreamDefaultController {
    constructor() { if (arguments[0] !== secret) throw new TypeError('Illegal constructor'); }
    get signal() { return slots(controllerSlots, this, 'writable').abortController.signal; }
    error(error = undefined) { errorWritable(slots(controllerSlots, this, 'writable'), error); }
  }

  class WritableStream {
    constructor(underlyingSink = {}, queuingStrategy = {}) {
      const sink = dictionary(underlyingSink, 'underlyingSink');
      const input = dictionary(queuingStrategy, 'strategy');
      const size = input.size;
      const mark = input.highWaterMark;
      const abort = callback(sink, 'abort');
      const close = callback(sink, 'close');
      const start = callback(sink, 'start');
      const type = sink.type;
      const write = callback(sink, 'write');
      if (type !== undefined) throw new RangeError('Invalid writable stream type');
      const config = strategy({ size, highWaterMark: mark }, 1);
      const controller = new WritableStreamDefaultController(secret);
      const s = { ...config, kind: 'writable', state: 'writable', controller, queue: new Queue(),
        pressure: config.mark <= 0, abortController: new AbortController(), abort, close, write, writer: null };
      writableSlots.set(this, s);
      controllerSlots.set(controller, s);
      startStream(start, controller, () => { s.started = true; advance(s); }, (error) => {
        s.started = true;
        if (s.state === 'erroring') finishWritableError(s);
        else errorWritable(s, error);
      });
    }
    get locked() { return !!slots(writableSlots, this).writer; }
    close() {
      try {
        const s = slots(writableSlots, this);
        if (s.writer) throw new TypeError('Stream is locked');
        return closeWritable(s);
      } catch (error) { return Promise.reject(error); }
    }
    abort(reason = undefined) {
      try {
        const s = slots(writableSlots, this);
        if (s.writer) throw new TypeError('Stream is locked');
        return abortWritable(s, reason);
      } catch (error) { return Promise.reject(error); }
    }
    getWriter() { return new WritableStreamDefaultWriter(this); }
  }

  function pipeOptions(options) {
    options = dictionary(options, 'options');
    const { preventAbort, preventCancel, preventClose, signal } = options;
    if (signal !== undefined) signalAborted.call(signal);
    return { preventAbort: !!preventAbort, preventCancel: !!preventCancel, preventClose: !!preventClose, signal };
  }

  let signalAborted, onAbort;

  function pipe(source, destination, { preventAbort, preventCancel, preventClose, signal }) {
    const s = slots(readableSlots, source);
    const d = slots(writableSlots, destination);
    if (s.reader || d.writer) throw new TypeError('Stream is locked');
    const reader = new ReadableStreamDefaultReader(source);
    const writer = new WritableStreamDefaultWriter(destination);
    s.disturbed = true;
    const result = Promise.withResolvers();
    let shuttingDown = false;
    let lastWrite = resolved;
    let removeAbort;
    function shutdown(action, failed, reason, waitWhileErroring = false) {
      if (shuttingDown) return;
      shuttingDown = true;
      void (async () => {
        try {
          if (!d.closing && (d.state === 'writable' || (waitWhileErroring && d.state === 'erroring'))) {
            await then(lastWrite, undefined, noop);
          }
          await action?.();
          if (failed) result.reject(reason);
          else result.resolve();
        } catch (error) {
          result.reject(error);
        } finally {
          removeAbort?.();
          releaseReader(readerSlots.get(reader));
          releaseWriter(writerSlots.get(writer));
        }
      })();
    }
    function abort() {
      const { reason } = signal;
      shutdown(() => Promise.all([
        !preventAbort && d.state === 'writable' ? writer.abort(reason) : undefined,
        !preventCancel && s.state === 'readable' ? reader.cancel(reason) : undefined,
      ]), true, reason);
    }
    function sourceError(error) {
      shutdown(preventAbort ? null : () => writer.abort(error), true, error);
    }
    function destinationError(error) {
      shutdown(preventCancel ? null : () => reader.cancel(error), true, error);
    }
    function sourceClosed() {
      const closeDestination = preventClose ? null : () => {
        if (d.state === 'errored' || d.state === 'erroring') throw d.error;
        if (!d.closing && d.state !== 'closed') return closeWritable(d);
      };
      shutdown(closeDestination, false, undefined, true);
    }
    if (signal?.aborted) { abort(); return result.promise; }
    if (signal) removeAbort = onAbort(signal, abort);
    if (s.state === 'errored') sourceError(s.error);
    else if (d.state === 'errored') destinationError(d.error);
    else if (s.state === 'closed') sourceClosed();
    else if (d.closing || d.state === 'closed') destinationError(new TypeError('Destination stream is closed'));
    else {
      let reading = false;
      then(reader.closed, () => { if (!reading) sourceClosed(); }, sourceError);
      then(writer.closed, undefined, destinationError);
      void (async () => {
        while (!shuttingDown) {
          try { await writer.ready; }
          catch { break; }
          if (shuttingDown) break;
          if (s.state === 'closed') { sourceClosed(); break; }
          let item;
          try {
            reading = true;
            item = await read(s, undefined, true);
          }
          catch (error) { sourceError(error); break; }
          finally { reading = false; }
          if (shuttingDown) break;
          if (item.done) {
            sourceClosed();
            break;
          }
          const job = Promise.withResolvers();
          lastWrite = job.promise;
          observe(lastWrite);
          write(writer, item.value, job);
          if (s.state === 'closed') sourceClosed();
        }
      })();
    }
    return result.promise;
  }

  function setTransformPressure(t, pressure) {
    if (t.pressure === pressure) return;
    if (pressure) t.wait = Promise.withResolvers();
    else t.wait?.resolve();
    t.pressure = pressure;
  }

  function errorTransform(t, error) {
    t.readController.error(error);
    t.writeController.error(error);
    setTransformPressure(t, false);
  }

  function finishTransform(t, fn, arg, success, failure) {
    if (t.finish) return t.finish;
    const done = Promise.withResolvers();
    t.finish = done.promise;
    const operation = fn ? new Promise((resolve) => resolve(fn(arg))) : resolved;
    then(then(operation, success, failure), done.resolve, done.reject);
    return t.finish;
  }

  class TransformStreamDefaultController {
    constructor() { if (arguments[0] !== secret) throw new TypeError('Illegal constructor'); }
    get desiredSize() { return slots(controllerSlots, this, 'transform').readController.desiredSize; }
    enqueue(chunk = undefined) {
      const t = slots(controllerSlots, this, 'transform');
      const r = controllerSlots.get(t.readController);
      checkEnqueue(r);
      try { t.readController.enqueue(chunk); }
      catch (error) { errorTransform(t, error); throw r.error; }
      if (!r.pending.length && !(readableDesired(r) > 0)) setTransformPressure(t, true);
    }
    error(error = undefined) { errorTransform(slots(controllerSlots, this, 'transform'), error); }
    terminate() {
      const t = slots(controllerSlots, this, 'transform');
      const r = controllerSlots.get(t.readController);
      if (r.state === 'readable' && !r.closing) t.readController.close();
      t.writeController.error(new TypeError('Transform stream terminated'));
      setTransformPressure(t, false);
    }
  }

  class TransformStream {
    constructor(transformer = {}, writableStrategy = {}, readableStrategy = {}) {
      const input = dictionary(transformer, 'transformer');
      const w = dictionary(writableStrategy, 'writableStrategy');
      const r = dictionary(readableStrategy, 'readableStrategy');
      const writableConfig = { size: w.size, highWaterMark: w.highWaterMark };
      const readableSize = r.size;
      const readableMark = r.highWaterMark;
      const cancel = callback(input, 'cancel');
      const flush = callback(input, 'flush');
      const readableType = input.readableType;
      const start = callback(input, 'start');
      const transform = callback(input, 'transform');
      const writableType = input.writableType;
      if (readableType !== undefined || writableType !== undefined) throw new RangeError('Invalid transform stream type');
      const readableConfig = { size: readableSize, highWaterMark: highWaterMark(readableMark, 0) };
      const controller = new TransformStreamDefaultController(secret);
      const t = { kind: 'transform' };
      setTransformPressure(t, true);
      controllerSlots.set(controller, t);
      const started = Promise.withResolvers();
      const readable = new ReadableStream({
        start(c) { t.readController = c; return started.promise; },
        pull() { setTransformPressure(t, false); },
        cancel(reason) {
          const state = controllerSlots.get(t.writeController);
          return finishTransform(t, cancel, reason, () => {
            if (state.state === 'errored') throw state.error;
            t.writeController.error(reason);
            setTransformPressure(t, false);
          }, (error) => { t.writeController.error(error); setTransformPressure(t, false); throw error; });
        },
      }, readableConfig);
      const writable = new WritableStream({
        start(c) { t.writeController = c; return started.promise; },
        async write(chunk) {
          if (t.pressure) await t.wait.promise;
          const state = controllerSlots.get(t.writeController);
          if (state.state === 'erroring') throw state.error;
          try {
            if (transform) await transform(chunk, controller);
            else controller.enqueue(chunk);
          } catch (error) { errorTransform(t, error); throw error; }
        },
        close() {
          return finishTransform(t, flush, controller, () => {
            const state = controllerSlots.get(t.readController);
            if (state.state === 'errored') throw state.error;
            if (state.state === 'readable' && !state.closing) t.readController.close();
          }, (error) => { errorTransform(t, error); throw error; });
        },
        abort(reason) {
          return finishTransform(t, cancel, reason, () => {
            const state = controllerSlots.get(t.readController);
            if (state.state === 'errored') throw state.error;
            t.readController.error(reason);
          }, (error) => { t.readController.error(error); throw error; });
        },
      }, writableConfig);
      onAbort(t.writeController.signal, () => setTransformPressure(t, false));
      transformSlots.set(this, { readable, writable });
      try { started.resolve(start?.(controller)); }
      catch (error) { started.reject(error); throw error; }
    }
    get readable() { return slots(transformSlots, this).readable; }
    get writable() { return slots(transformSlots, this).writable; }
  }

  const byteMarks = new WeakMap();
  const countMarks = new WeakMap();
  function setMark(map, object, options) {
    if (options === undefined) throw new TypeError('A strategy is required');
    const mark = dictionary(options, 'strategy').highWaterMark;
    if (mark === undefined) throw new TypeError('highWaterMark is required');
    map.set(object, +mark);
  }
  function getMark(map, object) {
    if (!map.has(object)) throw new TypeError('Invalid strategy receiver');
    return map.get(object);
  }
  const byteLength = { size(chunk) { return chunk.byteLength; } }.size;
  const count = { size() { return 1; } }.size;
  class ByteLengthQueuingStrategy {
    constructor(options) { setMark(byteMarks, this, options); }
    get highWaterMark() { return getMark(byteMarks, this); }
    get size() { getMark(byteMarks, this); return byteLength; }
  }
  class CountQueuingStrategy {
    constructor(options) { setMark(countMarks, this, options); }
    get highWaterMark() { return getMark(countMarks, this); }
    get size() { getMark(countMarks, this); return count; }
  }

  Object.defineProperty(ReadableStream.prototype, Symbol.asyncIterator, {
    value: ReadableStream.prototype.values, configurable: true, writable: true,
  });
  const globals = { ReadableStream, ReadableStreamDefaultReader, ReadableStreamBYOBReader,
    ReadableStreamDefaultController, ReadableByteStreamController, ReadableStreamBYOBRequest,
    WritableStream, WritableStreamDefaultWriter, WritableStreamDefaultController,
    TransformStream, TransformStreamDefaultController, ByteLengthQueuingStrategy, CountQueuingStrategy };

  return function installStreams(registerAbort) {
    onAbort = registerAbort;
    signalAborted = Object.getOwnPropertyDescriptor(AbortSignal.prototype, 'aborted').get;
    for (const [name, ctor] of Object.entries(globals)) {
      Object.defineProperty(globalThis, name, { value: ctor, configurable: true, writable: true });
      Object.defineProperty(ctor.prototype, Symbol.toStringTag, { value: name, configurable: true });
      for (const key of Object.keys(Object.getOwnPropertyDescriptors(ctor.prototype))) {
        if (key !== 'constructor') Object.defineProperty(ctor.prototype, key, { enumerable: true });
      }
    }
    Object.defineProperty(ReadableStream, 'from', { enumerable: true });
    return (stream) => readableSlots.get(stream)?.disturbed === true;
  };
})()
