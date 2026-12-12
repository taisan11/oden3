'use strict';

const path = require('node:path');
const util = require('node:util');
const fs = require('node:fs');
const commonDir = path.join(process.env.NODE_TEST_DIR, 'common');

process.execArgv ??= [];
process.config ??= {
  variables: { v8_enable_i18n_support: typeof Intl === 'object', node_shared: false },
};
process.features ??= {};
process.versions ??= {};

function totalmem() {
  const meminfo = fs.readFileSync('/proc/meminfo', 'utf8');
  return Number(/^MemTotal:\s+(\d+) kB$/m.exec(meminfo)[1]) * 1024;
}

function networkInterfaces() {
  // common.hasIPv6 only checks for an IPv6 address on Linux loopback.
  const entries = fs.existsSync('/proc/net/if_inet6') ?
    fs.readFileSync('/proc/net/if_inet6', 'utf8') : '';
  return /[ \t]lo$/m.test(entries) ? { lo: [{ family: 'IPv6' }] } : {};
}

// Match Node's global property descriptors without disabling common's leak check.
for (const name of [
  'enroll', 'unenroll', 'active', '_unrefActive', 'process', 'Buffer', 'URL',
  'DOMException', 'Event', 'EventTarget', 'AbortSignal', 'TextEncoder', 'TextDecoder',
  'URLSearchParams', 'Blob', 'File', 'FormData', 'Request', 'Response', 'Headers',
]) {
  if (Object.prototype.propertyIsEnumerable.call(globalThis, name)) {
    Object.defineProperty(globalThis, name, { enumerable: false });
  }
}
let attemptTimeout = 250;
const net = {
  getDefaultAutoSelectFamilyAttemptTimeout: () => attemptTimeout,
  setDefaultAutoSelectFamilyAttemptTimeout: (value) => { attemptTimeout = value; },
};
const workerThreads = { isMainThread: true };

function getCallSites() {
  const error = {};
  const { prepareStackTrace, stackTraceLimit } = Error;
  try {
    Error.prepareStackTrace = (_, frames) => frames;
    Error.stackTraceLimit = 10;
    Error.captureStackTrace(error, getCallSites);
    return error.stack.map(frame => ({
      scriptName: frame.getScriptNameOrSourceURL(), lineNumber: frame.getLineNumber(),
    }));
  } finally {
    Error.prepareStackTrace = prepareStackTrace;
    Error.stackTraceLimit = stackTraceLimit;
  }
}

const commonOverrides = {
  net,
  worker_threads: workerThreads,
  'node:worker_threads': workerThreads,
  util: util.getCallSites ? util : { ...util, getCallSites },
  get os() {
    const os = require('node:os');
    return Object.assign(Object.create(os), {
      totalmem: os.totalmem ?? totalmem,
      networkInterfaces: os.networkInterfaces ?? networkInterfaces,
    });
  },
};
const tmpdirOverrides = { worker_threads: workerThreads };
const initHooks = path.join(process.env.NODE_TEST_DIR, 'async-hooks', 'init-hooks.js');
module.exports = (filename) => {
  if (filename === path.join(commonDir, 'index.js')) return commonOverrides;
  if (filename === path.join(commonDir, 'tmpdir.js')) return tmpdirOverrides;
  if (filename === initHooks) return tmpdirOverrides;
};
