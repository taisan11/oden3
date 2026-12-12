(function (host, builtins) {
  'use strict';

  const { Duplex } = builtins.stream;
  const EventEmitter = builtins.events;
  const { setTimeout, clearTimeout } = builtins.timers;
  const isIP = (input) => typeof input === 'string' ? host('tcp', 'isIP', input) : 0;
  const address = ([address, port, family]) => ({ address, port, family });
  const portNumber = (port) => {
    if ((typeof port !== 'number' && typeof port !== 'string') ||
        (typeof port === 'string' && !port.trim()) ||
        !Number.isInteger(+port) || +port < 0 || +port > 65535) {
      throw Object.assign(new RangeError('Port must be between 0 and 65535'), { code: 'ERR_SOCKET_BAD_PORT' });
    }
    return +port;
  };
  const socketOptions = (port, hostname) =>
    port && typeof port === 'object' ? port : { port, host: hostname };

  class Socket extends Duplex {
    #id;
    #opening;
    #deadline;
    #timeout = 0;

    constructor(options = {}, accepted) {
      super({ allowHalfOpen: options.allowHalfOpen ?? false });
      this.connecting = false;
      if (accepted) this.#attach(accepted);
    }

    #attach([id, local, remote]) {
      this.#id = id;
      [this.localAddress, this.localPort, this.localFamily] = local;
      [this.remoteAddress, this.remotePort, this.remoteFamily] = remote;
    }

    connect(port, hostname, callback) {
      const options = socketOptions(port, typeof hostname === 'string' ? hostname : undefined);
      const listener = typeof hostname === 'function' ? hostname : callback;
      if (listener) this.once('connect', listener);
      const number = portNumber(options.port);
      const name = options.host ?? 'localhost';
      this.connecting = true;
      this.#opening = (async () => {
        try {
          const remote = options.lookup && !isIP(name) ?
            await new Promise((resolve, reject) => options.lookup(name, { all: true }, (error, result) =>
              error ? reject(error) : resolve(Array.isArray(result) ? result[0]?.address : result))) : name;
          const socket = await host('tcp', 'connect', remote, number);
          if (this.destroyed) { host('tcp', 'close', socket[0]); return; }
          this.#attach(socket);
          this.connecting = false;
          this.#activity();
          this.emit('connect');
        } catch (error) {
          this.connecting = false;
          this.destroy(error);
        }
      })();
      return this;
    }

    _read() {
      const read = async () => {
        await this.#opening;
        if (this.destroyed || this.#id === undefined) return;
        const data = await host('tcp', 'read', this.#id);
        if (this.destroyed) return;
        if (data !== null) this.#activity();
        this.push(data === null ? null : Buffer.from(data));
        if (data === null) this.read(0);
      };
      read().catch((error) => this.destroy(error));
    }

    _write(data, encoding, callback) {
      this.#write('write', data, callback);
    }

    _final(callback) { this.#write('end', undefined, callback); }

    #write(op, data, callback) {
      const write = async () => {
        await this.#opening;
        if (this.#id === undefined) throw Object.assign(new Error('Socket is closed'), { code: 'ERR_SOCKET_CLOSED' });
        await host('tcp', op, this.#id, data);
        this.#activity();
      };
      write().then(() => callback(), callback);
    }

    _destroy(error, callback) {
      clearTimeout(this.#deadline);
      this.connecting = false;
      if (this.#id !== undefined) {
        host('tcp', 'close', this.#id);
        this.#id = undefined;
      }
      callback(error);
    }

    #activity() {
      clearTimeout(this.#deadline);
      if (this.#timeout > 0) this.#deadline = setTimeout(() => this.emit('timeout'), this.#timeout);
    }

    address() { return address([this.localAddress, this.localPort, this.localFamily]); }

    setTimeout(timeout, callback) {
      this.#timeout = timeout;
      if (callback) this.once('timeout', callback);
      this.#activity();
      return this;
    }
  }

  class Server extends EventEmitter {
    #id;
    #address;
    #opening = false;
    #closing = false;
    #sockets = new Set();

    constructor(options, listener) {
      super();
      if (typeof options === 'function') [options, listener] = [undefined, options];
      this.allowHalfOpen = options?.allowHalfOpen ?? false;
      if (listener) this.on('connection', listener);
    }

    get listening() { return this.#id !== undefined; }

    listen(port, hostname, callback) {
      const options = socketOptions(port, typeof hostname === 'string' ? hostname : undefined);
      const listener = typeof hostname === 'function' ? hostname : callback;
      if (this.listening || this.#opening) {
        throw Object.assign(new Error('Server is already listening'), { code: 'ERR_SERVER_ALREADY_LISTEN' });
      }
      const number = portNumber(options.port ?? 0);
      if (listener) this.once('listening', listener);
      this.#opening = true;
      this.#closing = false;
      host('tcp', 'listen', options.host ?? '::', number).then(([id, addr]) => {
        this.#opening = false;
        if (this.#closing) {
          host('tcp', 'stop', id);
          this.#finishClose();
          return;
        }
        this.#id = id;
        this.#address = address(addr);
        this.#accept(id);
        this.emit('listening');
      }, (error) => {
        this.#opening = false;
        this.#finishClose();
        this.emit('error', error);
      });
      return this;
    }

    #accept(id) {
      host('tcp', 'accept', id).then((accepted) => {
        if (!accepted) return;
        if (this.#id !== id) { host('tcp', 'close', accepted[0]); return; }
        this.#accept(id);
        const socket = new Socket({ allowHalfOpen: this.allowHalfOpen }, accepted);
        this.#sockets.add(socket);
        socket.once('close', () => {
          this.#sockets.delete(socket);
          this.#finishClose();
        });
        this.emit('connection', socket);
        socket.read(0);
      }, (error) => this.emit('error', error));
    }

    address() { return this.#address ?? null; }

    close(callback) {
      if (callback) this.once('close', callback);
      this.#closing = true;
      if (this.#id !== undefined) {
        host('tcp', 'stop', this.#id);
        this.#id = undefined;
        this.#address = undefined;
      }
      this.#finishClose();
      return this;
    }

    #finishClose() {
      if (!this.#closing || this.#opening || this.#sockets.size) return;
      this.#closing = false;
      process.nextTick(() => this.emit('close'));
    }
  }

  const connect = (...args) => new Socket(socketOptions(args[0])).connect(...args);
  builtins.net = {
    Socket, Stream: Socket, Server, connect, createConnection: connect,
    createServer: (options, callback) => new Server(options, callback),
    isIP, isIPv4: (input) => isIP(input) === 4, isIPv6: (input) => isIP(input) === 6,
  };
})
