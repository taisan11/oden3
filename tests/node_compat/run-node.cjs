'use strict';

const common = require('./node/common');
let exitCode = process.exitCode;
const exit = process.exit;
process.exit = function (code) {
  common.verifyCalls();
  exit(code);
};
Object.defineProperty(process, 'exitCode', {
  configurable: true,
  get() {
    common.verifyCalls();
    return exitCode;
  },
  set(value) { exitCode = value; },
});
const fixture = process.argv[2];
if (fixture.endsWith('/test-buffer-tostring-4gb.js')) common.skip('requires a buffer over 4 GiB');
process.argv.splice(1, 2, require('node:path').resolve(fixture));
require('./' + fixture);
