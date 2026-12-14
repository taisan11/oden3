'use strict';

const { registerHooks } = require('node:module');
const { pathToFileURL } = require('node:url');

const modules = new Map([
  ['bun', pathToFileURL(require.resolve('./compat.mjs')).href],
  ['bun:test', pathToFileURL(require.resolve('./test.mjs')).href],
]);
registerHooks({
  resolve(specifier, context, nextResolve) {
    const url = modules.get(specifier);
    return url === undefined ? nextResolve(specifier, context) :
      { url, format: 'module', shortCircuit: true };
  },
});
globalThis.Bun = require('./compat.cjs');
