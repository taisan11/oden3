'use strict';

const fs = require('node:fs');
const paths = require('node:path');
const { tmpdir: path } = require('./index.js');
exports.path = path;
exports.resolve = (...parts) => paths.resolve(path, ...parts);
exports.refresh = () => {
  fs.rmSync(path, { recursive: true, force: true });
  fs.mkdirSync(path, { recursive: true });
};
