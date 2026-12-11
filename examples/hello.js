const { EventEmitter } = require('node:events');
const { basename } = require('node:path');
const { format } = require('node:util');

const events = new EventEmitter();
events.once('ready', (name) => console.log(format('Hello, %s!', name)));
process.nextTick(() => events.emit('ready', process.argv[2] || 'world'));

require('node:fs/promises').readFile(__filename, 'utf8').then((source) => {
  setTimeout(() => console.log('%s: %d bytes', basename(__filename), Buffer.byteLength(source)), 10);
});
