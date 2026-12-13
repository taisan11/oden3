(function installNetwork(host, builtins, invalidArgumentValue) {
  const { EventEmitter } = builtins.events ? { EventEmitter: builtins.events } : {};
  const { process } = builtins;

  // --- node:domain ---
  class Domain extends EventEmitter {
    constructor() {
      super();
      this.members = [];
      this._stack = [];
    }
    enter() {
      this._stack.push(process.domain);
      process.domain = this;
    }
    exit() {
      if (process.domain === this) {
        process.domain = this._stack.length ? this._stack.pop() : null;
      }
    }
    run(fn, ...args) {
      this.enter();
      try {
        return fn.apply(this, args);
      } catch (err) {
        if (this.listenerCount('error') > 0) {
          this.emit('error', err);
        } else {
          throw err;
        }
      } finally {
        this.exit();
      }
    }
    bind(cb) {
      const self = this;
      return function (...args) {
        return self.run(() => cb.apply(this, args));
      };
    }
    intercept(cb) {
      const self = this;
      return function (err, ...args) {
        if (err) {
          self.emit('error', err);
          return;
        }
        return self.run(() => cb.apply(this, args));
      };
    }
    add(ee) {
      if (!this.members.includes(ee)) this.members.push(ee);
    }
    remove(ee) {
      const idx = this.members.indexOf(ee);
      if (idx !== -1) this.members.splice(idx, 1);
    }
  }
  process.domain = null;
  const domain = {
    Domain,
    create: () => new Domain(),
    createDomain: () => new Domain(),
    get active() { return process.domain; },
  };
  builtins.domain = domain;

  function withDomain(cb) {
    const active = process.domain;
    if (!active) return cb;
    return function (...args) {
      return active.run(() => cb.apply(this, args));
    };
  }

  // --- IP helpers (shared by dns & net) ---
  function isIPv4(input) {
    if (typeof input !== 'string') return false;
    const parts = input.split('.');
    if (parts.length !== 4) return false;
    for (const part of parts) {
      if (!/^(0|[1-9]\d{0,2})$/.test(part)) return false;
      if (Number(part) > 255) return false;
    }
    return true;
  }

  function expandIPv6(input) {
    if (typeof input !== 'string' || !input.includes(':')) return null;
    const zoneIdx = input.indexOf('%');
    const addr = zoneIdx >= 0 ? input.slice(0, zoneIdx) : input;
    const doubleColon = addr.indexOf('::');
    if (doubleColon !== -1 && addr.indexOf('::', doubleColon + 2) !== -1) return null;
    let left = [];
    let right = [];
    if (doubleColon !== -1) {
      const l = addr.slice(0, doubleColon);
      const r = addr.slice(doubleColon + 2);
      left = l ? l.split(':') : [];
      right = r ? r.split(':') : [];
    } else {
      left = addr.split(':');
    }
    // Handle embedded IPv4 in last group
    const lastArr = right.length ? right : left;
    if (lastArr.length && lastArr[lastArr.length - 1].includes('.')) {
      const v4 = lastArr.pop();
      if (!isIPv4(v4)) return null;
      const octets = v4.split('.').map(Number);
      lastArr.push(((octets[0] << 8) | octets[1]).toString(16));
      lastArr.push(((octets[2] << 8) | octets[3]).toString(16));
    }
    const groups = [];
    if (doubleColon !== -1) {
      const missing = 8 - (left.length + right.length);
      if (missing < 1) return null;
      groups.push(...left, ...new Array(missing).fill('0'), ...right);
    } else {
      if (left.length !== 8) return null;
      groups.push(...left);
    }
    if (groups.length !== 8) return null;
    for (const g of groups) {
      if (!/^[0-9a-fA-F]{1,4}$/.test(g)) return null;
    }
    return groups.map((g) => g.padStart(4, '0').toLowerCase());
  }

  function isIPv6(input) {
    return expandIPv6(input) !== null;
  }

  function isIP(input) {
    if (isIPv4(input)) return 4;
    if (isIPv6(input)) return 6;
    return 0;
  }

  function ipToArpa(ip) {
    if (isIPv4(ip)) {
      return ip.split('.').reverse().join('.') + '.in-addr.arpa';
    }
    const groups = expandIPv6(ip);
    if (groups) {
      return groups.join('').split('').reverse().join('.') + '.ip6.arpa';
    }
    const err = new Error(`getHostByAddr EINVAL ${ip}`);
    err.code = 'EINVAL';
    err.errno = 'EINVAL';
    err.syscall = 'getHostByAddr';
    err.hostname = ip;
    throw err;
  }

  // --- node:dns & node:dns/promises ---
  const dnsConstants = host('dns', 'constants');
  const VALID_RRTYPES = new Set([
    'A', 'AAAA', 'ANY', 'CAA', 'CNAME', 'MX', 'NAPTR', 'NS', 'PTR', 'SOA', 'SRV', 'TLSA', 'TXT',
  ]);
  const VALID_ORDERS = new Set(['verbatim', 'ipv4first', 'ipv6first']);
  let defaultResultOrder = 'verbatim';
  let defaultServers = host('dns', 'systemServers');

  function invalidArgValue(name, value, reason) {
    const detail = reason ? `. ${reason}` : '';
    const err = new TypeError(`The argument '${name}' is invalid${detail}. Received ${JSON.stringify(value)}`);
    err.code = 'ERR_INVALID_ARG_VALUE';
    return err;
  }

  function setDefaultResultOrder(order) {
    if (!VALID_ORDERS.has(order)) {
      throw invalidArgValue('dnsOrder', order, "must be one of: 'verbatim', 'ipv4first', 'ipv6first'");
    }
    defaultResultOrder = order;
  }

  function getDefaultResultOrder() {
    return defaultResultOrder;
  }

  function validateLookupOptions(options) {
    let family = 0;
    let hints = 0;
    let all = false;
    let order = defaultResultOrder;
    if (options === undefined || options === null) {
      return { family, hints, all, order };
    }
    if (typeof options === 'number') {
      if (options !== 0 && options !== 4 && options !== 6) {
        throw invalidArgValue('family', options, 'must be one of: 0, 4, 6');
      }
      return { family: options, hints, all, order };
    }
    if (typeof options !== 'object') {
      throw Object.assign(
        new TypeError(`The "options" argument must be of type object or number. Received type ${typeof options}`),
        { code: 'ERR_INVALID_ARG_TYPE' },
      );
    }
    if (options.family !== undefined) {
      if (options.family === 0 || options.family === 4 || options.family === 6) {
        family = options.family;
      } else if (options.family === 'IPv4') {
        family = 4;
      } else if (options.family === 'IPv6') {
        family = 6;
      } else {
        throw invalidArgValue('options.family', options.family, "must be one of: 0, 4, 6, 'IPv4', 'IPv6'");
      }
    }
    if (options.hints !== undefined) {
      if (typeof options.hints !== 'number') {
        throw Object.assign(
          new TypeError(`The "options.hints" property must be of type number. Received type ${typeof options.hints}`),
          { code: 'ERR_INVALID_ARG_TYPE' },
        );
      }
      hints = options.hints | 0;
    }
    if (options.all !== undefined) {
      if (typeof options.all !== 'boolean') {
        throw Object.assign(
          new TypeError(`The "options.all" property must be of type boolean. Received type ${typeof options.all}`),
          { code: 'ERR_INVALID_ARG_TYPE' },
        );
      }
      all = options.all;
    }
    if (options.order !== undefined) {
      if (!VALID_ORDERS.has(options.order)) {
        throw invalidArgValue('options.order', options.order, "must be one of: 'verbatim', 'ipv4first', 'ipv6first'");
      }
      order = options.order;
    } else if (options.verbatim !== undefined) {
      order = options.verbatim ? 'verbatim' : 'ipv4first';
    }
    return { family, hints, all, order };
  }

  function validateRrtype(rrtype) {
    if (rrtype === undefined) return 'A';
    if (typeof rrtype !== 'string') {
      const err = new TypeError(
        `The "rrtype" argument must be of type string. Received type ${typeof rrtype} (${rrtype})`,
      );
      err.code = 'ERR_INVALID_ARG_TYPE';
      throw err;
    }
    if (!VALID_RRTYPES.has(rrtype)) {
      const err = new TypeError(`The argument 'rrtype' is invalid. Received '${rrtype}'`);
      err.code = 'ERR_INVALID_ARG_VALUE';
      throw err;
    }
    return rrtype;
  }

  function normalizeTlsaRecords(records) {
    // Rust returns Uint8Array for TLSA data; Node returns ArrayBuffer
    for (const r of records) {
      if (r && r.data && r.data instanceof Uint8Array) {
        r.data = r.data.buffer.slice(r.data.byteOffset, r.data.byteOffset + r.data.byteLength);
      }
    }
    return records;
  }

  function resolvePromise(hostname, rrtype, ttl, isReverse, servers) {
    if (typeof hostname !== 'string') {
      const err = new TypeError(
        `The "hostname" argument must be of type string. Received type ${typeof hostname}`,
      );
      err.code = 'ERR_INVALID_ARG_TYPE';
      throw err;
    }
    const p = host('dns', 'resolve', hostname, rrtype, Boolean(ttl), Boolean(isReverse), servers);
    if (rrtype === 'TLSA' || rrtype === 'ANY') {
      return p.then((res) => (Array.isArray(res) ? normalizeTlsaRecords(res) : res));
    }
    return p;
  }

  function lookupPromise(hostname, options) {
    if (hostname && typeof hostname !== 'string') {
      const err = new TypeError(
        `The "hostname" argument must be of type string. Received type ${typeof hostname}`,
      );
      err.code = 'ERR_INVALID_ARG_TYPE';
      throw err;
    }
    const { family, hints, all, order } = validateLookupOptions(options);
    if (!hostname) {
      return Promise.resolve(all ? [] : { address: null, family: family === 6 ? 6 : 4 });
    }
    return host('dns', 'lookup', hostname, family, hints, order).then((list) => (all ? list : list[0]));
  }

  function lookupServicePromise(address, port) {
    if (typeof address !== 'string') {
      throw Object.assign(new TypeError('The "address" argument must be of type string'), { code: 'ERR_INVALID_ARG_TYPE' });
    }
    if (typeof port !== 'number' || !Number.isInteger(port) || port < 0 || port > 65535) {
      throw invalidArgumentValue('port', port);
    }
    return host('dns', 'lookupService', address, port);
  }

  class PromisesResolver {
    constructor() {
      this._servers = null;
    }
    getServers() {
      return (this._servers ?? defaultServers).slice();
    }
    setServers(servers) {
      if (!Array.isArray(servers)) {
        throw Object.assign(new TypeError('The "servers" argument must be an instance of Array'), { code: 'ERR_INVALID_ARG_TYPE' });
      }
      this._servers = servers.map(String);
    }
    cancel() {}
    _effectiveServers() {
      return this._servers ?? defaultServers;
    }
    resolve(hostname, rrtype) {
      const type = validateRrtype(rrtype);
      return resolvePromise(hostname, type, false, false, this._effectiveServers());
    }
    resolve4(hostname, options) {
      return resolvePromise(hostname, 'A', Boolean(options?.ttl), false, this._effectiveServers());
    }
    resolve6(hostname, options) {
      return resolvePromise(hostname, 'AAAA', Boolean(options?.ttl), false, this._effectiveServers());
    }
    resolveAny(hostname) { return resolvePromise(hostname, 'ANY', false, false, this._effectiveServers()); }
    resolveCaa(hostname) { return resolvePromise(hostname, 'CAA', false, false, this._effectiveServers()); }
    resolveCname(hostname) { return resolvePromise(hostname, 'CNAME', false, false, this._effectiveServers()); }
    resolveMx(hostname) { return resolvePromise(hostname, 'MX', false, false, this._effectiveServers()); }
    resolveNaptr(hostname) { return resolvePromise(hostname, 'NAPTR', false, false, this._effectiveServers()); }
    resolveNs(hostname) { return resolvePromise(hostname, 'NS', false, false, this._effectiveServers()); }
    resolvePtr(hostname) { return resolvePromise(hostname, 'PTR', false, false, this._effectiveServers()); }
    resolveSoa(hostname) { return resolvePromise(hostname, 'SOA', false, false, this._effectiveServers()); }
    resolveSrv(hostname) { return resolvePromise(hostname, 'SRV', false, false, this._effectiveServers()); }
    resolveTlsa(hostname) { return resolvePromise(hostname, 'TLSA', false, false, this._effectiveServers()); }
    resolveTxt(hostname) { return resolvePromise(hostname, 'TXT', false, false, this._effectiveServers()); }
    reverse(ip) {
      let arpa;
      try {
        arpa = ipToArpa(ip);
      } catch (err) {
        return Promise.reject(err);
      }
      return resolvePromise(arpa, 'PTR', false, true, this._effectiveServers());
    }
  }

  class CallbackResolver {
    constructor() {
      this._inner = new PromisesResolver();
    }
    getServers() { return this._inner.getServers(); }
    setServers(servers) { this._inner.setServers(servers); }
    cancel() {}
    _wrap(promise, callback) {
      if (typeof callback !== 'function') {
        throw Object.assign(new TypeError('The "callback" argument must be of type function'), { code: 'ERR_INVALID_ARG_TYPE' });
      }
      const cb = withDomain(callback);
      const req = {};
      promise.then(
        (res) => { process.nextTick(() => cb(null, res)); },
        (err) => { process.nextTick(() => cb(err)); },
      );
      return req;
    }
    resolve(hostname, rrtype, callback) {
      if (typeof rrtype === 'function') {
        callback = rrtype;
        rrtype = undefined;
      }
      return this._wrap(this._inner.resolve(hostname, rrtype), callback);
    }
    resolve4(hostname, options, callback) {
      if (typeof options === 'function') { callback = options; options = undefined; }
      return this._wrap(this._inner.resolve4(hostname, options), callback);
    }
    resolve6(hostname, options, callback) {
      if (typeof options === 'function') { callback = options; options = undefined; }
      return this._wrap(this._inner.resolve6(hostname, options), callback);
    }
    resolveAny(hostname, callback) { return this._wrap(this._inner.resolveAny(hostname), callback); }
    resolveCaa(hostname, callback) { return this._wrap(this._inner.resolveCaa(hostname), callback); }
    resolveCname(hostname, callback) { return this._wrap(this._inner.resolveCname(hostname), callback); }
    resolveMx(hostname, callback) { return this._wrap(this._inner.resolveMx(hostname), callback); }
    resolveNaptr(hostname, callback) { return this._wrap(this._inner.resolveNaptr(hostname), callback); }
    resolveNs(hostname, callback) { return this._wrap(this._inner.resolveNs(hostname), callback); }
    resolvePtr(hostname, callback) { return this._wrap(this._inner.resolvePtr(hostname), callback); }
    resolveSoa(hostname, callback) { return this._wrap(this._inner.resolveSoa(hostname), callback); }
    resolveSrv(hostname, callback) { return this._wrap(this._inner.resolveSrv(hostname), callback); }
    resolveTlsa(hostname, callback) { return this._wrap(this._inner.resolveTlsa(hostname), callback); }
    resolveTxt(hostname, callback) { return this._wrap(this._inner.resolveTxt(hostname), callback); }
    reverse(ip, callback) { return this._wrap(this._inner.reverse(ip), callback); }
  }

  const defaultPromisesResolver = new PromisesResolver();
  const defaultCallbackResolver = new CallbackResolver();
  defaultCallbackResolver._inner = defaultPromisesResolver;

  const dnsPromises = {
    Resolver: PromisesResolver,
    lookup: lookupPromise,
    lookupService: lookupServicePromise,
    getServers: () => defaultServers.slice(),
    setServers: (servers) => {
      if (!Array.isArray(servers)) {
        throw Object.assign(new TypeError('The "servers" argument must be an instance of Array'), { code: 'ERR_INVALID_ARG_TYPE' });
      }
      defaultServers = servers.map(String);
    },
    getDefaultResultOrder,
    setDefaultResultOrder,
    resolve: (h, r) => defaultPromisesResolver.resolve(h, r),
    resolve4: (h, o) => defaultPromisesResolver.resolve4(h, o),
    resolve6: (h, o) => defaultPromisesResolver.resolve6(h, o),
    resolveAny: (h) => defaultPromisesResolver.resolveAny(h),
    resolveCaa: (h) => defaultPromisesResolver.resolveCaa(h),
    resolveCname: (h) => defaultPromisesResolver.resolveCname(h),
    resolveMx: (h) => defaultPromisesResolver.resolveMx(h),
    resolveNaptr: (h) => defaultPromisesResolver.resolveNaptr(h),
    resolveNs: (h) => defaultPromisesResolver.resolveNs(h),
    resolvePtr: (h) => defaultPromisesResolver.resolvePtr(h),
    resolveSoa: (h) => defaultPromisesResolver.resolveSoa(h),
    resolveSrv: (h) => defaultPromisesResolver.resolveSrv(h),
    resolveTlsa: (h) => defaultPromisesResolver.resolveTlsa(h),
    resolveTxt: (h) => defaultPromisesResolver.resolveTxt(h),
    reverse: (ip) => defaultPromisesResolver.reverse(ip),
  };

  function dnsLookup(hostname, options, callback) {
    if (typeof options === 'function') {
      callback = options;
      options = undefined;
    }
    if (typeof callback !== 'function') {
      throw Object.assign(new TypeError('The "callback" argument must be of type function'), { code: 'ERR_INVALID_ARG_TYPE' });
    }
    const { all } = validateLookupOptions(options);
    const cb = withDomain(callback);
    const req = {};
    lookupPromise(hostname, options).then(
      (res) => {
        if (all) {
          process.nextTick(() => cb(null, res));
        } else {
          process.nextTick(() => cb(null, res.address, res.family));
        }
      },
      (err) => { process.nextTick(() => cb(err)); },
    );
    return req;
  }

  function dnsLookupService(address, port, callback) {
    if (typeof callback !== 'function') {
      throw Object.assign(new TypeError('The "callback" argument must be of type function'), { code: 'ERR_INVALID_ARG_TYPE' });
    }
    const cb = withDomain(callback);
    const req = {};
    lookupServicePromise(address, port).then(
      (res) => { process.nextTick(() => cb(null, res.hostname, res.service)); },
      (err) => { process.nextTick(() => cb(err)); },
    );
    return req;
  }

  const dnsCodes = {
    NODATA: 'ENODATA',
    FORMERR: 'EFORMERR',
    SERVFAIL: 'ESERVFAIL',
    NOTFOUND: 'ENOTFOUND',
    NOTIMP: 'ENOTIMP',
    REFUSED: 'EREFUSED',
    BADQUERY: 'EBADQUERY',
    BADNAME: 'EBADNAME',
    BADFAMILY: 'EBADFAMILY',
    BADRESP: 'EBADRESP',
    CONNREFUSED: 'ECONNREFUSED',
    TIMEOUT: 'ETIMEOUT',
    EOF: 'EOF',
    FILE: 'EFILE',
    NOMEM: 'ENOMEM',
    DESTRUCTION: 'EDESTRUCTION',
    BADSTR: 'EBADSTR',
    BADFLAGS: 'EBADFLAGS',
    NONAME: 'ENONAME',
    BADHINTS: 'EBADHINTS',
    NOTINITIALIZED: 'ENOTINITIALIZED',
    LOADIPHLPAPI: 'ELOADIPHLPAPI',
    ADDRGETNETWORKPARAMS: 'EADDRGETNETWORKPARAMS',
    CANCELLED: 'ECANCELLED',
  };

  const dns = {
    ...dnsCodes,
    ADDRCONFIG: dnsConstants.ADDRCONFIG,
    V4MAPPED: dnsConstants.V4MAPPED,
    ALL: dnsConstants.ALL,
    Resolver: CallbackResolver,
    promises: dnsPromises,
    lookup: dnsLookup,
    lookupService: dnsLookupService,
    getServers: dnsPromises.getServers,
    setServers: dnsPromises.setServers,
    getDefaultResultOrder,
    setDefaultResultOrder,
    resolve: (h, r, c) => defaultCallbackResolver.resolve(h, r, c),
    resolve4: (h, o, c) => defaultCallbackResolver.resolve4(h, o, c),
    resolve6: (h, o, c) => defaultCallbackResolver.resolve6(h, o, c),
    resolveAny: (h, c) => defaultCallbackResolver.resolveAny(h, c),
    resolveCaa: (h, c) => defaultCallbackResolver.resolveCaa(h, c),
    resolveCname: (h, c) => defaultCallbackResolver.resolveCname(h, c),
    resolveMx: (h, c) => defaultCallbackResolver.resolveMx(h, c),
    resolveNaptr: (h, c) => defaultCallbackResolver.resolveNaptr(h, c),
    resolveNs: (h, c) => defaultCallbackResolver.resolveNs(h, c),
    resolvePtr: (h, c) => defaultCallbackResolver.resolvePtr(h, c),
    resolveSoa: (h, c) => defaultCallbackResolver.resolveSoa(h, c),
    resolveSrv: (h, c) => defaultCallbackResolver.resolveSrv(h, c),
    resolveTlsa: (h, c) => defaultCallbackResolver.resolveTlsa(h, c),
    resolveTxt: (h, c) => defaultCallbackResolver.resolveTxt(h, c),
    reverse: (ip, c) => defaultCallbackResolver.reverse(ip, c),
  };

  builtins.dns = dns;
  builtins['dns/promises'] = dnsPromises;

  // --- node:net ---
  const { Buffer } = builtins.buffer;
  const { Duplex } = builtins.stream;

  let defaultAutoSelectFamily = true;
  let defaultAutoSelectFamilyAttemptTimeout = 250;

  function getDefaultAutoSelectFamily() { return defaultAutoSelectFamily; }
  function setDefaultAutoSelectFamily(val) {
    if (typeof val !== 'boolean') {
      throw Object.assign(new TypeError('The "value" argument must be of type boolean'), { code: 'ERR_INVALID_ARG_TYPE' });
    }
    defaultAutoSelectFamily = val;
  }
  function getDefaultAutoSelectFamilyAttemptTimeout() { return defaultAutoSelectFamilyAttemptTimeout; }
  function setDefaultAutoSelectFamilyAttemptTimeout(val) {
    if (typeof val !== 'number' || val < 10) {
      throw invalidArgValue('value', val, 'must be >= 10');
    }
    defaultAutoSelectFamilyAttemptTimeout = val;
  }

  function interleaveAddresses(list) {
    if (list.length <= 1) return list.slice();
    const firstFamily = list[0].family;
    const same = [];
    const other = [];
    for (const item of list) {
      if (item.family === firstFamily) same.push(item);
      else other.push(item);
    }
    const out = [];
    const maxLen = Math.max(same.length, other.length);
    for (let i = 0; i < maxLen; i++) {
      if (i < same.length) out.push(same[i]);
      if (i < other.length) out.push(other[i]);
    }
    return out;
  }

  function normalizeConnectArgs(args) {
    let options = {};
    let cb;
    if (args.length === 0) return [options, cb];
    const first = args[0];
    if (first !== null && typeof first === 'object') {
      options = { ...first };
      if (typeof args[1] === 'function') cb = args[1];
    } else if (typeof first === 'number' || (typeof first === 'string' && /^\d+$/.test(first))) {
      options.port = Number(first);
      if (typeof args[1] === 'string') {
        options.host = args[1];
        if (typeof args[2] === 'function') cb = args[2];
      } else if (typeof args[1] === 'function') {
        cb = args[1];
      }
    } else if (typeof first === 'string') {
      options.path = first;
      if (typeof args[1] === 'function') cb = args[1];
    }
    return [options, cb];
  }

  function keepAliveDelay(value) {
    return Math.min(0xffffffff, Math.max(0, Math.floor(Number(value) / 1000) * 1000 || 0));
  }

  class Socket extends Duplex {
    constructor(options = {}) {
      super({ allowHalfOpen: Boolean(options?.allowHalfOpen), highWaterMark: options?.highWaterMark });
      this.connecting = false;
      this.pending = true;
      this.localAddress = undefined;
      this.localPort = undefined;
      this.localFamily = undefined;
      this.remoteAddress = undefined;
      this.remotePort = undefined;
      this.remoteFamily = undefined;
      this.autoSelectFamilyAttemptedAddresses = [];
      this._id = null;
      this._refed = true;
      this._timeoutMs = 0;
      this._timeoutHandle = null;
      this._pendingAttempts = new Set();
      this._attemptTimer = null;
      this._queuedWrites = [];
      this._reading = false;
      this._noDelay = options?.noDelay;
      this._keepAlive = options?.keepAlive;
      this._keepAliveDelay = keepAliveDelay(options?.keepAliveInitialDelay);
    }

    address() {
      if (this.localAddress === undefined) return {};
      return {
        address: this.localAddress,
        family: this.localFamily,
        port: this.localPort,
      };
    }

    setTimeout(msecs, callback) {
      if (typeof callback === 'function') {
        this.once('timeout', callback);
      }
      this._clearTimeout();
      this._timeoutMs = Number(msecs) || 0;
      if (this._timeoutMs > 0 && !this.destroyed) {
        this._timeoutHandle = globalThis.setTimeout(() => {
          this._timeoutHandle = null;
          if (!this.destroyed) {
            this.emit('timeout');
          }
        }, this._timeoutMs);
      }
      return this;
    }

    _resetTimeout() {
      if (this._timeoutMs > 0 && !this.destroyed) {
        this.setTimeout(this._timeoutMs);
      }
    }

    _clearTimeout() {
      if (this._timeoutHandle !== null) {
        globalThis.clearTimeout(this._timeoutHandle);
        this._timeoutHandle = null;
      }
    }

    ref() {
      this._refed = true;
      if (this._id !== null) host('net', 'setRef', this._id, true);
      return this;
    }

    unref() {
      this._refed = false;
      if (this._id !== null) host('net', 'setRef', this._id, false);
      return this;
    }

    setNoDelay(enable = true) {
      this._noDelay = Boolean(enable);
      if (this._id !== null) host('net', 'setNoDelay', this._id, this._noDelay);
      return this;
    }

    setKeepAlive(enable = false, initialDelay = 0) {
      this._keepAlive = Boolean(enable);
      this._keepAliveDelay = keepAliveDelay(initialDelay);
      if (this._id !== null) host('net', 'setKeepAlive', this._id, this._keepAlive, this._keepAliveDelay);
      return this;
    }

    _applyTcpOptions() {
      if (this._noDelay !== undefined) this.setNoDelay(this._noDelay);
      if (this._keepAlive !== undefined) this.setKeepAlive(this._keepAlive, this._keepAliveDelay);
    }

    _cancelAllAttempts(exceptId) {
      if (this._attemptTimer !== null) {
        globalThis.clearTimeout(this._attemptTimer);
        this._attemptTimer = null;
      }
      for (const id of this._pendingAttempts) {
        if (id !== exceptId) {
          host('net', 'cancelConnect', id);
        }
      }
      this._pendingAttempts.clear();
    }

    _attachConnection(info) {
      this._initConnection(info);
      this._transportReady();
    }

    _initConnection(info) {
      this._id = info.id;
      this.localAddress = info.localAddress;
      this.localPort = info.localPort;
      this.localFamily = info.localFamily;
      this.remoteAddress = info.remoteAddress;
      this.remotePort = info.remotePort;
      this.remoteFamily = info.remoteFamily;
      this._applyTcpOptions();
      if (!this._refed) {
        host('net', 'setRef', this._id, false);
      }
      this._resetTimeout();
    }

    _transportReady(emitConnect = true) {
      this.connecting = false;
      this.pending = false;
      if (emitConnect) this.emit('connect');
      if (!this.destroyed) {
        this.emit('ready');
      }
      // Flush queued writes
      const queued = this._queuedWrites;
      this._queuedWrites = [];
      const writes = [];
      for (const [data, cb] of queued) {
        if (this.destroyed || this._id === null) {
          cb(new Error('Socket is closed'));
        } else {
          writes.push(this._send(data, cb));
        }
      }
      if (this._pendingFinal) {
        const finalCb = this._pendingFinal;
        this._pendingFinal = null;
        const sockId = this._id;
        Promise.all(writes).then(() => {
          if (!this.destroyed && this._id === sockId) {
            this._final(finalCb);
          } else {
            finalCb();
          }
        });
      }
      if (!this.destroyed && this._id !== null) {
        this._startReading();
      }
    }

    _startReading() {
      if (this._reading || this.destroyed || this._id === null || this._tlsDetach) return;
      this._reading = true;
      const id = this._id;
      const pump = () => {
        if (this.destroyed || this._id !== id) {
          this._reading = false;
          return;
        }
        const read = this._readJob = host('net', 'read', id);
        read.then(
          (chunk) => {
            this._readJob = undefined;
            if (this.destroyed || this._id !== id || this._tlsDetach) {
              this._reading = false;
              return;
            }
            if (chunk === null) {
              this._reading = false;
              this.push(null);
              this.read(0);
              if (!this.allowHalfOpen && !this.destroyed) {
                this.end();
              }
              return;
            }
            this._resetTimeout();
            if (this.push(Buffer.from(chunk.buffer, chunk.byteOffset, chunk.byteLength))) {
              pump();
            } else {
              this._reading = false;
            }
          },
          (err) => {
            this._readJob = undefined;
            this._reading = false;
            if (!this.destroyed && this._id === id && !this._tlsDetach) {
              this.destroy(err);
            }
          },
        );
      };
      pump();
    }

    async _detachForTls() {
      const id = this._id;
      const state = this._readableState;
      if (id === null || this._tlsDetach || this.destroyed || this.writableEnded ||
          this.writableLength || state.decoder) {
        throw new Error('TLS requires a TCP socket without pending writes or text decoding');
      }
      this._tlsDetach = true;
      this.pause();
      let pending;
      if (this._readJob) {
        host('net', 'stopRead', id);
        pending = await this._readJob;
      }
      if (this.destroyed || this._id !== id) throw new Error('TCP socket closed before the TLS handshake');
      let prefix;
      if (state.length) {
        prefix = state.buffer.concat(state.length);
        state.buffer.clear();
        state.length = 0;
      }
      if (pending?.length) prefix = prefix ? Buffer.concat([prefix, pending]) : pending;
      this._id = null;
      return [id, prefix];
    }

    _read() {
      if (!this._reading && !this.destroyed && this._id !== null) {
        this._startReading();
      }
    }

    _write(chunk, encoding, callback) {
      const buf = Buffer.isBuffer(chunk) ? chunk : Buffer.from(chunk, encoding);
      this._writeData(buf, callback);
    }

    _writev(chunks, callback) {
      const buffers = chunks.map(({ chunk, encoding }) =>
        Buffer.isBuffer(chunk) ? chunk : Buffer.from(chunk, encoding));
      this._writeData(buffers, callback);
    }

    _writeData(data, callback) {
      if (this.destroyed || this._tlsDetach) {
        callback(new Error('Socket is closed'));
        return;
      }
      if (this._id === null) {
        this._queuedWrites.push([data, callback]);
        return;
      }
      this._send(data, callback);
    }

    _send(data, callback) {
      return host('net', Array.isArray(data) ? 'writev' : 'write', this._id, data).then(() => {
        this._resetTimeout();
        callback();
      }, callback);
    }

    _final(callback) {
      if (this._id !== null && !this._tlsDetach) {
        host('net', 'shutdown', this._id).then(() => callback(), () => callback());
      } else if (this.connecting && !this.destroyed) {
        this._pendingFinal = callback;
      } else {
        callback();
      }
    }

    _destroy(err, callback) {
      this._clearTimeout();
      this._cancelAllAttempts(null);
      this.connecting = false;
      if (this._id !== null) {
        const id = this._id;
        this._id = null;
        host('net', 'destroy', id);
      }
      const queued = this._queuedWrites;
      this._queuedWrites = [];
      for (const [, cb] of queued) {
        cb(err || new Error('Socket is closed'));
      }
      if (this._pendingFinal) {
        const finalCb = this._pendingFinal;
        this._pendingFinal = null;
        finalCb(err);
      }
      callback(err);
    }

    _connectSingle(address, port, family) {
      if (this.destroyed) return;
      this.emit('connectionAttempt', address, port, family);
      if (this.destroyed) return;
      const { attemptId, promise } = host('net', 'connect', address, port, this._refed);
      this._pendingAttempts.add(attemptId);
      promise.then(
        (info) => {
          this._pendingAttempts.delete(attemptId);
          if (!info || this.destroyed) {
            if (info) host('net', 'destroy', info.id);
            return;
          }
          this._attachConnection(info);
        },
        (err) => {
          this._pendingAttempts.delete(attemptId);
          if (this.destroyed) return;
          this.emit('connectionAttemptFailed', address, port, family, err);
          if (!this.destroyed) {
            this.destroy(err);
          }
        },
      );
    }

    _connectAutoSelectFamily(addresses, port, attemptTimeout) {
      const ordered = interleaveAddresses(addresses);
      this.autoSelectFamilyAttemptedAddresses = [];
      const errors = [];
      let nextIndex = 0;
      let inFlight = 0;
      let settled = false;

      const finishIfAllFailed = () => {
        if (settled || this.destroyed) return;
        if (inFlight === 0 && nextIndex >= ordered.length) {
          settled = true;
          this._cancelAllAttempts(null);
          const agg = new AggregateError(errors, '');
          if (errors.length > 0) agg.code = errors[0].code;
          this.destroy(agg);
        }
      };

      const startNext = () => {
        if (settled || this.destroyed || nextIndex >= ordered.length) return;
        const entry = ordered[nextIndex++];
        const addr = entry.address;
        const fam = entry.family || isIP(addr) || 4;
        const isLast = nextIndex >= ordered.length;
        this.autoSelectFamilyAttemptedAddresses.push(`${addr}:${port}`);
        this.emit('connectionAttempt', addr, port, fam);
        if (settled || this.destroyed) return;

        const { attemptId, promise } = host('net', 'connect', addr, port, this._refed);
        this._pendingAttempts.add(attemptId);
        inFlight++;

        let myTimer = null;
        let timedOut = false;
        if (!isLast) {
          myTimer = globalThis.setTimeout(() => {
            if (this._attemptTimer === myTimer) this._attemptTimer = null;
            myTimer = null;
            if (settled || this.destroyed) return;
            timedOut = true;
            this._pendingAttempts.delete(attemptId);
            host('net', 'cancelConnect', attemptId);
            inFlight--;
            this.emit('connectionAttemptTimeout', addr, port, fam);
            if (!settled && !this.destroyed) {
              startNext();
            }
          }, attemptTimeout);
          this._attemptTimer = myTimer;
        }

        promise.then(
          (info) => {
            if (timedOut) {
              if (info) host('net', 'destroy', info.id);
              return;
            }
            this._pendingAttempts.delete(attemptId);
            inFlight--;
            if (myTimer !== null) {
              globalThis.clearTimeout(myTimer);
              if (this._attemptTimer === myTimer) this._attemptTimer = null;
              myTimer = null;
            }
            if (!info || settled || this.destroyed) {
              if (info) host('net', 'destroy', info.id);
              return;
            }
            settled = true;
            this._cancelAllAttempts(attemptId);
            this._attachConnection(info);
          },
          (err) => {
            if (timedOut) return;
            this._pendingAttempts.delete(attemptId);
            inFlight--;
            if (myTimer !== null) {
              globalThis.clearTimeout(myTimer);
              if (this._attemptTimer === myTimer) this._attemptTimer = null;
              myTimer = null;
            }
            if (settled || this.destroyed) return;
            errors.push(err);
            this.emit('connectionAttemptFailed', addr, port, fam, err);
            if (!settled && !this.destroyed) {
              if (nextIndex < ordered.length && this._attemptTimer === null) {
                startNext();
              } else {
                finishIfAllFailed();
              }
            }
          },
        );
      };

      startNext();
    }

    connect(...args) {
      const [options, cb] = normalizeConnectArgs(args);
      if (typeof cb === 'function') {
        this.once('connect', cb);
      }
      const port = Number(options.port);
      const hostname = options.host || 'localhost';
      this._connectHost = hostname;
      const family = options.family || 0;
      const autoSelectFamily = options.autoSelectFamily ?? defaultAutoSelectFamily;
      const attemptTimeout = Math.max(
        10,
        options.autoSelectFamilyAttemptTimeout ?? defaultAutoSelectFamilyAttemptTimeout,
      );
      const lookupFn = options.lookup || dns.lookup;

      if (options.noDelay !== undefined) this._noDelay = options.noDelay;
      if (options.keepAlive !== undefined) this._keepAlive = options.keepAlive;
      if (options.keepAliveInitialDelay !== undefined) this._keepAliveDelay = keepAliveDelay(options.keepAliveInitialDelay);
      this.connecting = true;
      this.pending = true;

      const ipFamily = isIP(hostname);
      if (ipFamily !== 0) {
        process.nextTick(() => this._connectSingle(hostname, port, ipFamily));
        return this;
      }

      if (autoSelectFamily && family === 0) {
        const lookupOpts = { all: true, family: 0, hints: options.hints || 0 };
        lookupFn(hostname, lookupOpts, (err, addresses, fam) => {
          if (this.destroyed) return;
          if (err) {
            this.destroy(err);
            return;
          }
          let list;
          if (Array.isArray(addresses)) {
            list = addresses;
          } else {
            list = [{ address: addresses, family: fam || isIP(addresses) || 4 }];
          }
          if (list.length === 0) {
            const e = new Error(`getaddrinfo ENOTFOUND ${hostname}`);
            e.code = 'ENOTFOUND';
            this.destroy(e);
            return;
          }
          if (list.length === 1) {
            this.emit('lookup', null, list[0].address, list[0].family, hostname);
            this._connectSingle(list[0].address, port, list[0].family || isIP(list[0].address) || 4);
          } else {
            this._connectAutoSelectFamily(list, port, attemptTimeout);
          }
        });
      } else {
        const lookupOpts = { family, hints: options.hints || 0 };
        lookupFn(hostname, lookupOpts, (err, address, fam) => {
          if (this.destroyed) return;
          this.emit('lookup', err, address, fam, hostname);
          if (err) {
            this.destroy(err);
            return;
          }
          this._connectSingle(address, port, fam || isIP(address) || 4);
        });
      }
      return this;
    }
  }

  class Server extends EventEmitter {
    #connections = 0;

    constructor(options, connectionListener) {
      super();
      if (typeof options === 'function') {
        connectionListener = options;
        options = {};
      }
      this._options = options || {};
      if (typeof connectionListener === 'function') {
        this.on('connection', connectionListener);
      }
      this._id = null;
      this._address = null;
      this._refed = true;
      this.listening = false;
    }

    address() {
      return this._address;
    }

    listen(...args) {
      let port = 0;
      let hostAddr = '';
      let cb;
      if (args[0] && typeof args[0] === 'object') {
        port = Number(args[0].port) || 0;
        if (args[0].host) hostAddr = args[0].host;
        if (typeof args[1] === 'function') cb = args[1];
      } else {
        if (typeof args[0] === 'number' || (typeof args[0] === 'string' && Number(args[0]) >= 0)) {
          port = Number(args[0]);
        }
        if (typeof args[1] === 'string') {
          hostAddr = args[1];
          if (typeof args[2] === 'function') cb = args[2];
        } else if (typeof args[1] === 'function') {
          cb = args[1];
        }
      }
      if (this.listening || this._id !== null) {
        throw Object.assign(new Error('Listen method has been called more than once without closing.'), {
          code: 'ERR_SERVER_ALREADY_LISTEN',
        });
      }
      if (!Number.isInteger(port) || port < 0 || port > 65535) {
        throw Object.assign(new RangeError('options.port must be an integer between 0 and 65535'), {
          code: 'ERR_SOCKET_BAD_PORT',
        });
      }
      if (typeof cb === 'function') this.once('listening', cb);
      const info = host('net', 'listen', hostAddr, port, this._tlsConfig);
      this._id = info.id;
      this._address = { address: info.address, family: info.family, port: info.port };
      this.listening = true;
      if (!this._refed) host('net', 'setServerRef', this._id, false);
      process.nextTick(() => {
        if (this.listening) this.emit('listening');
      });
      this._acceptLoop();
      return this;
    }

    _acceptLoop() {
      const serverId = this._id;
      const next = () => {
        if (!this.listening || this._id !== serverId) return;
        host('net', 'accept', serverId).then(
          (batch) => {
            if (!batch) return;
            const [connections, error] = batch;
            for (const info of connections) {
              if (!this.listening || this._id !== serverId) {
                host('net', 'destroy', info.id);
                continue;
              }
              this._acceptSocket(info);
            }
            if (error) {
              if (this.listening && this._id === serverId) this.emit('error', error);
              return;
            }
            next();
          },
          (err) => {
            if (this.listening && this._id === serverId) {
              this.emit('error', err);
            }
          },
        );
      };
      next();
    }

    _acceptSocket(info) {
      const socket = this._makeSocket();
      socket._id = info.id;
      socket.connecting = false;
      socket.pending = false;
      socket.localAddress = info.localAddress;
      socket.localPort = info.localPort;
      socket.localFamily = info.localFamily;
      socket.remoteAddress = info.remoteAddress;
      socket.remotePort = info.remotePort;
      socket.remoteFamily = info.remoteFamily;
      socket._applyTcpOptions();
      const pause = this._options.pauseOnConnect;
      if (pause) socket.pause();
      this.#connections++;
      socket.once('close', () => {
        this.#connections--;
        this.#emitCloseIfDrained();
      });
      this.emit('connection', socket);
      if (!pause && !socket.destroyed && socket._id !== null) {
        socket._startReading();
      }
    }

    _makeSocket() {
      return new Socket(this._options);
    }

    close(cb) {
      if (typeof cb === 'function') this.once('close', cb);
      if (this._id !== null) {
        const id = this._id;
        this._id = null;
        this.listening = false;
        host('net', 'closeServer', id);
        this.#emitCloseIfDrained();
      }
      return this;
    }

    #emitCloseIfDrained() {
      if (this._id === null && this.#connections === 0) {
        process.nextTick(() => this.emit('close'));
      }
    }

    ref() {
      this._refed = true;
      if (this._id !== null) host('net', 'setServerRef', this._id, true);
      return this;
    }

    unref() {
      this._refed = false;
      if (this._id !== null) host('net', 'setServerRef', this._id, false);
      return this;
    }
  }

  function createConnection(...args) {
    const [options, cb] = normalizeConnectArgs(args);
    const socket = new Socket(options);
    return socket.connect(options, cb);
  }

  function createServer(options, connectionListener) {
    return new Server(options, connectionListener);
  }

  const net = {
    Socket,
    Server,
    Stream: Socket,
    connect: createConnection,
    createConnection,
    createServer,
    isIP,
    isIPv4,
    isIPv6,
    getDefaultAutoSelectFamily,
    setDefaultAutoSelectFamily,
    getDefaultAutoSelectFamilyAttemptTimeout,
    setDefaultAutoSelectFamilyAttemptTimeout,
  };
  builtins.net = net;

  // --- node:dgram ---
  class DgramSocket extends EventEmitter {
    constructor(type, listener) {
      super();
      let opts;
      if (typeof type === 'string') {
        opts = { type };
      } else if (type && typeof type === 'object') {
        opts = type;
      } else {
        throw invalidArgValue('type', type, "must be 'udp4' or 'udp6'");
      }
      if (opts.type !== 'udp4' && opts.type !== 'udp6') {
        throw invalidArgValue('type', opts.type, "must be 'udp4' or 'udp6'");
      }
      this._type = opts.type;
      this._family = opts.type === 'udp6' ? 6 : 4;
      this._reuseAddr = Boolean(opts.reuseAddr);
      this._lookup = typeof opts.lookup === 'function' ? opts.lookup : dns.lookup;
      this._id = host('dgram', 'create', this._family, this._reuseAddr);
      this._bound = false;
      this._closed = false;
      this._connected = false;
      this._remote = null;
      this._refed = true;
      this._receiving = false;
      if (typeof listener === 'function') {
        this.on('message', listener);
      }
    }

    _startRecv() {
      if (this._receiving || this._closed || !this._bound) return;
      this._receiving = true;
      const loop = () => {
        if (this._closed || this._id === null) {
          this._receiving = false;
          return;
        }
        host('dgram', 'recv', this._id).then(
          (pkt) => {
            if (pkt === null || this._closed) {
              this._receiving = false;
              return;
            }
            const buf = Buffer.from(pkt.data);
            const rinfo = {
              address: pkt.address,
              family: pkt.family,
              port: pkt.port,
              size: pkt.size,
            };
            this.emit('message', buf, rinfo);
            if (!this._closed) loop();
            else this._receiving = false;
          },
          (err) => {
            this._receiving = false;
            if (!this._closed) this.emit('error', err);
          },
        );
      };
      loop();
    }

    _ensureBoundSync() {
      if (this._bound || this._closed) return;
      host('dgram', 'bind', this._id, '', 0);
      this._bound = true;
      if (!this._refed) host('dgram', 'setRef', this._id, false);
      this.emit('listening');
      this._startRecv();
    }

    bind(port, address, callback) {
      let bindPort = 0;
      let bindAddr = '';
      let cb;
      if (port && typeof port === 'object') {
        bindPort = Number(port.port) || 0;
        bindAddr = port.address || '';
        if (typeof address === 'function') cb = address;
      } else {
        if (typeof port === 'function') {
          cb = port;
        } else {
          if (port !== undefined && port !== null) bindPort = Number(port) || 0;
          if (typeof address === 'function') {
            cb = address;
          } else {
            if (typeof address === 'string') bindAddr = address;
            if (typeof callback === 'function') cb = callback;
          }
        }
      }
      if (typeof cb === 'function') this.once('listening', cb);
      const doBind = (ip) => {
        if (this._closed) return;
        try {
          host('dgram', 'bind', this._id, ip, bindPort);
          this._bound = true;
          if (!this._refed) host('dgram', 'setRef', this._id, false);
          process.nextTick(() => {
            if (!this._closed) {
              this.emit('listening');
              this._startRecv();
            }
          });
        } catch (err) {
          process.nextTick(() => {
            if (!this._closed) this.emit('error', err);
          });
        }
      };
      if (bindAddr && !isIP(bindAddr)) {
        this._lookup(bindAddr, { family: this._family }, (err, ip) => {
          if (err) {
            if (!this._closed) this.emit('error', err);
            return;
          }
          doBind(ip);
        });
      } else {
        doBind(bindAddr);
      }
      return this;
    }

    connect(port, address, callback) {
      if (typeof address === 'function') {
        callback = address;
        address = undefined;
      }
      const targetAddr = address || (this._family === 6 ? '::1' : '127.0.0.1');
      const onErr = (err) => {
        if (this._closed) return;
        if (typeof callback === 'function') callback(err);
        else this.emit('error', err);
      };
      const doConnect = (ip) => {
        if (this._closed) return;
        try {
          const wasBound = this._bound;
          const peer = host('dgram', 'connect', this._id, ip, Number(port) || 0);
          this._bound = true;
          this._connected = true;
          this._remote = peer;
          if (!this._refed) host('dgram', 'setRef', this._id, false);
          process.nextTick(() => {
            if (!this._closed) {
              if (!wasBound) this.emit('listening');
              if (typeof callback === 'function') callback();
              this.emit('connect');
              this._startRecv();
            }
          });
        } catch (err) {
          process.nextTick(() => onErr(err));
        }
      };
      if (!isIP(targetAddr)) {
        this._lookup(targetAddr, { family: this._family }, (err, ip) => {
          if (err) {
            onErr(err);
            return;
          }
          doConnect(ip);
        });
      } else {
        doConnect(targetAddr);
      }
    }

    send(msg, offset, length, port, address, callback) {
      let buf;
      if (Array.isArray(msg)) {
        buf = Buffer.concat(msg.map((m) => (typeof m === 'string' ? Buffer.from(m) : Buffer.from(m))));
        callback = port;
        address = length;
        port = offset;
      } else {
        const raw = typeof msg === 'string' ? Buffer.from(msg) : Buffer.from(msg);
        if (typeof offset === 'number' && typeof length === 'number') {
          buf = raw.subarray(offset, offset + length);
        } else {
          buf = raw;
          callback = port;
          address = length;
          port = offset;
        }
      }
      if (typeof port === 'function') {
        callback = port;
        port = 0;
        address = '';
      } else if (typeof address === 'function') {
        callback = address;
        address = '';
      }
      if (this._closed) {
        const err = Object.assign(new Error('Not running'), { code: 'ERR_SOCKET_DGRAM_NOT_RUNNING' });
        if (typeof callback === 'function') process.nextTick(() => callback(err));
        else process.nextTick(() => this.emit('error', err));
        return;
      }
      try {
        this._ensureBoundSync();
      } catch (err) {
        if (typeof callback === 'function') process.nextTick(() => callback(err));
        else process.nextTick(() => this.emit('error', err));
        return;
      }
      const doSend = (ip) => {
        if (this._closed) return;
        host('dgram', 'send', this._id, buf, Number(port) || 0, ip).then(
          (bytesSent) => {
            if (typeof callback === 'function') callback(null, bytesSent);
          },
          (err) => {
            if (typeof callback === 'function') callback(err);
            else this.emit('error', err);
          },
        );
      };
      if (this._connected && !address && !port) {
        doSend('');
      } else {
        const target = address || (this._family === 6 ? '::1' : '127.0.0.1');
        if (!isIP(target)) {
          this._lookup(target, { family: this._family }, (err, ip) => {
            if (err) {
              if (typeof callback === 'function') callback(err);
              else this.emit('error', err);
              return;
            }
            doSend(ip);
          });
        } else {
          doSend(target);
        }
      }
    }

    address() {
      if (this._closed) throw Object.assign(new Error('Not running'), { code: 'ERR_SOCKET_DGRAM_NOT_RUNNING' });
      return host('dgram', 'address', this._id);
    }

    remoteAddress() {
      if (!this._connected || !this._remote) {
        throw Object.assign(new Error('Not connected'), { code: 'ERR_SOCKET_DGRAM_NOT_CONNECTED' });
      }
      return this._remote;
    }

    close(callback) {
      if (this._closed) return this;
      this._closed = true;
      if (typeof callback === 'function') this.once('close', callback);
      if (this._id !== null) {
        host('dgram', 'close', this._id);
        this._id = null;
      }
      process.nextTick(() => this.emit('close'));
      return this;
    }

    ref() {
      this._refed = true;
      if (this._id !== null) host('dgram', 'setRef', this._id, true);
      return this;
    }

    unref() {
      this._refed = false;
      if (this._id !== null) host('dgram', 'setRef', this._id, false);
      return this;
    }

    setBroadcast(flag) {
      host('dgram', 'setBroadcast', this._id, flag ? 1 : 0);
    }

    setTTL(ttl) {
      if (typeof ttl !== 'number' || ttl < 1 || ttl > 255) {
        throw invalidArgValue('ttl', ttl, 'must be between 1 and 255');
      }
      host('dgram', 'setTTL', this._id, ttl);
      return ttl;
    }

    setMulticastTTL(ttl) {
      if (typeof ttl !== 'number' || ttl < 0 || ttl > 255) {
        throw invalidArgValue('ttl', ttl, 'must be between 0 and 255');
      }
      host('dgram', 'setMulticastTTL', this._id, ttl);
      return ttl;
    }

    setMulticastLoopback(flag) {
      host('dgram', 'setMulticastLoopback', this._id, flag ? 1 : 0);
      return Boolean(flag);
    }

    setMulticastInterface(iface) {
      host('dgram', 'setMulticastInterface', this._id, String(iface));
    }

    addMembership(multicastAddress, multicastInterface) {
      if (!multicastAddress) {
        throw Object.assign(new Error('Multicast address must be specified'), { code: 'ERR_MISSING_ARGS' });
      }
      host('dgram', 'addMembership', this._id, String(multicastAddress), multicastInterface ?? undefined);
    }

    dropMembership(multicastAddress, multicastInterface) {
      if (!multicastAddress) {
        throw Object.assign(new Error('Multicast address must be specified'), { code: 'ERR_MISSING_ARGS' });
      }
      host('dgram', 'dropMembership', this._id, String(multicastAddress), multicastInterface ?? undefined);
    }

    addSourceSpecificMembership(sourceAddress, groupAddress, multicastInterface) {
      host('dgram', 'addSourceSpecificMembership', this._id, String(sourceAddress), String(groupAddress), multicastInterface ?? undefined);
    }

    dropSourceSpecificMembership(sourceAddress, groupAddress, multicastInterface) {
      host('dgram', 'dropSourceSpecificMembership', this._id, String(sourceAddress), String(groupAddress), multicastInterface ?? undefined);
    }
  }

  function createDgramSocket(type, listener) {
    return new DgramSocket(type, listener);
  }

  builtins.dgram = {
    Socket: DgramSocket,
    createSocket: createDgramSocket,
  };

  // --- node:tls ---
  function alpnProtocols(protocols) {
    if (protocols === undefined) return [];
    if (Array.isArray(protocols)) return protocols.map((value) => Buffer.from(value));
    const wire = Buffer.from(protocols);
    const result = [];
    for (let offset = 0; offset < wire.length;) {
      const length = wire[offset++];
      if (!length || offset + length > wire.length) throw new TypeError('Invalid ALPNProtocols');
      result.push(wire.subarray(offset, offset + length));
      offset += length;
    }
    return result;
  }

  function pemList(value) {
    return value === undefined ? undefined : (Array.isArray(value) ? value : [value]).map((pem) => Buffer.from(pem));
  }

  function rejectUnsupportedTlsOptions(options, unsupported) {
    for (const name of unsupported) {
      if (options[name] !== undefined) throw new TypeError('Unsupported TLS option: ' + name);
    }
  }

  const unsupportedClientOptions = ['key', 'cert', 'pfx', 'checkServerIdentity', 'secureContext', 'minVersion', 'maxVersion'];

  class TLSSocket extends Socket {
    constructor(socket, options = {}) {
      super(options);
      this.encrypted = true;
      this.authorized = false;
      this.authorizationError = null;
      this.alpnProtocol = null;
      this.servername = null;
      this._tlsPending = true;
      this._tlsOptions = options;
      if (options.timeout !== undefined) this.setTimeout(options.timeout);
      if (socket != null) {
        rejectUnsupportedTlsOptions(options, unsupportedClientOptions);
        if (!(socket instanceof Socket) || socket.encrypted) throw new TypeError('Expected a TCP socket');
        const failed = (error) => this.destroy(error);
        const closed = () => {
          if (this._id === null && !this.destroyed) this.destroy(new Error('TCP socket closed before the TLS handshake'));
        };
        const adopt = () => {
          if (this.destroyed) return;
          socket._detachForTls().then(([id, prefix]) => {
            if (this.destroyed) {
              host('net', 'destroy', id);
              return;
            }
            this._attachConnection({
              id,
              localAddress: socket.localAddress,
              localPort: socket.localPort,
              localFamily: socket.localFamily,
              remoteAddress: socket.remoteAddress,
              remotePort: socket.remotePort,
              remoteFamily: socket.remoteFamily,
            }, socket._connectHost, prefix);
          }, failed);
        };
        this.connecting = socket._id === null && !socket.destroyed;
        socket.once('error', failed);
        socket.once('close', closed);
        this.once('close', () => {
          socket.removeListener('connect', adopt);
          socket.removeListener('error', failed);
          socket.removeListener('close', closed);
          socket.destroy();
        });
        if (this.connecting) socket.once('connect', adopt);
        else process.nextTick(adopt);
      }
    }

    _attachConnection(info, wrappedHost, prefix) {
      this._initConnection(info);
      const options = this._tlsOptions;
      this.servername = options.servername || null;
      let config;
      try {
        const name = options.servername || options.host || wrappedHost || this._connectHost;
        if (!name) throw new TypeError('A TLS server name is required for this TCP socket');
        config = {
          name,
          sni: Boolean(options.servername),
          ca: pemList(options.ca), crl: pemList(options.crl), rejectUnauthorized: options.rejectUnauthorized,
          alpn: alpnProtocols(options.ALPNProtocols),
        };
      } catch (error) {
        this.destroy(error);
        return;
      }
      this._startTls(config, undefined, prefix);
      if (!this.destroyed) this.emit('connect');
    }

    connect(...args) {
      const [options, callback] = normalizeTlsArgs(args);
      this._tlsOptions = { ...this._tlsOptions, ...options, host: options.host || this._tlsOptions.host || 'localhost' };
      rejectUnsupportedTlsOptions(this._tlsOptions, unsupportedClientOptions);
      if (typeof callback === 'function') this.once('secureConnect', callback);
      return super.connect(this._tlsOptions);
    }

    _startTls(config, server, prefix) {
      const failed = (error) => {
        if (this.destroyed) return;
        if (server) {
          try { server.emit('tlsClientError', error, this); }
          finally { this.destroy(); }
        } else this.destroy(error);
      };
      try {
        host('net', 'startTls', this._id, config, server?._handshakeTimeout ?? 120000, prefix).then(
          (peer) => {
            if (!peer || this.destroyed) return;
            this.alpnProtocol = peer.alpn ?? false;
            this.servername = peer.servername ?? this.servername;
            this.authorizationError = peer.authorizationError ?? null;
            this.authorized = !server && !this.authorizationError;
            this._peerCertificate = peer.certificate;
            process.nextTick(() => {
              if (this.destroyed) return;
              this._tlsPending = false;
              this._applyTcpOptions();
              this.connecting = false;
              this.pending = false;
              if (server) server.emit('secureConnection', this);
              else this.emit('secureConnect');
              if (!this.destroyed) this._transportReady(false);
            });
          },
          (error) => process.nextTick(failed, error),
        );
      } catch (error) {
        process.nextTick(failed, error);
      }
    }

    _startReading() {
      if (!this._tlsPending) super._startReading();
    }

    _writeData(data, callback) {
      if (this._tlsPending && !this.destroyed) this._queuedWrites.push([data, callback]);
      else super._writeData(data, callback);
    }

    _final(callback) {
      if (this._tlsPending && !this.destroyed) this._pendingFinal = callback;
      else if (this._id !== null) host('net', 'shutdown', this._id).then(() => callback(), callback);
      else super._final(callback);
    }

    getPeerCertificate() {
      if (this.destroyed) return null;
      if (!this._peerCertificate) return {};
      const { raw, subject, issuer, ...rest } = this._peerCertificate;
      return { ...rest, raw: Buffer.from(raw), subject: { ...subject }, issuer: { ...issuer } };
    }
  }

  class TLSServer extends Server {
    constructor(options, secureConnectionListener) {
      if (typeof options === 'function') {
        secureConnectionListener = options;
        options = {};
      }
      options = options || {};
      super({ ...options, noDelay: options.noDelay ?? true });
      rejectUnsupportedTlsOptions(options, ['pfx', 'SNICallback', 'ALPNCallback', 'minVersion', 'maxVersion', 'crl']);
      if (options.requestCert) throw new TypeError('TLS client certificate authentication is not supported');
      this._tlsConfig = {
        cert: pemList(options.cert), key: options.key === undefined ? undefined : Buffer.from(options.key),
        alpn: alpnProtocols(options.ALPNProtocols),
      };
      this._handshakeTimeout = options.handshakeTimeout;
      if (this._handshakeTimeout !== undefined &&
          (!Number.isInteger(this._handshakeTimeout) || this._handshakeTimeout < 0 || this._handshakeTimeout > 0xffffffff)) {
        throw new RangeError('Invalid TLS handshakeTimeout');
      }
      if (typeof secureConnectionListener === 'function') this.on('secureConnection', secureConnectionListener);
      this.on('connection', (socket) => socket._startTls(this._id, this));
    }

    _makeSocket() {
      return new TLSSocket(null, this._options);
    }
  }

  function normalizeTlsArgs(args) {
    const [options, callback] = normalizeConnectArgs(args);
    const tlsOptions = args[typeof args[1] === 'string' ? 2 : 1];
    return [
      { ...options, ...(typeof tlsOptions === 'object' && tlsOptions) },
      typeof args.at(-1) === 'function' ? args.at(-1) : callback,
    ];
  }

  function tlsConnect(...args) {
    const [options, callback] = normalizeTlsArgs(args);
    const socket = new TLSSocket(options.socket, { noDelay: true, ...options });
    if (typeof callback === 'function') socket.once('secureConnect', callback);
    if (!options.socket) socket.connect(options);
    return socket;
  }

  builtins.tls = {
    TLSSocket,
    Server: TLSServer,
    createServer(options, listener) {
      return new TLSServer(options, listener);
    },
    connect: tlsConnect,
  };

  // --- node:https & http.Agent ---
  const { Writable } = builtins.stream;

  class HttpsClientRequest extends Writable {
    constructor(options, cb) {
      super({ autoDestroy: false });
      this.method = (options.method || 'GET').toUpperCase();
      this.path = options.path || '/';
      this._host = options.hostname || options.host || 'localhost';
      if (this._host.includes(':') && !isIPv6(this._host)) {
        const idx = this._host.lastIndexOf(':');
        if (!options.port) options.port = Number(this._host.slice(idx + 1));
        this._host = this._host.slice(0, idx);
      }
      this._port = Number(options.port) || 443;
      this._headers = {};
      if (options.headers) {
        for (const [k, v] of Object.entries(options.headers)) {
          this._headers[k.toLowerCase()] = [k, v];
        }
      }
      this.socket = null;
      if (typeof cb === 'function') this.once('response', cb);
      const tlsSock = tlsConnect({
        host: this._host,
        port: this._port,
        family: options.family,
        autoSelectFamily: options.autoSelectFamily,
        autoSelectFamilyAttemptTimeout: options.autoSelectFamilyAttemptTimeout,
      });
      this.socket = tlsSock;
      tlsSock.on('error', (err) => {
        if (!this.destroyed) this.destroy(err);
      });
    }

    setHeader(name, value) {
      this._headers[String(name).toLowerCase()] = [String(name), value];
      return this;
    }

    getHeader(name) {
      const entry = this._headers[String(name).toLowerCase()];
      return entry ? entry[1] : undefined;
    }

    removeHeader(name) {
      delete this._headers[String(name).toLowerCase()];
    }

    _write(_chunk, _encoding, callback) {
      callback();
    }

    _final(callback) {
      callback();
    }

    abort() {
      this.destroy();
    }

    _destroy(err, callback) {
      if (this.socket && !this.socket.destroyed) this.socket.destroy();
      callback(err);
    }
  }

  function parseHttpsRequestArgs(input, options, cb) {
    let opts = {};
    if (typeof input === 'string' || input instanceof URL) {
      const u = typeof input === 'string' ? new URL(input) : input;
      opts = {
        protocol: u.protocol,
        hostname: u.hostname,
        port: u.port ? Number(u.port) : undefined,
        path: u.pathname + u.search,
      };
      if (typeof options === 'function') {
        cb = options;
      } else if (options && typeof options === 'object') {
        opts = { ...opts, ...options };
      }
    } else {
      opts = { ...(input || {}) };
      if (typeof options === 'function') cb = options;
    }
    return new HttpsClientRequest(opts, cb);
  }

  class Agent extends EventEmitter {
    constructor(options = {}) {
      super();
      this.options = options;
    }
    destroy() {}
  }

  const https = {
    Agent,
    globalAgent: new Agent(),
    Server: TLSServer,
    createServer(options, listener) {
      return new TLSServer(options, listener);
    },
    request(input, options, cb) {
      return parseHttpsRequestArgs(input, options, cb);
    },
    get(input, options, cb) {
      const req = parseHttpsRequestArgs(input, options, cb);
      req.end();
      return req;
    },
  };
  builtins.https = https;

  // --- Fork IPC over localhost TCP ---
  function extractLines(buf, onLine) {
    let start = 0;
    let nl;
    while ((nl = buf.indexOf(0x0a, start)) !== -1) {
      const line = buf.subarray(start, nl).toString('utf8');
      start = nl + 1;
      onLine(line);
    }
    return start > 0 ? buf.subarray(start) : buf;
  }

  if (builtins.child_process && typeof builtins.child_process.fork === 'function') {
    const origFork = builtins.child_process.fork;
    builtins.child_process.fork = function fork(file, args, options) {
      if (!Array.isArray(args)) [args, options] = [[], args ?? options];
      options ??= {};
      const ipcServer = new Server();
      ipcServer.listen(0, '127.0.0.1');
      ipcServer.unref();
      const ipcPort = ipcServer.address().port;
      const ipcToken = builtins.crypto.randomBytes(16).toString('hex');
      const env = {
        ...(options.env ?? process.env),
        ODEN3_IPC_ADDR: `127.0.0.1:${ipcPort}`,
        ODEN3_IPC_TOKEN: ipcToken,
      };
      const child = origFork(file, args, { ...options, env });
      let ipcSock = null;
      const outQueue = [];
      child.connected = true;

      const failPendingSends = () => {
        const err = Object.assign(new Error('Channel closed'), { code: 'ERR_IPC_CHANNEL_CLOSED' });
        for (const item of outQueue.splice(0)) {
          if (typeof item.cb === 'function') process.nextTick(() => item.cb(err));
        }
      };

      ipcServer.on('connection', (sock) => {
        if (ipcSock !== null || !child.connected) {
          sock.destroy();
          return;
        }
        let authenticated = false;
        let recvBuf = Buffer.alloc(0);
        sock.on('data', (chunk) => {
          recvBuf = Buffer.concat([recvBuf, chunk]);
          recvBuf = extractLines(recvBuf, (line) => {
            if (!authenticated) {
              if (line !== ipcToken || ipcSock !== null || !child.connected) {
                sock.destroy();
                return;
              }
              authenticated = true;
              ipcSock = sock;
              for (const item of outQueue.splice(0)) {
                sock.write(item.line, item.cb);
              }
              return;
            }
            if (!line) return;
            try {
              const msg = JSON.parse(line);
              child.emit('message', msg);
            } catch {}
          });
        });
        sock.on('close', () => {
          if (ipcSock === sock && child.connected) {
            child.connected = false;
            failPendingSends();
            child.emit('disconnect');
          }
        });
        sock.on('error', () => {});
      });

      child.send = function send(message, sendHandle, opts, callback) {
        if (typeof sendHandle === 'function') callback = sendHandle;
        else if (typeof opts === 'function') callback = opts;
        if (!child.connected) {
          const err = Object.assign(new Error('Channel closed'), { code: 'ERR_IPC_CHANNEL_CLOSED' });
          if (typeof callback === 'function') process.nextTick(() => callback(err));
          return false;
        }
        const line = JSON.stringify(message) + '\n';
        if (ipcSock) {
          ipcSock.write(line, callback);
        } else {
          outQueue.push({ line, cb: callback });
        }
        return true;
      };

      child.disconnect = function disconnect() {
        if (!child.connected) return;
        child.connected = false;
        failPendingSends();
        if (ipcSock) ipcSock.end();
        ipcServer.close();
        process.nextTick(() => child.emit('disconnect'));
      };

      child.on('exit', () => {
        const wasConnected = child.connected;
        child.connected = false;
        failPendingSends();
        if (ipcSock) ipcSock.destroy();
        ipcServer.close();
        if (wasConnected) child.emit('disconnect');
      });

      return child;
    };
  }

  // Child-side IPC initialization
  if (process.env && process.env.ODEN3_IPC_ADDR) {
    const ipcAddr = process.env.ODEN3_IPC_ADDR;
    const ipcToken = process.env.ODEN3_IPC_TOKEN || '';
    delete process.env.ODEN3_IPC_ADDR;
    delete process.env.ODEN3_IPC_TOKEN;
    const colon = ipcAddr.lastIndexOf(':');
    const ipcHost = ipcAddr.slice(0, colon);
    const ipcPort = Number(ipcAddr.slice(colon + 1));
    const ipcSock = createConnection({ host: ipcHost, port: ipcPort });
    let recvBuf = Buffer.alloc(0);
    process.connected = true;
    ipcSock.write(ipcToken + '\n');
    ipcSock.unref();
    process.on('newListener', (event) => {
      if (event === 'message' && process.connected) ipcSock.ref();
    });
    process.on('removeListener', (event) => {
      if (event === 'message' && process.listenerCount('message') === 0) ipcSock.unref();
    });
    ipcSock.on('data', (chunk) => {
      recvBuf = Buffer.concat([recvBuf, chunk]);
      recvBuf = extractLines(recvBuf, (line) => {
        if (!line) return;
        try {
          const msg = JSON.parse(line);
          process.emit('message', msg);
        } catch {}
      });
    });
    ipcSock.on('close', () => {
      if (process.connected) {
        process.connected = false;
        process.emit('disconnect');
      }
    });
    ipcSock.on('error', () => {});
    process.send = function send(message, sendHandle, opts, callback) {
      if (typeof sendHandle === 'function') callback = sendHandle;
      else if (typeof opts === 'function') callback = opts;
      if (!process.connected) {
        const err = Object.assign(new Error('Channel closed'), { code: 'ERR_IPC_CHANNEL_CLOSED' });
        if (typeof callback === 'function') process.nextTick(() => callback(err));
        return false;
      }
      const line = JSON.stringify(message) + '\n';
      ipcSock.write(line, callback);
      return true;
    };
    process.disconnect = function disconnect() {
      if (!process.connected) return;
      process.connected = false;
      ipcSock.end();
      process.nextTick(() => process.emit('disconnect'));
    };
  }
})
