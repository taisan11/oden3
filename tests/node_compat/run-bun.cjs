'use strict';

Object.assign(globalThis, require('./bun/shim.cjs'));
require('./' + process.argv[2]);
