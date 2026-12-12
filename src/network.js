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

  class Socket extends Duplex {
    constructor(options = {}) {
      super({ allowHalfOpen: Boolean(options?.allowHalfOpen) });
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

    setNoDelay() { return this; }
    setKeepAlive() { return this; }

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
      this._id = info.id;
      this.connecting = false;
      this.pending = false;
      this.localAddress = info.localAddress;
      this.localPort = info.localPort;
      this.localFamily = info.localFamily;
      this.remoteAddress = info.remoteAddress;
      this.remotePort = info.remotePort;
      this.remoteFamily = info.remoteFamily;
      if (!this._refed) {
        host('net', 'setRef', this._id, false);
      }
      this._resetTimeout();
      this.emit('connect');
      if (!this.destroyed) {
        this.emit('ready');
      }
      // Flush queued writes
      const queued = this._queuedWrites;
      this._queuedWrites = [];
      const writes = [];
      for (const [buf, cb] of queued) {
        if (this.destroyed || this._id === null) {
          cb(new Error('Socket is closed'));
        } else {
          writes.push(host('net', 'write', this._id, buf).then(() => cb(), (err) => cb(err)));
        }
      }
      if (this._pendingFinal) {
        const finalCb = this._pendingFinal;
        this._pendingFinal = null;
        const sockId = this._id;
        Promise.all(writes).then(() => {
          if (!this.destroyed && this._id === sockId) {
            host('net', 'shutdown', sockId).then(() => finalCb(), () => finalCb());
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
      if (this._reading || this.destroyed || this._id === null) return;
      this._reading = true;
      const id = this._id;
      const pump = () => {
        if (this.destroyed || this._id !== id) {
          this._reading = false;
          return;
        }
        host('net', 'read', id).then(
          (chunk) => {
            if (this.destroyed || this._id !== id) {
              this._reading = false;
              return;
            }
            if (chunk === null) {
              this._reading = false;
              this.push(null);
              if (!this.allowHalfOpen && !this.destroyed) {
                this.end();
              }
              return;
            }
            this._resetTimeout();
            if (this.push(Buffer.from(chunk))) {
              pump();
            } else {
              this._reading = false;
            }
          },
          (err) => {
            this._reading = false;
            if (!this.destroyed && this._id === id) {
              this.destroy(err);
            }
          },
        );
      };
      pump();
    }

    _read() {
      if (!this._reading && !this.destroyed && this._id !== null) {
        this._startReading();
      }
    }

    _write(chunk, encoding, callback) {
      const buf = Buffer.isBuffer(chunk) ? chunk : Buffer.from(chunk, encoding);
      if (this.destroyed) {
        callback(new Error('Socket is closed'));
        return;
      }
      if (this._id === null) {
        this._queuedWrites.push([buf, callback]);
        return;
      }
      host('net', 'write', this._id, buf).then(() => callback(), (err) => callback(err));
    }

    _final(callback) {
      if (this._id !== null) {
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
      const family = options.family || 0;
      const autoSelectFamily = options.autoSelectFamily ?? defaultAutoSelectFamily;
      const attemptTimeout = Math.max(
        10,
        options.autoSelectFamilyAttemptTimeout ?? defaultAutoSelectFamilyAttemptTimeout,
      );
      const lookupFn = options.lookup || dns.lookup;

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
      let hostAddr = '0.0.0.0';
      let cb;
      if (args[0] && typeof args[0] === 'object') {
        port = Number(args[0].port) || 0;
        if (args[0].host) hostAddr = args[0].host;
        if (typeof args[1] === 'function') cb = args[1];
      } else {
        if (typeof args[0] === 'number') port = args[0];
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
      if (typeof cb === 'function') this.once('listening', cb);
      const info = host('net', 'listen', hostAddr, port);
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
          (info) => {
            if (!info || !this.listening || this._id !== serverId) return;
            const socket = new Socket(this._options);
            socket._id = info.id;
            socket.connecting = false;
            socket.pending = false;
            socket.localAddress = info.localAddress;
            socket.localPort = info.localPort;
            socket.localFamily = info.localFamily;
            socket.remoteAddress = info.remoteAddress;
            socket.remotePort = info.remotePort;
            socket.remoteFamily = info.remoteFamily;
            this.emit('connection', socket);
            if (!socket.destroyed && socket._id !== null) {
              socket._startReading();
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

    close(cb) {
      if (typeof cb === 'function') this.once('close', cb);
      if (this._id !== null) {
        const id = this._id;
        this._id = null;
        this.listening = false;
        host('net', 'closeServer', id);
        process.nextTick(() => this.emit('close'));
      }
      return this;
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
  class TLSSocket extends EventEmitter {
    constructor(socket, options = {}) {
      super();
      this._socket = socket;
      this.encrypted = true;
      this.authorized = false;
      this.destroyed = false;
      this.localAddress = socket?.localAddress;
      this.localPort = socket?.localPort;
      this.localFamily = socket?.localFamily;
      this.remoteAddress = socket?.remoteAddress;
      this.remotePort = socket?.remotePort;
      this.remoteFamily = socket?.remoteFamily;
      this._addr = socket ? socket.address() : {};
    }

    address() {
      if (this._socket && !this._socket.destroyed) {
        const a = this._socket.address();
        if (a && Object.keys(a).length) return a;
      }
      return this._addr || {};
    }

    destroy(err) {
      if (this.destroyed) return this;
      this.destroyed = true;
      if (this._socket) this._socket.destroy(err);
      return this;
    }

    end(...args) {
      if (this._socket) this._socket.end(...args);
      return this;
    }

    write(...args) {
      return this._socket ? this._socket.write(...args) : false;
    }
  }

  class TLSServer extends Server {
    constructor(options, secureConnectionListener) {
      if (typeof options === 'function') {
        secureConnectionListener = options;
        options = {};
      }
      options = options || {};
      super();
      this._tlsOptions = options;
      if (typeof secureConnectionListener === 'function') {
        this.on('secureConnection', secureConnectionListener);
      }
      this.on('connection', (rawSocket) => {
        const tlsSocket = new TLSSocket(rawSocket, { isServer: true });
        const err = !options.cert && !options.pfx && !options.SNICallback
          ? Object.assign(new Error('no shared cipher'), { code: 'ERR_SSL_NO_SHARED_CIPHER' })
          : Object.assign(new Error('TLS server handshake is not supported'), { code: 'ERR_TLS_HANDSHAKE_UNSUPPORTED' });
        rawSocket.once('data', () => {
          this.emit('tlsClientError', err, tlsSocket);
          tlsSocket.destroy();
        });
        rawSocket.once('error', (e) => {
          this.emit('tlsClientError', e, tlsSocket);
          tlsSocket.destroy();
        });
      });
    }
  }

  function tlsConnect(...args) {
    const [options, cb] = normalizeConnectArgs(args);
    const raw = createConnection(options);
    const tlsSock = new TLSSocket(raw, options);
    raw.on('connect', () => {
      tlsSock.localAddress = raw.localAddress;
      tlsSock.localPort = raw.localPort;
      tlsSock.remoteAddress = raw.remoteAddress;
      tlsSock.remotePort = raw.remotePort;
      tlsSock.remoteFamily = raw.remoteFamily;
      tlsSock._addr = raw.address();
      // Send a minimal TLS 1.2 ClientHello so a TLS server reacts to the handshake.
      raw.write(Buffer.from([0x16, 0x03, 0x01, 0x00, 0x05, 0x01, 0x00, 0x00, 0x01, 0x00]));
      if (typeof cb === 'function') tlsSock.once('secureConnect', cb);
    });
    raw.resume();
    raw.on('end', () => {
      if (!raw.destroyed) raw.destroy();
    });
    raw.on('error', (err) => tlsSock.emit('error', err));
    raw.on('close', () => {
      if (!tlsSock.destroyed) {
        const err = Object.assign(new Error('socket hang up'), { code: 'ECONNRESET' });
        tlsSock.emit('error', err);
      }
      tlsSock.emit('close');
    });
    return tlsSock;
  }

  builtins.tls = {
    TLSSocket,
    Server: TLSServer,
    createServer(options, listener) {
      return new TLSServer(options, listener);
    },
    connect: tlsConnect,
  };

  // --- node:http & node:https ---
  const { Readable, Writable } = builtins.stream;

  const MAX_HTTP_HEADER_BYTES = 64 * 1024;

  function createChunkedDecoder(msg, onError, onDone) {
    let state = 'size'; // 'size' | 'data' | 'crlf' | 'trailers' | 'done'
    let buf = Buffer.alloc(0);
    let remaining = 0;
    return function feed(data) {
      if (state === 'done') return;
      if (data.length > 0) {
        buf = buf.length > 0 ? Buffer.concat([buf, data]) : data;
      }
      while (state !== 'done') {
        if (state === 'size') {
          const crlf = buf.indexOf('\r\n');
          if (crlf === -1) {
            if (buf.length > MAX_HTTP_HEADER_BYTES) {
              state = 'done';
              onError(Object.assign(new Error('Chunk header too large'), { code: 'HPE_INVALID_CHUNK_SIZE' }));
            }
            return;
          }
          const sizeHex = buf.subarray(0, crlf).toString('ascii').split(';')[0].trim();
          const size = parseInt(sizeHex, 16);
          if (Number.isNaN(size) || size < 0 || !/^[0-9a-fA-F]+$/.test(sizeHex)) {
            state = 'done';
            onError(Object.assign(new Error('Invalid chunk size'), { code: 'HPE_INVALID_CHUNK_SIZE' }));
            return;
          }
          buf = buf.subarray(crlf + 2);
          if (size === 0) {
            state = 'trailers';
          } else {
            remaining = size;
            state = 'data';
          }
        } else if (state === 'data') {
          if (buf.length === 0) return;
          const take = Math.min(buf.length, remaining);
          msg.push(buf.subarray(0, take));
          buf = buf.subarray(take);
          remaining -= take;
          if (remaining === 0) state = 'crlf';
        } else if (state === 'crlf') {
          if (buf.length < 2) return;
          if (buf[0] !== 0x0d || buf[1] !== 0x0a) {
            state = 'done';
            onError(Object.assign(new Error('Invalid chunk terminator'), { code: 'HPE_INVALID_CHUNK_SIZE' }));
            return;
          }
          buf = buf.subarray(2);
          state = 'size';
        } else if (state === 'trailers') {
          if (buf.length >= 2 && buf[0] === 0x0d && buf[1] === 0x0a) {
            buf = buf.subarray(2);
            state = 'done';
            onDone();
            return;
          }
          const end = buf.indexOf('\r\n\r\n');
          if (end === -1) {
            if (buf.length > MAX_HTTP_HEADER_BYTES) {
              state = 'done';
              onError(Object.assign(new Error('Trailers too large'), { code: 'HPE_HEADER_OVERFLOW' }));
            }
            return;
          }
          const trailerLines = buf.subarray(0, end).toString('latin1').split('\r\n');
          for (const line of trailerLines) {
            const colon = line.indexOf(':');
            if (colon === -1) continue;
            const name = line.slice(0, colon).trim();
            const val = line.slice(colon + 1).trim();
            msg.rawTrailers.push(name, val);
            msg.trailers[name.toLowerCase()] = val;
          }
          buf = buf.subarray(end + 4);
          state = 'done';
          onDone();
          return;
        }
      }
    };
  }

  class IncomingMessage extends Readable {
    constructor(socket) {
      super();
      this.socket = socket;
      this.httpVersion = '1.1';
      this.headers = {};
      this.rawHeaders = [];
      this.trailers = {};
      this.rawTrailers = [];
      this.statusCode = null;
      this.statusMessage = '';
      this.method = null;
      this.url = '';
      this.complete = false;
    }
    _read() {}
  }

  class ClientRequest extends Writable {
    constructor(options, cb, isHttps) {
      super({ autoDestroy: false });
      this._isHttps = Boolean(isHttps);
      const defaultPort = this._isHttps ? 443 : 80;
      this.method = (options.method || 'GET').toUpperCase();
      this.path = options.path || '/';
      this._host = options.hostname || options.host || 'localhost';
      if (this._host.includes(':') && !isIPv6(this._host)) {
        const idx = this._host.lastIndexOf(':');
        if (!options.port) options.port = Number(this._host.slice(idx + 1));
        this._host = this._host.slice(0, idx);
      }
      this._port = Number(options.port) || defaultPort;
      this._headers = {};
      if (options.headers) {
        for (const [k, v] of Object.entries(options.headers)) {
          this._headers[k.toLowerCase()] = [k, v];
        }
      }
      if (!this._headers.host) {
        this._headers.host = ['Host', this._port === defaultPort ? this._host : `${this._host}:${this._port}`];
      }
      if (!this._headers.connection) {
        this._headers.connection = ['Connection', 'close'];
      }
      this._bodyChunks = [];
      this._ended = false;
      this._sent = false;
      this.socket = null;
      if (typeof cb === 'function') this.once('response', cb);

      const connectOpts = {
        host: this._host,
        port: this._port,
        family: options.family,
        autoSelectFamily: options.autoSelectFamily,
        autoSelectFamilyAttemptTimeout: options.autoSelectFamilyAttemptTimeout,
      };
      if (this._isHttps) {
        const tlsSock = tlsConnect(connectOpts);
        this.socket = tlsSock;
        tlsSock.on('error', (err) => {
          if (!this.destroyed) this.destroy(err);
        });
      } else {
        const sock = typeof options.createConnection === 'function'
          ? options.createConnection(connectOpts)
          : createConnection(connectOpts);
        this.socket = sock;
        let headBuf = Buffer.alloc(0);
        let parsedHead = false;
        let res = null;
        let isChunked = false;
        let contentLength = null;
        let bodyBytesRead = 0;
        let bodyComplete = false;
        let chunkDecoder = null;

        const finishResponse = () => {
          if (bodyComplete || !res) return;
          bodyComplete = true;
          res.complete = true;
          res.push(null);
        };

        const pushBody = (data) => {
          if (!res || bodyComplete) return;
          if (isChunked) {
            chunkDecoder(data);
          } else if (contentLength !== null) {
            const remaining = contentLength - bodyBytesRead;
            const slice = data.length > remaining ? data.subarray(0, remaining) : data;
            if (slice.length > 0) {
              bodyBytesRead += slice.length;
              res.push(slice);
            }
            if (bodyBytesRead >= contentLength) {
              finishResponse();
            }
          } else if (data.length > 0) {
            res.push(data);
          }
        };

        sock.on('error', (err) => {
          if (!this.destroyed) this.destroy(err);
        });
        sock.on('connect', () => {
          this._flushHttp();
        });
        sock.on('data', (chunk) => {
          if (!parsedHead) {
            headBuf = Buffer.concat([headBuf, chunk]);
            const sep = headBuf.indexOf('\r\n\r\n');
            if (sep === -1) {
              if (headBuf.length > MAX_HTTP_HEADER_BYTES) {
                const err = Object.assign(new Error('Header overflow'), { code: 'HPE_HEADER_OVERFLOW' });
                sock.destroy(err);
                if (!this.destroyed) this.destroy(err);
              }
              return;
            }
            parsedHead = true;
            const headText = headBuf.subarray(0, sep).toString('latin1');
            const rest = headBuf.subarray(sep + 4);
            headBuf = Buffer.alloc(0);
            const lines = headText.split('\r\n');
            const statusLine = lines[0] || 'HTTP/1.1 200 OK';
            const m = statusLine.match(/^HTTP\/(\S+)\s+(\d+)\s*(.*)$/);
            res = new IncomingMessage(sock);
            if (m) {
              res.httpVersion = m[1];
              res.statusCode = Number(m[2]);
              res.statusMessage = m[3];
            }
            for (let i = 1; i < lines.length; i++) {
              const colon = lines[i].indexOf(':');
              if (colon === -1) continue;
              const name = lines[i].slice(0, colon).trim();
              const val = lines[i].slice(colon + 1).trim();
              res.rawHeaders.push(name, val);
              const lower = name.toLowerCase();
              if (lower === 'set-cookie') {
                if (Array.isArray(res.headers[lower])) res.headers[lower].push(val);
                else res.headers[lower] = [val];
              } else {
                res.headers[lower] = val;
              }
            }
            const noBody = this.method === 'HEAD' ||
              res.statusCode === 204 ||
              res.statusCode === 304 ||
              (res.statusCode >= 100 && res.statusCode < 200);
            if (noBody) {
              contentLength = 0;
            } else if ((res.headers['transfer-encoding'] || '').toLowerCase().includes('chunked')) {
              isChunked = true;
              chunkDecoder = createChunkedDecoder(
                res,
                (err) => {
                  res.destroy(err);
                  if (!this.destroyed) this.destroy(err);
                },
                finishResponse,
              );
            } else if (res.headers['content-length'] !== undefined) {
              const parsed = Number(res.headers['content-length']);
              if (Number.isFinite(parsed) && parsed >= 0) contentLength = parsed;
            }
            this.emit('response', res);
            if (contentLength === 0) {
              finishResponse();
            } else if (rest.length > 0) {
              pushBody(rest);
            }
          } else if (res) {
            pushBody(chunk);
          }
        });
        sock.on('end', () => {
          if (!res) {
            if (!this.destroyed) {
              this.destroy(Object.assign(new Error('socket hang up'), { code: 'ECONNRESET' }));
            }
            return;
          }
          if (!bodyComplete) {
            if (isChunked || (contentLength !== null && bodyBytesRead < contentLength)) {
              const err = Object.assign(new Error('aborted'), { code: 'ECONNRESET' });
              res.destroy(err);
              if (!this.destroyed) this.destroy(err);
              return;
            }
            finishResponse();
          }
        });
      }
    }

    setHeader(name, value) {
      this._headers[String(name).toLowerCase()] = [String(name), value];
    }

    getHeader(name) {
      const entry = this._headers[String(name).toLowerCase()];
      return entry ? entry[1] : undefined;
    }

    removeHeader(name) {
      delete this._headers[String(name).toLowerCase()];
    }

    _flushHttp() {
      if (this._sent || !this._ended || this._isHttps || !this.socket || this.socket.connecting) return;
      this._sent = true;
      const body = this._bodyChunks.length ? Buffer.concat(this._bodyChunks) : null;
      if (body && body.length > 0 && !this._headers['content-length']) {
        this._headers['content-length'] = ['Content-Length', String(body.length)];
      }
      let head = `${this.method} ${this.path} HTTP/1.1\r\n`;
      for (const [k, v] of Object.values(this._headers)) {
        head += `${k}: ${v}\r\n`;
      }
      head += '\r\n';
      this.socket.write(head);
      if (body && body.length > 0) this.socket.write(body);
    }

    _write(chunk, encoding, callback) {
      this._bodyChunks.push(Buffer.isBuffer(chunk) ? chunk : Buffer.from(chunk, encoding));
      callback();
    }

    _final(callback) {
      this._ended = true;
      this._flushHttp();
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

  function parseHttpRequestArgs(input, options, cb, isHttps) {
    let opts = {};
    if (typeof input === 'string') {
      const u = new URL(input);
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
    } else if (input instanceof URL) {
      opts = {
        protocol: input.protocol,
        hostname: input.hostname,
        port: input.port ? Number(input.port) : undefined,
        path: input.pathname + input.search,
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
    return new ClientRequest(opts, cb, isHttps);
  }

  class ServerResponse extends Writable {
    constructor(socket, reqMethod) {
      super();
      this.socket = socket;
      this._reqMethod = (reqMethod || 'GET').toUpperCase();
      this.statusCode = 200;
      this.statusMessage = 'OK';
      this.headersSent = false;
      this._headers = {};
      this._chunked = false;
    }

    setHeader(name, value) {
      this._headers[String(name).toLowerCase()] = [String(name), value];
    }

    getHeader(name) {
      const e = this._headers[String(name).toLowerCase()];
      return e ? e[1] : undefined;
    }

    removeHeader(name) {
      delete this._headers[String(name).toLowerCase()];
    }

    writeHead(statusCode, statusMessage, headers) {
      this.statusCode = statusCode;
      if (typeof statusMessage === 'string') {
        this.statusMessage = statusMessage;
      } else {
        headers = statusMessage;
      }
      if (headers && typeof headers === 'object') {
        for (const [k, v] of Object.entries(headers)) {
          this.setHeader(k, v);
        }
      }
      return this;
    }

    _noBody() {
      return this._reqMethod === 'HEAD' ||
        this.statusCode === 204 ||
        this.statusCode === 304 ||
        (this.statusCode >= 100 && this.statusCode < 200);
    }

    _flushHeaders(explicitContentLength) {
      if (this.headersSent) return;
      this.headersSent = true;
      const noBody = this._noBody();
      const te = this._headers['transfer-encoding'];
      const teVal = te ? String(Array.isArray(te[1]) ? te[1].join(', ') : te[1]).toLowerCase() : '';
      if (!noBody) {
        if (teVal.includes('chunked')) {
          this._chunked = true;
          delete this._headers['content-length'];
        } else if (!this._headers['content-length']) {
          if (explicitContentLength !== undefined) {
            this._headers['content-length'] = ['Content-Length', String(explicitContentLength)];
          } else {
            this._headers['transfer-encoding'] = ['Transfer-Encoding', 'chunked'];
            this._chunked = true;
          }
        }
      }
      if (!this._headers.connection) {
        this._headers.connection = ['Connection', 'close'];
      }
      let head = `HTTP/1.1 ${this.statusCode} ${this.statusMessage}\r\n`;
      for (const [k, v] of Object.values(this._headers)) {
        if (Array.isArray(v)) {
          for (const item of v) head += `${k}: ${item}\r\n`;
        } else {
          head += `${k}: ${v}\r\n`;
        }
      }
      head += '\r\n';
      this.socket.write(head);
    }

    _write(chunk, encoding, callback) {
      const buf = Buffer.isBuffer(chunk) ? chunk : Buffer.from(chunk, encoding);
      this._flushHeaders();
      if (this._noBody() || buf.length === 0) {
        callback();
        return;
      }
      if (this._chunked) {
        this.socket.write(`${buf.length.toString(16)}\r\n`);
        this.socket.write(buf);
        this.socket.write('\r\n', callback);
      } else {
        this.socket.write(buf, callback);
      }
    }

    _final(callback) {
      if (!this.headersSent) {
        this._flushHeaders(0);
      }
      if (this._chunked && !this._noBody()) {
        this.socket.write('0\r\n\r\n');
      }
      this.socket.end();
      callback();
    }
  }

  class HTTPServer extends Server {
    constructor(options, requestListener) {
      if (typeof options === 'function') {
        requestListener = options;
        options = {};
      }
      super();
      if (typeof requestListener === 'function') {
        this.on('request', requestListener);
      }
      this.on('connection', (sock) => {
        let headBuf = Buffer.alloc(0);
        let parsed = false;
        let req = null;
        let isChunked = false;
        let contentLength = 0;
        let bodyRead = 0;
        let chunkDecoder = null;

        const finishReq = () => {
          if (!req || req.complete) return;
          req.complete = true;
          req.push(null);
        };

        const pushReqBody = (data) => {
          if (!req || req.complete) return;
          if (isChunked) {
            chunkDecoder(data);
          } else {
            const remaining = contentLength - bodyRead;
            const slice = data.length > remaining ? data.subarray(0, remaining) : data;
            if (slice.length > 0) {
              bodyRead += slice.length;
              req.push(slice);
            }
            if (bodyRead >= contentLength) finishReq();
          }
        };

        sock.on('data', (chunk) => {
          if (!parsed) {
            headBuf = Buffer.concat([headBuf, chunk]);
            const sep = headBuf.indexOf('\r\n\r\n');
            if (sep === -1) {
              if (headBuf.length > MAX_HTTP_HEADER_BYTES) {
                sock.end('HTTP/1.1 431 Request Header Fields Too Large\r\nConnection: close\r\n\r\n');
                sock.destroy();
              }
              return;
            }
            parsed = true;
            const headText = headBuf.subarray(0, sep).toString('latin1');
            const rest = headBuf.subarray(sep + 4);
            headBuf = Buffer.alloc(0);
            const lines = headText.split('\r\n');
            const reqLine = (lines[0] || 'GET / HTTP/1.1').split(' ');
            req = new IncomingMessage(sock);
            req.method = reqLine[0] || 'GET';
            req.url = reqLine[1] || '/';
            req.httpVersion = (reqLine[2] || 'HTTP/1.1').replace(/^HTTP\//, '');
            for (let i = 1; i < lines.length; i++) {
              const colon = lines[i].indexOf(':');
              if (colon === -1) continue;
              const name = lines[i].slice(0, colon).trim();
              const val = lines[i].slice(colon + 1).trim();
              req.rawHeaders.push(name, val);
              req.headers[name.toLowerCase()] = val;
            }
            if ((req.headers['transfer-encoding'] || '').toLowerCase().includes('chunked')) {
              isChunked = true;
              chunkDecoder = createChunkedDecoder(
                req,
                (err) => {
                  req.destroy(err);
                  sock.destroy();
                },
                finishReq,
              );
            } else {
              contentLength = Math.max(0, Number(req.headers['content-length']) || 0);
            }
            const res = new ServerResponse(sock, req.method);
            this.emit('request', req, res);
            if (!isChunked && contentLength === 0) {
              finishReq();
            } else if (rest.length > 0) {
              pushReqBody(rest);
            }
          } else if (req && !req.complete) {
            pushReqBody(chunk);
          }
        });
        const onAbort = () => {
          if (req && !req.complete) {
            req.destroy(Object.assign(new Error('aborted'), { code: 'ECONNRESET' }));
          }
        };
        sock.on('end', onAbort);
        sock.on('close', onAbort);
        sock.on('error', () => {});
      });
    }
  }

  class Agent extends EventEmitter {
    constructor(options = {}) {
      super();
      this.options = options;
    }
    destroy() {}
  }

  const http = {
    Agent,
    globalAgent: new Agent(),
    ClientRequest,
    IncomingMessage,
    Server: HTTPServer,
    createServer(options, listener) {
      return new HTTPServer(options, listener);
    },
    request(input, options, cb) {
      return parseHttpRequestArgs(input, options, cb, false);
    },
    get(input, options, cb) {
      const req = parseHttpRequestArgs(input, options, cb, false);
      req.end();
      return req;
    },
  };
  builtins.http = http;

  const https = {
    Agent,
    globalAgent: new Agent(),
    Server: TLSServer,
    createServer(options, listener) {
      return new TLSServer(options, listener);
    },
    request(input, options, cb) {
      return parseHttpRequestArgs(input, options, cb, true);
    },
    get(input, options, cb) {
      const req = parseHttpRequestArgs(input, options, cb, true);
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
