const assert = require('node:assert/strict');
const fs = require('node:fs');
const tls = require('node:tls');
const https = require('node:https');
const { once } = require('node:events');

(async () => {
  const watchdog = setTimeout(() => { throw Error('HTTPS GET stalled'); }, 2500);
  const server = tls.createServer({
    key: fs.readFileSync('key.pem'), cert: fs.readFileSync('cert.pem'),
  }, (socket) => {
    let request = '';
    socket.on('data', (chunk) => {
      request += chunk;
      if (!request.includes('\r\n\r\n')) return;
      assert(request.startsWith('GET /test?q=1 HTTP/1.1\r\n'));
      socket.end('HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok');
    });
  });
  server.listen(0, '127.0.0.1');
  await once(server, 'listening');
  const req = https.get('https://127.0.0.1:' + server.address().port + '/test?q=1', {
    ca: fs.readFileSync('ca.pem'), servername: 'localhost',
  });
  const [response] = await once(req, 'response');
  assert.equal(response.statusCode, 200);
  assert.equal(response.socket.encrypted, true);
  let body = '';
  for await (const chunk of response) body += chunk;
  assert.equal(body, 'ok');
  server.close();
  await once(server, 'close');
  clearTimeout(watchdog);
  console.log('HTTPS exchange');
})().catch((err) => { process.nextTick(() => { throw err; }); });
