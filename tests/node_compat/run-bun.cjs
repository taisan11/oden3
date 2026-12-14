'use strict';

require('./bun/preload.cjs');
Object.assign(globalThis, require('./bun/shim.cjs'));
require('./' + process.argv[2]);
