'use strict';

const fixture = process.argv[2];
const common = require('./' + fixture.split('/', 1)[0] + '/common');
const exit = process.exit;
const emit = process.emit;
process.exit = function (code) {
  if (process._exiting) common.verifyCalls();
  exit(code);
};
process.emit = function (name) {
  const emitted = Reflect.apply(emit, this, arguments);
  if (name === 'exit' && process._exiting) common.verifyCalls();
  return emitted;
};
if (fixture.endsWith('/test-buffer-tostring-4gb.js')) common.skip('requires a buffer over 4 GiB');
if (fixture.endsWith('/test-assert-checktag.js') && !common.hasCrypto) common.skip('requires crypto');
if (fixture.endsWith('/test-assert-esm-cjs-message-verify.js')) common.skip('requires --input-type for CommonJS and ESM eval');
if (fixture.endsWith('/test-process-getgroups.js') && !process.getgroups) common.skip('requires process.getgroups');
if (fixture.endsWith('/test-timers-throw-when-cb-not-function.js')) {
  // The Web globals also accept script text; the Node timer module requires functions.
  const { setTimeout, setInterval } = require('node:timers');
  Object.assign(globalThis, { setTimeout, setInterval });
}
process.argv.splice(1, 2, require('node:path').resolve(fixture));
require('./' + fixture);
