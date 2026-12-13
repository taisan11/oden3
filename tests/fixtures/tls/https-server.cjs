const assert = require('node:assert/strict');
const fs = require('node:fs');
const https = require('node:https');
const tls = require('node:tls');
const { once } = require('node:events');

(async () => {
  const timer = setTimeout(() => { throw Error('HTTPS exchange stalled'); }, 2500);
  let handshakes = 0;
  const server = https.createServer({
    key: fs.readFileSync('key.pem'), cert: fs.readFileSync('cert.pem'),
  }, async (req, res) => {
    assert(req.socket instanceof tls.TLSSocket);
    let body = '';
    for await (const chunk of req) body += chunk;
    res.end(req.url + body);
  });
  assert(server instanceof https.Server);
  server.on('secureConnection', () => handshakes++);
  server.listen(0, '127.0.0.1');
  await once(server, 'listening');
  const url = new URL('https://127.0.0.1:' + server.address().port + '/');
  const agent = new https.Agent({ keepAlive: true, maxSockets: 1, servername: 'localhost' });
  const ca = fs.readFileSync('ca.pem');
  async function exchange(options, upload) {
    const req = https.request(url, { ...options, agent, method: upload ? 'POST' : 'GET' });
    req.end(upload);
    const [res] = await once(req, 'response');
    assert.equal(res.statusCode, 200);
    let body = '';
    for await (const chunk of res) body += chunk;
    assert.equal(body, '/' + (upload ?? ''));
    return req;
  }
  const first = await exchange({ ca }, 'payload');
  const reused = await exchange({ ca });
  assert(reused.reusedSocket);
  assert.equal(reused.socket, first.socket);
  assert.equal(handshakes, 1);
  const unsupported = https.get(url, { agent, ca, checkServerIdentity() {} });
  const [optionError] = await once(unsupported, 'error');
  assert.match(optionError.message, /Unsupported TLS option: checkServerIdentity/);
  await exchange({ rejectUnauthorized: false });
  const strict = https.get(url, { agent });
  const [trustError] = await once(strict, 'error');
  assert.equal(trustError.code, 'UNABLE_TO_VERIFY_LEAF_SIGNATURE');
  const revoked = https.get(url, { agent, ca, crl: fs.readFileSync('crl.pem') });
  const [revocationError] = await once(revoked, 'error');
  assert.equal(revocationError.code, 'CERT_REVOKED');
  assert((await exchange({ ca })).reusedSocket);
  server.close();
  await once(server, 'close');
  clearTimeout(timer);
  console.log('HTTPS server and Agent');
})().catch((err) => { process.nextTick(() => { throw err; }); });
