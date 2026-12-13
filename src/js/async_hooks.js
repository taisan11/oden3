(function (host, process, invalidArgumentValue) {
  'use strict';

  const phases = ['init', 'before', 'after', 'destroy', 'promiseResolve'];
  let hooks = new Map();
  let pendingHooks;
  const promises = new WeakMap();
  const resources = new WeakMap();
  const promiseStack = [];
  const destroyed = [];
  const finalized = new FinalizationRegistry(record => destroy(record));
  let current = { id: 1, trigger: 0, resource: {} };
  let nextId = 1;
  let promiseHooksInstalled = false;
  let warned = false;

  const getContext = () => host('getAsyncContext');
  const setContext = context => host('setAsyncContext', context);

  function withContext(context, callback, receiver, args) {
    const previous = getContext();
    setContext(context);
    try {
      return Reflect.apply(callback, receiver, args);
    } finally {
      setContext(previous);
    }
  }

  function emit(phase, record, ...args) {
    if (!hooks.size) return;
    const outermost = pendingHooks === undefined;
    if (outermost) pendingHooks = hooks;
    try {
      for (const [hook, callbacks] of hooks) {
        if (record.promise && !callbacks.trackPromises) continue;
        try {
          callbacks[phase]?.call(hook, record.id, ...args);
        } catch (error) {
          process.stderr.write((error?.stack ?? ('Error: ' + String(error))) + '\n');
          host('exit', 1);
        }
      }
    } finally {
      if (outermost) {
        hooks = pendingHooks;
        pendingHooks = undefined;
      }
    }
  }

  function mutableHooks() {
    if (pendingHooks === undefined) return hooks;
    if (pendingHooks === hooks) pendingHooks = new Map(hooks);
    return pendingHooks;
  }

  function init(type, resource, trigger = current.id, capture = true) {
    const record = { id: ++nextId, trigger, resource, context: capture ? getContext() : undefined };
    emit('init', record, type, trigger, resource);
    return record;
  }

  function destroy(record) {
    if (record.destroyed) return;
    record.destroyed = true;
    const { id, promise } = record;
    if (hooks.size) destroyed.push({ id, promise });
  }

  function flushDestroy() {
    const batch = destroyed.splice(0);
    for (let i = 0; i < batch.length; i++) emit('destroy', batch[i]);
    return !!batch.length;
  }

  function enter(record) {
    if (!record) return;
    const previous = current;
    const previousContext = getContext();
    current = record;
    setContext(record.context);
    emit('before', record);
    return () => {
      try {
        emit('after', record);
      } finally {
        current = previous;
        setContext(previousContext);
      }
    };
  }
  function run(record, callback, receiver, args) {
    const leave = enter(record);
    try { return Reflect.apply(callback, receiver, args); }
    finally { leave(); }
  }

  function promiseRecord(promise, trigger) {
    let record = promises.get(promise);
    if (record === undefined) {
      record = { id: ++nextId, trigger, resource: promise, promise: true };
      promises.set(promise, record);
      finalized.register(promise, { id: record.id, promise: true });
    }
    return record;
  }

  function installPromiseHooks() {
    promiseHooksInstalled = true;
    host('setPromiseHooks',
      (promise, parent) => {
        const trigger = parent === undefined ? current.id : promiseRecord(parent, current.id).id;
        const record = promiseRecord(promise, trigger);
        emit('init', record, 'PROMISE', trigger, promise);
      },
      promise => {
        const record = promiseRecord(promise, current.id);
        promiseStack.push(current);
        current = record;
        emit('before', record);
      },
      promise => {
        const record = promises.get(promise);
        if (!record || current !== record || !promiseStack.length) return;
        emit('after', record);
        current = promiseStack.pop();
      },
      promise => emit('promiseResolve', promiseRecord(promise, current.id)),
    );
  }

  class AsyncHook {
    #callbacks;
    constructor(callbacks) { this.#callbacks = callbacks; }
    enable() {
      mutableHooks().set(this, this.#callbacks);
      if (this.#callbacks.trackPromises && !promiseHooksInstalled) installPromiseHooks();
      return this;
    }
    disable() {
      mutableHooks().delete(this);
      return this;
    }
  }

  function createHook(callbacks) {
    const validated = {};
    for (const phase of phases) {
      const callback = callbacks[phase];
      if (callback !== undefined && typeof callback !== 'function') {
        throw Object.assign(new TypeError('hook.' + phase + ' must be a function'), { code: 'ERR_ASYNC_CALLBACK' });
      }
      validated[phase] = callback;
    }
    const { trackPromises = true } = callbacks;
    if (typeof trackPromises !== 'boolean') {
      throw invalidArgumentValue('trackPromises', 'of type boolean', trackPromises);
    }
    if (!trackPromises && validated.promiseResolve) {
      throw Object.assign(new TypeError('trackPromises: false is incompatible with a promiseResolve hook'),
                          { code: 'ERR_INVALID_ARG_VALUE' });
    }
    validated.trackPromises = trackPromises;
    if (!warned) {
      warned = true;
      process.emitWarning('async_hooks.createHook() is deprecated. Use AsyncLocalStorage for async ' +
        'context tracking and diagnostics_channel for tracing instead.', 'DeprecationWarning', 'DEP0215');
    }
    return new AsyncHook(validated);
  }

  function validateCallback(fn) {
    if (typeof fn !== 'function') throw invalidArgumentValue('fn', 'of type function', fn);
  }

  class AsyncResource {
    constructor(type, options = {}) {
      if (typeof type !== 'string') throw invalidArgumentValue('type', 'of type string', type);
      if (!type.length) {
        throw Object.assign(new TypeError('Invalid name for async "type": ' + type), { code: 'ERR_ASYNC_TYPE' });
      }
      const { triggerAsyncId = current.id, requireManualDestroy = false } =
        typeof options === 'number' ? { triggerAsyncId: options } : options;
      if (!Number.isSafeInteger(triggerAsyncId) || triggerAsyncId < -1) {
        throw Object.assign(new RangeError('Invalid triggerAsyncId value: ' + triggerAsyncId), { code: 'ERR_INVALID_ASYNC_ID' });
      }
      const record = { id: ++nextId, trigger: triggerAsyncId, resource: this, context: getContext() };
      resources.set(this, record);
      if (!requireManualDestroy) finalized.register(this, { id: record.id }, this);
      emit('init', record, type, triggerAsyncId, this);
    }
    asyncId() { return resources.get(this).id; }
    triggerAsyncId() { return resources.get(this).trigger; }
    emitDestroy() {
      finalized.unregister(this);
      destroy(resources.get(this));
      return this;
    }
    runInAsyncScope(fn, thisArg, ...args) {
      validateCallback(fn);
      return run(resources.get(this), fn, thisArg, args);
    }
    bind(fn, thisArg) {
      validateCallback(fn);
      const resource = this;
      const bound = function (...args) {
        return resource.runInAsyncScope(fn, thisArg === undefined ? this : thisArg, ...args);
      };
      Object.defineProperty(bound, 'length', { value: fn.length, configurable: true });
      return bound;
    }
    static bind(fn, type = fn?.name || 'bound-anonymous-fn', thisArg) {
      validateCallback(fn);
      return new AsyncResource(type).bind(fn, thisArg);
    }
  }

  class AsyncLocalStorage {
    #token = {};
    #defaultValue;
    #name;
    constructor(options = {}) {
      if (options === null || typeof options !== 'object') {
        throw invalidArgumentValue('options', 'of type object', options);
      }
      const { defaultValue, name = '' } = options;
      if (typeof name !== 'string') throw invalidArgumentValue('options.name', 'of type string', name);
      this.#defaultValue = defaultValue;
      this.#name = name;
    }
    get name() { return this.#name; }
    getStore() {
      const context = getContext();
      return context?.has(this.#token) ? context.get(this.#token) : this.#defaultValue;
    }
    disable() {
      const previous = getContext();
      if (previous?.has(this.#token)) {
        const context = new Map(previous);
        context.delete(this.#token);
        setContext(context.size ? context : undefined);
      }
      this.#token = {};
    }
    enterWith(store) {
      const context = new Map(getContext());
      context.set(this.#token, store);
      setContext(context);
    }
    withScope(store) {
      const previous = getContext();
      const token = this.#token;
      this.enterWith(store);
      let active = true;
      const dispose = () => {
        if (!active) return;
        active = false;
        this.#restore(previous, token);
      };
      return { dispose, [Symbol.dispose]: dispose };
    }
    run(store, callback, ...args) {
      validateCallback(callback);
      const previous = getContext();
      const token = this.#token;
      if (previous?.has(token) && Object.is(previous.get(token), store)) {
        return Reflect.apply(callback, undefined, args);
      }
      this.enterWith(store);
      try {
        return Reflect.apply(callback, undefined, args);
      } finally {
        this.#restore(previous, token);
      }
    }
    exit(callback, ...args) {
      return this.run(undefined, callback, ...args);
    }
    #restore(previous, token) {
      const context = new Map(getContext());
      context.delete(token);
      if (previous?.has(token)) context.set(this.#token, previous.get(token));
      else context.delete(this.#token);
      setContext(context.size ? context : undefined);
    }
    static bind(fn) { return AsyncResource.bind(fn); }
    static snapshot() { return AsyncResource.bind((fn, ...args) => fn(...args)); }
  }

  function runRejection(promise, context, callback) {
    const previous = current;
    current = promises.get(promise) ?? previous;
    try {
      return withContext(context, callback, undefined, []);
    } finally {
      current = previous;
    }
  }

  return {
    builtin: { AsyncLocalStorage, AsyncResource, createHook,
      executionAsyncId: () => current.id, triggerAsyncId: () => current.trigger,
      executionAsyncResource: () => current.resource },
    init, enter, run, destroy, flushDestroy, runRejection,
  };
})
