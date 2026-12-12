'use strict';

const common = require('./node/common');
let exitCode = process.exitCode;
Object.defineProperty(process, 'exitCode', {
  configurable: true,
  get() {
    common.verifyCalls();
    return exitCode;
  },
  set(value) { exitCode = value; },
});
require('./' + process.argv[2]);
