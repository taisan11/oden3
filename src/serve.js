(function (host, web, makeServerRequest, takeServerBody) {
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

  class RequestAbort {
    #controller;
    #aborted = false;

    get signal() {
      if (!this.#controller) {
        this.#controller = new AbortController();
        if (this.#aborted) this.#controller.abort();
      }
      return this.#controller.signal;
    }

    abort() {
      this.#aborted = true;
      this.#controller?.abort();
    }
  }

  async function respond(handler, [id, url, method, headers, hasBody], active) {
    const controller = new RequestAbort();
    let reader;
    let closed = false;
    let sent = false;
    active.set(id, (disconnected) => {
      closed = true;
      if (!sent || disconnected) controller.abort();
      reader?.cancel().catch(() => {});
    });
    try {
      const request = makeServerRequest(url, method, headers, hasBody ? upload(id) : null, controller);
      const response = await handler(request);
      if (closed) return;
      if (!(response instanceof Response) || response.status < 200) throw new TypeError('Expected an HTTP Response');
      const buffered = method !== 'HEAD' ? takeServerBody(response) : undefined;
      if (buffered === undefined && response.body && method !== 'HEAD') reader = response.body.getReader();
      const pairs = Array.from(response.headers, ([name, value]) => [
        name, typeof value === 'string' ? value : Buffer.from(value, 'latin1'),
      ]);
      sent = host('serve', 'respond', id, response.status, pairs, buffered ?? !!reader);
      if (method === 'HEAD') response.body?.cancel().catch(() => {});
      if (!sent) {
        reader?.cancel().catch(() => {});
        return;
      }
      if (reader) {
        while (!closed) {
          const { done, value } = await reader.read();
          if (done || closed) break;
          if (value.byteLength && !await host('serve', 'write', id, value)) {
            reader.cancel().catch(() => {});
            break;
          }
        }
        host('serve', 'write', id, null);
      }
    } catch {
      if (!sent) sent = host('serve', 'respond', id, 500, [], false);
      else if (!closed) await host('serve', 'error', id);
      reader?.cancel().catch(() => {});
    } finally {
      reader?.releaseLock();
      reader = undefined;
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
        const finish = active.get(id);
        active.delete(id);
        try { finish(disconnected); } catch (error) { void Promise.reject(error); }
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
