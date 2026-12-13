'use strict';

const path = require('node:path');
const fixturesDir = path.resolve(__dirname, '../fixtures');
exports.fixturesDir = fixturesDir;
exports.path = (...parts) => path.join(fixturesDir, ...parts);
exports.readSync = (...parts) => require('node:fs').readFileSync(exports.path(...parts));
exports.fileURL = (...parts) => require('node:url').pathToFileURL(exports.path(...parts));
exports.utf8TestText = 'ümlaut sechzig €';
