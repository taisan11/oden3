'use strict';

const childProcess = require('node:child_process');
const { accessSync, closeSync, constants, openSync, statSync } = require('node:fs');
const { readFile } = require('node:fs/promises');
const { delimiter, resolve } = require('node:path');
const { setTimeout: sleep } = require('node:timers/promises');
const { fileURLToPath, pathToFileURL } = require('node:url');
const { inspect: inspectNode } = require('node:util');

const filePath = Symbol();
const lock = new Int32Array(new SharedArrayBuffer(4));

function file(path) {
  return { [filePath]: path, text: () => readFile(path, 'utf8') };
}

function inspect(value, options, legacyDepth) {
  const settings = typeof options === 'object' && options !== null ? options :
    { colors: Boolean(options), depth: legacyDepth ?? undefined };
  const { colors = false, compact = false, depth = 2 } = settings;
  if (depth < 0) throw new RangeError('depth must be non-negative');
  const active = new Set();
  function format(item, level) {
    if (item === null || typeof item !== 'object') return inspectNode(item, { colors });
    if (active.has(item)) return '[Circular]';
    if (level > 1024) throw new RangeError('Maximum call stack size exceeded.');
    const hook = item[inspectNode.custom];
    if (typeof hook === 'function') {
      const result = hook.call(item, depth - level, { ...settings, colors }, inspectNode);
      if (result !== item) {
        if (typeof result === 'string') return result;
        active.add(item);
        try { return format(result, level); } finally { active.delete(item); }
      }
    }
    const proto = Object.getPrototypeOf(item);
    const object = proto === Object.prototype || proto === null;
    const error = item instanceof Error;
    if (!object && !error) return inspectNode(item, { ...settings, depth: Math.max(0, depth - level) });
    if (level > depth) return '[Object ...]';
    active.add(item);
    const fields = [];
    try {
      for (const key of Reflect.ownKeys(item)) {
        const descriptor = Object.getOwnPropertyDescriptor(item, key);
        if (!descriptor?.enumerable) continue;
        const label = typeof key === 'symbol' ? '[' + String(key) + ']' :
          /^[\w$]+$/.test(key) && !/^\d/.test(key) ? key : JSON.stringify(key);
        const formatted = 'value' in descriptor ? format(descriptor.value, level + 1) :
          descriptor.get && descriptor.set ? '[Getter/Setter]' : descriptor.get ? '[Getter]' : '[Setter]';
        fields.push(label + ': ' + formatted);
      }
    } finally { active.delete(item); }
    const prefix = error ? inspectNode(item, { colors, depth: -1 }) + ' ' : '';
    if (!fields.length) return error ? prefix.trimEnd() : '{}';
    if (compact) return prefix + '{ ' + fields.join(', ') + ' }';
    const indent = '  '.repeat(level);
    return prefix + '{\n' + fields.map(field => indent + '  ' + field + ',\n').join('') + indent + '}';
  }
  return format(value, 0);
}

function withCommand(command, options, run) {
  const { cmd, cwd, env, stdin = 'ignore', stdout = 'pipe', stderr = 'pipe', stdio = [stdin, stdout, stderr] } =
    Array.isArray(command) ? { ...options, cmd: command } : command;
  const [executable, ...args] = cmd;
  const childEnv = { ...env ?? process.env };
  if (executable === process.execPath) {
    if (args[0] === 'run') args.shift();
    childEnv.ODEN3_PRELOAD = require.resolve('./preload.cjs');
  }
  const fd = stdio[0]?.[filePath] === undefined ? undefined : openSync(stdio[0][filePath], 'r');
  try {
    return run(executable, args, {
      cwd, env: childEnv, stdio: [fd ?? stdio[0], ...stdio.slice(1)].map(mode => mode ?? 'ignore'),
    });
  } finally {
    if (fd !== undefined) closeSync(fd);
  }
}

function spawnSync(command, options) {
  const result = withCommand(command, options, (exe, args, spec) =>
    childProcess.spawnSync(exe, args, { ...spec, maxBuffer: Infinity }));
  if (result.error) throw result.error;
  return {
    stdout: result.stdout, stderr: result.stderr, exitCode: result.status,
    success: result.status === 0, signalCode: result.signal,
  };
}

function outputStream(source) {
  if (source === null) return null;
  const chunks = [];
  const done = Promise.withResolvers();
  let cancelled = false;
  const stream = new ReadableStream({
    start(controller) {
      source.on('data', chunk => {
        chunks.push(chunk);
        if (!cancelled) controller.enqueue(chunk);
      });
      source.once('end', () => {
        done.resolve();
        if (!cancelled) controller.close();
      });
      source.once('error', error => {
        done.reject(error);
        if (!cancelled) controller.error(error);
      });
    },
    cancel() { cancelled = true; },
  });
  done.promise.catch(() => {});
  return Object.assign(stream, {
    async text() {
      await done.promise;
      return Buffer.concat(chunks).toString();
    },
  });
}

function spawn(command, options) {
  const child = withCommand(command, options, childProcess.spawn);
  const exited = new Promise((resolve, reject) => {
    child.once('error', reject);
    child.once('exit', code => resolve(code));
  });
  return {
    exited, pid: child.pid, stdout: outputStream(child.stdout), stderr: outputStream(child.stderr),
    stdin: child.stdin && {
      write: chunk => child.stdin.write(chunk),
      flush() {},
      end: chunk => child.stdin.end(chunk),
    },
    get exitCode() { return child.exitCode; },
    get signalCode() { return child.signalCode; },
    kill(signal) { return child.kill(signal); },
  };
}

function which(name) {
  const windows = process.platform === 'win32';
  const dirs = name.includes('/') || windows && name.includes('\\') ? [''] :
    (process.env.PATH ?? '').split(delimiter);
  const extensions = windows ? ['', ...(process.env.PATHEXT ?? '.EXE;.CMD;.BAT').split(';')] : [''];
  for (const dir of dirs) {
    for (const ext of extensions) {
      const path = resolve(dir, name + ext);
      try {
        accessSync(path, windows ? constants.F_OK : constants.X_OK);
        if (statSync(path).isFile()) return path;
      } catch {}
    }
  }
  return null;
}

class ArrayBufferSink {
  #chunks = [];
  write(chunk) {
    const buffer = typeof chunk === 'string' ? Buffer.from(chunk) :
      ArrayBuffer.isView(chunk) ? Buffer.from(new Uint8Array(chunk.buffer, chunk.byteOffset, chunk.byteLength)) :
        Buffer.from(new Uint8Array(chunk));
    this.#chunks.push(buffer);
    return buffer.length;
  }
  end() {
    const buffer = Buffer.concat(this.#chunks);
    this.#chunks.length = 0;
    return buffer.buffer.slice(buffer.byteOffset, buffer.byteOffset + buffer.byteLength);
  }
}

function stdoutWriter() {
  let chunks = [];
  return {
    write(chunk) {
      const buffer = Buffer.from(chunk);
      chunks.push(buffer);
      return buffer.length;
    },
    flush() {
      const bytes = Buffer.concat(chunks);
      chunks = [];
      return new Promise((resolve, reject) =>
        process.stdout.write(bytes, error => error ? reject(error) : resolve(bytes.length)));
    },
  };
}

module.exports = {
  spawn, spawnSync, which, ArrayBufferSink, file, sleep, inspect,
  sleepSync: ms => Atomics.wait(lock, 0, 0, ms),
  fileURLToPath, pathToFileURL, gc: globalThis.gc,
  get argv() { return process.argv; },
  stdout: { writer: stdoutWriter },
};
