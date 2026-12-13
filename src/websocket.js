(function (host, web) {
  'use strict';

  const { Event, EventTarget, DOMException, Blob, TextEncoder } = web.globals;
  const { dispatchTrustedEvent, blobBytes } = web;
  const token = /^[!#$%&'*+.^_`|~0-9A-Za-z-]+$/;
  const encode = new TextEncoder();

  class MessageEvent extends Event {
    #data; #origin; #lastEventId; #source; #ports;
    constructor(type, init = {}) {
      super(type, init);
      if (!arguments.length) throw new TypeError('Event type is required');
      this.#data = init?.data ?? null;
      this.#origin = String(init?.origin ?? '');
      this.#lastEventId = String(init?.lastEventId ?? '');
      this.#source = init?.source ?? null;
      this.#ports = Object.freeze(Array.from(init?.ports ?? []));
    }
    get data() { return this.#data; }
    get origin() { return this.#origin; }
    get lastEventId() { return this.#lastEventId; }
    get source() { return this.#source; }
    get ports() { return this.#ports; }
  }

  class CloseEvent extends Event {
    #code; #reason; #wasClean;
    constructor(type, init = {}) {
      super(type, init);
      if (!arguments.length) throw new TypeError('Event type is required');
      this.#code = Number(init?.code ?? 0) & 0xffff;
      this.#reason = String(init?.reason ?? '');
      this.#wasClean = Boolean(init?.wasClean);
    }
    get code() { return this.#code; }
    get reason() { return this.#reason; }
    get wasClean() { return this.#wasClean; }
  }

  function payload(data) {
    if (data instanceof Blob) return ['binary', blobBytes(data)];
    if (ArrayBuffer.isView(data)) return ['binary', new Uint8Array(data.buffer, data.byteOffset, data.byteLength)];
    if (data instanceof ArrayBuffer) return ['binary', new Uint8Array(data)];
    return ['text', String(data)];
  }

  function closeArgs(code, reason, client) {
    if (code !== undefined) {
      code = Number(code) & 0xffff;
      const valid = client ? code === 1000 || code >= 3000 && code <= 4999 :
        code >= 1000 && code < 5000 && ![1004, 1005, 1006, 1015].includes(code) &&
          (code <= 1014 || code >= 3000);
      if (!valid) throw new DOMException('Invalid WebSocket close code', 'InvalidAccessError');
    }
    reason = reason === undefined ? '' : String(reason);
    if (encode.encode(reason).length > 123) throw new DOMException('WebSocket close reason exceeds 123 bytes', 'SyntaxError');
    return [code ?? (client && !reason ? 1005 : 1000), reason];
  }

  const handlers = new WeakMap();
  class WebSocket extends EventTarget {
    #id;
    #url;
    #origin;
    #state = 0;
    #protocol = '';
    #extensions = '';
    #buffered = 0;
    #binaryType = 'blob';

    constructor(input, protocols = []) {
      super();
      if (!arguments.length) throw new TypeError('WebSocket URL is required');
      let url = URL.parse(String(input));
      if (url?.protocol === 'http:' || url?.protocol === 'https:') {
        url = new URL(url.href.replace(/^http/, 'ws'));
      }
      if (!url || !['ws:', 'wss:'].includes(url.protocol) || url.href.includes('#') ||
          url.username || url.password) throw new DOMException('Invalid WebSocket URL', 'SyntaxError');
      protocols = typeof protocols === 'string' ? [protocols] : Array.from(protocols, String);
      if (new Set(protocols).size !== protocols.length || protocols.some((value) => !token.test(value))) {
        throw new DOMException('Invalid WebSocket subprotocol', 'SyntaxError');
      }
      this.#url = url.href;
      this.#origin = url.origin;
      this.#id = host('websocket', 'connect', this.#url, protocols);
      void this.#receive();
    }

    get url() { return this.#url; }
    get readyState() { return this.#state; }
    get protocol() { return this.#protocol; }
    get extensions() { return this.#extensions; }
    get bufferedAmount() { return this.#buffered; }
    get binaryType() { return this.#binaryType; }
    set binaryType(value) {
      value = String(value);
      if (value === 'blob' || value === 'arraybuffer') this.#binaryType = value;
    }

    send(data) {
      if (!arguments.length) throw new TypeError('WebSocket data is required');
      const [type, value] = payload(data);
      if (this.#state === 0) throw new DOMException('WebSocket is connecting', 'InvalidStateError');
      this.#buffered += type === 'text' ? encode.encode(value).length : value.byteLength;
      if (this.#state === 1) host('websocket', type, this.#id, value);
    }

    close(code, reason) {
      const [status, text] = closeArgs(code, reason, true);
      if (this.#state >= 2) return;
      const connecting = this.#state === 0;
      this.#state = 2;
      if (connecting) host('websocket', 'abort', this.#id);
      else host('websocket', 'close', this.#id, status, text);
    }

    async #receive() {
      for (;;) {
        const [event, a, b, c] = await host('websocket', 'next', this.#id);
        if (event === 'open' && this.#state === 0) {
          this.#state = 1;
          this.#protocol = a;
          this.#extensions = b;
          dispatchTrustedEvent(this, new Event('open'));
        } else if ((event === 'text' || event === 'binary') && this.#state === 1) {
          const data = event === 'text' ? a : this.#binaryType === 'arraybuffer' ? a.buffer : new Blob([a]);
          dispatchTrustedEvent(this, new MessageEvent('message', { data, origin: this.#origin }));
        } else if (event === 'sent') this.#buffered -= a;
        else if (event === 'close') {
          this.#state = 3;
          if (!c) dispatchTrustedEvent(this, new Event('error'));
          dispatchTrustedEvent(this, new CloseEvent('close', { code: a, reason: b, wasClean: c }));
          return;
        }
      }
    }
  }

  for (const [name, value] of Object.entries({ CONNECTING: 0, OPEN: 1, CLOSING: 2, CLOSED: 3 })) {
    Object.defineProperty(WebSocket, name, { value, enumerable: true });
    Object.defineProperty(WebSocket.prototype, name, { value, enumerable: true });
  }
  for (const type of ['open', 'message', 'error', 'close']) {
    Object.defineProperty(WebSocket.prototype, 'on' + type, {
      configurable: true, enumerable: true,
      get() { return handlers.get(this)?.[type]?.value ?? null; },
      set(value) {
        let record = handlers.get(this);
        if (!record) handlers.set(this, record = Object.create(null));
        if (typeof value !== 'function') {
          if (record[type]) this.removeEventListener(type, record[type].listener);
          delete record[type];
        } else if (record[type]) record[type].value = value;
        else {
          const listener = (event) => record[type]?.value.call(this, event);
          record[type] = { value, listener };
          this.addEventListener(type, listener);
        }
      },
    });
  }

  function serve(id, data, handlers) {
    const highWaterMark = 64 * 1024;
    let readyState = 0;
    let buffered = 0;
    let backpressured = false;
    const socket = {
      data,
      get readyState() { return readyState; },
      getBufferedAmount() { return buffered; },
      send(value) {
        if (readyState !== 1) return 0;
        const [type, bytes] = payload(value);
        const size = type === 'text' ? encode.encode(bytes).length : bytes.byteLength;
        if (!host('websocket', type, id, bytes)) return 0;
        buffered += size;
        if (buffered >= highWaterMark) backpressured = true;
        return backpressured ? -1 : size;
      },
      close(code, reason) {
        const [status, text] = closeArgs(code, reason, false);
        if (readyState !== 1) return;
        readyState = 2;
        host('websocket', 'close', id, status, text);
      },
    };
    async function receive() {
      for (;;) {
        const [event, a, b] = await host('websocket', 'next', id);
        try {
          if (event === 'open') {
            readyState = 1;
            handlers.open?.(socket);
          } else if (event === 'text' || event === 'binary') {
            if (readyState === 1) handlers.message?.(socket, a);
          } else if (event === 'sent') {
            buffered -= a;
            if (!buffered && backpressured) {
              backpressured = false;
              if (readyState === 1) handlers.drain?.(socket);
            }
          } else if (event === 'close') {
            readyState = 3;
            handlers.close?.(socket, a, b);
            return;
          }
        } catch (error) {
          host('websocket', 'abort', id);
          queueMicrotask(() => { throw error; });
          if (readyState === 3) return;
        }
      }
    }
    void receive();
  }

  return { globals: { WebSocket, MessageEvent, CloseEvent }, serve };
})
