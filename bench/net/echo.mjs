import { once } from 'node:events';
import { readFileSync } from 'node:fs';
import { createConnection, createServer } from 'node:net';
import { setTimeout as delay } from 'node:timers/promises';
import * as tls from 'node:tls';
import { fileURLToPath } from 'node:url';

const args = process.argv.slice(2);
const secure = args[0] === '--tls';
if (secure) args.shift();
const [mode, portArg, connectionsArg = '32', secondsArg = '10', bytesArg = '1024'] = args;
const host = '127.0.0.1';
const ready = secure ? 'secureConnect' : 'connect';
const fixture = (file) => readFileSync(fileURLToPath(new URL('../../tests/fixtures/tls/' + file, import.meta.url)));

function positiveInteger(arg, name, maximum) {
  const value = Number(arg);
  if (!Number.isSafeInteger(value) || value <= 0 || value > maximum) throw new Error('Invalid ' + name);
  return value;
}

if (mode === 'server') {
  function echo(socket) {
    socket.setNoDelay(true);
    socket.on('error', (err) => {
      if (err.code !== 'ECONNRESET' && err.code !== 'EPIPE') throw err;
    });
    socket.on('data', (chunk) => {
      if (!socket.write(chunk)) socket.pause();
    });
    socket.on('drain', () => socket.resume());
  }
  const server = secure
    ? tls.createServer({ key: fixture('server-key.pem'), cert: fixture('server-cert.pem') }, echo)
    : createServer(echo);
  server.listen(0, host);
  await once(server, 'listening');
  console.log(server.address().port);
} else if (mode === 'client') {
  const port = positiveInteger(portArg, 'port', 65535);
  const connections = positiveInteger(connectionsArg, 'connections', 4096);
  const seconds = positiveInteger(secondsArg, 'seconds', 3600);
  const bytes = positiveInteger(bytesArg, 'message size', 1024 * 1024);
  const payload = Buffer.alloc(bytes, 0x66);
  const histogram = new Uint32Array(1_000_001);
  let replies = 0;
  let phase = 'warmup';
  const ca = secure ? fixture('ca.pem') : undefined;
  function connect() {
    const socket = secure
      ? tls.connect({ host, port, ca, servername: 'localhost' })
      : createConnection({ host, port });
    socket.setNoDelay(true);
    let received = 0;
    let sent;
    let timed;
    function send() {
      timed = phase === 'measure';
      sent = process.hrtime.bigint();
      socket.write(payload);
    }
    socket.once(ready, send);
    socket.on('data', (chunk) => {
      received += chunk.length;
      if (received > bytes || chunk[0] !== 0x66 || chunk[chunk.length - 1] !== 0x66) {
        throw new Error('Invalid echo');
      }
      if (received !== bytes) return;
      if (timed && phase === 'measure') {
        const us = Number(process.hrtime.bigint() - sent) / 1000;
        histogram[Math.min(Math.floor(us), histogram.length - 1)]++;
        replies++;
      }
      received = 0;
      if (phase !== 'done') send();
      else socket.end();
    });
    return socket;
  }
  const sockets = Array.from({ length: connections }, connect);
  const deadline = globalThis.setTimeout(() => { throw new Error('Echo benchmark timed out'); }, (seconds + 15) * 1000);
  await Promise.all(sockets.map((socket) => once(socket, ready)));
  await delay(2000);
  phase = 'measure';
  const start = process.hrtime.bigint();
  await delay(seconds * 1000);
  phase = 'done';
  const elapsed = Number(process.hrtime.bigint() - start) / 1e9;
  await Promise.all(sockets.map((socket) => once(socket, 'close')));
  globalThis.clearTimeout(deadline);
  if (!replies) throw new Error('No complete echoes');
  function percentile(fraction) {
    let remaining = Math.ceil(fraction * replies);
    for (let us = 0; us < histogram.length; us++) {
      remaining -= histogram[us];
      if (remaining <= 0) return (us / 1000).toFixed(3);
    }
  }
  console.log(JSON.stringify({
    connections, bytes, repliesPerSec: (replies / elapsed).toFixed(0),
    echoedMiBPerSec: (replies * bytes / elapsed / 2 ** 20).toFixed(2),
    p50Ms: percentile(0.5), p99Ms: percentile(0.99),
  }));
} else {
  throw new Error('usage: echo.mjs [--tls] server | echo.mjs [--tls] client PORT [CONNECTIONS] [SECONDS] [BYTES]');
}
