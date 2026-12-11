(function (host, argv, makeBuiltins) {
  'use strict';

  const ticks = [];
  const pending = new Map();
  const immediates = new Map();
  let timerId = 0;
  let microtaskError;
  let microtaskFailed = false;
  const enqueue = Promise.prototype.then.bind(Promise.resolve());
  function validateCallback(callback) {
    if (typeof callback !== 'function') throw new TypeError('callback must be a function');
  }
  function queueMicrotask(callback) {
    validateCallback(callback);
    enqueue(() => {
      if (microtaskFailed) return;
      try {
        callback();
      } catch (error) {
        microtaskError = error;
        microtaskFailed = true;
      }
    });
  }
  function schedule(callback, delay, repeat, args) {
    validateCallback(callback);
    delay = Number(delay);
    delay = delay >= 1 && delay <= 2147483647 ? Math.trunc(delay) : 1;
    const id = ++timerId;
    const timer = { callback, delay, repeat, args, at: host('clock') + delay };
    pending.set(id, timer);
    return id;
  }
  const timers = {
    setTimeout: (callback, delay, ...args) => schedule(callback, delay, false, args),
    setInterval: (callback, delay, ...args) => schedule(callback, delay, true, args),
    clearTimeout: (id) => { pending.delete(Number(id)); },
    clearInterval: (id) => { pending.delete(Number(id)); },
    setImmediate(callback, ...args) {
      validateCallback(callback);
      const id = ++timerId;
      immediates.set(id, { callback, args });
      return id;
    },
    clearImmediate: (id) => { immediates.delete(Number(id)); },
  };
  const nextTick = (callback, ...args) => {
    validateCallback(callback);
    ticks.push(() => callback(...args));
  };

  const { builtins, path, process, Buffer } = makeBuiltins(host, argv, timers, nextTick);
  Object.assign(globalThis, timers, { process, Buffer, console: builtins.console, queueMicrotask, global: globalThis });

  const cache = Object.create(null);
  let main;
  const readText = (filename) => host('decode', host('read', filename));
  const isFile = (filename) => host('kind', filename) === 1;
  const isDirectory = (filename) => host('kind', filename) === 2;
  function loadAsFile(filename) {
    if (isFile(filename)) return filename;
    for (const ext of ['.js', '.json']) {
      if (isFile(filename + ext)) return filename + ext;
    }
  }
  function loadIndex(dirname) {
    for (const ext of ['.js', '.json']) {
      const filename = path.join(dirname, 'index' + ext);
      if (isFile(filename)) return filename;
    }
  }
  function parseJSON(filename) {
    try {
      return JSON.parse(readText(filename).replace(/^\uFEFF/, ''));
    } catch (error) {
      error.message = filename + ': ' + error.message;
      throw error;
    }
  }
  function loadAsDirectory(dirname) {
    if (!isDirectory(dirname)) return;
    const manifest = path.join(dirname, 'package.json');
    if (isFile(manifest)) {
      const pkg = parseJSON(manifest);
      if (typeof pkg?.main === 'string' && pkg.main) {
        const target = path.resolve(dirname, pkg.main);
        const found = loadAsFile(target) || loadIndex(target);
        if (found) return found;
      }
    }
    return loadIndex(dirname);
  }
  function resolve(request, dirname) {
    if (typeof request !== 'string' || request.length === 0) throw new TypeError('require expects a nonempty string');
    const prefixed = request.startsWith('node:');
    const builtin = prefixed ? request.slice(5) : request;
    if (Object.hasOwn(builtins, builtin)) return request;
    if (prefixed) {
      const error = new Error('No such built-in module: ' + request);
      error.code = 'ERR_UNKNOWN_BUILTIN_MODULE';
      throw error;
    }

    let found;
    const relative = request === '.' || request === '..' || request.startsWith('./') || request.startsWith('../');
    const candidate = (filename) =>
      (!request.endsWith('/') && loadAsFile(filename)) || loadAsDirectory(filename);
    if (relative || path.isAbsolute(request)) {
      found = candidate(path.resolve(dirname, request));
    } else {
      for (let dir = dirname;; dir = path.dirname(dir)) {
        if (path.basename(dir) !== 'node_modules') {
          found = candidate(path.join(dir, 'node_modules', request));
          if (found) break;
        }
        if (dir === path.dirname(dir)) break;
      }
    }
    if (found) return host('realpath', found);
    const error = new Error(`Cannot find module '${request}' from '${dirname}'`);
    error.code = 'MODULE_NOT_FOUND';
    throw error;
  }

  function load(filename, parent, isMain = !parent) {
    if (Object.hasOwn(cache, filename)) return cache[filename].exports;
    const dirname = path.dirname(filename);
    const module = {
      id: isMain ? '.' : filename, path: dirname, filename, exports: {}, loaded: false, parent, children: [],
    };
    if (isMain) main = module;
    if (parent) parent.children.push(module);
    cache[filename] = module;
    const require = (request) => {
      const id = resolve(request, dirname);
      if (!path.isAbsolute(id)) return builtins[id.startsWith('node:') ? id.slice(5) : id];
      return load(id, module);
    };
    require.resolve = (request) => resolve(request, dirname);
    require.cache = cache;
    require.main = main;
    module.require = require;
    try {
      if (filename.endsWith('.json')) {
        module.exports = parseJSON(filename);
      } else {
        if (/\.(?:mjs|node)$/.test(filename)) {
          throw new Error('Unsupported module type: ' + filename);
        }
        const source = readText(filename).replace(/^\uFEFF/, '').replace(/^#![^\r\n]*/, '');
        const compiled = host('compile', filename, source);
        compiled.call(module.exports, module.exports, require, module, filename, dirname);
      }
      module.loaded = true;
      return module.exports;
    } catch (error) {
      delete cache[filename];
      if (parent) parent.children.splice(parent.children.indexOf(module), 1);
      throw error;
    }
  }

  function resolveImport(request, referrer) {
    const builtin = request.startsWith('node:') ? request.slice(5) : request;
    if (Object.hasOwn(builtins, builtin)) return 'node:' + builtin;
    if (request.startsWith('node:')) return resolve(request, path.dirname(referrer));
    if (path.isAbsolute(request) || request.startsWith('./') || request.startsWith('../')) {
      const filename = path.resolve(path.dirname(referrer), request);
      if (!request.endsWith('/') && isFile(filename)) return host('realpath', filename);
    }
    const error = new Error(`Cannot import module '${request}' from '${referrer}'`);
    error.code = 'ERR_MODULE_NOT_FOUND';
    throw error;
  }

  return function step(operation, name, referrer) {
    switch (operation) {
      case 'entry': return load(argv[1], null);
      case 'resolveImport': return resolveImport(name, referrer);
      case 'builtinExports': return Object.keys(builtins[name]);
      case 'importBuiltin': return builtins[name];
      case 'importCommonJS': return load(name, undefined, false);
    }
    if (microtaskFailed) throw microtaskError;
    if (operation === 'exit') return process.exitCode ?? 0;
    if (operation === 'ticks') {
      for (let i = 0; i < ticks.length; ++i) ticks[i]();
      ticks.length = 0;
      return;
    }
    if (operation !== 'timers') return ticks.length > 0;

    const now = host('clock');
    let first;
    let firstId;
    for (const [id, timer] of pending) {
      if (!first || timer.at < first.at) {
        first = timer;
        firstId = id;
      }
    }
    if (first && first.at <= now) {
      if (first.repeat) first.at = now + first.delay;
      else pending.delete(firstId);
      Reflect.apply(first.callback, undefined, first.args);
      return 0;
    }
    if (immediates.size) {
      const [id, { callback, args }] = immediates.entries().next().value;
      immediates.delete(id);
      callback(...args);
      return 0;
    }
    return first ? Math.max(1, Math.ceil(first.at - now)) : -1;
  };
})
