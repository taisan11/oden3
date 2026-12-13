(function (host, web, makeServerRequest, takeServerBody, serverResponseHeaders) {
  'use strict';

  function upload(id) {
    return new ReadableStream({
      type: 'bytes',
      async pull(controller) {
        const chunk = await host('serve', 'read', id);
        if (chunk === null) {
          controller.close();
          controller.byobRequest?.respond(0);
        } else {
          controller.enqueue(chunk);
        }
      },
      cancel() { host('serve', 'discard', id); },
    });
  }

  class Exchange {
    #controller;
    #aborted = false;
    closed = false;
    sent = false;
    reader;

    constructor(id, head) {
      this.id = id;
      this.head = head;
    }

    get signal() {
      if (!this.#controller) {
        this.#controller = new AbortController();
        if (this.#aborted) this.#controller.abort();
      }
      return this.#controller.signal;
    }

    close(disconnected) {
      this.closed = true;
      if (!this.sent || disconnected) {
        this.#aborted = true;
        this.#controller?.abort();
      }
      this.reader?.cancel().catch(() => {});
    }
  }

  const noHeaders = [];
  const promisePrototype = Promise.prototype;

  async function stream(exchange) {
    const { id, reader } = exchange;
    try {
      while (!exchange.closed) {
        const { done, value } = await reader.read();
        if (done || exchange.closed) break;
        if (value.byteLength && !await host('serve', 'write', id, value)) {
          reader.cancel().catch(() => {});
          break;
        }
      }
      host('serve', 'write', id, null);
    } catch {
      if (!exchange.closed) await host('serve', 'error', id);
      reader.cancel().catch(() => {});
    } finally {
      reader.releaseLock();
      exchange.reader = undefined;
    }
  }

  function send(exchange, response) {
    if (exchange.closed) return;
    if (!(response instanceof Response) || response.status < 200) throw new TypeError('Expected an HTTP Response');
    const { id, head } = exchange;
    const buffered = !head ? takeServerBody(response) : undefined;
    if (buffered === undefined && !head && response.body) exchange.reader = response.body.getReader();
    const pairs = serverResponseHeaders(response.headers);
    exchange.sent = host('serve', 'respond', id, response.status, pairs, buffered ?? !!exchange.reader);
    if (head) response.body?.cancel().catch(() => {});
    if (exchange.reader) {
      if (exchange.sent) void stream(exchange);
      else release(exchange);
    }
  }

  function release(exchange) {
    if (exchange.reader) {
      exchange.reader.cancel().catch(() => {});
      exchange.reader.releaseLock();
      exchange.reader = undefined;
    }
  }

  async function pending(exchange, result) {
    try { send(exchange, await result); }
    catch { await failed(exchange); }
  }

  async function failed(exchange) {
    try {
      if (!exchange.sent) exchange.sent = host('serve', 'respond', exchange.id, 500, noHeaders, false);
      else if (!exchange.closed) await host('serve', 'error', exchange.id);
    } finally {
      release(exchange);
    }
  }

  function respond(handler, [id, metadata, flags], active) {
    const exchange = new Exchange(id, (flags & 2) !== 0);
    active.set(id, exchange);
    try {
      const request = makeServerRequest(metadata, flags & 1 ? upload(id) : null, exchange);
      const result = handler(request);
      if (result instanceof Response && !('then' in result)) {
        send(exchange, result);
        return;
      }
      if (result != null && Object.getPrototypeOf(result) === promisePrototype
          && !Object.hasOwn(result, 'constructor') && promisePrototype.constructor === Promise) {
        const fulfilled = host('serve', 'fulfilled', result);
        if (fulfilled !== result) {
          send(exchange, fulfilled);
          return;
        }
      }
      void pending(exchange, result);
    } catch {
      void failed(exchange);
    }
  }

  async function receive(id, handler) {
    const active = new Map();
    for (;;) {
      const events = await host('serve', 'next', id);
      if (!events) return;
      const [requests, closed] = events;
      for (const request of requests) void respond(handler, request, active);
      for (const [id, disconnected] of closed) {
        const exchange = active.get(id);
        active.delete(id);
        try { exchange.close(disconnected); } catch (error) { void Promise.reject(error); }
      }
    }
  }

  return function serve(options) {
    if (typeof options === 'function') options = { fetch: options };
    if (options === null || typeof options !== 'object') throw new TypeError('Expected server options or a handler');
    const { fetch: handler, port = 3000, hostname = '127.0.0.1', onListen, signal } = options;
    if (typeof handler !== 'function') throw new TypeError('Expected a fetch handler');
    if (!Number.isInteger(port) || port < 0 || port > 65535) throw new RangeError('Invalid port');
    if (typeof hostname !== 'string' || !hostname) throw new TypeError('Invalid hostname');
    if (onListen !== undefined && typeof onListen !== 'function') throw new TypeError('Expected an onListen callback');
    if (signal !== undefined && !(signal instanceof AbortSignal)) throw new TypeError('Expected an AbortSignal');

    const hostName = hostname.startsWith('[') && hostname.endsWith(']') ? hostname.slice(1, -1) : hostname;
    const urlHost = hostName.includes(':') ? '[' + hostName + ']' : hostName;
    const origin = new URL('http://' + urlHost);
    if (origin.username || origin.password || origin.pathname !== '/' || origin.search || origin.hash) throw new TypeError('Invalid hostname');
    const [id, boundPort, completion] = host('serve', 'start', hostName, port);
    const url = new URL(origin.origin + ':' + boundPort);
    const receiving = receive(id, handler);
    const stop = () => {
      host('serve', 'stop', id);
      return finished;
    };
    const removeAbort = signal && !signal.aborted ? web.onAbort(signal, stop) : undefined;
    const finished = Promise.all([completion, receiving]).then(() => {}).finally(() => removeAbort?.());
    const server = { port: boundPort, hostname: hostName, url, stop, shutdown: stop, finished };
    if (signal?.aborted) stop();
    else {
      try { onListen?.({ hostname: hostName, port: boundPort }); }
      catch (error) {
        stop().catch(() => {});
        throw error;
      }
    }
    return server;
  };
})
