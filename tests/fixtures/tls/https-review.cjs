const assert = require('node:assert/strict');
const fs = require('node:fs');
const https = require('node:https');
const tls = require('node:tls');
const { once } = require('node:events');

(async () => {
  const mode = 'REVIEW_MODE';
  const watchdog = setTimeout(() => { throw Error('HTTPS stalled: ' + mode); }, 2500);
  const trust = { ca: fs.readFileSync('ca.pem'), servername: 'localhost' };
  let continued = false;
  let pausedSocket;
  const server = tls.createServer({
    key: fs.readFileSync('key.pem'), cert: fs.readFileSync('cert.pem'),
  }, (socket) => {
    let request = '';
    socket.on('data', (chunk) => {
      request += chunk;
      const split = request.indexOf('\r\n\r\n');
      if (split === -1) return;
      if (mode === 'continue') {
        const body = request.slice(split + 4);
        if (!continued) {
          assert.equal(body, '');
          assert.match(request, /expect: 100-continue\r\n/i);
          continued = true;
          socket.write('HTTP/1.1 100 Continue\r\n\r\n');
          return;
        }
        if (body.length < 3) return;
        assert.equal(body, 'abc');
      } else if (mode === 'continue-final' && request.startsWith('POST ')) {
        pausedSocket = socket;
        socket.removeAllListeners('data');
        socket.pause();
        socket.write('HTTP/1.1 100 Continue\r\n\r\n');
        setTimeout(() => {
          socket.write('HTTP/1.1 417 Expectation Failed\r\nContent-Length: 2\r\nConnection: close\r\n\r\nno');
        }, 30);
        return;
      } else if (mode.startsWith('early-final') && request.startsWith('POST ')) {
        assert.match(request, /expect: 100-continue\r\n/i);
        socket.write('HTTP/1.1 417 Expectation Failed\r\nContent-Length: 0\r\n\r\n');
        return;
      } else if (mode === 'flush') {
        assert.match(request, /x-flushed: value\r\n/i);
      }
      socket.end('HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok');
    });
  });
  server.listen(0, '127.0.0.1');
  await once(server, 'listening');
  const url = new URL('https://127.0.0.1:' + server.address().port + '/');
  async function checkResponse(req) {
    const [response] = await once(req, 'response');
    assert.equal(response.statusCode, 200);
    let body = '';
    for await (const chunk of response) body += chunk;
    assert.equal(body, 'ok');
  }
  if (mode === 'agent') {
    await checkResponse(https.get(url, { agent: new https.Agent(trust), servername: 'wrong.example' }));
    const crl = fs.readFileSync('crl.pem');
    const agent = new https.Agent(trust);
    assert.notEqual(agent.getName({}), agent.getName({ crl }));
    assert.notEqual(agent.getName({}), agent.getName({ rejectUnauthorized: false }));
    assert.equal(agent.getName({ servername: 'wrong.example' }), agent.getName({}));
    const req = https.get(url, { agent: new https.Agent({ ...trust, crl }) });
    const [err] = await once(req, 'error');
    assert.equal(err.code, 'CERT_REVOKED');
    let lookedUp = false;
    const withLookup = new https.Agent({ ...trust, lookup(name, _options, callback) {
      assert.equal(name, 'https-agent.test');
      lookedUp = true;
      callback(null, '127.0.0.1', 4);
    } });
    await checkResponse(https.get({ host: 'https-agent.test', port: +url.port, agent: withLookup }));
    assert(lookedUp);
  } else if (mode === 'factory') {
    let calls = 0;
    await checkResponse(https.get(url, { ...trust, createConnection(options) {
      calls++;
      return tls.connect(options);
    } }));
    class Agent extends https.Agent {
      createConnection(options, callback) {
        calls++;
        const socket = super.createConnection(options);
        socket.once('error', callback);
        socket.once('secureConnect', () => {
          socket.removeListener('error', callback);
          callback(null, socket);
        });
      }
    }
    await checkResponse(https.get(url, { ...trust, agent: new Agent() }));
    assert.equal(calls, 2);
  } else if (mode === 'lookup') {
    const lookupError = Object.assign(new Error('custom lookup failed'), { code: 'ENOTFOUND' });
    const agent = new https.Agent({ ...trust, maxSockets: 1 });
    const req = https.get({ host: 'localhost', port: +url.port, agent, lookup(_name, _options, cb) {
      cb(lookupError);
    } });
    const next = https.get({ host: 'localhost', port: +url.port, agent, lookup(_name, _options, cb) {
      cb(null, '127.0.0.1', 4);
    } });
    const [, [err]] = await Promise.all([checkResponse(next), once(req, 'error')]);
    assert.equal(err, lookupError);
  } else if (mode === 'continue-final') {
    const agent = new https.Agent({ ...trust, maxSockets: 1 });
    const body = Buffer.alloc(16 * 1024 * 1024);
    const req = https.request(url, {
      agent, method: 'POST', headers: { Expect: '100-continue', 'Content-Length': body.length },
    });
    let writeResult;
    req.on('error', () => {});
    req.once('continue', () => {
      writeResult = new Promise((resolve) => {
        req.write(body, (err) => resolve(err ?? 'success'));
      });
    });
    const res = await new Promise((resolve) => req.once('response', resolve));
    assert.equal(res.statusCode, 417);
    let received = '';
    for await (const chunk of res) received += chunk;
    assert.equal(received, 'no');
    assert(await writeResult instanceof Error);
    pausedSocket.destroy();
    await checkResponse(https.get(url, { agent }));
  } else if (mode === 'early-final' || mode === 'early-final-body') {
    const agent = new https.Agent({ ...trust, maxSockets: 1 });
    const req = https.request(url, {
      agent, method: 'POST', headers: { Expect: '100-continue', 'Content-Length': 3 },
    });
    const [res] = await once(req, 'response');
    assert.equal(res.statusCode, 417);
    res.resume();
    await once(res, 'end');
    await checkResponse(https.get(url, { agent }));
    if (mode === 'early-final') {
      const finished = once(req, 'finish');
      req.end();
      await finished;
    } else {
      const failed = once(req, 'error');
      req.end('abc');
      const [err] = await failed;
      assert.equal(err.code, 'ERR_STREAM_DESTROYED');
    }
  } else if (mode === 'positional') {
    const agent = new https.Agent();
    const config = { ...trust, host: '127.0.0.1' };
    for (const args of [[{ ...config, port: +url.port }], [+url.port, config],
      [+url.port, '127.0.0.1', trust], [+url.port, undefined, config], [+url.port, null, config]]) {
      const socket = agent.createConnection(...args);
      await once(socket, 'secureConnect');
      assert.equal(socket.authorized, true);
      socket.end('GET / HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n');
      let raw = '';
      for await (const chunk of socket) raw += chunk;
      assert.match(raw, /^HTTP\/1.1 200 OK\r\n/);
    }
  } else if (mode === 'flush') {
    const req = https.request(url, { ...trust, headers: { 'X-Flushed': 'value' } });
    req.flushHeaders();
    assert(req.headersSent);
    assert.throws(() => req.setHeader('X-Flushed', 'other'), { code: 'ERR_HTTP_HEADERS_SENT' });
    assert.throws(() => req.removeHeader('X-Flushed'), { code: 'ERR_HTTP_HEADERS_SENT' });
    const done = checkResponse(req);
    req.end();
    await done;
  } else {
    const req = https.request(url, {
      ...trust, method: 'POST', headers: { Expect: '100-continue', 'Content-Length': 3 },
    });
    req.once('continue', () => req.end('abc'));
    await checkResponse(req);
    assert(continued);
  }
  server.close();
  await once(server, 'close');
  clearTimeout(watchdog);
  console.log(mode);
})().catch((err) => { process.nextTick(() => { throw err; }); });
