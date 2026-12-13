const assert = require('node:assert/strict');
const fs = require('node:fs');
const net = require('node:net');
const tls = require('node:tls');
const { once } = require('node:events');

(async () => {
  const mode = 'WRAP_MODE';
  const watchdog = setTimeout(() => { throw Error('TLS upgrade stalled: ' + mode); }, 5000);
  const server = tls.createServer({
    key: fs.readFileSync('key.pem'), cert: fs.readFileSync('cert.pem'),
  }, (socket) => socket.end('ok'));
  server.listen(0, '127.0.0.1');
  await once(server, 'listening');
  const port = server.address().port;
  const raw = new net.Socket();
  if (mode !== 'unconnected') raw.connect(port, 'localhost');
  if (mode === 'connected' || mode === 'buffered') {
    await once(raw, 'connect');
    await new Promise((resolve) => setTimeout(resolve, 10));
  }
  const options = { socket: raw, ca: fs.readFileSync('ca.pem') };
  if (mode !== 'hostname') options.servername = 'localhost';
  if (mode === 'buffered') raw.unshift(Buffer.from('unexpected plaintext'));
  const client = tls.connect(options);
  if (mode === 'buffered') {
    client.once('secureConnect', () => { throw Error('buffered input was discarded'); });
    const [error] = await once(client, 'error');
    assert.equal(error.code, 'ERR_TLS_HANDSHAKE_FAILED');
    server.close();
    await once(server, 'close');
    clearTimeout(watchdog);
    console.log(mode);
    return;
  }
  const closed = once(client, 'close');
  let body = '';
  client.on('data', (chunk) => { body += chunk; });
  if (mode === 'unconnected') {
    await new Promise((resolve) => setTimeout(resolve, 10));
    raw.connect(port, '127.0.0.1');
  }
  await once(client, 'secureConnect');
  assert.equal(client.authorized, true);
  await closed;
  assert.equal(body, 'ok');
  server.close();
  await once(server, 'close');
  clearTimeout(watchdog);
  console.log(mode);
})().catch((err) => { process.nextTick(() => { throw err; }); });
