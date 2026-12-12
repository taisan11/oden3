'use strict';

const path = require('node:path');
const fixturesDir = path.resolve(__dirname, '../fixtures');
exports.fixturesDir = fixturesDir;
exports.path = (...parts) => path.join(fixturesDir, ...parts);
