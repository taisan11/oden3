(function (invalidArgument, reportException, nextTick) {
  const channels = new Map();
  const active = new Set();
  const checkName = (name) => {
    if (typeof name !== 'string' && typeof name !== 'symbol') {
      throw invalidArgument('name', 'of type string or symbol', name);
    }
  };
  const checkCallback = (callback) => {
    if (typeof callback !== 'function') throw invalidArgument('fn', 'of type function', callback);
  };
  class Channel {
    #subscribers = [];
    #stores = new Map();
    constructor(name) {
      checkName(name);
      const existing = channels.get(name)?.deref();
      if (existing) return existing;
      this.name = name;
      const ref = new WeakRef(this);
      channels.set(name, ref);
      expired.register(this, { name, ref });
    }
    get hasSubscribers() { return this.#subscribers.length !== 0 || this.#stores.size !== 0; }
    #keepAlive() { if (this.hasSubscribers) active.add(this); else active.delete(this); }
    subscribe(fn) {
      checkCallback(fn);
      this.#subscribers.push(fn);
      this.#keepAlive();
    }
    unsubscribe(fn) {
      const index = this.#subscribers.indexOf(fn);
      if (index === -1) return false;
      this.#subscribers.splice(index, 1);
      this.#keepAlive();
      return true;
    }
    publish(message) {
      for (const fn of this.#subscribers.slice()) {
        try { fn(message, this.name); } catch (error) { nextTick(() => { throw error; }); }
      }
    }
    bindStore(store, transform) { this.#stores.set(store, transform); this.#keepAlive(); }
    unbindStore(store) {
      const removed = this.#stores.delete(store);
      this.#keepAlive();
      return removed;
    }
    runStores(message, fn, thisArg, ...args) {
      let run = () => {
        this.publish(message);
        return Reflect.apply(fn, thisArg, args);
      };
      for (const [store, transform] of this.#stores) {
        const next = run;
        run = () => {
          let value;
          try { value = transform ? transform(message) : message; }
          catch (error) { reportException(error); return next(); }
          return store.run(value, next);
        };
      }
      return run();
    }
  }
  const expired = new FinalizationRegistry(({ name, ref }) => {
    if (channels.get(name) === ref) channels.delete(name);
  });
  function channel(name) {
    return channels.get(name)?.deref() ?? new Channel(name);
  }
  function hasSubscribers(name) { return channels.get(name)?.deref()?.hasSubscribers ?? false; }
  function subscribe(name, fn) { channel(name).subscribe(fn); }
  function unsubscribe(name, fn) { return channel(name).unsubscribe(fn); }

  const events = ['start', 'end', 'asyncStart', 'asyncEnd', 'error'];
  class TracingChannel {
    constructor(nameOrChannels) {
      for (const event of events) {
        const value = typeof nameOrChannels === 'string'
          ? channel('tracing:' + nameOrChannels + ':' + event) : nameOrChannels?.[event];
        if (!(value instanceof Channel)) throw invalidArgument(event, 'an instance of Channel', value);
        this[event] = value;
      }
    }
    get hasSubscribers() { return events.some((event) => this[event].hasSubscribers); }
    subscribe(handlers) {
      for (const event of events) if (handlers[event] !== undefined) this[event].subscribe(handlers[event]);
    }
    unsubscribe(handlers) {
      let removed = true;
      for (const event of events) if (handlers[event] !== undefined) removed = this[event].unsubscribe(handlers[event]) && removed;
      return removed;
    }
    traceSync(fn, context = {}, thisArg, ...args) {
      if (!this.hasSubscribers) return Reflect.apply(fn, thisArg, args);
      return this.start.runStores(context, () => {
        try { return context.result = Reflect.apply(fn, thisArg, args); }
        catch (error) { context.error = error; this.error.publish(context); throw error; }
        finally { this.end.publish(context); }
      });
    }
    tracePromise(fn, context = {}, thisArg, ...args) {
      if (!this.hasSubscribers) return Reflect.apply(fn, thisArg, args);
      return this.start.runStores(context, () => {
        try {
          return Promise.resolve(Reflect.apply(fn, thisArg, args)).then(
            (result) => {
              context.result = result;
              return this.asyncStart.runStores(context, () => { this.asyncEnd.publish(context); return result; });
            },
            (error) => {
              context.error = error;
              this.error.publish(context);
              return this.asyncStart.runStores(context, () => { this.asyncEnd.publish(context); throw error; });
            },
          );
        } catch (error) { context.error = error; this.error.publish(context); throw error; }
        finally { this.end.publish(context); }
      });
    }
    traceCallback(fn, position = -1, context = {}, thisArg, ...args) {
      if (!this.hasSubscribers) return Reflect.apply(fn, thisArg, args);
      const callback = args.at(position);
      checkCallback(callback);
      const tracing = this;
      args[position < 0 ? args.length + position : position] = function (...cbArgs) {
        const [error, result] = cbArgs;
        if (error == null) context.result = result;
        else { context.error = error; tracing.error.publish(context); }
        return tracing.asyncStart.runStores(context, () => {
          try { return Reflect.apply(callback, this, cbArgs); }
          finally { tracing.asyncEnd.publish(context); }
        });
      };
      return this.start.runStores(context, () => {
        try { return Reflect.apply(fn, thisArg, args); }
        catch (error) { context.error = error; this.error.publish(context); throw error; }
        finally { this.end.publish(context); }
      });
    }
  }
  function tracingChannel(nameOrChannels) { return new TracingChannel(nameOrChannels); }
  return { Channel, TracingChannel, channel, hasSubscribers, subscribe, unsubscribe, tracingChannel };
})
