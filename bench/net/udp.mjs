import { createSocket } from 'node:dgram';
import { once } from 'node:events';
import { setTimeout as delay } from 'node:timers/promises';

const host = '127.0.0.1';
const [mode, portArg, clientsArg = '32', secondsArg = '10'] = process.argv.slice(2);

if (mode === 'server') {
  const server = createSocket('udp4');
  server.on('message', (data, peer) => server.send(data, peer.port, peer.address));
  server.bind(0, host);
  await once(server, 'listening');
  console.log(server.address().port);
} else if (mode === 'client') {
  const [port, clients, seconds] = [portArg, clientsArg, secondsArg].map(Number);
  if (![port, clients, seconds].every(n => Number.isSafeInteger(n) && n > 0) || port > 65535) {
    throw new Error('Expected positive integers: port, clients, seconds');
  }
  const deadline = setTimeout(() => { throw new Error('UDP benchmark timed out'); }, (seconds + 15) * 1000);
  const payload = Buffer.alloc(1024, 0x66);
  const histogram = new Uint32Array(1_000_001);
  let measuring = false;
  let replies = 0;
  const sockets = await Promise.all(Array.from({ length: clients }, async () => {
    const socket = createSocket('udp4');
    socket.connect(port, host);
    await once(socket, 'connect');
    let sent, count;
    const send = () => {
      count = measuring;
      sent = process.hrtime.bigint();
      socket.send(payload);
    };
    socket.on('message', (data) => {
      if (!data.equals(payload)) throw new Error('Invalid UDP echo');
      if (count && measuring) {
        const us = Number(process.hrtime.bigint() - sent) / 1000;
        histogram[Math.min(Math.floor(us), histogram.length - 1)]++;
        replies++;
      }
      send();
    });
    send();
    return socket;
  }));
  await delay(2000);
  measuring = true;
  const start = process.hrtime.bigint();
  await delay(seconds * 1000);
  const elapsed = Number(process.hrtime.bigint() - start) / 1e9;
  measuring = false;
  for (const socket of sockets) socket.close();
  clearTimeout(deadline);
  if (!replies) throw new Error('No UDP echoes');
  function percentile(fraction) {
    let remaining = Math.ceil(replies * fraction);
    for (let us = 0; us < histogram.length; us++) {
      remaining -= histogram[us];
      if (remaining <= 0) return us / 1000;
    }
  }
  console.log(JSON.stringify({ clients, bytes: payload.length, replies, repliesPerSec: replies / elapsed,
    mibPerSec: replies / elapsed / 1024, p50Ms: percentile(0.5), p99Ms: percentile(0.99) }));
} else {
  throw new Error('Usage: udp.mjs server | client PORT [CLIENTS] [SECONDS]');
}
