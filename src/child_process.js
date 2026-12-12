(function (host, process, timers, EventEmitter, Buffer) {
  'use strict';

  const defaultMaxBuffer = 1024 * 1024;
  function normalize(file, args, options, forceShell = false) {
    if (typeof file !== 'string' || !file || file.includes('\0')) throw new TypeError('Invalid executable');
    if (!Array.isArray(args)) [args, options] = [[], args ?? options];
    options ??= {};
    if (typeof options !== 'object') throw new TypeError('Invalid child process options');
    args = args.map(String);
    const cwd = options.cwd == null ? null : String(options.cwd);
    const env = Object.entries(options.env ?? process.env)
      .filter(([, value]) => value !== undefined).map(([key, value]) => [key, String(value)]);
    const modes = options.stdio ?? 'pipe';
    const stdio = Array.from({ length: 3 }, (_, i) => {
      const mode = (Array.isArray(modes) ? modes[i] : modes) ?? 'pipe';
      if (mode !== 'pipe' && mode !== 'inherit' && mode !== 'ignore') {
        throw new TypeError('Only pipe, inherit and ignore stdio are supported');
      }
      return mode;
    });
    if (Array.isArray(modes) && modes.length > 3) throw new TypeError('Extra file descriptors are not supported');
    if (forceShell || options.shell) {
      const command = [file, ...args].join(' ');
      const windows = process.platform === 'win32';
      file = typeof options.shell === 'string' ? options.shell :
        windows ? process.env.ComSpec || 'cmd.exe' : '/bin/sh';
      args = windows ? ['/d', '/s', '/c', command] : ['-c', command];
    }
    const argv0 = options.argv0 == null ? null : String(options.argv0);
    return { request: [file, args, cwd, env, stdio, argv0], options, stdio };
  }

  function limits(options) {
    const timeout = options.timeout ?? 0;
    const maxBuffer = options.maxBuffer ?? defaultMaxBuffer;
    if (!Number.isSafeInteger(timeout) || timeout < 0 ||
        (maxBuffer !== Infinity && (!Number.isSafeInteger(maxBuffer) || maxBuffer < 0))) {
      throw new RangeError('Invalid timeout or maxBuffer');
    }
    return { timeout, maxBuffer };
  }

  function output(bytes, encoding) {
    if (bytes === null) return null;
    const buffer = Buffer.from(bytes);
    return encoding && encoding !== 'buffer' ? buffer.toString(encoding) : buffer;
  }

  function sync({ request, options, stdio }) {
    const { timeout, maxBuffer } = limits(options);
    const input = options.input ?? '';
    let result;
    try {
      result = host('childSync', request, input, timeout, maxBuffer);
    } catch (error) {
      return { pid: 0, status: null, signal: null, stdout: null, stderr: null, output: null, error };
    }
    const [pid, status, signal, out, err, , code] = result;
    const stdout = stdio[1] === 'pipe' ? output(out, options.encoding) : null;
    const stderr = stdio[2] === 'pipe' ? output(err, options.encoding) : null;
    const details = { pid, status, signal, stdout, stderr, output: [null, stdout, stderr] };
    if (code) details.error = Object.assign(new Error('spawnSync ' + request[0] + ' ' + code), { code });
    return details;
  }

  function readable(onBytes) {
    const pipe = new EventEmitter();
    let encoding;
    let pending = Buffer.alloc(0);
    pipe.setEncoding = (value) => { encoding = value; return pipe; };
    pipe.destroy = () => { pipe.destroyed = true; return pipe; };
    return {
      pipe,
      push(bytes) {
        if (!bytes.length) return;
        let chunk = Buffer.from(bytes);
        onBytes?.(chunk);
        if (pipe.destroyed) return;
        if (encoding === 'utf8' || encoding === 'utf-8') {
          if (pending.length) chunk = Buffer.concat([pending, chunk]);
          let start = chunk.length - 1;
          while (start >= 0 && start >= chunk.length - 3 && (chunk[start] & 0xc0) === 0x80) start--;
          const first = chunk[start];
          const expected = first >= 0xf0 && first < 0xf5 ? 4 : first >= 0xe0 && first < 0xf0 ? 3 :
            first >= 0xc2 && first < 0xe0 ? 2 : 1;
          const split = start >= 0 && chunk.length - start < expected ? start : chunk.length;
          pending = chunk.subarray(split);
          chunk = chunk.subarray(0, split);
        }
        if (chunk.length) pipe.emit('data', encoding ? chunk.toString(encoding) : chunk);
      },
      end() {
        if (pipe.destroyed) return;
        if (pending.length) pipe.emit('data', pending.toString(encoding));
        pipe.emit('end');
        pipe.emit('close');
      },
    };
  }

  function launch({ request, stdio }, onStdout, onStderr) {
    const child = Object.assign(new EventEmitter(), {
      pid: undefined, exitCode: null, signalCode: null, killed: false,
      stdin: null, stdout: null, stderr: null,
      spawnfile: request[0], spawnargs: [request[5] ?? request[0], ...request[1]],
    });
    let id;
    const kill = (discard) => {
      if (id === undefined || !host('childKill', id, discard)) return false;
      child.killed = true;
      return true;
    };
    child.kill = (signal = 'SIGKILL') => {
      if (signal !== 'SIGKILL' && signal !== 9) throw new TypeError('Only SIGKILL is supported');
      return kill(false);
    };
    try {
      [id, child.pid] = host('childStart', request);
    } catch (error) {
      timers.setImmediate(() => {
        child.emit('error', error);
        child.emit('close', null, null);
      });
      return { child, kill };
    }
    if (stdio[0] === 'pipe') {
      const stdin = child.stdin = new EventEmitter();
      const write = (chunk, encoding, end, callback) => {
        if (typeof encoding === 'function') [encoding, callback] = [undefined, encoding];
        const data = typeof chunk === 'string' ? Buffer.from(chunk, encoding) : chunk;
        const written = id !== undefined && host('childWrite', id, data, end);
        if (callback) process.nextTick(callback, written ? undefined : new Error('Child stdin is closed'));
        if (end && written) process.nextTick(() => stdin.emit('finish'));
        return written;
      };
      stdin.write = (chunk, encoding, callback) => write(chunk, encoding, false, callback);
      stdin.end = (chunk = '', encoding, callback) => {
        if (typeof chunk === 'function') [chunk, callback] = ['', chunk];
        write(chunk, encoding, true, callback);
        return stdin;
      };
      stdin.destroy = () => stdin.end();
    }
    const out = stdio[1] === 'pipe' ? readable(onStdout) : null;
    const err = stdio[2] === 'pipe' ? readable(onStderr) : null;
    child.stdout = out?.pipe ?? null;
    child.stderr = err?.pipe ?? null;
    process.nextTick(() => child.emit('spawn'));
    let exited = false;
    const timer = timers.setInterval(() => {
      let result;
      try { result = host('childPoll', id); }
      catch (error) {
        timers.clearInterval(timer);
        id = undefined;
        child.emit('error', error);
        child.emit('close', null, null);
        return;
      }
      const [status, signal, stdout, stderr, done] = result;
      out?.push(stdout);
      err?.push(stderr);
      if (!exited && (status !== null || signal !== null || done)) {
        exited = true;
        child.exitCode = status;
        child.signalCode = signal;
        child.emit('exit', status, signal);
      }
      if (done) {
        timers.clearInterval(timer);
        id = undefined;
        out?.end();
        err?.end();
        child.emit('close', status, signal);
      }
    }, 2);
    return { child, kill };
  }

  function failure(command, result) {
    if (result.error) {
      const { error, ...details } = result;
      return Object.assign(error, details);
    }
    if (result.status === 0 && result.signal === null) return null;
    const error = new Error('Command failed: ' + command + (result.stderr?.length ? '\n' + result.stderr : ''));
    return Object.assign(error, result, { code: result.status });
  }

  function execSyncResult(command, spec) {
    const result = sync(spec);
    const error = failure(command, result);
    if (error) throw error;
    return result.stdout;
  }

  function execAsync(command, spec, callback) {
    if (callback !== undefined && typeof callback !== 'function') throw new TypeError('Expected a callback');
    const { timeout, maxBuffer } = limits(spec.options);
    const buffers = [[], []];
    const sizes = [0, 0];
    const encoding = spec.options.encoding ?? 'utf8';
    let error;
    let timer;
    const collect = (index) => (chunk) => {
      const count = Math.min(chunk.length, maxBuffer - sizes[index]);
      if (count) buffers[index].push(chunk.subarray(0, count));
      sizes[index] += count;
      if (count < chunk.length && !error) {
        error = Object.assign(new RangeError('maxBuffer exceeded'), { code: 'ERR_CHILD_PROCESS_STDIO_MAXBUFFER' });
        kill(true);
      }
    };
    const { child, kill } = launch(spec, collect(0), collect(1));
    if (timeout) timer = timers.setTimeout(() => {
      error ??= Object.assign(new Error('Command timed out: ' + command), { code: 'ETIMEDOUT' });
      kill(true);
    }, timeout);
    child.on('error', (err) => { error ??= err; });
    child.on('close', (status, signal) => {
      if (timer !== undefined) timers.clearTimeout(timer);
      const [stdout, stderr] = buffers.map((list) => output(Buffer.concat(list), encoding));
      const result = { status, signal, stdout, stderr, killed: child.killed };
      if (error) Object.assign(error, result);
      callback?.(error ?? failure(command, result), stdout, stderr);
    });
    return child;
  }

  return {
    spawn(file, args, options) { return launch(normalize(file, args, options)).child; },
    spawnSync(file, args, options) { return sync(normalize(file, args, options)); },
    exec(command, options, callback) {
      if (typeof options === 'function') [options, callback] = [undefined, options];
      return execAsync(command, normalize(command, [], options, true), callback);
    },
    execSync(command, options) { return execSyncResult(command, normalize(command, [], options, true)); },
    execFile(file, args, options, callback) {
      if (typeof args === 'function') [args, callback] = [undefined, args];
      if (typeof options === 'function') [options, callback] = [undefined, options];
      return execAsync(file, normalize(file, args, options), callback);
    },
    execFileSync(file, args, options) { return execSyncResult(file, normalize(file, args, options)); },
    fork(file, args, options) {
      if (!Array.isArray(args)) [args, options] = [[], args ?? options];
      options ??= {};
      if (typeof file !== 'string' || !file) throw new TypeError('Expected a script path');
      if (options.execArgv?.length || options.execPath || options.shell) {
        throw new TypeError('fork only supports running an oden3 script directly');
      }
      const stdio = options.stdio ?? (options.silent ? 'pipe' : 'inherit');
      return launch(normalize(process.execPath, [file, ...args], { ...options, stdio })).child;
    },
  };
})
