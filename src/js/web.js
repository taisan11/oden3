(function (host, timers, Buffer, reportException, EventEmitter, invalidArgumentValue, nextTick) {
  'use strict';

  const usv = (value) => String(value).toWellFormed();
  const utf8 = (value) => host('buffer', 'encode', String(value), 'utf8');
  const eol = host('osEol');
  function view(value, allowShared = true) {
    if (ArrayBuffer.isView(value)) {
      if (!allowShared && value.buffer instanceof SharedArrayBuffer) {
        throw new TypeError('SharedArrayBuffer is not allowed');
      }
      if (value.buffer.detached) return new Uint8Array(0);
      return new Uint8Array(value.buffer, value.byteOffset, value.byteLength);
    }
    if (value instanceof ArrayBuffer) {
      return value.detached ? new Uint8Array(0) : new Uint8Array(value);
    }
    if (allowShared && value instanceof SharedArrayBuffer) return new Uint8Array(value);
    throw new TypeError('Expected a BufferSource');
  }
  function join(parts) {
    const result = new Uint8Array(parts.reduce((size, part) => size + part.byteLength, 0));
    let offset = 0;
    for (const part of parts) { result.set(part, offset); offset += part.byteLength; }
    return result;
  }

  const kResistStopPropagation = Symbol('kResistStopPropagation');
  const kEvents = Symbol('kEvents');
  const kWeakHandler = Symbol('kWeakHandler');
  const kNodeListener = Symbol('kNodeListener');
  let initEvent, dispatchEvent, dispatchTrustedEvent, abortSignal, onAbort, eventListeners, bindSearchParams, blobBytes;
  const registerClone = (object, clone) => host('web', 'registerClone', object, clone);
  function rejectClone() { throw new DOMException('Unsupported object type', 'DataCloneError'); }
  function setEntry(entries, name, value) {
    const index = entries.findIndex(([key]) => key === name);
    if (index < 0) {
      entries.push([name, value]);
      return entries;
    }
    entries = entries.filter(([key], offset) => key !== name || offset === index);
    entries[index][1] = value;
    return entries;
  }
  function isObject(value) { return value !== null && (typeof value === 'object' || typeof value === 'function'); }
  function dictionary(value) {
    if (value != null && !isObject(value)) throw new TypeError('Expected a dictionary');
    return value ?? {};
  }
  const names = ['IndexSizeError', '', 'HierarchyRequestError', 'WrongDocumentError',
    'InvalidCharacterError', '', 'NoModificationAllowedError', 'NotFoundError',
    'NotSupportedError', 'InUseAttributeError', 'InvalidStateError', 'SyntaxError',
    'InvalidModificationError', 'NamespaceError', 'InvalidAccessError', '',
    'TypeMismatchError', 'SecurityError', 'NetworkError', 'AbortError', 'URLMismatchError',
    'QuotaExceededError', 'TimeoutError', 'InvalidNodeTypeError', 'DataCloneError'];
  const domExceptionData = new WeakMap();
  class DOMException {
    constructor(message = '', name = 'Error') {
      const self = Reflect.construct(Error, [], new.target);
      message = String(message);
      name = String(name);
      domExceptionData.set(self, { message, name });
      registerClone(self, () => new DOMException(message, name));
      return self;
    }
    get message() {
      const data = domExceptionData.get(this);
      if (!data) throw new TypeError('Illegal invocation');
      return data.message;
    }
    get name() {
      const data = domExceptionData.get(this);
      if (!data) throw new TypeError('Illegal invocation');
      return data.name;
    }
    get code() {
      const data = domExceptionData.get(this);
      if (!data) throw new TypeError('Illegal invocation');
      return data.name ? names.indexOf(data.name) + 1 : 0;
    }
  }
  Object.setPrototypeOf(DOMException.prototype, Error.prototype);
  Object.defineProperty(DOMException.prototype, Symbol.toStringTag, { value: 'DOMException', configurable: true });
  Object.defineProperties(DOMException.prototype, {
    name: { enumerable: true }, message: { enumerable: true }, code: { enumerable: true },
  });
  const exceptionConstants = [
    'INDEX_SIZE_ERR', 'DOMSTRING_SIZE_ERR', 'HIERARCHY_REQUEST_ERR', 'WRONG_DOCUMENT_ERR',
    'INVALID_CHARACTER_ERR', 'NO_DATA_ALLOWED_ERR', 'NO_MODIFICATION_ALLOWED_ERR', 'NOT_FOUND_ERR',
    'NOT_SUPPORTED_ERR', 'INUSE_ATTRIBUTE_ERR', 'INVALID_STATE_ERR', 'SYNTAX_ERR',
    'INVALID_MODIFICATION_ERR', 'NAMESPACE_ERR', 'INVALID_ACCESS_ERR', 'VALIDATION_ERR',
    'TYPE_MISMATCH_ERR', 'SECURITY_ERR', 'NETWORK_ERR', 'ABORT_ERR', 'URL_MISMATCH_ERR',
    'QUOTA_EXCEEDED_ERR', 'TIMEOUT_ERR', 'INVALID_NODE_TYPE_ERR', 'DATA_CLONE_ERR',
  ];
  for (const [index, name] of exceptionConstants.entries()) {
    const descriptor = { value: index + 1, enumerable: true };
    Object.defineProperty(DOMException, name, descriptor);
    Object.defineProperty(DOMException.prototype, name, descriptor);
  }
  class QuotaExceededError extends DOMException {
    #quota;
    #requested;
    constructor(message = '', options = {}) {
      super(message = String(message), 'QuotaExceededError');
      this.#quota = options?.quota == null ? null : +options.quota;
      this.#requested = options?.requested == null ? null : +options.requested;
      registerClone(this, () => new QuotaExceededError(message, {
        quota: this.#quota, requested: this.#requested,
      }));
    }
    get quota() { return this.#quota; }
    get requested() { return this.#requested; }
  }
  Object.defineProperty(QuotaExceededError.prototype, Symbol.toStringTag, { value: 'QuotaExceededError', configurable: true });
  Object.defineProperties(QuotaExceededError.prototype, { quota: { enumerable: true }, requested: { enumerable: true } });
  let isTrustedOf;
  const isTrustedDesc = {
    get: Object.getOwnPropertyDescriptor({
      get isTrusted() { return isTrustedOf(this); },
    }, 'isTrusted').get,
    enumerable: true,
    configurable: false,
  };
  class Event {
    #type;
    #target = null;
    #currentTarget = null;
    #bubbles;
    #cancelable;
    #composed;
    #timeStamp;
    #stopped = false;
    #immediateStopped = false;
    #prevented = false;
    #passive = false;
    #trusted = false;
    constructor(type, init = {}) {
      if (arguments.length === 0) throw new TypeError('Event type is required');
      this.#type = `${type}`;
      if (init != null && !isObject(init)) throw invalidArgumentValue('options', 'of type object', init);
      this.#bubbles = Boolean(init?.bubbles);
      this.#cancelable = Boolean(init?.cancelable);
      this.#composed = Boolean(init?.composed);
      this.#timeStamp = performanceNow();
      Object.defineProperty(this, 'isTrusted', isTrustedDesc);
    }
    get type() { return this.#type; }
    get bubbles() { return this.#bubbles; }
    get cancelable() { return this.#cancelable; }
    get composed() { return this.#composed; }
    get timeStamp() { return this.#timeStamp; }
    get target() { return this.#target; }
    get srcElement() { return this.#target; }
    get currentTarget() { return this.#currentTarget; }
    get eventPhase() { return this.#currentTarget === null ? 0 : 2; }
    get defaultPrevented() { return this.#prevented; }
    composedPath() { return this.#currentTarget === null ? [] : [this.#currentTarget]; }
    get cancelBubble() { return this.#stopped; }
    set cancelBubble(value) { if (value) this.#stopped = true; }
    get returnValue() { return !this.#prevented; }
    set returnValue(value) { if (!value) this.#cancel(); }
    #cancel() { if (this.#cancelable && !this.#passive) this.#prevented = true; }
    preventDefault() { this.#cancel(); }
    stopPropagation() { this.#stopped = true; }
    stopImmediatePropagation() { this.#stopped = this.#immediateStopped = true; }
    initEvent(type, bubbles = false, cancelable = false) {
      if (arguments.length === 0) throw new TypeError('Event type is required');
      this.#initialize(String(type), Boolean(bubbles), Boolean(cancelable));
    }
    #initialize(type, bubbles, cancelable) {
      if (this.#currentTarget !== null) return false;
      this.#type = type;
      this.#bubbles = bubbles;
      this.#cancelable = cancelable;
      this.#stopped = this.#immediateStopped = this.#prevented = this.#trusted = false;
      this.#target = null;
      return true;
    }
    static {
      isTrustedOf = (event) => event.#trusted;
      initEvent = (event, ...args) => event.#initialize(...args);
      dispatchEvent = (event, target, listeners, trusted, nodeArgs) => {
        if (event.#currentTarget !== null) throw new DOMException('Event already being dispatched', 'InvalidStateError');
        event.#trusted = trusted;
        event.#target = target;
        try {
          for (let phase = 0; phase < 2; phase++) {
            const capture = phase === 0;
            const stopped = event.#stopped;
            event.#currentTarget = target;
            const records = (listeners.get(event.#type) ?? []).slice();
            for (let index = 0; index < records.length; index++) {
              const record = records[index];
              if (record.capture !== capture || record.removed) continue;
              if ((stopped || event.#immediateStopped) && !record.resistStop) continue;
              const callback = getListener(record);
              if (!callback) continue;
              if (record.once) removeRecord(listeners, event.#type, record);
              event.#passive = record.passive;
              try {
                callEventListener(callback, target, record.node && nodeArgs ? nodeArgs[0] : event);
              } catch (error) {
                if (event.#type === 'abort' && target instanceof AbortSignal) nextTick(() => { throw error; });
                else reportException(error);
              } finally {
                event.#passive = false;
              }
            }
          }
        } finally {
          event.#currentTarget = null;
          event.#stopped = event.#immediateStopped = false;
        }
        return !event.#prevented;
      };
    }
  }
  for (const [name, value] of Object.entries({ NONE: 0, CAPTURING_PHASE: 1, AT_TARGET: 2, BUBBLING_PHASE: 3 })) {
    Object.defineProperty(Event, name, { value, enumerable: true });
    Object.defineProperty(Event.prototype, name, { value, enumerable: true });
  }
  Object.defineProperty(Event.prototype, Symbol.toStringTag, { value: 'Event', configurable: true });
  class CustomEvent extends Event {
    #detail;
    constructor(type, init = {}) {
      if (arguments.length === 0) throw new TypeError('Event type is required');
      super(type, init ?? {});
      this.#detail = init?.detail ?? null;
    }
    get detail() { return this.#detail; }
    initCustomEvent(type, bubbles = false, cancelable = false, detail = null) {
      if (arguments.length === 0) throw new TypeError('Event type is required');
      if (initEvent(this, String(type), Boolean(bubbles), Boolean(cancelable))) this.#detail = detail;
    }
  }
  Object.defineProperty(CustomEvent.prototype, Symbol.toStringTag, { value: 'CustomEvent', configurable: true });
  Object.defineProperty(Event.prototype, Symbol.for('nodejs.util.inspect.custom'), {
    configurable: true, writable: true,
    value(depth, options, inspect) {
      const name = this.constructor.name;
      if (depth < 0) return name;
      return name + ' ' + inspect({ type: this.type, defaultPrevented: this.defaultPrevented,
        cancelable: this.cancelable, timeStamp: this.timeStamp }, { ...options, depth });
    },
  });
  class ErrorEvent extends Event {
    #init;
    constructor(type, init = {}) {
      super(type, init ?? {});
      this.#init = { message: String(init?.message ?? ''), filename: String(init?.filename ?? ''),
        lineno: init?.lineno >>> 0, colno: init?.colno >>> 0, error: init?.error };
    }
    get message() { return this.#init.message; }
    get filename() { return this.#init.filename; }
    get lineno() { return this.#init.lineno; }
    get colno() { return this.#init.colno; }
    get error() { return this.#init.error; }
  }
  class PromiseRejectionEvent extends Event {
    #promise;
    #reason;
    constructor(type, init) {
      if (init?.promise === undefined) {
        throw new TypeError("PromiseRejectionEvent requires an init dictionary with a 'promise' member");
      }
      super(type, init);
      this.#promise = init.promise;
      this.#reason = init.reason;
    }
    get promise() { return this.#promise; }
    get reason() { return this.#reason; }
  }
  let createMessageEvent;
  class MessageEvent extends Event {
    #data;
    #origin;
    #lastEventId;
    #source;
    #ports;
    constructor(type, init = {}) {
      if (!arguments.length) throw new TypeError('Event type is required');
      super(type, init = dictionary(init));
      const { data = null, origin = '', lastEventId = '', source = null, ports = [] } = init;
      this.#data = data;
      this.#origin = usv(origin);
      this.#lastEventId = String(lastEventId);
      this.#source = source;
      if (this.#source !== null && !isMessagePort(this.#source)) throw new TypeError('Invalid message source');
      const copiedPorts = [...dictionary(ports)];
      if (!copiedPorts.every(isMessagePort)) throw new TypeError('Expected MessagePorts');
      this.#ports = Object.freeze(copiedPorts);
      registerClone(this, rejectClone);
    }
    static {
      createMessageEvent = (data, ports) => {
        const event = new MessageEvent('message', { ports });
        event.#data = data;
        return event;
      };
    }
    get data() { return this.#data; }
    get origin() { return this.#origin; }
    get lastEventId() { return this.#lastEventId; }
    get source() { return this.#source; }
    get ports() { return this.#ports; }
  }
  function performanceNow() { return host('uptime') * 1000; }
  function listenerCallback(callback) {
    if (callback == null) return null;
    if (typeof callback === 'function' || typeof callback === 'object') return callback;
    throw new TypeError('Expected an EventListener');
  }
  function callEventListener(callback, target, value) {
    if (typeof callback === 'function') Reflect.apply(callback, target, [value]);
    else callback.handleEvent(value);
  }
  const weakListeners = new WeakMap();
  const collectedListeners = new FinalizationRegistry(({ listeners, type, record }) => {
    const targetListeners = listeners.deref();
    if (targetListeners) removeRecord(targetListeners, type, record);
  });
  const getListener = (record) => record.owner ? record.callback.deref() : record.callback;
  function removeListener(listeners, type, callback, capture) {
    const records = listeners.get(type);
    const record = records?.find((record) => getListener(record) === callback && record.capture === capture);
    if (record) removeRecord(listeners, type, record);
  }
  function removeRecord(listeners, type, record) {
    const records = listeners.get(type);
    const index = records?.indexOf(record) ?? -1;
    if (index < 0) return;
    records.splice(index, 1);
    record.removed = true;
    record.off?.();
    if (record.owner) {
      collectedListeners.unregister(record);
      const owner = record.owner.deref();
      if (owner) weakListeners.get(owner)?.delete(record);
    }
    if (records.length === 0) listeners.delete(type);
  }
  class ListenerList extends Array {
    get size() { return this.length; }
  }
  const globalListeners = new Map();
  let prependEventListener;
  class EventTarget {
    #listeners = new Map();
    static {
      eventListeners = (target, type) => Array.from(EventTarget.#of(target).get(String(type)) ?? [], getListener)
        .filter(callback => callback !== undefined);
      dispatchTrustedEvent = (target, event) => dispatchEvent(event, target, EventTarget.#of(target), true);
      prependEventListener = (target, type) => {
        const records = EventTarget.#of(target).get(type);
        records.unshift(records.pop());
      };
    }
    static #of(target) {
      target ??= globalThis;
      if (#listeners in target) return target.#listeners;
      if (target === globalThis) return globalListeners;
      throw new TypeError('Illegal invocation');
    }
    get [kEvents]() { return EventTarget.#of(this); }
    addEventListener(type, callback, options = {}) {
      if (arguments.length < 2) throw new TypeError('Event type and callback are required');
      type = String(type);
      callback = listenerCallback(callback);
      const capture = typeof options === 'boolean' ? options : Boolean(options?.capture);
      const once = Boolean(options?.once);
      const passive = Boolean(options?.passive);
      const signal = options?.signal;
      if (signal !== undefined && !(signal instanceof AbortSignal)) throw new TypeError('Expected an AbortSignal');
      const resistStop = Boolean(options?.[kResistStopPropagation]);
      if (signal?.aborted || callback === null) return;
      const listeners = EventTarget.#of(this);
      let records = listeners.get(type);
      if (records?.some((record) => getListener(record) === callback && record.capture === capture)) return;
      const record = { callback, capture, once, passive, resistStop, node: Boolean(options?.[kNodeListener]) };
      const owner = options?.[kWeakHandler];
      if (owner) {
        record.callback = new WeakRef(callback);
        record.owner = new WeakRef(owner);
        let retained = weakListeners.get(owner);
        if (!retained) weakListeners.set(owner, retained = new Map());
        retained.set(record, callback);
        collectedListeners.register(callback, { listeners: new WeakRef(listeners), type, record }, record);
      }
      if (signal) record.off = onAbort(signal, () => {
        removeRecord(listeners, type, record);
        if (type === 'abort' && this instanceof AbortSignal) syncAbortTimerRef(this);
      });
      if (!records) listeners.set(type, records = new ListenerList());
      records.push(record);
      if (type === 'abort' && this instanceof AbortSignal) syncAbortTimerRef(this);
    }
    removeEventListener(type, callback, options = {}) {
      if (arguments.length < 2) throw new TypeError('Event type and callback are required');
      type = String(type);
      callback = listenerCallback(callback);
      const capture = typeof options === 'boolean' ? options : Boolean(options?.capture);
      removeListener(EventTarget.#of(this), type, callback, capture);
      if (type === 'abort' && this instanceof AbortSignal) syncAbortTimerRef(this);
    }
    dispatchEvent(event) {
      if (!(event instanceof Event)) throw new TypeError('Expected an Event');
      return dispatchEvent(event, this ?? globalThis, EventTarget.#of(this), false);
    }
  }
  class NodeEventTarget extends EventTarget {
    setMaxListeners(count) { EventEmitter.setMaxListeners(count, this); }
    getMaxListeners() { return EventEmitter.getMaxListeners(this); }
    eventNames() { return Array.from(this[kEvents].keys()); }
    listenerCount(type) { return eventListeners(this, type).length; }
    addListener(type, listener) {
      this.addEventListener(type, listener, { [kNodeListener]: true });
      return this;
    }
    on(type, listener) { return this.addListener(type, listener); }
    removeListener(type, listener, options) {
      this.removeEventListener(type, listener, options);
      return this;
    }
    off(type, listener, options) { return this.removeListener(type, listener, options); }
    once(type, listener) {
      this.addEventListener(type, listener, { once: true, [kNodeListener]: true });
      return this;
    }
    removeAllListeners(type) {
      const listeners = this[kEvents];
      for (const name of type === undefined ? listeners.keys() : [String(type)]) {
        for (const record of (listeners.get(name) ?? []).slice()) removeRecord(listeners, name, record);
      }
      return this;
    }
    emit(type, value) {
      if (typeof type !== 'string') throw invalidArgumentValue('type', 'of type string', type);
      const listeners = this[kEvents];
      const records = listeners.get(type);
      if (!records?.length) return false;
      dispatchEvent(new CustomEvent(type, { detail: value }), this, listeners, false, [value]);
      return true;
    }
  }
  const performanceToken = Symbol();
  class Performance extends EventTarget {
    #timeOrigin;
    constructor() {
      super();
      if (arguments[0] !== performanceToken) throw new TypeError('Illegal constructor');
      this.#timeOrigin = host('timeOrigin');
    }
    get timeOrigin() { return this.#timeOrigin; }
    now() {
      if (!(#timeOrigin in this)) throw new TypeError('Illegal invocation');
      return performanceNow();
    }
    toJSON() { return { timeOrigin: this.#timeOrigin }; }
  }
  const performance = new Performance(performanceToken);
  const portToken = Symbol();
  const emitter = EventEmitter.prototype;
  const nodeListenerAdapters = new WeakMap();
  let isMessagePort, connectPorts, preparePortTransfer;
  class MessagePort extends EventTarget {
    #endpoint;
    #referenced = true;
    #started = false;
    #pending;
    #closeNotified = false;
    #handlers = new Map();
    constructor(token) {
      super();
      if (token !== portToken) throw new TypeError('Illegal constructor');
      this.#endpoint = { owner: this, peer: null, queue: [] };
      registerClone(this, (ports) => {
        const replacement = ports?.get(this);
        if (!replacement) throw new DOMException('MessagePort must be transferred', 'DataCloneError');
        return replacement;
      });
    }
    static {
      isMessagePort = (value) => isObject(value) && #endpoint in value;
      connectPorts = (port1, port2) => {
        port1.#endpoint.peer = port2.#endpoint;
        port2.#endpoint.peer = port1.#endpoint;
      };
      preparePortTransfer = (port) => {
        function validate() {
          if (!port.#endpoint) throw new DOMException('MessagePort is detached', 'DataCloneError');
        }
        validate();
        const replacement = new MessagePort(portToken);
        return { replacement, validate, move() {
          const endpoint = port.#endpoint;
          port.#detach();
          replacement.#endpoint = endpoint;
          endpoint.owner = replacement;
        } };
      };
    }
    postMessage(value, options) {
      const endpoint = this.#endpoint;
      if (!arguments.length) throw new TypeError('Message is required');
      const peer = endpoint?.peer;
      options = dictionary(options);
      const transfer = options[Symbol.iterator] == null ? options.transfer : options;
      const { data, ports } = cloneMessage(value, transfer, this);
      if (!peer || endpoint.peer !== peer || ports.includes(peer.owner)) return;
      peer.queue.push({ data, ports });
      peer.owner.#schedule();
    }
    #detach() {
      this.#endpoint = null;
      if (this.#pending) timers.clearImmediate(this.#pending);
      this.#pending = undefined;
    }
    #schedule() {
      const endpoint = this.#endpoint;
      if (this.#pending || !endpoint || (!endpoint.closing && (!endpoint.queue.length ||
          (!this.#started && !emitter.listenerCount.call(this, 'message'))))) return;
      this.#pending = timers.setImmediate(() => {
        this.#pending = undefined;
        if (this.#endpoint !== endpoint) return;
        if (!endpoint.queue.length || (!this.#started && !emitter.listenerCount.call(this, 'message'))) {
          if (endpoint.closing) {
            endpoint.queue.length = 0;
            this.#detach();
            this.#notifyClose();
          }
          return;
        }
        const { data, ports } = endpoint.queue.shift();
        this.#schedule();
        dispatchTrustedEvent(this, createMessageEvent(data, ports));
      });
      if (!this.#referenced) this.#pending.unref();
    }
    #addNodeListener(name, listener, prepend) {
      const add = prepend ? emitter.prependListener : emitter.addListener;
      if (typeof name === 'symbol' || typeof listener !== 'function') return add.call(this, name, listener);
      name = String(name);
      const wrapped = (...args) => Reflect.apply(listener, this, args);
      wrapped.listener = listener.listener ?? listener;
      const dispatch = (event) => {
        if (event instanceof MessageEvent) wrapped(event.data);
        else if (event.type === 'close') wrapped();
        else wrapped(event);
      };
      nodeListenerAdapters.set(wrapped, { listener, dispatch });
      add.call(this, name, wrapped);
      super.addEventListener(name, dispatch);
      if (prepend) prependEventListener(this, name);
      if (name === 'message') this.#schedule();
      return this;
    }
    addListener(name, listener) { return this.#addNodeListener(name, listener, false); }
    on(name, listener) { return this.addListener(name, listener); }
    prependListener(name, listener) { return this.#addNodeListener(name, listener, true); }
    removeListener(name, listener) {
      const wrapped = emitter.rawListeners.call(this, name).findLast((candidate) =>
        candidate === listener || candidate.listener === listener ||
        nodeListenerAdapters.get(candidate)?.listener === listener);
      const adapter = nodeListenerAdapters.get(wrapped);
      if (adapter) super.removeEventListener(name, adapter.dispatch);
      return emitter.removeListener.call(this, name, wrapped ?? listener);
    }
    off(name, listener) { return this.removeListener(name, listener); }
    removeAllListeners(...args) {
      const names = args.length ? args : emitter.eventNames.call(this);
      const listeners = names.map(name => [name, emitter.rawListeners.call(this, name)]);
      emitter.removeAllListeners.apply(this, args);
      for (const [name, previous] of listeners) {
        const active = emitter.rawListeners.call(this, name);
        for (const wrapped of previous) {
          const adapter = nodeListenerAdapters.get(wrapped);
          if (adapter && !active.includes(wrapped)) super.removeEventListener(name, adapter.dispatch);
        }
      }
      return this;
    }
    rawListeners(name) {
      return emitter.rawListeners.call(this, name).map(listener => nodeListenerAdapters.get(listener)?.listener ?? listener);
    }
    start() {
      this.#started = true;
      this.#schedule();
    }
    ref() {
      this.#referenced = true;
      this.#pending?.ref();
    }
    unref() {
      this.#referenced = false;
      this.#pending?.unref();
    }
    hasRef() { return this.#referenced; }
    get onmessage() { return this.#handlers.get('message')?.callback ?? null; }
    set onmessage(value) {
      this.#setHandler('message', value);
      this.start();
    }
    get onmessageerror() { return this.#handlers.get('messageerror')?.callback ?? null; }
    set onmessageerror(value) { this.#setHandler('messageerror', value); }
    #setHandler(name, value) {
      const handler = this.#handlers.get(name);
      if (typeof value !== 'function') {
        if (handler) {
          super.removeEventListener(name, handler.listener);
          this.#handlers.delete(name);
        }
      } else if (handler) handler.callback = value;
      else {
        const record = { callback: value, listener: (event) => record.callback.call(this, event) };
        this.#handlers.set(name, record);
        super.addEventListener(name, record.listener);
      }
    }
    #notifyClose() {
      if (this.#closeNotified) return;
      this.#closeNotified = true;
      dispatchTrustedEvent(this, new Event('close'));
    }
    close() {
      const endpoint = this.#endpoint;
      if (!endpoint) return;
      const peer = endpoint.peer;
      endpoint.peer = null;
      endpoint.queue.length = 0;
      this.#detach();
      if (peer) {
        peer.peer = null;
        peer.closing = true;
        peer.owner.#schedule();
      }
      timers.setImmediate(() => this.#notifyClose());
    }
  }
  for (const name of Object.keys(emitter)) {
    if (!Object.hasOwn(MessagePort.prototype, name)) {
      Object.defineProperty(MessagePort.prototype, name, { value: emitter[name], writable: true, configurable: true });
    }
  }
  class MessageChannel {
    #port1 = new MessagePort(portToken);
    #port2 = new MessagePort(portToken);
    constructor() {
      connectPorts(this.#port1, this.#port2);
      registerClone(this, rejectClone);
    }
    get port1() { return this.#port1; }
    get port2() { return this.#port2; }
  }
  for (const type of [MessageEvent, MessageChannel, MessagePort]) {
    Object.defineProperty(type.prototype, Symbol.toStringTag, { value: type.name, configurable: true });
  }
  const signalToken = Symbol();
  let syncAbortTimerRef;
  const dependentSignals = new FinalizationRegistry((remove) => { for (const off of remove) off(); });
  class AbortSignal extends EventTarget {
    #aborted = false;
    #reason;
    #onabort = null;
    #handler = (event) => this.#onabort?.call(this, event);
    #steps = new Set();
    #cleanup = null;
    #sources = null;
    #dependents = new Set();
    #timer = null;
    constructor() {
      super();
      if (arguments[0] !== signalToken) throw new TypeError('Illegal constructor');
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
        const timer = timers.setTimeout(() => {
          signal.#timer = null;
          delay -= interval;
          if (delay > 0) schedule();
          else abortSignal(signal, new DOMException('The operation timed out', 'TimeoutError'));
        }, interval);
        signal.#timer = timer;
        syncAbortTimerRef(signal);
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
          return () => {
            source.#dependents.delete(weak);
            syncAbortTimerRef(source);
          };
        });
        const key = {};
        dependentSignals.register(signal, remove, key);
        signal.#cleanup = () => {
          dependentSignals.unregister(key);
          for (const off of remove) off();
          sources.clear();
        };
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
          affected.#cleanup?.();
          affected.#cleanup = null;
          for (const step of affected.#steps) step();
          affected.#steps.clear();
          dispatchTrustedEvent(affected, new Event('abort'));
        }
      };
      const hasAbortConsumers = (signal) =>
        signal.#steps.size > 0 || signal[kEvents].get('abort')?.some((record) => !record.owner);
      syncAbortTimerRef = (signal) => {
        const targets = signal.#sources ?? [signal];
        for (const source of targets) {
          if (!source.#timer) continue;
          let active = hasAbortConsumers(source);
          if (!active) {
            for (const weak of source.#dependents) {
              const dep = weak.deref();
              if (dep && hasAbortConsumers(dep)) {
                active = true;
                break;
              }
            }
          }
          if (active) source.#timer.ref();
          else source.#timer.unref();
        }
      };
      onAbort = (signal, step) => {
        signal.#steps.add(step);
        syncAbortTimerRef(signal);
        return () => {
          signal.#steps.delete(step);
          syncAbortTimerRef(signal);
        };
      };
    }
  }
  class AbortController {
    #signal = new AbortSignal(signalToken);
    get signal() { return this.#signal; }
    abort(reason) { abortSignal(this.#signal, reason); }
  }

  function atob(value) {
    if (arguments.length === 0) throw new TypeError('Base64 input is required');
    const text = host('buffer', 'atob', String(value));
    if (text === null) throw new DOMException('Invalid base64', 'InvalidCharacterError');
    return text;
  }
  function btoa(value) {
    if (arguments.length === 0) throw new TypeError('Binary string is required');
    const text = host('buffer', 'btoa', String(value));
    if (text === null) throw new DOMException('The string contains characters outside Latin1', 'InvalidCharacterError');
    return text;
  }
  class TextEncoder {
    #brand = true;
    get encoding() { this.#brand; return 'utf-8'; }
    encode(value = '') { this.#brand; return utf8(value); }
    encodeInto(value, destination) {
      this.#brand;
      if (!(destination instanceof Uint8Array)) throw new TypeError('Expected a Uint8Array');
      const [read, written] = host('buffer', 'encodeInto', String(value), destination);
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
  class TextEncoderStream {
    #transform;
    #pendingHighSurrogate = null;
    constructor() {
      this.#transform = new TransformStream({
        transform: (chunk, controller) => {
          let input = '' + chunk;
          if (input.length === 0) return;
          if (this.#pendingHighSurrogate !== null) {
            input = this.#pendingHighSurrogate + input;
            this.#pendingHighSurrogate = null;
          }
          const last = input.charCodeAt(input.length - 1);
          if (last >= 0xd800 && last <= 0xdbff) {
            this.#pendingHighSurrogate = input[input.length - 1];
            input = input.slice(0, -1);
          }
          if (input.length > 0) controller.enqueue(utf8(input));
        },
        flush: (controller) => {
          if (this.#pendingHighSurrogate !== null) {
            this.#pendingHighSurrogate = null;
            controller.enqueue(new Uint8Array([0xef, 0xbf, 0xbd]));
          }
        },
      });
    }
    get encoding() { this.#transform; return 'utf-8'; }
    get readable() { return this.#transform.readable; }
    get writable() { return this.#transform.writable; }
  }
  class TextDecoderStream {
    #decoder;
    #transform;
    constructor(label = 'utf-8', options = {}) {
      if (options !== null && typeof options !== 'object') throw new TypeError('Expected an object');
      const decoder = new TextDecoder(label, options ?? {});
      this.#decoder = decoder;
      this.#transform = new TransformStream({
        transform(chunk, controller) {
          const output = decoder.decode(view(chunk), { stream: true });
          if (output.length > 0) controller.enqueue(output);
        },
        flush(controller) {
          const output = decoder.decode(new Uint8Array(), { stream: false });
          if (output.length > 0) controller.enqueue(output);
        },
      });
    }
    get encoding() { return this.#decoder.encoding; }
    get fatal() { return this.#decoder.fatal; }
    get ignoreBOM() { return this.#decoder.ignoreBOM; }
    get readable() { return this.#transform.readable; }
    get writable() { return this.#transform.writable; }
  }
  const compressionFormats = Object.assign(Object.create(null), { deflate: 0, gzip: 2, 'deflate-raw': 4, brotli: 6 });
  const compressionCleanup = new FinalizationRegistry((id) => host('zlib', 'drop', id));
  function createCompressionTransform(format, decompress) {
    if (format === undefined) throw new TypeError('Compression format is required');
    const base = compressionFormats['' + format];
    if (base === undefined) throw new TypeError('Unsupported compression format: ' + format);
    const kind = decompress && base === 2 ? 8 : base + (decompress ? 1 : 0);
    const params = kind === 6 ? [0, 11, 22, 0, 0, 0] : undefined;
    let id = host('zlib', 'new', kind, -1, 0, params);
    const token = {};
    compressionCleanup.register(token, id, token);
    const release = () => {
      if (id === undefined) return;
      host('zlib', 'drop', id);
      compressionCleanup.unregister(token);
      id = undefined;
    };
    const process = (chunk, finish, controller) => {
      try {
        const [output, ended] = host('zlib', 'process', id, chunk, finish, decompress);
        if (finish) {
          compressionCleanup.unregister(token);
          id = undefined;
        }
        if (output.byteLength > 0) controller.enqueue(output);
        if (decompress && ended) {
          release();
          throw new TypeError('Junk found after end of compressed data');
        }
      } catch (error) {
        if (finish) {
          compressionCleanup.unregister(token);
          id = undefined;
        } else {
          release();
        }
        throw error instanceof TypeError ? error : new TypeError(error?.message || 'Compression error');
      }
    };
    return new TransformStream({
      transform(chunk, controller) {
        const input = view(chunk, false);
        if (input.byteLength === 0) return;
        process(input, false, controller);
      },
      flush(controller) {
        process(new Uint8Array(), true, controller);
      },
      cancel() {
        release();
      },
    });
  }
  class CompressionStream {
    #transform;
    constructor(format) { this.#transform = createCompressionTransform(format, false); }
    get readable() { return this.#transform.readable; }
    get writable() { return this.#transform.writable; }
  }
  class DecompressionStream {
    #transform;
    constructor(format) { this.#transform = createCompressionTransform(format, true); }
    get readable() { return this.#transform.readable; }
    get writable() { return this.#transform.writable; }
  }
  for (const ctor of [Performance, TextEncoder, TextDecoder, TextEncoderStream, TextDecoderStream, CompressionStream, DecompressionStream]) {
    Object.defineProperty(ctor.prototype, Symbol.toStringTag, { value: ctor.name, configurable: true });
    for (const key of Object.keys(Object.getOwnPropertyDescriptors(ctor.prototype))) {
      if (key !== 'constructor') Object.defineProperty(ctor.prototype, key, { enumerable: true });
    }
  }
  const transferBuffer = ArrayBuffer.prototype.transfer;
  const emptyTransfer = Object.freeze([]);
  function cloneMessage(value, transfer, sender) {
    if (transfer === undefined) return {
      data: host('web', 'clone', value, DOMException, emptyTransfer, transferBuffer),
      ports: emptyTransfer,
    };
    const list = [...dictionary(transfer)];
    if (!list.every(isObject)) throw new TypeError('Transfer list entries must be objects');
    if (new Set(list).size !== list.length) throw new DOMException('Duplicate transferable', 'DataCloneError');
    const buffers = [], ports = [], pending = [];
    const replacements = new Map();
    for (const item of list) {
      if (item === sender) throw new DOMException('Cannot transfer the sending port', 'DataCloneError');
      if (isMessagePort(item)) {
        const move = preparePortTransfer(item);
        replacements.set(item, move.replacement);
        ports.push(move.replacement);
        pending.push(move);
      } else buffers.push(item);
    }
    const validate = pending.length ? () => { for (const move of pending) move.validate(); } : undefined;
    const data = host('web', 'clone', value, DOMException, buffers, transferBuffer, replacements, validate);
    for (const move of pending) move.move();
    return { data, ports };
  }
  function structuredClone(value, options = {}) {
    if (!arguments.length) throw new TypeError('Value is required');
    return cloneMessage(value, dictionary(options).transfer).data;
  }
  const { crypto, Crypto, CryptoKey, SubtleCrypto } = makeWebCrypto(host, DOMException, QuotaExceededError);

  const percentDecode = (text) => host('buffer', 'percentDecode', String(text));
  const formEncode = (text) => encodeURIComponent(text).replace(/[!'()~]/g, (char) => '%' + char.charCodeAt(0).toString(16).toUpperCase()).replace(/%20/g, '+');
  const formDecode = (text) => Buffer.from(percentDecode(text.replace(/\+/g, ' '))).toString();
  const urlParamString = (value) => `${value}`.toWellFormed();
  function requiredParams(actual, required) {
    if (actual < required) {
      throw Object.assign(new TypeError('Not enough arguments'), { code: 'ERR_MISSING_ARGS' });
    }
  }
  class URLSearchParams {
    #entries = [];
    #update;
    constructor(input = '') {
      if (isObject(input)) {
        const iterator = input[Symbol.iterator];
        if (iterator != null) {
          const pairs = Array.from({ [Symbol.iterator]: () => Reflect.apply(iterator, input, []) }, (pair) => {
            const method = isObject(pair) && pair[Symbol.iterator];
            if (typeof method !== 'function') throw new TypeError('Expected an iterable name/value pair');
            return Array.from({ [Symbol.iterator]: () => Reflect.apply(method, pair, []) }, urlParamString);
          });
          for (const pair of pairs) {
            if (pair.length !== 2) throw new TypeError('Expected name/value pair');
          }
          this.#entries = pairs;
        } else {
          const record = new Map();
          for (const key of Reflect.ownKeys(input)) {
            if (Object.getOwnPropertyDescriptor(input, key)?.enumerable) {
              record.set(urlParamString(key), urlParamString(input[key]));
            }
          }
          this.#entries = Array.from(record);
        }
      } else {
        for (const pair of urlParamString(input).replace(/^\?/, '').split('&')) {
          if (!pair) continue;
          const equals = pair.indexOf('=');
          this.#entries.push([formDecode(equals < 0 ? pair : pair.slice(0, equals)), equals < 0 ? '' : formDecode(pair.slice(equals + 1))]);
        }
      }
      registerClone(this, rejectClone);
    }
    get size() { return this.#entries.length; }
    append(name, value) {
      requiredParams(arguments.length, 2);
      this.#append(name, value);
    }
    #append(name, value) {
      const pair = [urlParamString(name), urlParamString(value)];
      this.#entries.push(pair);
      this.#sync();
    }
    delete(name, value = undefined) {
      requiredParams(arguments.length, 1);
      this.#delete(name, value);
    }
    #delete(name, value) {
      name = urlParamString(name);
      if (value !== undefined) value = urlParamString(value);
      this.#entries = this.#entries.filter(([key, text]) => key !== name || value !== undefined && text !== value);
      this.#sync();
    }
    get(name) {
      requiredParams(arguments.length, 1);
      return this.#getAll(name)[0] ?? null;
    }
    getAll(name) {
      requiredParams(arguments.length, 1);
      return this.#getAll(name);
    }
    #getAll(name) {
      name = urlParamString(name);
      return this.#entries.filter(([key]) => key === name).map(([, text]) => text);
    }
    has(name, value = undefined) {
      requiredParams(arguments.length, 1);
      return this.#has(name, value);
    }
    #has(name, value) {
      name = urlParamString(name);
      if (value !== undefined) value = urlParamString(value);
      return this.#entries.some(([key, text]) => key === name && (value === undefined || value === text));
    }
    set(name, value) {
      requiredParams(arguments.length, 2);
      this.#set(name, value);
    }
    #set(name, value) {
      this.#entries = setEntry(this.#entries, urlParamString(name), urlParamString(value));
      this.#sync();
    }
    sort() {
      this.#entries.sort(([a], [b]) => a < b ? -1 : a > b ? 1 : 0);
      this.#sync();
    }
    entries() { return this.#iterate(2); }
    keys() { return this.#iterate(0); }
    values() { return this.#iterate(1); }
    #iterate(kind) {
      return new URLSearchParamsIterator(() => this.#entries, kind);
    }
    forEach(callback, thisArg = undefined) {
      if (typeof callback !== 'function') throw new TypeError('Expected a callback');
      for (let index = 0; index < this.#entries.length; index++) {
        const [key, value] = this.#entries[index];
        Reflect.apply(callback, thisArg, [value, key, this]);
      }
    }
    toString() { return this.#serialize(); }
    #serialize() { return this.#entries.map(([key, value]) => formEncode(key) + '=' + formEncode(value)).join('&'); }
    #sync() { this.#update?.(this.#serialize()); }
    static {
      bindSearchParams = (query, update) => {
        const params = new URLSearchParams(query);
        params.#update = update;
        return [params, (value) => { params.#entries = new URLSearchParams(value).#entries; }];
      };
    }
  }
  class URLSearchParamsIterator {
    #index = 0;
    #entries;
    #kind;
    constructor(entries, kind) { this.#entries = entries; this.#kind = kind; }
    next() {
      const entry = this.#entries()[this.#index];
      if (entry === undefined) return { value: undefined, done: true };
      this.#index++;
      return { value: this.#kind === 2 ? [...entry] : entry[this.#kind], done: false };
    }
  }
  Object.setPrototypeOf(URLSearchParamsIterator.prototype, Iterator.prototype);
  delete URLSearchParamsIterator.prototype.constructor;
  Object.defineProperty(URLSearchParamsIterator.prototype, 'next', { enumerable: true });
  Object.defineProperty(URLSearchParamsIterator.prototype, Symbol.toStringTag, {
    value: 'URLSearchParams Iterator', configurable: true,
  });
  Object.defineProperty(URLSearchParams.prototype, Symbol.iterator, {
    value: URLSearchParams.prototype.entries, writable: true, configurable: true,
  });
  Object.defineProperty(URLSearchParams.prototype, Symbol.toStringTag, { value: 'URLSearchParams', configurable: true });
  for (const name of Object.getOwnPropertyNames(URLSearchParams.prototype)) {
    if (name !== 'constructor') Object.defineProperty(URLSearchParams.prototype, name, { enumerable: true });
  }

  const patternFields = ['protocol', 'username', 'password', 'hostname', 'port', 'pathname', 'search', 'hash', 'baseURL'];
  const patternDictionaryOrder = [...patternFields].sort();
  const PatternRegExp = RegExp;
  const patternExec = Function.call.bind(RegExp.prototype.exec);
  function patternInput(input) {
    if (input == null) return {};
    if (!isObject(input)) return urlParamString(input);
    const result = {};
    for (const name of patternDictionaryOrder) {
      const value = input[name];
      if (value !== undefined) Object.defineProperty(result, name, {
        value: urlParamString(value), writable: true, enumerable: true, configurable: true,
      });
    }
    return result;
  }
  function patternHostInput(input, base) {
    if (typeof input === 'string') return input;
    if (base !== undefined) throw new TypeError('A separate base URL requires a string input');
    return patternFields.map((name) => Object.hasOwn(input, name) ? input[name] : undefined);
  }

  class URLPattern {
    #components;
    #hasRegExpGroups;
    constructor(input = undefined, baseOrOptions = undefined, options = undefined) {
      input = patternInput(input);
      let base;
      if (arguments.length >= 3 || baseOrOptions != null && !isObject(baseOrOptions)) {
        base = urlParamString(baseOrOptions);
      } else {
        options = baseOrOptions;
      }
      if (options != null && !isObject(options)) throw new TypeError('Invalid URLPattern options');
      const ignoreCase = Boolean(options?.ignoreCase);
      const parsed = host('url', 8, patternHostInput(input, base), base, ignoreCase);
      if (parsed === null) throw new TypeError('Invalid URLPattern');
      const [components, hasGroups] = parsed;
      this.#hasRegExpGroups = hasGroups;
      this.#components = components.map(([pattern, source, names], index) => {
        try {
          return [pattern, new PatternRegExp(source, ignoreCase && index >= 5 ? 'vi' : 'v'), names];
        } catch {
          throw new TypeError('Invalid URLPattern regular expression');
        }
      });
    }
    get protocol() { return this.#components[0][0]; }
    get username() { return this.#components[1][0]; }
    get password() { return this.#components[2][0]; }
    get hostname() { return this.#components[3][0]; }
    get port() { return this.#components[4][0]; }
    get pathname() { return this.#components[5][0]; }
    get search() { return this.#components[6][0]; }
    get hash() { return this.#components[7][0]; }
    get hasRegExpGroups() { return this.#hasRegExpGroups; }
    test(input = undefined, base = undefined) { return this.#match(input, base, false); }
    exec(input = undefined, base = undefined) { return this.#match(input, base, true); }
    #match(input, base, capture) {
      input = patternInput(input);
      if (base !== undefined) base = urlParamString(base);
      const values = host('url', 9, patternHostInput(input, base), base);
      if (values === null) return capture ? null : false;
      const result = capture ? { inputs: base === undefined ? [input] : [input, base] } : undefined;
      for (let index = 0; index < this.#components.length; index++) {
        const [, regexp, names] = this.#components[index];
        const input = values[index];
        const match = patternExec(regexp, input);
        if (match === null) return capture ? null : false;
        if (capture) {
          result[patternFields[index]] = {
            input, groups: Object.fromEntries(names.map((name, offset) => [name, match[offset + 1]])),
          };
        }
      }
      return capture ? result : true;
    }
  }
  Object.defineProperty(URLPattern.prototype, Symbol.toStringTag, { value: 'URLPattern', configurable: true });
  for (const name of Object.getOwnPropertyNames(URLPattern.prototype)) {
    if (name !== 'constructor') Object.defineProperty(URLPattern.prototype, name, { enumerable: true });
  }
  function clampLongLong(value) {
    const n = Number(value);
    if (!Number.isFinite(n)) return n === Infinity ? Number.MAX_SAFE_INTEGER : n === -Infinity ? -Number.MAX_SAFE_INTEGER : 0;
    const f = Math.floor(n), diff = n - f;
    if (diff < 0.5) return f;
    if (diff > 0.5) return f + 1;
    return f % 2 === 0 ? f : f + 1;
  }
  let copyBlobData;
  class Blob {
    #bytes;
    #type;
    constructor(parts = [], options = {}) {
      if (!isObject(parts)) throw new TypeError('Expected an iterable');
      const iterator = parts[Symbol.iterator];
      if (typeof iterator !== 'function') throw new TypeError('Expected an iterable');
      const raw = [];
      for (const part of { [Symbol.iterator]: () => Reflect.apply(iterator, parts, []) }) {
        if (part instanceof Blob) raw.push(part.#bytes);
        else if (ArrayBuffer.isView(part) || part instanceof ArrayBuffer) raw.push(view(part));
        else raw.push(usv(part));
      }
      options = dictionary(options);
      const option = options.endings;
      const endings = option === undefined ? 'transparent' : String(option);
      if (endings !== 'native' && endings !== 'transparent') {
        throw new TypeError('Invalid Blob endings');
      }
      this.#bytes = join(raw.map((item) => typeof item === 'string'
        ? utf8(endings === 'native' ? item.replace(/\r\n?|\n/g, eol) : item) : item));
      const rawType = options.type;
      const type = rawType === undefined ? '' : String(rawType);
      this.#type = /[^\x20-\x7e]/.test(type) ? '' : type.toLowerCase();
      registerClone(this, () => copyBlobData(this, new Blob()));
    }
    get size() { return this.#bytes.length; }
    get type() { return this.#type; }
    slice(start = 0, end = this.size, type = '') {
      const size = this.#bytes.length;
      const from = start === undefined ? 0 : clampLongLong(start);
      const to = end === undefined ? size : clampLongLong(end);
      const relStart = from < 0 ? Math.max(size + from, 0) : Math.min(from, size);
      const relEnd = to < 0 ? Math.max(size + to, 0) : Math.min(to, size);
      return new Blob([this.#bytes.subarray(relStart, Math.max(relStart, relEnd))], { type });
    }
    async bytes() { return this.#bytes.slice(); }
    async arrayBuffer() { return (await this.bytes()).buffer; }
    async text() { return new TextDecoder().decode(this.#bytes); }
    stream() {
      return new ReadableStream({ type: 'bytes', start: (controller) => {
        if (this.#bytes.length) controller.enqueue(this.#bytes.slice());
        controller.close();
      } });
    }
    textStream() {
      return this.stream().pipeThrough(new TextDecoderStream());
    }
    static {
      blobBytes = (blob) => blob.#bytes.slice();
      copyBlobData = (source, destination) => {
        destination.#bytes = source.#bytes;
        destination.#type = source.#type;
        return destination;
      };
    }
  }
  class File extends Blob {
    #name;
    #lastModified;
    constructor(parts, name, options = {}) {
      if (arguments.length < 2) throw new TypeError('File parts and name are required');
      super(parts, options);
      this.#name = usv(name);
      this.#lastModified = Number(options?.lastModified ?? Date.now());
      registerClone(this, () => copyBlobData(this, new File([], this.#name, { lastModified: this.#lastModified })));
    }
    get name() { return this.#name; }
    get lastModified() { return this.#lastModified; }
  }
  for (const ctor of [Blob, File]) {
    Object.defineProperty(ctor.prototype, Symbol.toStringTag, { value: ctor.name, configurable: true });
    for (const key of Object.keys(Object.getOwnPropertyDescriptors(ctor.prototype))) {
      if (key !== 'constructor') Object.defineProperty(ctor.prototype, key, { enumerable: true });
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
    append(name, value, filename) {
      if (arguments.length < 2) throw new TypeError('FormData name and value are required');
      this.#entries.push([usv(name), this.#value(value, filename)]);
    }
    delete(name) {
      if (arguments.length === 0) throw new TypeError('FormData name is required');
      name = usv(name);
      this.#entries = this.#entries.filter(([key]) => key !== name);
    }
    get(name) {
      if (arguments.length === 0) throw new TypeError('FormData name is required');
      return this.getAll(name)[0] ?? null;
    }
    getAll(name) {
      if (arguments.length === 0) throw new TypeError('FormData name is required');
      name = usv(name);
      return this.#entries.filter(([key]) => key === name).map(([, value]) => value);
    }
    has(name) {
      if (arguments.length === 0) throw new TypeError('FormData name is required');
      return this.getAll(name).length !== 0;
    }
    set(name, value, filename) {
      if (arguments.length < 2) throw new TypeError('FormData name and value are required');
      this.#entries = setEntry(this.#entries, usv(name), this.#value(value, filename));
    }
    *entries() { for (let index = 0; index < this.#entries.length; index++) yield [...this.#entries[index]]; }
    *keys() { for (const [key] of this) yield key; }
    *values() { for (const [, value] of this) yield value; }
    [Symbol.iterator]() { return this.entries(); }
    forEach(callback, thisArg) {
      if (typeof callback !== 'function') throw new TypeError('Expected a FormData callback');
      for (const [key, value] of this) Reflect.apply(callback, thisArg, [value, key, this]);
    }
  }

  return {
    globals: { DOMException, Event, CustomEvent, ErrorEvent, PromiseRejectionEvent, EventTarget, AbortSignal, AbortController, Performance, performance, atob, btoa,
      TextEncoder, TextDecoder, TextEncoderStream, TextDecoderStream, CompressionStream, DecompressionStream,
      structuredClone, crypto, URLPattern, URLSearchParams, Blob, File, FormData },
    cryptoClasses: { Crypto, CryptoKey, SubtleCrypto, QuotaExceededError },
    messagingClasses: { MessageChannel, MessagePort, MessageEvent },
    eventTargetInternals: { Event, CustomEvent, EventTarget, NodeEventTarget, kEvents, kWeakHandler,
      kResistStopPropagation, isEventTarget: (value) => value instanceof EventTarget },
    onAbort, eventListeners, dispatchTrustedEvent, kResistStopPropagation, bindSearchParams, blobBytes, percentDecode, join, view, utf8,
  };
})
