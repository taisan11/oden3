(function (host, process, timers, EventEmitter, Buffer, stream, signals) {
  'use strict';

  const { Readable, Writable } = stream;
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
      if (mode === 'ipc') return 'ignore';
      if (typeof mode === 'number' && Number.isInteger(mode) && mode >= 0) {
        return mode;
      }
      if (mode !== 'pipe' && mode !== 'inherit' && mode !== 'ignore') {
        throw new TypeError('Only pipe, inherit and ignore stdio are supported');
      }
      return mode;
    });
    if (Array.isArray(modes) && modes.slice(3).some((mode) => mode !== 'ipc' && mode != null)) {
      throw new TypeError('Extra file descriptors are not supported');
    }
    let cmdShell = false;
    if (forceShell || options.shell) {
      const windows = process.platform === 'win32';
      const shell = typeof options.shell === 'string' ? options.shell :
        windows ? process.env.ComSpec || 'cmd.exe' : '/bin/sh';
      cmdShell = windows && /(?:^|[\\/])cmd(?:\.exe)?$/i.test(shell);
      [file, args] = host('childShell', file, args, shell, cmdShell);
    }
    const argv0 = options.argv0 == null ? null : String(options.argv0);
    return { request: [file, args, cwd, env, stdio, argv0, cmdShell], options, stdio };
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
    const pipe = new Readable({ read() {} });
    if (onBytes) pipe.resume();
    return {
      pipe,
      wantsData: () => pipe.destroyed || pipe.readableLength < pipe.readableHighWaterMark,
      push(bytes) {
        if (!bytes.length) return;
        const chunk = Buffer.from(bytes);
        onBytes?.(chunk);
        if (!pipe.destroyed) pipe.push(chunk);
      },
      end() {
        if (pipe.destroyed) return;
        pipe.push(null);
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
    const kill = (discard, signal = signals.SIGKILL) => {
      if (id === undefined || !host('childKill', id, discard, signal)) return false;
      child.killed = true;
      return true;
    };
    child.kill = (signal = 'SIGTERM') => {
      if (typeof signal === 'string' && Object.hasOwn(signals, signal)) signal = signals[signal];
      if (!Number.isInteger(signal) || signal < 0 || signal > 0x7fffffff) {
        throw Object.assign(new TypeError('Unknown signal: ' + String(signal)), { code: 'ERR_UNKNOWN_SIGNAL' });
      }
      return kill(false, signal);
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
      const closeInput = () => {
        if (id !== undefined) host('childWrite', id, Buffer.alloc(0), true);
      };
      child.stdin = new Writable({
        write(chunk, encoding, callback) {
          const written = id !== undefined && host('childWrite', id, chunk, false);
          callback(written ? null : Object.assign(new Error('Child stdin is closed'), { code: 'EPIPE' }));
        },
        final(callback) { closeInput(); callback(); },
        destroy(error, callback) { closeInput(); callback(error); },
      });
    }
    const out = stdio[1] === 'pipe' ? readable(onStdout) : null;
    const err = stdio[2] === 'pipe' ? readable(onStderr) : null;
    child.stdout = out?.pipe ?? null;
    child.stderr = err?.pipe ?? null;
    process.nextTick(() => child.emit('spawn'));
    let exited = false;
    const timer = timers.setInterval(() => {
      let result;
      try { result = host('childPoll', id, out?.wantsData() ?? true, err?.wantsData() ?? true); }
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
        process.nextTick(() => {
          out?.pipe.resume();
          err?.pipe.resume();
        });
      }
      if (done) {
        timers.clearInterval(timer);
        id = undefined;
        child.stdin?.destroy();
        const pipes = [out, err].filter(output => output && !output.pipe.closed);
        let pending = pipes.length;
        if (!pending) child.emit('close', status, signal);
        for (const output of pipes) {
          output.pipe.once('close', () => {
            if (--pending === 0) child.emit('close', status, signal);
          });
        }
        out?.end();
        err?.end();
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
      if (options.execPath || options.shell) {
        throw new TypeError('fork only supports running an oden3 script directly');
      }
      let execArgv = options.execArgv;
      if (execArgv === undefined || execArgv === null) {
        execArgv = [];
        const inherited = process.execArgv;
        for (let i = 0; i < inherited.length; i++) {
          const flag = inherited[i];
          if (['-e', '--eval', '-pe', '--input-type'].includes(flag)) { i++; continue; }
          if (flag.startsWith('--eval=') || flag.startsWith('--input-type=')) continue;
          execArgv.push(flag);
          if (['--title', '--redirect-warnings', '--max-old-space-size', '--max-semi-space-size'].includes(flag)) {
            execArgv.push(inherited[++i]);
          }
        }
      }
      if (!Array.isArray(execArgv)) throw new TypeError('Expected execArgv to be an array');
      const stdio = options.stdio ?? (options.silent ? 'pipe' : 'inherit');
      return launch(normalize(process.execPath, [...execArgv, file, ...args], { ...options, stdio })).child;
    },
  };
})
