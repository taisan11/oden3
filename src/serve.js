(function (host, web, makeServerRequest, takeServerBody, serverResponseHeaders, serveWebSocket) {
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
    if (exchange.closed) return true;
    if (!(response instanceof Response) || response.status < 200) throw new TypeError('Expected an HTTP Response');
    const { id, head } = exchange;
    const buffered = !head ? takeServerBody(response) : undefined;
    if (buffered === undefined && !head && response.body) exchange.reader = response.body.getReader();
    const pairs = serverResponseHeaders(response.headers);
    const status = host('serve', 'respond', id, response.status, pairs, buffered ?? !!exchange.reader);
    exchange.sent = status !== 0;
    if (head) response.body?.cancel().catch(() => {});
    if (status === 2) {
      exchange.closed = true;
      return true;
    }
    if (exchange.reader) {
      if (exchange.sent) void stream(exchange);
      else release(exchange);
    }
    return false;
  }

  function release(exchange) {
    if (exchange.reader) {
      exchange.reader.cancel().catch(() => {});
      exchange.reader.releaseLock();
      exchange.reader = undefined;
    }
  }

  async function pending(exchange, result, active) {
    try {
      if (send(exchange, await result)) active.delete(exchange.id);
    } catch {
      await failed(exchange, active);
    }
  }

  async function failed(exchange, active) {
    try {
      if (!exchange.sent) {
        const status = host('serve', 'respond', exchange.id, 500, noHeaders, false);
        exchange.sent = status !== 0;
        if (status === 2) {
          exchange.closed = true;
          active.delete(exchange.id);
        }
      } else if (!exchange.closed) {
        await host('serve', 'error', exchange.id);
      }
    } finally {
      release(exchange);
    }
  }

  function respond(handler, id, metadata, flags, active, server, requests) {
    const exchange = new Exchange(id, (flags & 2) !== 0);
    try {
      const request = makeServerRequest(metadata, flags & 1 ? upload(id) : null, exchange);
      requests?.set(request, exchange);
      const result = handler(request, server);
      if (exchange.closed) {
        Promise.resolve(result).catch((error) => { void Promise.reject(error); });
        return;
      }
      if (result instanceof Response && !('then' in result)) {
        if (!send(exchange, result)) active.set(id, exchange);
        return;
      }
      if (result != null && Object.getPrototypeOf(result) === promisePrototype
          && !Object.hasOwn(result, 'constructor') && promisePrototype.constructor === Promise) {
        const fulfilled = host('serve', 'fulfilled', result);
        if (fulfilled !== result) {
          if (!send(exchange, fulfilled)) active.set(id, exchange);
          return;
        }
      }
      active.set(id, exchange);
      void pending(exchange, result, active);
    } catch {
      active.set(id, exchange);
      void failed(exchange, active);
    }
  }

  async function receive(id, handler, server, requests) {
    const active = new Map();
    for (;;) {
      const next = host('serve', 'next', id);
      const events = Array.isArray(next) ? next : await next;
      if (!events) return;
      const [incoming, closed] = events;
      for (let i = 0; i < incoming.length; i += 3) {
        respond(handler, incoming[i], incoming[i + 1], incoming[i + 2], active, server, requests);
      }
      if (closed) {
        for (const [id, disconnected] of closed) {
          const exchange = active.get(id);
          if (!exchange) continue;
          active.delete(id);
          try { exchange.close(disconnected); } catch (error) { void Promise.reject(error); }
        }
      }
    }
  }

  return function serve(options) {
    if (typeof options === 'function') options = { fetch: options };
    if (options === null || typeof options !== 'object') throw new TypeError('Expected server options or a handler');
    const { fetch: handler, port = 3000, hostname = '127.0.0.1', onListen, signal, websocket } = options;
    if (typeof handler !== 'function') throw new TypeError('Expected a fetch handler');
    if (!Number.isInteger(port) || port < 0 || port > 65535) throw new RangeError('Invalid port');
    if (typeof hostname !== 'string' || !hostname) throw new TypeError('Invalid hostname');
    if (onListen !== undefined && typeof onListen !== 'function') throw new TypeError('Expected an onListen callback');
    if (signal !== undefined && !(signal instanceof AbortSignal)) throw new TypeError('Expected an AbortSignal');
    if (websocket !== undefined && (websocket === null || typeof websocket !== 'object' ||
        ['open', 'message', 'close', 'drain'].some((event) => websocket[event] !== undefined && typeof websocket[event] !== 'function'))) {
      throw new TypeError('Expected WebSocket handlers');
    }

    const hostName = hostname.startsWith('[') && hostname.endsWith(']') ? hostname.slice(1, -1) : hostname;
    const urlHost = hostName.includes(':') ? '[' + hostName + ']' : hostName;
    const origin = new URL('http://' + urlHost);
    if (origin.username || origin.password || origin.pathname !== '/' || origin.search || origin.hash) throw new TypeError('Invalid hostname');
    const [id, boundPort, completion] = host('serve', 'start', hostName, port);
    const url = new URL(origin.origin + ':' + boundPort);
    const requests = websocket && new WeakMap();
    const stop = () => {
      host('serve', 'stop', id);
      return finished;
    };
    const server = { port: boundPort, hostname: hostName, url, stop, shutdown: stop, finished: undefined,
      upgrade(request, { data } = {}) {
        const exchange = requests?.get(request);
        if (!exchange || exchange.closed || exchange.sent) return false;
        const socket = host('serve', 'upgrade', exchange.id);
        if (socket === undefined) return false;
        requests.delete(request);
        exchange.sent = exchange.closed = true;
        serveWebSocket(socket, data, websocket);
        return true;
      },
    };
    const receiving = receive(id, handler, server, requests);
    const removeAbort = signal && !signal.aborted ? web.onAbort(signal, stop) : undefined;
    const finished = Promise.all([completion, receiving]).then(() => {}).finally(() => removeAbort?.());
    server.finished = finished;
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
