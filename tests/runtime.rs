use std::{
    fs,
    path::PathBuf,
    process::{Command, Output},
    sync::atomic::{AtomicUsize, Ordering},
};

static NEXT: AtomicUsize = AtomicUsize::new(0);

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        let prefix = std::env::temp_dir();
        loop {
            let path = prefix.join(format!(
                "oden3-test-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            match fs::create_dir(&path) {
                Ok(()) => return Self(path),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => panic!("{error}"),
            }
        }
    }

    fn write(&self, name: &str, contents: &str) {
        let path = self.0.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, contents).unwrap();
    }

    fn run(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_oden3"))
            .current_dir(&self.0)
            .env("ODEN3_TEST", "found")
            .args(args)
            .output()
            .unwrap()
    }

    fn check(&self, body: &str) -> Output {
        self.write(
            "main.js",
            &format!(
                "function check(value, label) {{ if (!value) throw new Error(label); }}\n{body}"
            ),
        );
        let output = self.run(&["main.js", "argument"]);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        output
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn stdout(output: &Output) -> &str {
    std::str::from_utf8(&output.stdout).unwrap()
}

fn stderr(output: &Output) -> &str {
    std::str::from_utf8(&output.stderr).unwrap()
}

fn tls_fixture() -> Fixture {
    let fixture = Fixture::new();
    for (name, pem) in [
        ("ca.pem", include_str!("fixtures/tls/ca.pem")),
        ("cert.pem", include_str!("fixtures/tls/server-cert.pem")),
        ("crl.pem", include_str!("fixtures/tls/server-crl.pem")),
        ("empty-crl.pem", include_str!("fixtures/tls/empty-crl.pem")),
        (
            "expired-crl.pem",
            include_str!("fixtures/tls/expired-crl.pem"),
        ),
        ("key.pem", include_str!("fixtures/tls/server-key.pem")),
    ] {
        fixture.write(name, pem);
    }
    fixture
}

#[test]
fn http2_multiplexes_bodies_trailers_and_resets() {
    let output = Fixture::new().check(
        r#"
const assert = require('node:assert/strict');
const h2 = require('node:http2');
const { once } = require('node:events');
const timeout = setTimeout(() => { throw new Error('HTTP/2 timed out'); }, 5000);
const body = Buffer.alloc(256 * 1024, 97);
let receivedPartial;
const partialRead = new Promise(resolve => { receivedPartial = resolve; });
const server = h2.createServer();
server.on('stream', async (stream, headers) => {
  if (headers[':path'] === '/reset') return stream.close(h2.constants.NGHTTP2_CANCEL);
  if (headers[':path'] === '/partial') {
    stream.respond();
    stream.write('partial');
    await partialRead;
    stream.close(h2.constants.NGHTTP2_CANCEL);
    return;
  }
  if (headers[':path'] === '/echo') {
    const chunks = [];
    for await (const chunk of stream) chunks.push(chunk);
    stream.respond({ ':status': 201, 'x-mode': 'echo' }, { waitForTrailers: true });
    stream.on('wantTrailers', () => stream.sendTrailers({ 'x-final': 'yes' }));
    stream.end(Buffer.concat(chunks));
  } else {
    stream.respond();
    stream.end('other');
  }
});

(async () => {
  server.listen(0, '127.0.0.1');
  await once(server, 'listening');
  const client = h2.connect('http://127.0.0.1:' + server.address().port);
  const echo = client.request({ ':path': '/echo', ':method': 'POST' });
  const reset = client.request({ ':path': '/reset' });
  const other = client.request({ ':path': '/other' });
  const response = once(echo, 'response');
  const trailers = once(echo, 'trailers');
  const resetDone = once(reset, 'close');
  const read = async (stream) => {
    const chunks = [];
    for await (const chunk of stream) chunks.push(chunk);
    return Buffer.concat(chunks);
  };
  const echoBody = read(echo);
  const otherBody = read(other);
  echo.end(body);
  assert.equal(String(await otherBody), 'other');
  const [headers] = await response;
  assert.equal(headers[':status'], 201);
  assert.equal(headers['x-mode'], 'echo');
  assert.deepStrictEqual(await echoBody, body);
  assert.equal((await trailers)[0]['x-final'], 'yes');
  await resetDone;
  assert.equal(reset.rstCode, h2.constants.NGHTTP2_CANCEL);
  const partial = client.request({ ':path': '/partial' });
  let aborted = 0;
  partial.on('aborted', () => { aborted++; });
  const chunks = [];
  await assert.rejects(async () => {
    for await (const chunk of partial) {
      chunks.push(chunk);
      receivedPartial();
    }
  }, { code: 'ERR_STREAM_PREMATURE_CLOSE' });
  assert.equal(String(Buffer.concat(chunks)), 'partial');
  assert.equal(aborted, 1);
  assert.equal(partial.rstCode, h2.constants.NGHTTP2_CANCEL);
  const close = once(client, 'close');
  client.close();
  await close;
  await new Promise(resolve => server.close(resolve));
  clearTimeout(timeout);
  console.log('HTTP/2 streams complete');
})();
"#,
    );
    assert_eq!(stdout(&output).trim(), "HTTP/2 streams complete");
}

#[test]
fn http2_compatibility_response_and_upload_lifecycle() {
    let output = Fixture::new().check(
        r#"
const assert = require('node:assert/strict');
const { once } = require('node:events');
const h2 = require('node:http2');
const timeout = setTimeout(() => { throw new Error('HTTP/2 compatibility timed out'); }, 5000);
const body = Buffer.alloc(256 * 1024, 97);
let finishedAbort;
const abortHandled = new Promise(resolve => { finishedAbort = resolve; });
const server = h2.createServer(async (req, res) => {
  if (req.url === '/abort-response') {
    let streamAborted = 0;
    let requestAborted = 0;
    req.stream.on('aborted', () => { streamAborted++; });
    req.on('aborted', () => { requestAborted++; });
    const closed = once(req.stream, 'close');
    assert.equal(String(await read(req)), 'upload');
    assert.equal(req.complete, true);
    res.write('partial response');
    await closed;
    assert.equal(streamAborted, 1);
    assert.equal(requestAborted, 1);
    assert.equal(req.aborted, true);
    assert.equal(req.complete, true);
    finishedAbort();
    return;
  }
  if (req.url === '/destroy') return res.destroy();
  if (req.url === '/discard') return res.end('ignored');
  if (req.url === '/flush') return;
  if (req.url === '/final-first') {
    assert.equal(res.writeContinue(), false);
    return;
  }
  if (req.url === '/continue-checked') assert.fail('checkContinue must replace request');
  await echo(req, res);
});
async function echo(req, res) {
  const chunks = [];
  for await (const chunk of req) chunks.push(chunk);
  res.end(Buffer.concat(chunks));
}
server.on('stream', (stream, headers) => {
  if (headers[':path'] === '/final-first') {
    stream.respond({ ':status': 417 }, { endStream: true });
  }
  if (headers[':path'] === '/flush') {
    stream.end(body);
    stream.close(h2.constants.NGHTTP2_NO_ERROR);
  }
});
async function read(stream) {
  const chunks = [];
  for await (const chunk of stream) chunks.push(chunk);
  return Buffer.concat(chunks);
}

(async () => {
  server.listen(0, '127.0.0.1');
  await once(server, 'listening');
  const client = h2.connect('http://127.0.0.1:' + server.address().port);
  async function continueRequest(path) {
    const req = client.request({ ':path': path, ':method': 'POST', expect: '100-continue' });
    const response = read(req);
    await once(req, 'continue');
    req.end(body);
    assert.deepStrictEqual(await response, body);
  }
  await continueRequest('/continue-default');
  server.on('checkContinue', (req, res) => {
    res.writeContinue();
    return echo(req, res);
  });
  await continueRequest('/continue-checked');
  server.removeAllListeners('checkContinue');
  const refused = client.request({ ':path': '/final-first', ':method': 'POST', expect: '100-continue' });
  const refusedResponse = once(refused, 'response');
  refused.end();
  assert.equal((await refusedResponse)[0][':status'], 417);
  assert.equal((await read(refused)).length, 0);
  const skipped = client.request({ ':path': '/discard', ':method': 'POST' });
  skipped.end(body);
  assert.equal(String(await read(skipped)), 'ignored');
  const other = client.request({ ':path': '/echo', ':method': 'POST' });
  other.end(body);
  assert.deepStrictEqual(await read(other), body);
  const destroyed = client.request({ ':path': '/destroy' });
  let received = false;
  destroyed.on('response', () => { received = true; });
  await once(destroyed, 'close');
  assert.equal(received, false);
  assert.equal(destroyed.rstCode, h2.constants.NGHTTP2_CANCEL);
  assert.deepStrictEqual(await read(client.request({ ':path': '/flush' })), body);
  const aborted = client.request({ ':path': '/abort-response', ':method': 'POST' });
  aborted.once('data', () => aborted.close(h2.constants.NGHTTP2_CANCEL));
  aborted.end('upload');
  await abortHandled;
  const close = once(client, 'close');
  client.close();
  await close;
  await new Promise(resolve => server.close(resolve));
  clearTimeout(timeout);
  console.log('HTTP/2 compatibility complete');
})();
"#,
    );
    assert_eq!(stdout(&output).trim(), "HTTP/2 compatibility complete");
}

#[test]
fn http2_compatibility_upload_ends_when_stream_is_destroyed() {
    let output = Fixture::new().check(
        r#"
const assert = require('node:assert/strict');
const { once } = require('node:events');
const h2 = require('node:http2');
const timeout = setTimeout(() => { throw new Error('HTTP/2 upload abort timed out'); }, 5000);
let started, finished;
const reading = new Promise(resolve => { started = resolve; });
const handled = new Promise(resolve => { finished = resolve; });
const server = h2.createServer(async (req) => {
  const closed = new Promise(resolve => req.once('close', resolve));
  const failed = once(req, 'error');
  let aborted = 0;
  req.on('aborted', () => { aborted++; });
  try {
    for await (const chunk of req) started();
    assert.fail('Incomplete upload ended normally');
  } catch (err) {
    assert.equal(err.code, 'ERR_STREAM_PREMATURE_CLOSE');
  }
  await closed;
  assert.equal((await failed)[0].code, 'ERR_STREAM_PREMATURE_CLOSE');
  assert.equal(aborted, 1);
  assert.equal(req.complete, false);
  finished();
});
(async () => {
  server.listen(0, '127.0.0.1');
  await once(server, 'listening');
  const client = h2.connect('http://127.0.0.1:' + server.address().port);
  const upload = client.request({ ':method': 'POST' });
  upload.write('partial');
  await reading;
  client.destroy();
  await handled;
  await new Promise(resolve => server.close(resolve));
  clearTimeout(timeout);
  console.log('HTTP/2 upload aborted');
})();
"#,
    );
    assert_eq!(stdout(&output).trim(), "HTTP/2 upload aborted");
}

#[test]
fn http2_no_error_reset_keeps_completed_response_readable() {
    let output = Fixture::new().check(
        r#"
const assert = require('node:assert/strict');
const { once } = require('node:events');
const h2 = require('node:http2');
const timeout = setTimeout(() => { throw new Error('HTTP/2 normal reset timed out'); }, 5000);
const body = Buffer.alloc(32 * 1024, 97);
const server = h2.createServer();
server.on('stream', stream => {
  stream.end(body);
  stream.close(h2.constants.NGHTTP2_NO_ERROR);
});
(async () => {
  server.listen(0, '127.0.0.1');
  await once(server, 'listening');
  const client = h2.connect('http://127.0.0.1:' + server.address().port);
  const req = client.request({ ':method': 'POST' });
  const finished = once(req, 'finish');
  req.write(Buffer.alloc(256 * 1024));
  await finished;
  assert.equal(req.destroyed, false);
  await new Promise((resolve, reject) => {
    assert.equal(req.write('discard this', err => err ? reject(err) : resolve()), true);
  });
  await new Promise((resolve, reject) => {
    assert.equal(req.end('discard this too', 'utf8', err => err ? reject(err) : resolve()), req);
  });
  assert.equal(req.destroyed, false);
  const chunks = [];
  for await (const chunk of req) chunks.push(chunk);
  assert.deepStrictEqual(Buffer.concat(chunks), body);
  req.destroy();
  const writeError = await new Promise(resolve => {
    assert.equal(req.write('after destroy', resolve), false);
  });
  assert.equal(writeError?.code, 'ERR_STREAM_DESTROYED');
  const endError = await new Promise(resolve => {
    assert.equal(req.end('after destroy', 'utf8', resolve), req);
  });
  assert.equal(endError?.code, 'ERR_STREAM_DESTROYED');
  const close = once(client, 'close');
  client.close();
  await close;
  await new Promise(resolve => server.close(resolve));
  clearTimeout(timeout);
  console.log('HTTP/2 normal reset preserved response');
})();
"#,
    );
    assert_eq!(
        stdout(&output).trim(),
        "HTTP/2 normal reset preserved response"
    );
}

#[test]
fn http2_secure_compatibility_handler_negotiates_alpn() {
    let output = tls_fixture().check(r#"
const assert = require('node:assert/strict');
const { readFileSync } = require('node:fs');
const { once } = require('node:events');
const { connect, createSecureServer, Http2ServerRequest, Http2ServerResponse } = require('node:http2');
const timeout = setTimeout(() => { throw new Error('TLS HTTP/2 timed out'); }, 5000);
const server = createSecureServer({ cert: readFileSync('cert.pem'), key: readFileSync('key.pem') }, async (req, res) => {
  assert.ok(req instanceof Http2ServerRequest);
  assert.ok(res instanceof Http2ServerResponse);
  assert.equal(req.httpVersion, '2.0');
  assert.equal(req.stream.session.alpnProtocol, 'h2');
  let data = '';
  for await (const chunk of req) data += chunk;
  res.writeHead(202, { 'x-compat': 'yes' });
  res.end(data + req.url);
});

(async () => {
  server.listen(0, '127.0.0.1');
  await once(server, 'listening');
  const client = connect('https://127.0.0.1:' + server.address().port, {
    ca: readFileSync('ca.pem'), servername: 'localhost',
  });
  await once(client, 'connect');
  assert.equal(client.alpnProtocol, 'h2');
  const req = client.request({ ':method': 'POST', ':path': '/compat' });
  const response = once(req, 'response');
  req.end('body');
  let data = '';
  for await (const chunk of req) data += chunk;
  const [headers] = await response;
  assert.equal(headers[':status'], 202);
  assert.equal(headers['x-compat'], 'yes');
  assert.equal(data, 'body/compat');
  const close = once(client, 'close');
  client.close();
  await close;
  await new Promise(resolve => server.close(resolve));
  clearTimeout(timeout);
  console.log('HTTP/2 TLS complete');
})();
"#);
    assert_eq!(stdout(&output).trim(), "HTTP/2 TLS complete");
}

#[test]
fn oden_serve_http2_cleartext_and_tls_with_http1_fallback() {
    let output = tls_fixture().check(r#"
const assert = require('node:assert/strict');
const h2 = require('node:http2');
const https = require('node:https');
const { readFileSync } = require('node:fs');
const { once } = require('node:events');
const timeout = setTimeout(() => { throw new Error('Oden HTTP/2 timed out'); }, 5000);
const body = Buffer.alloc(180000, 97);
const fetch = request => {
  const url = new URL(request.url);
  return new Response(request.body ?? url.protocol, { headers: { 'x-scheme': url.protocol } });
};

(async () => {
  for (const secure of [false, true]) {
    const tls = secure ? { cert: readFileSync('cert.pem'), key: readFileSync('key.pem') } : undefined;
    const server = Oden.serve({ port: 0, fetch, tls });
    const trust = { ca: readFileSync('ca.pem'), servername: 'localhost' };
    const client = h2.connect(server.url, trust);
    const req = client.request({ ':method': 'POST', ':path': '/body' });
    const response = once(req, 'response');
    req.end(body);
    const chunks = [];
    for await (const chunk of req) chunks.push(chunk);
    assert.deepStrictEqual(Buffer.concat(chunks), body);
    assert.equal((await response)[0]['x-scheme'], secure ? 'https:' : 'http:');
    const closed = once(client, 'close');
    client.close();
    await closed;
    if (secure) {
      const text = await new Promise((resolve, reject) => {
        https.get(server.url, trust, res => {
          let body = '';
          res.on('data', chunk => body += chunk);
          res.on('end', () => resolve(body));
          res.on('error', reject);
        }).on('error', reject);
      });
      assert.equal(text, 'https:');
    }
    await server.stop();
  }
  clearTimeout(timeout);
  console.log('Oden HTTP/2 complete');
})();
"#);
    assert_eq!(stdout(&output).trim(), "Oden HTTP/2 complete");
}

#[test]
fn oden_serve_tls_http1_aborts_after_disconnect_and_preserves_half_close() {
    let output = tls_fixture().check(r#"
const assert = require('node:assert/strict');
const { readFileSync } = require('node:fs');
const { once } = require('node:events');
const tls = require('node:tls');
const timeout = setTimeout(() => { throw new Error('TLS HTTP/1.1 disconnect timed out'); }, 5000);
let ready, observed;
const bodyRead = new Promise(resolve => { ready = resolve; });
const disconnected = new Promise(resolve => { observed = resolve; });
const server = Oden.serve({
  port: 0,
  tls: { cert: readFileSync('cert.pem'), key: readFileSync('key.pem') },
  async fetch(request) {
    const aborted = new Promise(resolve => request.signal.addEventListener('abort', resolve, { once: true }));
    assert.equal(await request.text(), 'body');
    if (new URL(request.url).pathname === '/half-close') {
      await new Promise(resolve => setTimeout(resolve, 25));
      assert.equal(request.signal.aborted, false);
      return new Response('ok', { headers: { Connection: 'close' } });
    }
    ready();
    await aborted;
    observed();
    return new Response(null);
  },
});
async function connect() {
  const socket = tls.connect({ port: server.port, host: '127.0.0.1', servername: 'localhost',
    ALPNProtocols: ['http/1.1'], ca: readFileSync('ca.pem'), allowHalfOpen: true });
  await once(socket, 'secureConnect');
  return socket;
}
(async () => {
  const half = await connect();
  let response = '';
  half.on('data', chunk => { response += chunk; });
  const end = once(half, 'end');
  half.end('POST /half-close HTTP/1.1\r\nHost: localhost\r\nContent-Length: 4\r\n\r\nbody');
  await end;
  assert.match(response, /^HTTP\/1\.1 200 [\s\S]*\r\n\r\nok$/);
  const peer = await connect();
  peer.write('POST /disconnect HTTP/1.1\r\nHost: localhost\r\nContent-Length: 4\r\n\r\nbody');
  await bodyRead;
  const stopped = server.stop();
  peer.destroy();
  await disconnected;
  await stopped;
  clearTimeout(timeout);
  console.log('TLS HTTP/1.1 disconnect handled');
})();
"#);
    assert_eq!(stdout(&output).trim(), "TLS HTTP/1.1 disconnect handled");
}

#[test]
fn oden_serve_http2_interoperates_with_curl_when_available() {
    use std::io::{BufRead, BufReader};
    use std::process::Stdio;

    let Ok(version) = Command::new("curl").arg("--version").output() else {
        return;
    };
    if !stdout(&version)
        .split_whitespace()
        .any(|part| part == "HTTP2")
    {
        return;
    }
    let fixture = Fixture::new();
    fixture.write(
        "server.js",
        r#"
const server = Oden.serve({
  port: 0,
  fetch(request) {
    const response = new Response(request.body);
    setTimeout(() => server.stop(), 500);
    return response;
  },
});
console.log(server.port);
"#,
    );
    let mut server = Command::new(env!("CARGO_BIN_EXE_oden3"))
        .current_dir(&fixture.0)
        .arg("server.js")
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut port = String::new();
    BufReader::new(server.stdout.take().unwrap())
        .read_line(&mut port)
        .unwrap();
    let result = Command::new("curl")
        .args([
            "--silent",
            "--show-error",
            "--fail",
            "--max-time",
            "5",
            "--http2-prior-knowledge",
            "--data",
            "independent peer",
        ])
        .arg(format!("http://127.0.0.1:{}/echo", port.trim()))
        .output();
    let _ = server.kill();
    let _ = server.wait();
    let result = result.unwrap();
    assert!(result.status.success(), "{}", stderr(&result));
    assert_eq!(stdout(&result), "independent peer");
}

#[test]
fn https_fails_pending_upload_after_final_response_to_continue() {
    check_https_review("continue-final");
}

#[test]
fn https_releases_agent_slot_after_final_response_without_continue() {
    check_https_review("early-final");
    check_https_review("early-final-body");
}

#[test]
fn https_flush_headers_commits_headers_before_connect() {
    check_https_review("flush");
}

#[test]
fn https_agent_accepts_positional_connection_options() {
    check_https_review("positional");
}

#[test]
fn https_delivers_synchronous_lookup_errors_and_releases_agent_slot() {
    check_https_review("lookup");
}

#[test]
fn https_flushes_expect_headers_before_body() {
    check_https_review("continue");
}

#[test]
fn https_honors_request_and_agent_connection_factories() {
    check_https_review("factory");
}

#[test]
fn https_uses_agent_tls_options() {
    check_https_review("agent");
}

fn check_https_review(mode: &str) {
    let fixture = tls_fixture();
    let output =
        fixture.check(&include_str!("fixtures/tls/https-review.cjs").replace("REVIEW_MODE", mode));
    assert_eq!(stdout(&output).trim(), mode);
}

#[test]
fn https_serves_requests_and_reuses_only_matching_tls_connections() {
    let fixture = tls_fixture();
    let output = fixture.check(include_str!("fixtures/tls/https-server.cjs"));
    assert_eq!(stdout(&output).trim(), "HTTPS server and Agent");
}

#[test]
fn https_get_uses_http_framing_after_tls_handshake() {
    let fixture = tls_fixture();
    let output = fixture.check(include_str!("fixtures/tls/https-client.cjs"));
    assert_eq!(stdout(&output).trim(), "HTTPS exchange");
}

#[test]
fn tls_checks_client_revocation_list() {
    let fixture = tls_fixture();
    let output = fixture.check(
        r#"
        const assert = require('node:assert/strict');
        const fs = require('node:fs');
        const tls = require('node:tls');
        const { once } = require('node:events');
        (async () => {
          const deadline = setTimeout(() => { throw Error('revocation check stalled'); }, 5000);
          const server = tls.createServer({
            key: fs.readFileSync('key.pem'), cert: fs.readFileSync('cert.pem'),
          }, (socket) => socket.end());
          server.listen(0, '127.0.0.1');
          await once(server, 'listening');
          const options = {
            port: server.address().port, host: '127.0.0.1', servername: 'localhost',
            ca: fs.readFileSync('ca.pem'),
            crl: fs.readFileSync('empty-crl.pem', 'utf8') + fs.readFileSync('crl.pem', 'utf8'),
          };
          const strict = tls.connect(options);
          const result = await new Promise((resolve) => {
            strict.once('error', (err) => resolve(err.code));
            strict.once('secureConnect', () => resolve('accepted'));
          });
          assert.equal(result, 'CERT_REVOKED');
          const relaxed = tls.connect({ ...options, rejectUnauthorized: false });
          await once(relaxed, 'secureConnect');
          assert.equal(relaxed.authorized, false);
          assert.equal(relaxed.authorizationError, 'CERT_REVOKED');
          relaxed.resume();
          await once(relaxed, 'close');
          const empty = fs.readFileSync('empty-crl.pem');
          const expired = fs.readFileSync('expired-crl.pem');
          const stale = tls.connect({ ...options, crl: expired });
          const [staleError] = await once(stale, 'error');
          assert.equal(staleError.code, 'CRL_HAS_EXPIRED');
          for (const crl of [[empty, expired], [expired, empty]]) {
            const current = tls.connect({ ...options, crl });
            await once(current, 'secureConnect');
            assert.equal(current.authorized, true);
            current.resume();
            await once(current, 'close');
          }
          server.close();
          await once(server, 'close');
          clearTimeout(deadline);
          console.log('revocation checked');
        })().catch((err) => { process.nextTick(() => { throw err; }); });
        "#,
    );
    assert_eq!(stdout(&output).trim(), "revocation checked");
}

#[test]
fn tls_wrapped_socket_verifies_the_original_hostname() {
    check_tls_socket_wrap("hostname");
}

#[test]
fn tls_wraps_a_connected_socket_and_consumes_buffered_input() {
    check_tls_socket_wrap("connected");
    check_tls_socket_wrap("buffered");
}

#[test]
fn tls_waits_for_an_unconnected_tcp_socket() {
    check_tls_socket_wrap("unconnected");
}

fn check_tls_socket_wrap(mode: &str) {
    let fixture = tls_fixture();
    let output = fixture.check(&include_str!("fixtures/tls/wrap.cjs").replace("WRAP_MODE", mode));
    assert_eq!(stdout(&output).trim(), mode);
}

#[test]
fn tls_stream_backpressure_alpn_and_orderly_shutdown() {
    let fixture = tls_fixture();
    let output = fixture.check(
        r#"
        const assert = require('node:assert/strict');
        const fs = require('node:fs');
        const net = require('node:net');
        const tls = require('node:tls');
        const { once } = require('node:events');
        (async () => {
          const watchdog = setTimeout(() => { throw Error('TLS exchange stalled'); }, 5000);
          const body = Buffer.alloc(256 * 1024, 0x62);
          const server = tls.createServer({
            key: fs.readFileSync('key.pem'), cert: fs.readFileSync('cert.pem'),
            ALPNProtocols: ['test/1', 'test/2'], allowHalfOpen: true,
          }, (socket) => {
            assert(socket instanceof tls.TLSSocket);
            assert(socket instanceof net.Socket);
            assert.equal(socket.servername, 'localhost');
            assert.equal(socket.alpnProtocol, 'test/1');
            socket.pause();
            socket.on('error', (err) => { throw err; });
            setTimeout(() => socket.resume(), 25);
            let received = 0;
            socket.on('data', (chunk) => {
              assert(chunk.equals(body.subarray(received, received + chunk.length)));
              received += chunk.length;
            });
            socket.on('end', () => {
              assert.equal(received, body.length);
              socket.end('ack');
            });
          });
          server.on('tlsClientError', (err) => { throw err; });
          server.listen(0, '127.0.0.1');
          await once(server, 'listening');
          const raw = net.connect(server.address().port, '127.0.0.1');
          const client = tls.connect({
            socket: raw, servername: 'localhost', ca: fs.readFileSync('ca.pem'),
            ALPNProtocols: Buffer.from('\x06test/2\x06test/1'), highWaterMark: 32,
          });
          let reply = '';
          client.setEncoding('utf8');
          client.on('data', (chunk) => { reply += chunk; });
          const closed = once(client, 'close');
          assert.equal(client.write(body), false);
          const drained = once(client, 'drain');
          await once(client, 'secureConnect');
          assert.equal(client.authorized, true);
          assert.equal(client.authorizationError, null);
          assert.equal(client.alpnProtocol, 'test/1');
          const peer = client.getPeerCertificate();
          assert.equal(peer.subject.CN, 'localhost');
          assert.equal(peer.issuer.CN, 'Oden TLS Test CA');
          assert(Buffer.isBuffer(peer.raw));
          assert(peer.serialNumber.length > 0);
          await drained;
          client.end();
          await closed;
          assert.equal(reply, 'ack');
          server.close();
          await once(server, 'close');
          clearTimeout(watchdog);
          console.log('verified TLS exchange');
        })().catch((err) => { process.nextTick(() => { throw err; }); });
        "#,
    );
    assert_eq!(stdout(&output).trim(), "verified TLS exchange");
}

#[test]
fn tls_rejects_invalid_trust_and_hostnames_unless_requested() {
    let fixture = tls_fixture();
    let output = fixture.check(
        r#"
        const assert = require('node:assert/strict');
        const fs = require('node:fs');
        const tls = require('node:tls');
        const { once } = require('node:events');
        (async () => {
          const watchdog = setTimeout(() => { throw Error('TLS verification stalled'); }, 5000);
          let errors = 0;
          const server = tls.createServer({
            key: fs.readFileSync('key.pem'), cert: fs.readFileSync('cert.pem'),
          }, (socket) => socket.end('ok'));
          server.on('tlsClientError', () => errors++);
          server.listen(0, '127.0.0.1');
          await once(server, 'listening');
          const port = server.address().port;
          const ca = fs.readFileSync('ca.pem', 'utf8');
          async function reject(options, code) {
            const conn = tls.connect(port, '127.0.0.1', options, () => { throw Error('unexpected secureConnect'); });
            const [err] = await once(conn, 'error');
            assert.equal(err.code, code);
          }
          await reject({ servername: 'localhost' }, 'UNABLE_TO_VERIFY_LEAF_SIGNATURE');
          await reject({ servername: 'other.example', ca }, 'ERR_TLS_CERT_ALTNAME_INVALID');
          await reject({ ca: [ca] }, 'ERR_TLS_CERT_ALTNAME_INVALID');
          const conn = new tls.TLSSocket(null, { rejectUnauthorized: false });
          conn.connect({ port, host: '127.0.0.1', servername: 'localhost' });
          const closed = once(conn, 'close');
          let data = '';
          conn.on('data', (chunk) => { data += chunk; });
          await once(conn, 'secureConnect');
          assert.equal(conn.authorized, false);
          assert.equal(conn.authorizationError, 'UNABLE_TO_VERIFY_LEAF_SIGNATURE');
          assert.equal(conn.alpnProtocol, false);
          await closed;
          assert.equal(data, 'ok');
          server.close();
          await once(server, 'close');
          assert.equal(errors, 3);
          clearTimeout(watchdog);
          console.log('checked trust and names');
        })().catch((err) => { process.nextTick(() => { throw err; }); });
        "#,
    );
    assert_eq!(stdout(&output).trim(), "checked trust and names");
}

#[test]
fn performance_and_tty_builtins() {
    let fixture = Fixture::new();
    fixture.write(
        "main.mjs",
        r#"
import assert from 'node:assert/strict';
import { performance } from 'node:perf_hooks';
import { isatty } from 'node:tty';
import { createRequire } from 'node:module';
const require = createRequire(import.meta.url);
assert.equal(globalThis.performance, performance);
assert.equal(require('perf_hooks').performance, performance);
assert.equal(require('tty').isatty, isatty);
const before = performance.now();
assert.ok(before >= 0);
assert.ok(Math.abs(performance.timeOrigin + before - Date.now()) < 1000);
await new Promise((resolve) => setTimeout(resolve, 10));
assert.ok(performance.now() > before);
assert.equal(process.stdout.fd, 1);
assert.equal(process.stderr.fd, 2);
if (process.platform !== 'win32') assert.equal(process.kill(process.pid, 0), true);
for (const fd of [0, 1, 2, -1, 1.5, 2 ** 31, '2', undefined]) {
  assert.equal(isatty(fd), false);
}
"#,
    );
    let output = fixture.run(&["main.mjs"]);
    assert!(output.status.success(), "{}", stderr(&output));
}

#[test]
#[cfg(target_os = "linux")]
fn loads_and_caches_node_api_addons() {
    let fixture = Fixture::new();
    fixture.write(
        "addon.c",
        r#"
typedef struct napi_env__ *napi_env;
typedef struct napi_value__ *napi_value;
extern int napi_create_int32(napi_env, int, napi_value *);
extern int napi_set_named_property(napi_env, napi_value, const char *, napi_value);

napi_value napi_register_module_v1(napi_env env, napi_value exports) {
    napi_value answer;
    if (napi_create_int32(env, 42, &answer) != 0 ||
        napi_set_named_property(env, exports, "answer", answer) != 0)
        return 0;
    return exports;
}
"#,
    );
    let compiled = Command::new("cc")
        .current_dir(&fixture.0)
        .args(["-shared", "-fPIC", "addon.c", "-o", "addon.node"])
        .output()
        .unwrap();
    assert!(compiled.status.success(), "{}", stderr(&compiled));
    fs::create_dir(fixture.0.join("directory")).unwrap();
    fs::copy(
        fixture.0.join("addon.node"),
        fixture.0.join("directory/index.node"),
    )
    .unwrap();
    fixture.write("invalid.node", "not a shared library");
    fixture.write(
        "main.cjs",
        r#"
const assert = require('node:assert/strict');
const addon = require('./addon.node');
assert.equal(addon.answer, 42);
assert.equal(require('./addon.node'), addon);
assert.equal(require('./addon'), addon);
assert.equal(require('./directory').answer, 42);
assert.throws(() => require('./invalid.node'), { code: 'ERR_DLOPEN_FAILED' });
const moduleObject = { exports: {} };
process.dlopen(moduleObject, './addon.node');
assert.equal(moduleObject.exports.answer, 42);
"#,
    );
    let output = fixture.run(&["main.cjs"]);
    assert!(output.status.success(), "{}", stderr(&output));
}

#[test]
#[cfg(target_os = "linux")]
fn native_addon_values_callbacks_and_errors() {
    let fixture = Fixture::new();
    fixture.write("addon.c", include_str!("fixtures/node-api-addon.c"));
    fixture.write(
        "static.c",
        r#"
typedef void *(*register_fn)(void *, void *);
typedef struct {
    int version;
    unsigned int flags;
    const char *filename;
    register_fn register_module;
    const char *name;
    void *private;
    void *reserved[4];
} module_t;
extern void napi_module_register(const module_t *);
static void *init(void *env, void *exports) { return exports; }
static const module_t module = {1, 0, 0, init, "legacy", 0, {0}};
__attribute__((constructor)) static void register_module(void) { napi_module_register(&module); }
"#,
    );
    fixture.write("unregistered.c", "int not_an_addon(void) { return 0; }");
    for (c, addon) in [
        ("addon.c", "addon.node"),
        ("static.c", "static.node"),
        ("unregistered.c", "unregistered.node"),
    ] {
        let compiled = Command::new("cc")
            .current_dir(&fixture.0)
            .args(["-shared", "-fPIC", c, "-o", addon])
            .output()
            .unwrap();
        assert!(compiled.status.success(), "{}", stderr(&compiled));
    }
    fixture.write(
        "main.mjs",
        r#"
import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
const require = createRequire(import.meta.url);
const addon = require('./addon.node');
assert.equal(addon.major, Number(process.versions.node.split('.')[0]));
assert.equal(addon.empty.byteLength, 0);
assert.equal(addon.invoke(), undefined);
assert.equal(addon.invoke(() => addon.invoke(() => 13)), 13);
const error = { test: true };
assert.throws(() => addon.raise(error), (caught) => caught === error);
assert.equal(addon.invoke(() => addon.raise(error)), undefined);
assert.equal(new addon.Native().read(), 17);
assert.equal(Buffer.isBuffer(addon.buffer), true);
assert.equal(addon.buffer.toString(), 'abc');
addon.array[0] = 123;
assert.equal(addon.view.getUint16(0, true), 123);
assert.equal(await addon.promise, 42);
const exports = { existing: 55 };
const module = { exports };
process.dlopen(module, './static.node');
assert.equal(module.exports, exports);
assert.deepEqual(require('./static.node'), {});
assert.throws(() => require('./unregistered.node'), { code: 'ERR_DLOPEN_FAILED' });
assert.throws(() => process.dlopen({ exports: undefined }, './addon.node'), { code: 'ERR_DLOPEN_FAILED' });
"#,
    );
    let output = fixture.run(&["main.mjs"]);
    assert!(output.status.success(), "{}", stderr(&output));
}

#[test]
fn diagnostics_and_util_compatibility() {
    let fixture = Fixture::new();
    fixture.write(
        "main.mjs",
        r#"
import assert from 'node:assert/strict';
import diagnostics, { channel, tracingChannel } from 'node:diagnostics_channel';
import types, { isMap } from 'util/types';
import { debug, debuglog, parseArgs, toUSVString, types as utilTypes } from 'node:util';
import { AsyncLocalStorage } from 'node:async_hooks';
import { builtinModules, createRequire, isBuiltin } from 'node:module';
const require = createRequire(import.meta.url);
for (const name of ['diagnostics_channel', 'util/types']) {
  assert.ok(isBuiltin('node:' + name));
  assert.ok(builtinModules.includes(name));
}
assert.equal(diagnostics, require('diagnostics_channel'));
assert.equal(types, utilTypes);
assert.equal(types, require('util/types'));
assert.equal(isMap(new Map()), true);
assert.equal(isMap(Object.create(Map.prototype)), false);
const name = Symbol('test'), c = channel(name);
assert.equal(c, channel(name));
assert.equal(c, new diagnostics.Channel(name));
assert.equal(diagnostics.hasSubscribers(name), false);
assert.equal(c.unsubscribe(() => {}), false);
assert.throws(() => channel(1), { code: 'ERR_INVALID_ARG_TYPE' });
assert.throws(() => c.subscribe(null), { code: 'ERR_INVALID_ARG_TYPE' });
const messages = [];
const listener = (value, publishedName) => messages.push([value, publishedName]);
diagnostics.subscribe(name, listener);
c.publish(42);
assert.equal(diagnostics.unsubscribe(name, listener), true);
c.publish(0);
assert.deepEqual(messages, [[42, name]]);
const publishedError = Error('subscriber error'), order = [];
const throwing = channel('throwing');
throwing.subscribe(() => { throw publishedError; });
throwing.subscribe(() => order.push('subscriber'));
const uncaught = new Promise((resolve) => process.once('uncaughtException', resolve));
throwing.publish();
order.push('returned');
assert.deepEqual(order, ['subscriber', 'returned']);
assert.equal(await uncaught, publishedError);
const idle = tracingChannel('idle'), context = Object.freeze({}), receiver = {}, promise = Promise.resolve(2);
assert.equal(idle.traceSync(function (value) { assert.equal(this, receiver); return value; }, context, receiver, 1), 1);
assert.equal(idle.tracePromise(() => promise, context), promise);
const originalCallback = () => {};
assert.equal(idle.traceCallback((callback) => callback, 0, context, null, originalCallback), originalCallback);
const idleError = Error('idle');
assert.throws(() => idle.traceSync(() => { throw idleError; }, context), (error) => error === idleError);
const storage = new AsyncLocalStorage(), tracing = tracingChannel('work'), stages = [];
tracing.start.bindStore(storage, (ctx) => ctx.input);
tracing.subscribe({ start: () => stages.push('start'), end: () => stages.push('end'),
  asyncStart: () => stages.push('asyncStart'), asyncEnd: () => stages.push('asyncEnd'),
  error: (ctx) => stages.push(ctx.error.message) });
assert.equal(await tracing.tracePromise(async () => storage.getStore() * 2, { input: 4 }), 8);
assert.throws(() => tracing.traceSync(() => { throw Error('boom'); }), /boom/);
assert.deepEqual(stages, ['start', 'end', 'asyncStart', 'asyncEnd', 'start', 'boom', 'end']);
const callbackTracing = tracingChannel('callback'), callbackReceiver = {};
const callbackErrors = [];
callbackTracing.error.subscribe((ctx) => callbackErrors.push(ctx.error));
const callbackError = Error('callback');
for (const args of [[], [callbackError], [null, 42, 'extra']]) {
  assert.equal(callbackTracing.traceCallback(
    (callback) => callback.apply(callbackReceiver, args), 0, {}, null,
    function (...actual) {
      assert.equal(this, callbackReceiver);
      assert.deepEqual(actual, args);
      return 'done';
    }), 'done');
}
assert.deepEqual(callbackErrors, [callbackError]);
assert.equal(debug, debuglog);
process.env.NODE_DEBUG = 'test*,OTHER';
let received;
const log = debuglog('TESTER', (fn) => { received = fn; });
assert.equal(log.enabled, true);
assert.equal(debuglog('silent').enabled, false);
log('test %d', 7);
assert.equal(typeof received, 'function');
assert.equal(toUSVString('\ud800x\ud83d\ude00'), '�x😀');
assert.equal(toUSVString(''), '');
assert.throws(() => toUSVString(Symbol()), TypeError);
const parsed = parseArgs({
  args: ['-vnfirst', '--name', 'second', '--no-verbose', '--', '-literal'],
  options: { name: { type: 'string', short: 'n', multiple: true },
    verbose: { type: 'boolean', short: 'v' }, fallback: { type: 'string', default: 'default' } },
  tokens: true, allowNegative: true, allowPositionals: true,
});
assert.equal(Object.getPrototypeOf(parsed.values), null);
assert.deepEqual({ ...parsed.values }, { name: ['first', 'second'], verbose: false, fallback: 'default' });
assert.deepEqual(parsed.positionals, ['-literal']);
assert.deepEqual(parsed.tokens[1], { kind: 'option', index: 0, name: 'name', rawName: '-n',
  value: 'first', inlineValue: true });
assert.deepEqual(parseArgs({ args: [], tokens: true }).tokens, []);
assert.deepEqual({ ...parseArgs({ args: ['--no-cache', '--no-key=value'], strict: false,
  allowNegative: true }).values }, { cache: false, 'no-key': 'value' });
assert.throws(() => parseArgs({ args: ['--no-cache'], allowNegative: true }), { code: 'ERR_PARSE_ARGS_UNKNOWN_OPTION' });
assert.throws(() => parseArgs({ args: ['--unknown'] }), { code: 'ERR_PARSE_ARGS_UNKNOWN_OPTION' });
assert.throws(() => parseArgs({ args: ['--name', '--other'], options: { name: { type: 'string' } } }),
  { code: 'ERR_PARSE_ARGS_INVALID_OPTION_VALUE' });
"#,
    );
    let output = fixture.run(&["main.mjs"]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert!(stderr(&output).contains(": test 7"));
}

#[test]
fn process_os_resources_and_blob_urls() {
    let fixture = Fixture::new();
    fixture.write(
        "main.mjs",
        r#"
import assert from 'node:assert/strict';
import os from 'node:os';
import { resolveObjectURL } from 'node:buffer';
const previous = process.cpuUsage();
const delta = process.cpuUsage(previous);
assert.ok(delta.user >= 0 && delta.system >= 0);
assert.throws(() => process.cpuUsage(null), { code: 'ERR_INVALID_ARG_TYPE' });
assert.throws(() => process.cpuUsage({ user: -1, system: 0 }), { code: 'ERR_INVALID_ARG_VALUE' });
assert.equal(process.release.name, 'node');
assert.equal(process.release.lts, 'Jod');
assert.ok(process.release.headersUrl.includes(process.version));
assert.equal(Object.getPrototypeOf(process.features), Object.prototype);
assert.equal(typeof process.features.tls, 'boolean');
assert.ok(os.totalmem() > 0 && os.freemem() <= os.totalmem());
assert.ok(os.uptime() >= 0);
assert.equal(os.loadavg().length, 3);
assert.ok(os.version());
assert.equal(String(os.machine), os.machine());
const cpus = os.cpus();
assert.ok(cpus.length > 0);
assert.equal(typeof cpus[0].model, 'string');
assert.equal(typeof cpus[0].speed, 'number');
assert.equal(typeof cpus[0].times.user, 'number');
const user = os.userInfo(null);
assert.ok(user.homedir);
assert.equal(os.userInfo({ encoding: 'BUFFER' }).username.toString(), user.username);
const getterError = new Error('encoding getter');
assert.throws(() => os.userInfo({ get encoding() { throw getterError; } }), (error) => error === getterError);
const homeKey = process.platform === 'win32' ? 'USERPROFILE' : 'HOME';
const savedHome = process.env[homeKey];
delete process.env[homeKey];
assert.equal(os.homedir(), user.homedir);
if (savedHome !== undefined) process.env[homeKey] = savedHome;
if (process.platform !== 'win32') {
  process.env.TMPDIR = '';
  process.env.TMP = '/chosen/';
  assert.equal(os.tmpdir(), '/chosen');
}
assert.ok(process.availableMemory() >= 0 && process.availableMemory() <= os.totalmem());
assert.ok(process.constrainedMemory() >= 0);
assert.equal(os.constants.priority.PRIORITY_NORMAL, 0);
assert.equal(os.constants.priority.PRIORITY_HIGHEST, -20);
if (process.platform !== 'win32') {
  const current = os.getPriority();
  assert.equal(os.getPriority(process.pid), current);
  os.setPriority(current);
  assert.equal(os.getPriority(), current);
  assert.throws(() => os.setPriority(20), { code: 'ERR_OUT_OF_RANGE' });
  assert.throws(() => os.getPriority('pid'), { code: 'ERR_INVALID_ARG_TYPE' });
  assert.throws(() => os.getPriority(-1), (error) => error.name === 'SystemError' &&
    error.code === 'ERR_SYSTEM_ERROR' && error.info?.syscall === 'uv_os_getpriority' &&
    error.info.code === 'ESRCH');
}
const blob = new Blob(['oden'], { type: 'text/plain' });
const id = URL.createObjectURL(blob);
assert.match(id, /^blob:nodedata:/);
const resolved = resolveObjectURL(id);
assert.notEqual(resolved, blob);
assert.equal(await resolved.text(), 'oden');
for (const object of [blob, resolved]) {
  Object.defineProperties(object, { size: { value: 999 }, type: { value: 'text/fake' } });
}
const response = await fetch(id);
assert.equal(response.headers.get('content-length'), '4');
assert.equal(response.headers.get('content-type'), 'text/plain');
assert.equal(await response.text(), 'oden');
URL.revokeObjectURL(id);
URL.revokeObjectURL(id);
assert.equal(resolveObjectURL(id), undefined);
await assert.rejects(fetch(id), TypeError);
assert.throws(() => URL.createObjectURL({}), { code: 'ERR_INVALID_ARG_TYPE' });
assert.throws(() => URL.revokeObjectURL(), { code: 'ERR_MISSING_ARGS' });
"#,
    );
    let output = fixture.run(&["main.mjs"]);
    assert!(output.status.success(), "{}", stderr(&output));
}

#[test]
fn resolves_package_import_aliases() {
    let fixture = Fixture::new();
    fixture.write("package.json", r##"{"imports":{"#mode":{"import":"./esm.mjs","require":"./cjs.cjs"},"#lib/*":"./lib/*.mjs"}}"##);
    fixture.write("esm.mjs", "export default 'import';");
    fixture.write("cjs.cjs", "module.exports = 'require';");
    fixture.write("lib/value.mjs", "export default 'pattern';");
    fixture.write("main.mjs", r#"
import assert from 'node:assert/strict';
import value from '#mode';
import pattern from '#lib/value';
import { createRequire } from 'node:module';
import { formatWithOptions, isDeepStrictEqual, parseEnv, stripVTControlCharacters, styleText, types } from 'node:util';
const require = createRequire(import.meta.url);
assert.equal(value, 'import');
assert.equal(require('#mode'), 'require');
assert.equal(pattern, 'pattern');
assert.throws(() => require('#missing'), { code: 'ERR_PACKAGE_IMPORT_NOT_DEFINED' });
assert.equal(styleText(['red', 'bold'], 'text', { validateStream: false }), '\x1b[31m\x1b[1mtext\x1b[22m\x1b[39m');
assert.equal(stripVTControlCharacters('\x1b[31mtext\x1b[39m'), 'text');
assert.equal(formatWithOptions({ depth: 0 }, '%O', { a: { b: 1 } }), '{ a: [Object] }');
assert.ok(isDeepStrictEqual({ a: [1] }, { a: [1] }));
assert.deepEqual(parseEnv('VAR="a#b"\nEMPTY=\n'), { VAR: 'a#b', EMPTY: '' });
assert.ok(types.isAnyArrayBuffer(new ArrayBuffer(0)));
assert.ok(!types.isAnyArrayBuffer(new Uint8Array(0)));
"#);
    let output = fixture.run(&["main.mjs"]);
    assert!(output.status.success(), "{}", stderr(&output));
}

#[test]
fn vite_runtime_primitives() {
    let fixture = Fixture::new();
    fixture.check(
        r#"
const { once } = require('node:events');
const { MessageChannel } = require('node:worker_threads');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const { port1, port2 } = new MessageChannel();
const received = once(port2, 'message');
const message = { value: 42 };
port1.postMessage(message);
message.value = 0;
const target = new EventTarget();
target.addEventListener('custom', (event) => assert.equal(event.detail, 42), { once: true });
target.dispatchEvent(new CustomEvent('custom', { detail: 42 }));
assert.equal(require('node:crypto').hash('sha256', 'abc'),
  'ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad');
fs.writeFileSync('watched', 'a');
const watcher = fs.watch('watched');
const watchdog = setTimeout(() => { throw new Error('watch did not emit'); }, 2000);
const change = once(watcher, 'change');
fs.writeFileSync('watched', 'longer');
Promise.all([received, change]).then(([[value], [event, filename]]) => {
  assert.deepEqual(value, { value: 42 });
  assert.equal(event, 'change');
  assert.equal(filename, 'watched');
  watcher.close();
  port1.close();
  port2.close();
  clearTimeout(watchdog);
});
"#,
    );
}

#[test]
fn message_port_queues_messages_until_listener_is_added() {
    let fixture = Fixture::new();
    fixture.check(
        r#"
const assert = require('node:assert/strict');
const { once } = require('node:events');
const { MessageChannel } = require('node:worker_threads');
const { port1, port2 } = new MessageChannel();
const watchdog = setTimeout(() => { throw new Error('messages were not delivered'); }, 2000);
port2.on('message', () => { throw new Error('removed listener was called'); });
port2.removeAllListeners();
port1.postMessage(1);
port1.postMessage(2);
setTimeout(async () => {
  assert.deepEqual(await once(port2, 'message'), [1]);
  assert.deepEqual(await once(port2, 'message'), [2]);
  port1.close();
  port2.close();
  clearTimeout(watchdog);
}, 25);
"#,
    );
}

#[test]
fn web_message_ports_share_node_channels_and_transfer_queued_messages() {
    let output = Fixture::new().check(
        r#"
const assert = require('node:assert/strict');
const { once } = require('node:events');
const workerThreads = require('node:worker_threads');
assert.strictEqual(MessageChannel, workerThreads.MessageChannel);
assert.strictEqual(MessagePort, workerThreads.MessagePort);
assert.throws(() => new MessagePort(), TypeError);
assert.throws(() => new MessageEvent(), TypeError);
const watchdog = setTimeout(() => { throw new Error('message was not delivered'); }, 2000);

(async () => {
  const outer = new MessageChannel();
  const inner = new MessageChannel();
  assert.ok(outer.port1 instanceof EventTarget);
  const initPorts = [inner.port1];
  const custom = new MessageEvent('test', {
    data: 42, origin: 'https://example.com', lastEventId: 'id', source: inner.port1, ports: initPorts,
  });
  initPorts.length = 0;
  assert.ok(custom instanceof Event);
  assert.deepEqual([custom.type, custom.data, custom.origin, custom.lastEventId, custom.source, custom.isTrusted],
    ['test', 42, 'https://example.com', 'id', inner.port1, false]);
  assert.deepEqual(custom.ports, [inner.port1]);
  assert.ok(Object.isFrozen(custom.ports));
  const defaultEvent = new MessageEvent('message');
  assert.deepEqual([defaultEvent.data, defaultEvent.origin, defaultEvent.lastEventId, defaultEvent.source, defaultEvent.ports],
    [null, '', '', null, []]);
  assert.throws(() => new MessageEvent('test', { ports: [{}] }), TypeError);

  assert.throws(() => outer.port1.postMessage({}, [outer.port1]), { name: 'DataCloneError' });
  inner.port2.postMessage('queued before transfer');
  const buffer = new Uint8Array([42]).buffer;
  let delivered = false;
  const message = new Promise(resolve => outer.port2.addEventListener('message', event => {
    delivered = true;
    resolve(event);
  }, { once: true }));
  outer.port1.postMessage({ port: inner.port1, again: inner.port1, buffer }, {
    transfer: [inner.port1, buffer],
  });
  assert.equal(buffer.byteLength, 0);
  assert.throws(() => structuredClone(inner.port1, { transfer: [inner.port1] }), { name: 'DataCloneError' });
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(delivered, false);
  outer.port2.start();
  const event = await message;
  assert.ok(event instanceof MessageEvent);
  assert.strictEqual(event.target, outer.port2);
  assert.equal(event.isTrusted, true);
  assert.equal(event.origin, '');
  assert.deepEqual(new Uint8Array(event.data.buffer), Uint8Array.of(42));
  const [moved] = event.ports;
  assert.ok(moved instanceof MessagePort);
  assert.notStrictEqual(moved, inner.port1);
  assert.strictEqual(moved, event.data.port);
  assert.strictEqual(moved, event.data.again);
  const queued = await new Promise(resolve => { moved.onmessage = resolve; });
  assert.equal(queued.data, 'queued before transfer');
  const nodeMessage = once(inner.port2, 'message');
  moved.postMessage('node listener', []);
  assert.deepEqual(await nodeMessage, ['node listener']);

  const extra = new MessageChannel();
  const undefinedMessage = new Promise(resolve => { outer.port2.onmessage = resolve; });
  outer.port1.postMessage(undefined, [extra.port1]);
  const received = await undefinedMessage;
  assert.strictEqual(received.data, undefined);
  assert.equal(received.ports.length, 1);
  assert.ok(Object.isFrozen(received.ports));
  const viaExtraPort = once(extra.port2, 'message');
  received.ports[0].postMessage('port not listed in data');
  assert.deepEqual(await viaExtraPort, ['port not listed in data']);

  const closed = once(outer.port2, 'close');
  outer.port1.close();
  await closed;
  outer.port2.close();
  moved.close();
  inner.port2.close();
  received.ports[0].close();
  extra.port2.close();
  clearTimeout(watchdog);
  console.log('messages and transferred ports delivered');
})();
"#,
    );
    assert_eq!(
        stdout(&output),
        "messages and transferred ports delivered\n"
    );
}

#[test]
fn message_port_drains_before_peer_close() {
    let output = Fixture::new().check(
        r#"
const assert = require('node:assert/strict');
const { on } = require('node:events');
const { port1, port2 } = new MessageChannel();
const messages = on(port2, 'message', { close: ['close'] });
port1.postMessage(1);
port1.postMessage(2);
port1.postMessage(3);
port1.close();
(async () => {
  const received = [];
  for await (const [message] of messages) received.push(message);
  assert.deepEqual(received, [1, 2, 3]);
  console.log('queued messages precede close');
})();
"#,
    );
    assert_eq!(stdout(&output), "queued messages precede close\n");
}

#[test]
fn message_port_cannot_transfer_after_peer_close_notification() {
    let output = Fixture::new().check(
        r#"
const assert = require('node:assert/strict');
const { once } = require('node:events');
const { port1, port2 } = new MessageChannel();
const closed = once(port2, 'close');
port1.close();
(async () => {
  await closed;
  const buffer = new ArrayBuffer(2);
  assert.throws(() => structuredClone(port2, { transfer: [buffer, port2] }),
    { name: 'DataCloneError' });
  assert.equal(buffer.byteLength, 2);
  console.log('closed port rejected without detaching buffer');
})();
"#,
    );
    assert_eq!(
        stdout(&output),
        "closed port rejected without detaching buffer\n"
    );
}

#[test]
fn message_port_dispatches_web_and_node_listeners_in_one_order() {
    let output = Fixture::new().check(
        r#"
const assert = require('node:assert/strict');
const { once } = require('node:events');
const { port1, port2 } = new MessageChannel();
const seen = [];
const removed = () => assert.fail('removed listener ran');
port2.once('message', value => seen.push(['node once', value]));
port2.addEventListener('message', event => {
  seen.push(['web once', event.data]);
  event.stopImmediatePropagation();
}, { once: true });
port2.on('message', removed);
port2.off('message', removed);
port2.on('message', value => seen.push(['node', value]));
port2.addEventListener('message', event => seen.push(['web', event.data]));
port2.prependListener('message', value => seen.push(['prepended', value]));
const closed = once(port2, 'close');
port1.postMessage(1);
port1.postMessage(2);
port1.close();
closed.then(() => {
  assert.deepEqual(seen, [
    ['prepended', 1], ['node once', 1], ['web once', 1],
    ['prepended', 2], ['node', 2], ['web', 2],
  ]);
  console.log('mixed port listeners preserve order');
});
"#,
    );
    assert_eq!(stdout(&output), "mixed port listeners preserve order\n");
}

#[test]
fn structured_clone_preserves_web_objects_and_transfer_failures() {
    let output = Fixture::new().check(
        r#"
const assert = require('node:assert/strict');
(async () => {
  const blob = new Blob(['hello'], { type: 'TEXT/PLAIN' });
  const file = new File([blob], 'hello.txt', { type: blob.type, lastModified: 1234 });
  const failure = new DOMException('not found', 'NotFoundError');
  const quota = new QuotaExceededError('too much', { quota: 42, requested: 50 });
  const date = new Date(1234);
  const err = new TypeError('invalid', { cause: failure });
  const shared = new SharedArrayBuffer(2);
  const input = { values: new Map([[blob, file], [failure, new Set([blob, file, quota])]]),
    blob, file, failure, quota, date, pattern: /a+/gi, err, shared, view: new Uint8Array(shared) };
  input.self = input;
  file.extra = 'not part of a File';
  const copy = structuredClone(input);
  assert.strictEqual(copy.self, copy);
  assert.notStrictEqual(copy.blob, blob);
  assert.ok(copy.blob instanceof Blob);
  assert.ok(copy.file instanceof File);
  assert.ok(copy.failure instanceof DOMException);
  assert.ok(copy.quota instanceof QuotaExceededError);
  assert.strictEqual(copy.values.get(copy.blob), copy.file);
  assert.deepEqual([...copy.values.get(copy.failure)], [copy.blob, copy.file, copy.quota]);
  assert.equal(await copy.blob.text(), 'hello');
  assert.equal(await copy.file.text(), 'hello');
  assert.deepEqual([copy.file.name, copy.file.type, copy.file.lastModified, copy.file.extra],
    ['hello.txt', 'text/plain', 1234, undefined]);
  assert.deepEqual([copy.failure.name, copy.failure.message, copy.failure.code], ['NotFoundError', 'not found', 8]);
  assert.deepEqual([copy.quota.message, copy.quota.quota, copy.quota.requested], ['too much', 42, 50]);
  assert.deepEqual(copy.date, date);
  assert.deepEqual(copy.pattern, input.pattern);
  assert.ok(copy.err instanceof TypeError);
  assert.strictEqual(copy.err.cause, copy.failure);
  assert.notStrictEqual(copy.shared, shared);
  assert.strictEqual(copy.view.buffer, copy.shared);
  copy.view[1] = 42;
  assert.equal(input.view[1], 42);

  const { port1, port2 } = new MessageChannel();
  const buffer = new ArrayBuffer(2);
  assert.throws(() => structuredClone(), TypeError);
  assert.throws(() => structuredClone(port1), { name: 'DataCloneError' });
  assert.throws(() => structuredClone({}, { transfer: [port1, port1] }), { name: 'DataCloneError' });
  assert.throws(() => structuredClone({}, { transfer: [buffer, blob] }), { name: 'DataCloneError' });
  assert.throws(() => structuredClone({ port1, fn() {} }, { transfer: [port1, buffer] }), { name: 'DataCloneError' });
  assert.equal(buffer.byteLength, 2);
  const moved = structuredClone(port1, { transfer: [port1] });
  assert.ok(moved instanceof MessagePort);
  const watchdog = setTimeout(() => { throw new Error('cloned port did not work'); }, 2000);
  const reply = new Promise(resolve => { moved.onmessage = resolve; });
  port2.postMessage(42);
  assert.equal((await reply).data, 42);
  moved.close();
  port2.close();
  clearTimeout(watchdog);
  console.log('Web objects cloned and transfers validated');
})();
"#,
    );
    assert_eq!(
        stdout(&output),
        "Web objects cloned and transfers validated\n"
    );
}

#[test]
fn watch_file_reports_current_and_previous_stats() {
    let fixture = Fixture::new();
    fixture.check(
        r#"
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const filename = 'watched';
fs.writeFileSync(filename, 'a');
const watchdog = setTimeout(() => { throw new Error('watchFile did not emit'); }, 2000);
const discarded = () => { throw new Error('removed listener was called'); };
const watcher = fs.watchFile(filename, { interval: 20 }, discarded);
assert.equal(fs.watchFile(path.resolve(filename), (current, previous) => {
  assert.ok(current instanceof fs.Stats);
  assert.equal(current.size, 6);
  assert.equal(previous.size, 1);
  fs.unwatchFile(filename);
  clearTimeout(watchdog);
}), watcher);
fs.unwatchFile(filename, discarded);
fs.writeFileSync(filename, 'longer');
"#,
    );
}

#[test]
fn watch_file_reports_bigint_stats() {
    Fixture::new().check(
        r#"
const assert = require('node:assert/strict');
const fs = require('node:fs');
fs.writeFileSync('watched', 'a');
const watchdog = setTimeout(() => { throw new Error('watchFile did not emit'); }, 2000);
fs.watchFile('watched', { bigint: true, interval: 20 }, (current, previous) => {
  assert.ok(!(current instanceof fs.Stats));
  assert.equal(current.constructor.name, 'BigIntStats');
  assert.ok(current.isFile());
  assert.equal(current.mtime.getTime(), Number(current.mtimeMs));
  assert.equal(current.size, 6n);
  assert.equal(previous.size, 1n);
  assert.equal(typeof current.ino, 'bigint');
  assert.ok(current.mtimeNs > 0n);
  assert.equal(current.mtimeMs, current.mtimeNs / 1000000n);
  fs.unwatchFile('watched');
  clearTimeout(watchdog);
});
fs.writeFileSync('watched', 'longer');
"#,
    );
}

#[test]
fn watch_file_recreation_reports_last_present_stats() {
    Fixture::new().check(
        r#"
const assert = require('node:assert/strict');
const fs = require('node:fs');
fs.writeFileSync('watched', 'old');
const watchdog = setTimeout(() => { throw new Error('watchFile did not emit'); }, 2000);
fs.watchFile('watched', { interval: 20 }, (current, previous) => {
  assert.equal(previous.size, 3);
  if (current.size === 0) fs.writeFileSync('watched', 'new!');
  else {
    assert.equal(current.size, 4);
    fs.unwatchFile('watched');
    clearTimeout(watchdog);
  }
});
fs.unlinkSync('watched');
"#,
    );
}

#[test]
fn async_hooks_tracks_resources_and_propagates_local_storage() {
    let fixture = Fixture::new();
    fixture.write(
        "main.mjs",
        r#"
      import { AsyncLocalStorage, AsyncResource, createHook, executionAsyncId,
        executionAsyncResource, triggerAsyncId } from 'node:async_hooks';
      import assert from 'node:assert/strict';
      const storage = new AsyncLocalStorage({ defaultValue: 'default' });
      const events = [];
      let id;
      const hook = createHook({
        trackPromises: false,
        init(asyncId, type, trigger, resource) {
          assert.notStrictEqual(type, 'PROMISE');
          if (type !== 'custom') return;
          assert.strictEqual(trigger, executionAsyncId());
          assert.strictEqual(resource.asyncId(), asyncId);
          id = asyncId;
          events.push('init');
        },
        before(asyncId) { if (asyncId === id) events.push('before'); },
        after(asyncId) { if (asyncId === id) events.push('after'); },
        destroy(asyncId) { if (asyncId === id) events.push('destroy'); },
      }).enable();

      const root = executionAsyncId();
      const resource = storage.run('captured', () => new AsyncResource('custom'));
      assert.throws(() => resource.runInAsyncScope(() => {
        assert.strictEqual(storage.getStore(), 'captured');
        assert.strictEqual(executionAsyncResource(), resource);
        assert.strictEqual(executionAsyncId(), id);
        assert.strictEqual(triggerAsyncId(), root);
        throw Error('restore');
      }), /restore/);
      assert.strictEqual(storage.getStore(), 'default');
      assert.strictEqual(executionAsyncId(), root);
      resource.emitDestroy().emitDestroy();

      const out = [];
      await Promise.all(['first', 'second'].map(value => storage.run(value, async () => {
        await Promise.resolve();
        await new Promise(resolve => setTimeout(resolve, 1));
        await new Promise(resolve => process.nextTick(resolve));
        await new Promise(resolve => queueMicrotask(resolve));
        assert.strictEqual(storage.getStore(), value);
        out.push(value);
      })));
      assert.deepStrictEqual(out.sort(), ['first', 'second']);
      assert.strictEqual(storage.getStore(), 'default');
      assert.deepStrictEqual(events, ['init', 'before', 'after', 'destroy']);
      hook.disable();
      "#,
    );
    let output = fixture.run(&["--no-deprecation", "--expose-gc", "main.mjs"]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert!(stderr(&output).is_empty(), "{}", stderr(&output));
}

#[test]
fn async_hooks_tracks_native_promise_lifecycle() {
    Fixture::new().check(
        r#"
      const assert = require('node:assert/strict');
      const { createHook, executionAsyncId, triggerAsyncId } = require('async_hooks');
      const tracked = new Map();
      const byPromise = new WeakMap();
      const hook = createHook({
        init(id, type, trigger, resource) {
          if (type !== 'PROMISE') return;
          tracked.set(id, ['init', trigger]);
          byPromise.set(resource, id);
        },
        before(id) { tracked.get(id)?.push('before'); },
        after(id) { tracked.get(id)?.push('after'); },
        promiseResolve(id) { tracked.get(id)?.push('resolve'); },
      }).enable();
      const parent = Promise.resolve(42);
      const child = parent.then(value => {
        assert.strictEqual(value, 42);
        assert.strictEqual(executionAsyncId(), byPromise.get(child));
        assert.strictEqual(triggerAsyncId(), byPromise.get(parent));
      });
      setImmediate(() => {
        hook.disable();
        assert.deepStrictEqual(tracked.get(byPromise.get(child)),
          ['init', byPromise.get(parent), 'before', 'resolve', 'after']);
      });
      "#,
    );
}

#[test]
fn unhandled_rejection_restores_the_rejecting_async_context() {
    let fixture = Fixture::new();
    fixture.write(
        "main.js",
        r#"
      const assert = require('node:assert/strict');
      const { AsyncLocalStorage, createHook } = require('node:async_hooks');
      const storage = new AsyncLocalStorage();
      const tracked = process.argv[2] === 'tracked';
      if (tracked) createHook({ init() {} }).enable();
      let reject;
      const promise = storage.run('creator', () => new Promise((_, fail) => { reject = fail; }));
      let called = false;
      process.on('unhandledRejection', (error, rejected) => {
        assert.strictEqual(rejected, promise);
        assert.strictEqual(error, 'failure');
        assert.strictEqual(storage.getStore(), 'rejecter');
        called = true;
      });
      storage.run('rejecter', () => reject('failure'));
      setImmediate(() => {
        assert.strictEqual(called, true);
        assert.strictEqual(storage.getStore(), undefined);
      });
      "#,
    );
    for mode in ["tracked", "untracked"] {
        let output = fixture.run(&["--no-deprecation", "main.js", mode]);
        assert!(output.status.success(), "{mode}: {}", stderr(&output));
    }
}

#[test]
fn async_local_storage_disable_releases_the_current_store() {
    let fixture = Fixture::new();
    fixture.write(
        "main.js",
        r#"
      const assert = require('node:assert/strict');
      const { AsyncLocalStorage } = require('node:async_hooks');
      const storage = new AsyncLocalStorage();
      const other = new AsyncLocalStorage();
      other.enterWith('preserved');
      const ref = (() => {
        const store = {};
        storage.enterWith(store);
        storage.disable();
        return new WeakRef(store);
      })();
      setImmediate(() => {
        gc();
        assert.strictEqual(storage.getStore(), undefined);
        assert.strictEqual(other.getStore(), 'preserved');
        assert.strictEqual(ref.deref(), undefined);
      });
      "#,
    );
    let output = fixture.run(&["--expose-gc", "main.js"]);
    assert!(output.status.success(), "{}", stderr(&output));
}

#[test]
fn async_local_storage_scope_preserves_other_stores_on_disposal() {
    Fixture::new().check(
        r#"
      const assert = require('node:assert/strict');
      const { AsyncLocalStorage } = require('node:async_hooks');
      const storage = new AsyncLocalStorage();
      const other = new AsyncLocalStorage();
      storage.enterWith('original');
      {
        using scope = storage.withScope('scoped');
        assert.strictEqual(storage.getStore(), 'scoped');
        other.enterWith('independent');
      }
      assert.strictEqual(storage.getStore(), 'original');
      assert.strictEqual(other.getStore(), 'independent');
      "#,
    );
}

#[test]
fn async_hooks_can_cancel_an_immediate_during_init() {
    Fixture::new().check(
        r#"
      const assert = require('node:assert/strict');
      const { createHook } = require('node:async_hooks');
      let immediateId;
      let destroys = 0;
      const hook = createHook({
        init(id, type, trigger, resource) {
          if (type !== 'Immediate') return;
          immediateId = id;
          clearImmediate(resource);
        },
        destroy(id) { if (id === immediateId) destroys++; },
      }).enable();
      setImmediate(() => assert.fail('cancelled callback ran'));
      setTimeout(() => {
        assert.strictEqual(destroys, 1);
        hook.disable();
      }, 5);
      "#,
    );
}

#[test]
fn oden_serve_round_trip_and_shutdown() {
    let output = Fixture::new().check(r#"
const assert = require('node:assert/strict');
const watchdog = setTimeout(() => { throw new Error('serve timed out'); }, 3000);

(async () => {
  const controller = new AbortController();
  let listening;
  let release;
  const ready = new Promise((resolve) => { release = resolve; });
  let onCancel;
  const cancelled = new Promise((resolve) => { onCancel = resolve; });
  let onDisconnect;
  const disconnected = new Promise((resolve) => { onDisconnect = resolve; });
  let completedSignal;
  let savedRequest;
  const server = Oden.serve({
    hostname: '127.0.0.1',
    port: 0,
    signal: controller.signal,
    onListen(address) { listening = address; },
    async fetch(request) {
      assert.ok(request instanceof Request);
      assert.ok(request.headers instanceof Headers);
      if (request.method === 'GET') {
        assert.equal(request.body, null);
        assert.equal(request.bodyUsed, false);
        assert.equal((await request.clone().bytes()).length, 0);
        assert.equal((await new Request(request).text()), '');
      }
      const url = new URL(request.url);
      if (url.pathname === '/headers') {
        savedRequest = request;
        return new Response('ok', { headers: { 'x-latin1': 'café' } });
      }
      assert.ok(request.signal instanceof AbortSignal);
      if (url.pathname === '/ready') return new Response(null, { status: 204 });
      if (url.pathname === '/fail') throw new Error('handler failed');
      if (url.pathname === '/head') return new Response('ignored', { headers: { 'x-head': 'yes' } });
      if (url.pathname === '/cancel') {
        request.signal.addEventListener('abort', onDisconnect, { once: true });
        return new Response(new ReadableStream({
          async pull(output) {
            await new Promise((resolve) => setTimeout(resolve, 10));
            output.enqueue(new Uint8Array(1024).fill(1));
          },
          cancel() { onCancel(); },
        }));
      }
      if (url.pathname === '/stream') {
        completedSignal = request.signal;
        let index = 0;
        const encoder = new TextEncoder();
        return new Response(new ReadableStream({
          async pull(output) {
            if (index++ === 0) output.enqueue(encoder.encode('first'));
            else {
              await ready;
              output.enqueue(encoder.encode('second'));
              output.close();
            }
          },
        }));
      }
      assert.equal(request.method, 'POST');
      assert.equal(url.searchParams.get('query'), 'value');
      assert.equal(request.headers.get('x-test'), 'round-trip');
      const body = await request.text();
      return new Response(body.toUpperCase(), { status: 201, headers: [
        ['x-reply', 'yes'], ['set-cookie', 'one=1'], ['set-cookie', 'two=2'],
      ] });
    },
  });
  assert.ok(server.port > 0);
  assert.deepEqual(listening, { hostname: server.hostname, port: server.port });
  assert.equal(server.url.href, 'http://127.0.0.1:' + server.port + '/');
  assert.throws(() => Oden.serve({ port: server.port, fetch() {} }));
  assert.throws(() => Oden.serve({ port: -1, fetch() {} }), RangeError);
  const request = await fetch(new URL('/echo?query=value', server.url), {
    method: 'POST', headers: { 'x-test': 'round-trip' }, body: 'request body',
  });
  assert.equal(request.status, 201);
  assert.equal(request.headers.get('x-reply'), 'yes');
  assert.deepEqual(request.headers.getSetCookie(), ['one=1', 'two=2']);
  assert.equal(await request.text(), 'REQUEST BODY');
  const headersReply = await fetch(new URL('/headers', server.url), { headers: { 'x-test': 'lazy' } });
  assert.equal(headersReply.headers.get('x-latin1'), 'café');
  assert.equal(await headersReply.text(), 'ok');
  const savedSignal = savedRequest.signal;
  assert.ok(savedSignal instanceof AbortSignal);
  assert.equal(savedSignal.aborted, false);
  assert.equal(savedRequest.signal, savedSignal);
  assert.notEqual(savedRequest.clone().signal, savedSignal);
  assert.notEqual(new Request(savedRequest).signal, savedSignal);
  assert.equal(savedRequest.clone().headers.get('x-test'), 'lazy');
  assert.equal(new Request(savedRequest).headers.get('x-test'), 'lazy');
  assert.throws(() => savedRequest.headers.set('x-test', 'new'), TypeError);
  assert.equal((await fetch(new URL('/fail', server.url))).status, 500);
  const head = await fetch(new URL('/head', server.url), { method: 'HEAD' });
  assert.equal(head.headers.get('x-head'), 'yes');
  assert.equal(head.body, null);

  const abort = new AbortController();
  const abandoned = await fetch(new URL('/cancel', server.url), { signal: abort.signal });
  assert.equal((await abandoned.body.getReader().read()).value[0], 1);
  abort.abort();
  await Promise.all([cancelled, disconnected]);

  const streamed = await fetch(new URL('/stream', server.url));
  const reader = streamed.body.getReader();
  const decoder = new TextDecoder();
  assert.equal(decoder.decode((await reader.read()).value), 'first');
  assert.equal((await fetch(new URL('/ready', server.url))).status, 204);
  controller.abort();
  assert.equal(server.shutdown(), server.finished);
  assert.equal(server.stop(), server.finished);
  release();
  assert.equal(decoder.decode((await reader.read()).value), 'second');
  assert.equal((await reader.read()).done, true);
  await server.finished;
  assert.equal(completedSignal.aborted, false);
  await assert.rejects(fetch(server.url));
  clearTimeout(watchdog);
  console.log('serve ok');
})();
"#);
    assert_eq!(stdout(&output), "serve ok\n");
}

#[test]
fn webassembly_streaming_compiles_and_instantiates_responses() {
    let fixture = Fixture::new();
    fixture.write("main.mjs", include_str!("fixtures/wasm-streaming.mjs"));
    let output = fixture.run(&["main.mjs"]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(stdout(&output), "WebAssembly streaming ok\n");
}

#[test]
fn oden_serve_sends_unread_buffered_responses_with_content_length() {
    let output = Fixture::new().check(r#"
const assert = require('node:assert/strict');

(async () => {
  const text = new Response('日本語');
  const malformed = '\ud800😀\udfff';
  const bytes = new Uint8Array([0, 255, 128]);
  const binary = new Response(bytes);
  bytes.fill(1);
  const buffered = new Response('cloned');
  const copy = buffered.clone();
  const custom = new Response('unused');
  Object.defineProperty(custom, 'body', { value: new Response('override').body });
  const routes = { '/text': text, '/binary': binary, '/cloned': buffered,
    '/custom': custom, '/empty': new Response(''), '/malformed': new Response(malformed),
    '/blob': new Response(new Blob(['abc'], { type: ' Text/Plain ' }),
      { headers: { 'x-test': 'ok', 'set-cookie2': 'filtered' } }),
    '/explicit': new Response('ok', { headers: { 'content-length': '2' } }) };
  const server = Oden.serve({ port: 0, fetch(request) { return routes[new URL(request.url).pathname]; } });
  try {
    const reply = await fetch(new URL('/text', server.url));
    assert.equal(reply.headers.get('content-length'), '9');
    assert.equal(reply.headers.get('transfer-encoding'), null);
    assert.equal(await reply.text(), '日本語');
    assert.equal(text.bodyUsed, true);
    assert.throws(() => text.clone(), TypeError);
    await assert.rejects(text.text(), TypeError);
    assert.throws(() => new Response(text.body), TypeError);
    const reader = text.body.getReader();
    assert.equal((await reader.read()).done, true);
    reader.releaseLock();

    const bytesReply = await fetch(new URL('/binary', server.url));
    assert.equal(bytesReply.headers.get('content-length'), '3');
    assert.deepEqual([...await bytesReply.bytes()], [0, 255, 128]);
    const blobReply = await fetch(new URL('/blob', server.url));
    assert.equal(blobReply.headers.get('content-length'), '3');
    assert.equal(blobReply.headers.get('content-type'), 'text/plain');
    assert.equal(blobReply.headers.get('x-test'), 'ok');
    assert.equal(blobReply.headers.get('set-cookie2'), null);
    assert.equal(await blobReply.text(), 'abc');
    const empty = await fetch(new URL('/empty', server.url));
    assert.equal(empty.headers.get('content-length'), '0');
    assert.equal(await empty.text(), '');
    const normalized = await fetch(new URL('/malformed', server.url));
    assert.equal(normalized.headers.get('content-length'), '10');
    assert.equal(await normalized.text(), '�😀�');
    assert.equal(await new Response(malformed).text(), '�😀�');
    assert.equal(await (await fetch(new URL('/cloned', server.url))).text(), 'cloned');
    assert.equal(await copy.text(), 'cloned');
    assert.equal(await (await fetch(new URL('/custom', server.url))).text(), 'override');
    assert.equal(await (await fetch(new URL('/explicit', server.url))).text(), 'ok');
  } finally {
    await server.stop();
  }
  console.log('buffered responses ok');
})();
"#);
    assert_eq!(stdout(&output), "buffered responses ok\n");
}

#[test]
fn oden_serve_handles_sync_fulfilled_pending_and_thenable_responses() {
    Fixture::new().check(
        r#"
let saved;
const server = Oden.serve({ port: 0, fetch(request) {
  if (!saved) {
    saved = request;
    return new Response('sync', { headers: { 'content-type': 'text/plain; name=café' } });
  }
  const path = new URL(request.url).pathname;
  switch (path) {
    case '/fulfilled': return Promise.resolve(new Response('fulfilled'));
    case '/pending': return new Promise(resolve => setTimeout(() => resolve(new Response('pending')), 1));
    case '/thenable': return { then(resolve) { resolve(new Response('thenable')); } };
    case '/rejected': return Promise.reject(new Error('rejected'));
    default: throw new Error('thrown');
  }
} });
(async () => {
try {
  const sync = await fetch(server.url + 'sync?value=%C3%A9', { headers: { 'x-saved': 'café' } });
  check(sync.status === 200 && await sync.text() === 'sync', 'sync');
  check(sync.headers.get('content-type') === 'text/plain; name=café', 'Latin-1 response header');
  for (const path of ['fulfilled', 'pending', 'thenable']) {
    const response = await fetch(server.url + path);
    check(response.status === 200 && await response.text() === path, path);
  }
  for (const path of ['rejected', 'thrown']) {
    check((await fetch(server.url + path)).status === 500, path);
  }
} finally { await server.stop(); }
check(saved.url === server.url + 'sync?value=%C3%A9', 'deferred URL after shutdown');
check(saved.method === 'GET', 'deferred method after shutdown');
check(saved.headers.get('x-saved') === 'café', 'deferred Latin-1 request header after shutdown');
})();
"#,
    );
}

#[test]
fn oden_serve_dispatches_concurrent_requests() {
    let output = Fixture::new().check(
        r#"
const assert = require('node:assert/strict');

(async () => {
  const count = 48;
  const watchdog = setTimeout(() => { throw new Error('serve timed out'); }, 3000);
  let received = 0;
  let release;
  const ready = new Promise(resolve => { release = resolve; });
  const server = Oden.serve({ port: 0, async fetch(request) {
    if (++received === count) release();
    await ready;
    return new Response(new URL(request.url).pathname);
  } });
  try {
    const paths = Array.from({ length: count }, (_, id) => '/' + id);
    const replies = await Promise.all(paths.map(async path => {
      const reply = await fetch(new URL(path, server.url));
      assert.equal(reply.status, 200);
      return reply.text();
    }));
    assert.deepEqual(replies, paths);
  } finally {
    await server.stop();
    clearTimeout(watchdog);
  }
  console.log('concurrent requests ok');
})();
"#,
    );
    assert_eq!(stdout(&output), "concurrent requests ok\n");
}

#[test]
fn oden_serve_streams_chunked_uploads() {
    use std::{
        io::{BufRead, BufReader, Read, Write},
        net::TcpStream,
        process::Stdio,
        time::Duration,
    };

    let fixture = Fixture::new();
    fixture.write(
        "main.js",
        r#"
const assert = require('node:assert/strict');
const server = Oden.serve({
  port: 0,
  onListen({ port }) { console.log(port); },
  async fetch(request) {
    assert.equal(request.method, 'POST');
    assert.equal(new URL(request.url).pathname, '/upload');
    const reader = request.body.getReader({ mode: 'byob' });
    const first = await reader.read(new Uint8Array(3));
    assert.equal(new TextDecoder().decode(first.value), 'abc');
    console.log('first chunk read');
    const second = await reader.read(new Uint8Array(3));
    assert.equal(new TextDecoder().decode(second.value), 'def');
    assert.equal((await reader.read(new Uint8Array(3))).done, true);
    server.stop();
    return new Response('done');
  },
});
const watchdog = setTimeout(() => { throw new Error('serve timed out'); }, 3000).unref();
server.finished.then(() => clearTimeout(watchdog));
"#,
    );
    let mut child = Command::new(env!("CARGO_BIN_EXE_oden3"))
        .current_dir(&fixture.0)
        .arg("main.js")
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    output.read_line(&mut line).unwrap();
    let port = line.trim().parse::<u16>().unwrap();
    let mut client = TcpStream::connect(("127.0.0.1", port)).unwrap();
    client
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    client.write_all(b"POST /upload HTTP/1.1\r\nHost: localhost\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nabc\r\n").unwrap();
    line.clear();
    output.read_line(&mut line).unwrap();
    assert_eq!(line, "first chunk read\n");
    client.write_all(b"3\r\ndef\r\n0\r\n\r\n").unwrap();
    let mut response = String::new();
    client.read_to_string(&mut response).unwrap();
    assert!(response.starts_with("HTTP/1.1 200 "), "{response}");
    let (headers, body) = response.split_once("\r\n\r\n").unwrap();
    assert!(headers.lines().any(|line| line == "content-length: 4"));
    assert_eq!(body, "done");
    assert!(child.wait().unwrap().success());
}

#[test]
fn oden_serve_handles_continue_and_large_pipelined_responses() {
    use std::{
        io::{BufRead, BufReader, Write},
        net::TcpStream,
        process::Stdio,
        time::Duration,
    };

    fn read_response(reader: &mut impl BufRead, status: u16) -> Vec<u8> {
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        assert!(line.starts_with(&format!("HTTP/1.1 {status} ")), "{line:?}");
        let mut len = None;
        loop {
            line.clear();
            assert_ne!(reader.read_line(&mut line).unwrap(), 0);
            if line == "\r\n" {
                break;
            }
            if let Some(value) = line.strip_prefix("content-length: ") {
                len = Some(value.trim().parse().unwrap());
            }
        }
        let mut body = vec![0; if status == 100 { 0 } else { len.unwrap() }];
        reader.read_exact(&mut body).unwrap();
        body
    }

    let fixture = Fixture::new();
    fixture.write(
        "main.js",
        r#"
const server = Oden.serve({ port: 0, async fetch(request) {
  switch (new URL(request.url).pathname) {
    case '/upload': return new Response(String((await request.bytes()).byteLength));
    case '/large': return new Response('x'.repeat(70000));
    default:
      server.stop();
      return new Response('last');
  }
} });
const watchdog = setTimeout(() => { throw new Error('serve timed out'); }, 5000);
server.finished.then(() => clearTimeout(watchdog));
console.log(server.port);
"#,
    );
    let mut child = Command::new(env!("CARGO_BIN_EXE_oden3"))
        .current_dir(&fixture.0)
        .arg("main.js")
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut port = String::new();
    BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut port)
        .unwrap();
    let mut client =
        TcpStream::connect(("127.0.0.1", port.trim().parse::<u16>().unwrap())).unwrap();
    client
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut reader = BufReader::new(client.try_clone().unwrap());
    client
        .write_all(b"POST /upload HTTP/1.1\r\nHost: localhost\r\nContent-Length: 70000\r\nExpect: 100-continue\r\n\r\n")
        .unwrap();
    assert!(read_response(&mut reader, 100).is_empty());
    let upload = vec![b'a'; 70000];
    for chunk in upload.chunks(4096) {
        client.write_all(chunk).unwrap();
    }
    client
        .write_all(b"GET /large HTTP/1.1\r\nHost: localhost\r\n\r\nGET /final HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
        .unwrap();
    assert_eq!(read_response(&mut reader, 200), b"70000");
    assert_eq!(read_response(&mut reader, 200), vec![b'x'; 70000]);
    assert_eq!(read_response(&mut reader, 200), b"last");
    assert!(child.wait().unwrap().success());
}

#[test]
fn oden_serve_finishes_fixed_length_stream_without_waiting_for_source_close() {
    use std::io::{Read, Write};

    with_oden_serve_wire(
        r#"
let cancelled;
const cancellation = new Promise((resolve) => { cancelled = resolve; });
const server = Oden.serve({ port: 0, async fetch(request) {
  if (new URL(request.url).pathname === '/stream') {
    return new Response(new ReadableStream({
      start(controller) { controller.enqueue(new Uint8Array([111, 107])); },
      cancel() { cancelled(); },
    }), { headers: { 'content-length': '2' } });
  }
  await cancellation;
  server.stop();
  return new Response('last');
} });
"#,
        |client| {
            client.get_mut().write_all(b"GET /stream HTTP/1.1\r\nHost: localhost\r\n\r\nGET /final HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n").unwrap();
            let mut wire = String::new();
            client.read_to_string(&mut wire).unwrap();
            assert!(wire.starts_with("HTTP/1.1 200 "), "{wire:?}");
            assert!(wire.contains("\r\n\r\nokHTTP/1.1 200 "), "{wire:?}");
            assert!(wire.ends_with("\r\n\r\nlast"), "{wire:?}");
        },
    );
}

#[test]
fn oden_serve_keeps_pipeline_after_streaming_response_consumes_upload() {
    use std::io::{BufRead, Read, Write};

    with_oden_serve_wire(
        r#"
const server = Oden.serve({ port: 0, fetch(request) {
  if (request.method === 'POST') {
    return new Response(new ReadableStream({
      async pull(controller) {
        controller.enqueue(await request.bytes());
        controller.close();
      },
    }));
  }
  server.stop();
  return new Response('last');
} });
"#,
        |client| {
            client
                .get_mut()
                .write_all(b"POST /echo HTTP/1.1\r\nHost: localhost\r\nContent-Length: 3\r\n\r\n")
                .unwrap();
            let mut head = String::new();
            while !head.ends_with("\r\n\r\n") {
                assert_ne!(client.read_line(&mut head).unwrap(), 0);
            }
            assert!(head.starts_with("HTTP/1.1 200 "), "{head:?}");
            client
                .get_mut()
                .write_all(
                    b"abcGET /final HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
                )
                .unwrap();
            let mut body = String::new();
            client.read_to_string(&mut body).unwrap();
            assert!(
                body.starts_with("3\r\nabc\r\n0\r\n\r\nHTTP/1.1 200 "),
                "{body:?}"
            );
            assert!(body.ends_with("\r\n\r\nlast"), "{body:?}");
        },
    );
}

fn with_oden_serve_wire(
    script: &str,
    check: impl FnOnce(&mut std::io::BufReader<std::net::TcpStream>),
) {
    use std::{
        io::{BufRead, BufReader},
        net::TcpStream,
        process::Stdio,
        time::Duration,
    };

    let fixture = Fixture::new();
    fixture.write(
        "main.js",
        &format!(
            r#"
{script}
const watchdog = setTimeout(() => {{ throw new Error('serve timed out'); }}, 5000);
server.finished.then(() => clearTimeout(watchdog));
console.log(server.port);
"#
        ),
    );
    let mut child = Command::new(env!("CARGO_BIN_EXE_oden3"))
        .current_dir(&fixture.0)
        .arg("main.js")
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut port = String::new();
    BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut port)
        .unwrap();
    let client = TcpStream::connect(("127.0.0.1", port.trim().parse::<u16>().unwrap())).unwrap();
    client
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    client
        .set_write_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    check(&mut BufReader::new(client));
    assert!(child.wait().unwrap().success());
}

#[test]
fn oden_serve_aborts_when_client_resets_an_unread_upload() {
    check_oden_serve_truncated_upload(b"Content-Length: 65536", &[b'a'; 16384], true, false);
}

#[test]
fn oden_serve_aborts_when_fin_truncates_an_unread_upload() {
    check_oden_serve_truncated_upload(b"Content-Length: 65536", &[b'a'; 16384], false, false);
    check_oden_serve_truncated_upload(b"Transfer-Encoding: chunked", b"3\r\nabc\r\n", false, false);
}

#[test]
fn oden_serve_request_text_rejects_after_truncated_upload() {
    check_oden_serve_truncated_upload(b"Content-Length: 65536", &[b'a'; 16384], false, true);
    check_oden_serve_truncated_upload(b"Transfer-Encoding: chunked", b"3\r\nabc\r\n", false, true);
}

fn check_oden_serve_truncated_upload(framing: &[u8], data: &[u8], reset: bool, read: bool) {
    use std::{
        io::{BufRead, BufReader, Write},
        net::TcpStream,
        process::Stdio,
        time::Duration,
    };

    let fixture = Fixture::new();
    fixture.write(
        "main.js",
        r#"
const read = process.argv[2] === 'read';
const watchdog = setTimeout(() => { throw new Error('client disconnect was not detected'); }, 3000).unref();
const server = Oden.serve({
  port: 0,
  onListen({ port }) { console.log(port); },
  async fetch(request) {
    const aborted = new Promise((resolve) => request.signal.addEventListener('abort', resolve, { once: true }));
    const bodyResult = read ? request.text().then(() => 'resolved', (error) => error.name) : null;
    server.stop();
    console.log('waiting for abort');
    if (read) console.log(await bodyResult);
    else {
      await aborted;
      console.log('aborted');
    }
    return new Response(null);
  },
});
server.finished.then(() => clearTimeout(watchdog));
"#,
    );
    let mut child = Command::new(env!("CARGO_BIN_EXE_oden3"))
        .current_dir(&fixture.0)
        .arg("main.js")
        .arg(if read { "read" } else { "wait" })
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    output.read_line(&mut line).unwrap();
    let port = line.trim().parse::<u16>().unwrap();
    let mut client = TcpStream::connect(("127.0.0.1", port)).unwrap();
    client
        .write_all(b"POST / HTTP/1.1\r\nHost: localhost\r\n")
        .unwrap();
    client.write_all(framing).unwrap();
    client.write_all(b"\r\n\r\n").unwrap();
    line.clear();
    output.read_line(&mut line).unwrap();
    assert_eq!(line, "waiting for abort\n");
    client.write_all(data).unwrap();
    if reset {
        socket2::SockRef::from(&client)
            .set_linger(Some(Duration::ZERO))
            .unwrap();
    }
    drop(client);
    line.clear();
    output.read_line(&mut line).unwrap();
    assert!(child.wait().unwrap().success());
    if read {
        assert!(
            matches!(line.trim_end(), "AbortError" | "TypeError"),
            "{line:?}"
        );
    } else {
        assert_eq!(line, "aborted\n");
    }
}

#[test]
fn oden_serve_bodyless_request_signal_can_be_first_read_after_disconnect() {
    use std::{
        io::{BufRead, BufReader, Write},
        net::TcpStream,
        process::Stdio,
        time::Duration,
    };

    let fixture = Fixture::new();
    fixture.write(
        "main.js",
        r#"
const assert = require('node:assert/strict');
const watchdog = setTimeout(() => { throw new Error('serve timed out'); }, 3000);
let savedRequest;
const server = Oden.serve({ port: 0, async fetch(request) {
  savedRequest = request;
  server.stop();
  console.log('waiting for disconnect');
  await new Promise(() => {});
} });
console.log(server.port);
server.finished.then(() => {
  assert.equal(savedRequest.signal.aborted, true);
  assert.equal(savedRequest.signal.reason.name, 'AbortError');
  clearTimeout(watchdog);
});
"#,
    );
    let mut child = Command::new(env!("CARGO_BIN_EXE_oden3"))
        .current_dir(&fixture.0)
        .arg("main.js")
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    output.read_line(&mut line).unwrap();
    let port = line.trim().parse::<u16>().unwrap();
    let mut client = TcpStream::connect(("127.0.0.1", port)).unwrap();
    client
        .write_all(b"GET / HTTP/1.1\r\nHost: localhost\r\n\r\n")
        .unwrap();
    line.clear();
    output.read_line(&mut line).unwrap();
    assert_eq!(line, "waiting for disconnect\n");
    socket2::SockRef::from(&client)
        .set_linger(Some(Duration::ZERO))
        .unwrap();
    drop(client);
    assert!(child.wait().unwrap().success());
}

#[test]
fn oden_serve_replies_after_client_half_closes_with_complete_upload() {
    use std::{
        io::{BufRead, BufReader, Read, Write},
        net::{Shutdown, TcpStream},
        process::Stdio,
        time::Duration,
    };

    let fixture = Fixture::new();
    fixture.write(
        "main.js",
        r#"
const watchdog = setTimeout(() => { throw new Error('serve timed out'); }, 3000).unref();
const server = Oden.serve({
  port: 0,
  onListen({ port }) { console.log(port); },
  async fetch(request) {
    await new Promise((resolve) => setTimeout(resolve, 25));
    if (request.signal.aborted) throw new Error('write half-close aborted the request');
    if (new URL(request.url).pathname === '/read') {
      const body = await request.text();
      server.stop();
      return new Response(body, { headers: { 'Content-Length': '4' } });
    }
    return new Response('done', { headers: { 'Content-Length': '4', Connection: 'close' } });
  },
});
server.finished.then(() => clearTimeout(watchdog));
"#,
    );
    let mut child = Command::new(env!("CARGO_BIN_EXE_oden3"))
        .current_dir(&fixture.0)
        .arg("main.js")
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    let port = line.trim().parse::<u16>().unwrap();
    for (path, expected) in [("/ignore", "done"), ("/read", "data")] {
        let mut client = TcpStream::connect(("127.0.0.1", port)).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        write!(
            client,
            "POST {path} HTTP/1.1\r\nHost: localhost\r\nContent-Length: 4\r\n\r\ndata"
        )
        .unwrap();
        client.shutdown(Shutdown::Write).unwrap();
        let mut response = String::new();
        client.read_to_string(&mut response).unwrap();
        assert!(response.starts_with("HTTP/1.1 200 "), "{response:?}");
        assert_eq!(response.split_once("\r\n\r\n").unwrap().1, expected);
    }
    assert!(child.wait().unwrap().success());
}

#[test]
fn client_proxy_routing_restores_configuration_and_honors_bypass() {
    let fixture = Fixture::new();
    fixture.write("marker.cjs", "exports.marker = 'fixture';");
    fixture.write(
        "main.mjs",
        r#"
        import assert from 'node:assert/strict';
        import { once } from 'node:events';
        import http from 'node:http';
        import { marker } from './marker.cjs';

        const target = http.createServer((req, res) => {
          assert.equal(req.url, '/resource');
          res.end('direct');
        });
        const proxy = http.createServer((req, res) => {
          assert.equal(req.url, url);
          assert.equal(req.headers.host, new URL(url).host);
          res.end(marker);
        });
        target.listen(0, '127.0.0.1');
        proxy.listen(0, '127.0.0.1');
        await Promise.all([once(target, 'listening'), once(proxy, 'listening')]);
        const url = 'http://127.0.0.1:' + target.address().port + '/resource';
        const endpoint = 'http://127.0.0.1:' + proxy.address().port;
        async function request() {
          const [response] = await once(http.get(url), 'response');
          let body = '';
          for await (const chunk of response) body += chunk;
          return body;
        }
        const restore = http.setGlobalProxyFromEnv({ HTTP_PROXY: endpoint });
        assert.equal(await request(), marker);
        assert.equal(await (await fetch(url)).text(), marker);
        restore();
        const reset = http.setGlobalProxyFromEnv({ HTTP_PROXY: endpoint, NO_PROXY: '127.0.0.1' });
        assert.equal(await request(), 'direct');
        reset();
        assert.equal(await request(), 'direct');
        for (const [NO_PROXY, expected] of [
          ['127.0.0.1:' + target.address().port, 'direct'],
          ['127.0.0.1:' + proxy.address().port, marker],
          ['127.0.0.0-127.0.0.2', 'direct'],
        ]) {
          const restoreRules = http.setGlobalProxyFromEnv({ HTTP_PROXY: endpoint, NO_PROXY });
          assert.equal(await request(), expected);
          assert.equal(await (await fetch(url)).text(), expected);
          restoreRules();
        }
        proxy.close();
        target.close();
        "#,
    );
    let output = fixture.run(&["--no-use-env-proxy", "main.mjs"]);
    assert!(output.status.success(), "{}", stderr(&output));
}

#[test]
fn http_proxy_preserves_explicit_default_port_in_target_and_host() {
    Fixture::new().check(
        r#"
        const assert = require('node:assert/strict');
        const http = require('node:http');
        const net = require('node:net');
        const deadline = setTimeout(() => { throw Error('proxy request did not finish'); }, 3000);
        const proxy = net.createServer((socket) => {
          let head = '';
          socket.on('data', (data) => {
            head += data;
            if (!head.includes('\r\n\r\n')) return;
            assert.match(head, /^GET http:\/\/example.test:80\/ HTTP\/1\.1\r\n/);
            assert.match(head, /\r\nhost: example\.test:80\r\n/i);
            socket.end('HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n');
          });
        });
        proxy.listen(0, '127.0.0.1', () => {
          const agent = new http.Agent({ proxyEnv: { HTTP_PROXY: 'http://127.0.0.1:' + proxy.address().port } });
          http.get({ hostname: 'example.test', path: 'http://example.test:80/', agent }, (res) => {
            assert.equal(res.statusCode, 200);
            res.resume();
            res.on('end', () => {
              agent.destroy();
              proxy.close(() => clearTimeout(deadline));
            });
          });
        });
        "#,
    );
}

#[test]
fn http_proxy_reports_aggregate_connection_refusal() {
    Fixture::new().check(
        r#"
        const assert = require('node:assert/strict');
        const dns = require('node:dns');
        const http = require('node:http');
        const net = require('node:net');
        const deadline = setTimeout(() => { throw Error('connection did not fail'); }, 2000);
        dns.lookup = (hostname, options, callback) => {
          assert.equal(hostname, 'proxy.test');
          assert(options.all);
          callback(null, [
            { address: '127.0.0.1', family: 4 },
            { address: '127.0.0.2', family: 4 },
          ]);
        };
        const listener = net.createServer();
        listener.listen(0, '127.0.0.1', () => {
          const port = listener.address().port;
          listener.close(() => {
            const agent = new http.Agent({ proxyEnv: { HTTP_PROXY: 'http://proxy.test:' + port } });
            http.get('http://example.test/', { agent }, () => {
              throw Error('unexpected proxy response');
            }).once('error', (err) => {
              assert(err instanceof AggregateError);
              assert.equal(err.code, 'ECONNREFUSED');
              assert.deepStrictEqual(err.errors.map((error) => error.code), ['ECONNREFUSED', 'ECONNREFUSED']);
              clearTimeout(deadline);
            });
          });
        });
        "#,
    );
}

#[test]
fn http_agent_discards_buffered_idle_socket() {
    Fixture::new().check(
        r#"
        const assert = require('node:assert/strict');
        const http = require('node:http');
        const net = require('node:net');
        const agent = new http.Agent({ keepAlive: true });
        const server = net.createServer();
        const deadline = setTimeout(() => { throw Error('idle bytes did not arrive'); }, 3000);
        server.once('connection', (peer) => peer.write('x'));
        server.listen(0, '127.0.0.1', () => {
          const socket = net.connect(server.address().port, '127.0.0.1', () => {
            agent.track(socket);
            agent.release('test', socket);
            socket.pause();
            const wait = setInterval(() => {
              if (!socket.readableLength) return;
              clearInterval(wait);
              assert.equal(agent.take('test'), undefined);
              assert(socket.destroyed);
              clearTimeout(deadline);
              server.close();
            }, 5);
          });
        });
        "#,
    );
}

#[test]
fn http_server_listens_on_numeric_string_port() {
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    let fixture = Fixture::new();
    fixture.write("port.cjs", &format!("module.exports = {port};"));
    fixture.check(
        r#"
        const assert = require('node:assert/strict');
        const http = require('node:http');
        const port = require('./port.cjs');
        const server = http.createServer();
        server.listen(String(port), '127.0.0.1', () => {
          assert.equal(server.address().port, port);
          server.close();
        });
        "#,
    );
}

#[test]
fn http_server_rejects_out_of_range_numeric_string_port() {
    Fixture::new().check(
        r#"
        const assert = require('node:assert/strict');
        const http = require('node:http');
        const server = http.createServer();
        assert.throws(() => {
          server.listen('68536', '127.0.0.1', () => server.close());
        }, { name: 'RangeError', code: 'ERR_SOCKET_BAD_PORT' });
        assert(!server.listening);
        "#,
    );
}

#[test]
fn http_incoming_message_starts_with_empty_headers_and_trailers() {
    Fixture::new().check(
        r#"
        const assert = require('node:assert/strict');
        const { IncomingMessage } = require('node:http');
        const { Socket } = require('node:net');
        const socket = new Socket();
        const first = new IncomingMessage(socket);
        const second = new IncomingMessage(socket);
        assert.strictEqual(first.socket, socket);
        for (const [key, empty] of Object.entries({
          headers: {}, rawHeaders: [], trailers: {}, rawTrailers: [],
        })) {
          assert.deepStrictEqual(first[key], empty);
          assert.notStrictEqual(first[key], second[key]);
        }
        "#,
    );
}

#[test]
fn interrupted_http_upload_does_not_exit_the_server() {
    Fixture::new().check(
        r#"
        const http = require('node:http');
        const net = require('node:net');
        const deadline = setTimeout(() => { throw Error('request did not close'); }, 2000);
        const server = http.createServer((req) => {
          let aborted = false;
          req.on('aborted', () => { aborted = req.aborted; });
          req.on('close', () => {
            check(aborted, 'aborted before close');
            server.close(() => clearTimeout(deadline));
          });
        });
        server.listen(0, '127.0.0.1', () => {
          const client = net.connect(server.address().port, '127.0.0.1');
          client.end('POST / HTTP/1.1\r\nHost: localhost\r\nContent-Length: 6\r\n\r\nx');
          client.resume();
        });
        "#,
    );
}

#[test]
fn http_write_callback_can_reuse_the_buffer() {
    Fixture::new().check(
        r#"
        const http = require('node:http');
        const server = http.createServer((req, res) => {
          const data = Buffer.from('a');
          res.write(data, () => {
            data[0] = 98;
            res.end(data);
          });
        });
        server.listen(0, '127.0.0.1', () => {
          http.get('http://127.0.0.1:' + server.address().port, (res) => {
            let body = '';
            res.on('data', (chunk) => { body += chunk; });
            res.on('end', () => {
              check(body === 'ab', 'original write retained');
              server.close();
            });
          });
        });
        "#,
    );
}

#[test]
fn http_client_closes_short_content_length_and_unblocks_agent() {
    Fixture::new().check(
        r#"
        const assert = require('node:assert/strict');
        const http = require('node:http');
        const net = require('node:net');
        const agent = new http.Agent({ maxSockets: 1 });
        let connections = 0;
        const deadline = setTimeout(() => { throw Error('agent did not dispatch the queued request'); }, 3000);
        const server = net.createServer((peer) => {
          if (++connections === 1) peer.resume();
          else peer.once('data', () => peer.end('HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n'));
        });
        server.listen(0, '127.0.0.1', () => {
          const url = 'http://127.0.0.1:' + server.address().port;
          const req = http.request(url, { method: 'POST', agent, headers: { 'Content-Length': 2 } });
          req.on('error', (err) => {
            assert.equal(err.code, 'ERR_HTTP_CONTENT_LENGTH_MISMATCH');
            http.get(url, { agent }, (res) => {
              res.once('end', () => {
                assert.equal(connections, 2);
                clearTimeout(deadline);
                agent.destroy();
                server.close();
              });
              res.resume();
            });
          });
          req.end('x');
        });
        "#,
    );
}

#[test]
fn http_client_unhandled_framing_error_escapes_after_write_callback() {
    let fixture = Fixture::new();
    fixture.write(
        "main.js",
        r#"
        const http = require('node:http');
        const server = http.createServer();
        process.on('uncaughtExceptionMonitor', (err, origin) => console.log(origin, err.code));
        server.listen(0, '127.0.0.1', () => {
          const req = http.request('http://127.0.0.1:' + server.address().port, {
            method: 'POST', headers: { 'Content-Length': 1 },
          });
          req.write('too long', (err) => console.log('callback', err.code));
          setTimeout(() => {
            req.socket?.destroy();
            server.close();
          }, 100);
        });
        "#,
    );
    let output = fixture.run(&["main.js"]);
    assert_eq!(
        stdout(&output).lines().collect::<Vec<_>>(),
        [
            "callback ERR_HTTP_CONTENT_LENGTH_MISMATCH",
            "uncaughtException ERR_HTTP_CONTENT_LENGTH_MISMATCH",
        ],
        "{}",
        stderr(&output),
    );
    assert!(!output.status.success());
    assert!(
        stderr(&output).contains("Body length does not match Content-Length"),
        "{}",
        stderr(&output)
    );
}

#[test]
fn http_streams_chunked_uploads_and_reuses_agent_socket() {
    Fixture::new().check(
        r#"
        const assert = require('node:assert/strict');
        const http = require('node:http');
        const agent = new http.Agent({ keepAlive: true, maxSockets: 1 });
        const deadline = setTimeout(() => { throw Error('HTTP exchange did not finish'); }, 5000);
        const payload = Buffer.alloc(256 * 1024, 'x');
        let connections = 0;
        let requests = 0;
        const server = http.createServer(async (req, res) => {
          assert(req instanceof http.IncomingMessage);
          assert(res instanceof http.ServerResponse);
          assert.equal(req.socket, res.socket);
          if (++requests === 1) {
            assert.equal(req.headers['transfer-encoding'], 'chunked');
            assert.equal(req.headers['x-test'], 'one');
            res.setHeader('Set-Cookie', ['a=1', 'b=2']);
            res.write('prefix');
            let size = 0;
            for await (const chunk of req) size += chunk.length;
            assert(req.complete);
            assert.equal(size, payload.length);
            assert.equal(res.write(payload), false);
            res.once('drain', () => res.end('suffix'));
          } else {
            assert.equal(req.url, '/second');
            res.end('ok');
          }
        });
        server.on('connection', () => connections++);
        server.listen(0, '127.0.0.1', () => {
          const origin = 'http://127.0.0.1:' + server.address().port;
          const first = http.request(origin, { method: 'POST', agent, headers: { 'X-Test': 'one' } }, (res) => {
            assert.deepEqual(res.headers['set-cookie'], ['a=1', 'b=2']);
            assert(res.rawHeaders.includes('Set-Cookie'));
            assert.equal(res.headers['transfer-encoding'], 'chunked');
            // Leave the response paused briefly, so the parser has to resume after backpressure.
            setImmediate(async () => {
              const chunks = [];
              for await (const chunk of res) chunks.push(chunk);
              assert(res.complete);
              const body = Buffer.concat(chunks);
              assert.equal(body.length, payload.length + 12);
              assert.equal(body.subarray(0, 6).toString(), 'prefix');
              assert.equal(body.subarray(-6).toString(), 'suffix');
              const second = http.get(origin + '/second', { agent }, async (res) => {
                assert(second.reusedSocket);
                assert.equal(first.socket, second.socket);
                let body = '';
                for await (const chunk of res) body += chunk;
                assert.equal(body, 'ok');
                assert.equal(connections, 1);
                server.close(() => { agent.destroy(); clearTimeout(deadline); });
              });
            });
          });
          assert.equal(first.write(payload), false);
          first.once('drain', () => first.end());
        });
        "#,
    );
}

#[test]
fn http_response_write_callback_precedes_content_length_error() {
    Fixture::new().check(
        r#"
        const assert = require('node:assert/strict');
        const http = require('node:http');
        const deadline = setTimeout(() => { throw Error('response error was not emitted'); }, 3000);
        const server = http.createServer((req, res) => {
          res.setHeader('Content-Length', 1);
          let returned = false;
          let callbackError;
          res.once('error', (err) => {
            assert(returned);
            assert.equal(err.code, 'ERR_HTTP_CONTENT_LENGTH_MISMATCH');
            assert.equal(err, callbackError);
            server.close(() => clearTimeout(deadline));
          });
          res.write('too long', (err) => {
            assert(returned);
            assert.equal(err.code, 'ERR_HTTP_CONTENT_LENGTH_MISMATCH');
            callbackError = err;
          });
          returned = true;
        });
        server.listen(0, '127.0.0.1', () => {
          http.get('http://127.0.0.1:' + server.address().port).on('error', () => {});
        });
        "#,
    );
}

#[test]
fn http_server_preserves_pipelined_bytes_after_chunk_trailers() {
    Fixture::new().check(
        r#"
        const assert = require('node:assert/strict');
        const net = require('node:net');
        const http = require('node:http');
        const deadline = setTimeout(() => { throw Error('pipeline did not finish'); }, 5000);
        const server = http.createServer(async (req, res) => {
          if (req.url === '/first') {
            let body = '';
            for await (const chunk of req) body += chunk;
            assert.equal(body, 'x');
            assert.equal(req.trailers['x-trailer'], 'yes');
            assert.deepEqual(req.rawTrailers, ['X-Trailer', 'yes']);
            res.end('first');
          } else {
            assert.equal(req.url, '/second');
            res.end('second');
          }
        });
        server.listen(0, '127.0.0.1', () => {
          const socket = net.connect(server.address().port, '127.0.0.1', () => {
            socket.write('POST /first HTTP/1.1\r\nHost: localhost\r\nTransfer-Encoding: chunked\r\n\r\n1\r\nx\r');
            setImmediate(() => socket.write('\n0\r\nX-Trailer: yes\r\n\r\n' +
              'GET /second HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n'));
          });
          let raw = '';
          socket.on('data', (chunk) => raw += chunk);
          socket.on('end', () => {
            assert.match(raw, /\r\n\r\nfirstHTTP\/1\.1 200 OK\r\n/);
            assert(raw.endsWith('\r\n\r\nsecond'));
            server.close(() => clearTimeout(deadline));
          });
        });
        "#,
    );
}

#[test]
fn http_server_drains_pipeline_after_half_close_when_enabled() {
    Fixture::new().check(
        r#"
        const assert = require('node:assert/strict');
        const net = require('node:net');
        const http = require('node:http');
        const deadline = setTimeout(() => { throw Error('half-closed pipeline did not finish'); }, 3000);
        const server = http.createServer((req, res) => {
          if (req.url === '/first') {
            req.socket.once('end', () => res.end('first'));
          } else {
            assert.equal(req.url, '/second');
            res.end('second');
          }
        });
        server.httpAllowHalfOpen = true;
        server.listen(0, '127.0.0.1', () => {
          const socket = net.connect(server.address().port, '127.0.0.1', () => socket.end(
            'GET /first HTTP/1.1\r\nHost: localhost\r\n\r\n' +
            'GET /second HTTP/1.1\r\nHost: localhost\r\n\r\n',
          ));
          let raw = '';
          socket.on('data', (chunk) => raw += chunk);
          socket.on('end', () => {
            assert.match(raw, /\r\n\r\nfirstHTTP\/1\.1 200 OK\r\n/);
            assert(raw.endsWith('\r\n\r\nsecond'));
            server.close(() => clearTimeout(deadline));
          });
        });
        "#,
    );
}

#[test]
fn http_server_close_waits_for_upload_and_response() {
    Fixture::new().check(
        r#"
        const assert = require('node:assert/strict');
        const http = require('node:http');
        const net = require('node:net');
        const deadline = setTimeout(() => { throw Error('server did not close'); }, 2000);
        let client;
        let upload = '';
        const server = http.createServer((req, res) => {
          server.close(() => {
            assert.equal(upload, 'abc');
            assert(res.writableFinished);
            clearTimeout(deadline);
          });
          assert(!server.listening);
          req.on('data', (chunk) => { upload += chunk; });
          req.on('end', () => res.end('ok'));
          setImmediate(() => client.end('bc'));
        });
        server.listen(0, '127.0.0.1', () => {
          client = net.connect(server.address().port, '127.0.0.1', () => {
            client.write('POST / HTTP/1.1\r\nHost: localhost\r\nContent-Length: 3\r\nConnection: close\r\n\r\na');
          });
          client.resume();
        });
        "#,
    );
}

#[test]
fn http_server_closes_after_final_response_with_half_open_client() {
    Fixture::new().check(
        r#"
        const assert = require('node:assert/strict');
        const http = require('node:http');
        const net = require('node:net');
        const deadline = setTimeout(() => { throw Error('server did not close'); }, 2000);
        let socket;
        let response = '';
        let drained = false;
        let ended = false;
        function finish() {
          if (!drained || !ended) return;
          assert(socket.writable);
          assert(response.endsWith('\r\n\r\nhello'));
          clearTimeout(deadline);
          socket.destroy();
        }
        const server = http.createServer((_req, res) => {
          server.close(() => {
            drained = true;
            finish();
          });
          res.end('hello');
        });
        server.listen(0, '127.0.0.1', () => {
          socket = net.connect({
            port: server.address().port, host: '127.0.0.1', allowHalfOpen: true,
          }, () => socket.write('GET / HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n'));
          socket.on('data', (chunk) => { response += chunk; });
          socket.on('end', () => {
            ended = true;
            finish();
          });
        });
        "#,
    );
}

#[test]
fn http_server_upgrade_data_listener_receives_later_data() {
    Fixture::new().check(
        r#"
        const assert = require('node:assert/strict');
        const http = require('node:http');
        const net = require('node:net');
        const deadline = setTimeout(() => { throw Error('upgraded socket did not receive data'); }, 3000);
        const server = http.createServer();
        server.on('upgrade', (req, socket, head) => {
          assert.equal(req.url, '/upgrade');
          assert.equal(head.toString(), 'initial');
          socket.once('data', (data) => {
            assert.equal(data.toString(), 'later');
            socket.end();
          });
          socket.write('ready');
        });
        server.listen(0, '127.0.0.1', () => {
          const client = net.connect(server.address().port, '127.0.0.1', () => client.write(
            'GET /upgrade HTTP/1.1\r\nHost: localhost\r\nConnection: Upgrade\r\nUpgrade: example\r\n\r\ninitial',
          ));
          client.once('data', () => client.write('later'));
          client.once('end', () => server.close(() => clearTimeout(deadline)));
        });
        "#,
    );
}

#[test]
fn http_server_drains_upload_after_early_final_response() {
    Fixture::new().check(
        r#"
        const assert = require('node:assert/strict');
        const http = require('node:http');
        const net = require('node:net');
        const deadline = setTimeout(() => { throw Error('server did not drain the upload'); }, 2000);
        let client;
        let upload = '';
        let uploadEnded = false;
        const server = http.createServer((req, res) => {
          req.on('data', (chunk) => { upload += chunk; });
          req.on('aborted', () => { throw Error('upload aborted'); });
          req.on('end', () => {
            assert.equal(upload, 'abc');
            uploadEnded = true;
          });
          res.end('ok');
          server.close(() => {
            assert(uploadEnded);
            assert(client.writable);
            clearTimeout(deadline);
            client.destroy();
          });
        });
        server.listen(0, '127.0.0.1', () => {
          client = net.connect({
            port: server.address().port, host: '127.0.0.1', allowHalfOpen: true,
          }, () => client.write(
            'POST / HTTP/1.1\r\nHost: localhost\r\nContent-Length: 3\r\nConnection: keep-alive\r\n\r\na',
          ));
          client.once('data', () => setImmediate(() => client.write('bc')));
        });
        "#,
    );
}

#[test]
fn http_server_advances_once_after_discarded_chunked_upload() {
    Fixture::new().check(
        r#"
        const assert = require('node:assert/strict');
        const http = require('node:http');
        const net = require('node:net');
        const deadline = setTimeout(() => { throw Error('chunked pipeline did not finish'); }, 3000);
        const seen = [];
        const server = http.createServer((req, res) => {
          seen.push(req.url);
          if (req.url === '/upload') {
            // Force parser backpressure before it reaches the already-buffered chunk terminator.
            req._readableState.highWaterMark = 1;
            req._writableState.highWaterMark = 1;
            req.pause();
            res.end('first');
          } else {
            setImmediate(() => res.end('second'));
          }
        });
        server.listen(0, '127.0.0.1', () => {
          const client = net.connect(server.address().port, '127.0.0.1', () => client.write(
            'POST /upload HTTP/1.1\r\nHost: localhost\r\nTransfer-Encoding: chunked\r\n\r\n1\r\na\r\n0\r\n\r\n' +
            'GET /next HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n',
          ));
          client.resume();
          client.once('end', () => {
            assert.deepEqual(seen, ['/upload', '/next']);
            server.close(() => clearTimeout(deadline));
          });
        });
        "#,
    );
}

#[test]
fn http_server_discards_remaining_paused_upload_before_next_request() {
    Fixture::new().check(
        r#"
        const assert = require('node:assert/strict');
        const http = require('node:http');
        const net = require('node:net');
        const deadline = setTimeout(() => { throw Error('paused upload blocked the pipeline'); }, 3000);
        const size = 128 * 1024;
        const server = http.createServer((req, res) => {
          if (req.url === '/upload') {
            req.once('data', (chunk) => {
              assert.equal(chunk.toString(), 'a');
              req.pause();
              res.end('first');
            });
          } else {
            assert.equal(req.url, '/next');
            res.end('second');
          }
        });
        server.listen(0, '127.0.0.1', () => {
          const client = net.connect(server.address().port, '127.0.0.1', () => client.write(
            'POST /upload HTTP/1.1\r\nHost: localhost\r\nContent-Length: ' + (size + 1) + '\r\n\r\na',
          ));
          let raw = '';
          client.on('data', (chunk) => raw += chunk);
          client.once('data', () => client.end(Buffer.concat([
            Buffer.alloc(size, 'x'),
            Buffer.from('GET /next HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n'),
          ])));
          client.once('end', () => {
            assert.match(raw, /\r\n\r\nfirstHTTP\/1\.1 200 OK\r\n/);
            assert(raw.endsWith('\r\n\r\nsecond'));
            server.close(() => clearTimeout(deadline));
          });
        });
        "#,
    );
}

#[test]
fn http_server_keeps_streaming_upload_to_backpressured_pipe_after_response() {
    Fixture::new().check(
        r#"
        const assert = require('node:assert/strict');
        const http = require('node:http');
        const net = require('node:net');
        const { Writable } = require('node:stream');
        const deadline = setTimeout(() => { throw Error('pipe did not finish'); }, 3000);
        const size = 128 * 1024;
        let client;
        let unblock;
        const server = http.createServer((req, res) => {
          let received = 0;
          const sink = new Writable({
            highWaterMark: 1,
            write(chunk, _, callback) {
              received += chunk.length;
              if (received === 1) {
                unblock = callback;
                setImmediate(() => {
                  assert.equal(req.readableFlowing, false);
                  res.end('early');
                });
              } else callback();
            },
          });
          sink.on('finish', () => {
            assert.equal(received, size + 1);
            client.destroy();
            server.close(() => clearTimeout(deadline));
          });
          req.pipe(sink);
        });
        server.listen(0, '127.0.0.1', () => {
          client = net.connect(server.address().port, '127.0.0.1', () => client.write(
            'POST / HTTP/1.1\r\nHost: localhost\r\nContent-Length: ' + (size + 1) + '\r\n\r\na',
          ));
          client.once('data', () => {
            client.write(Buffer.alloc(size, 'x'));
            setTimeout(unblock, 25);
          });
        });
        "#,
    );
}

#[test]
fn http_server_discards_unread_upload_after_early_response() {
    Fixture::new().check(
        r#"
        const assert = require('node:assert/strict');
        const http = require('node:http');
        const net = require('node:net');
        const deadline = setTimeout(() => { throw Error('unread request did not end'); }, 2000);
        const body = Buffer.alloc(65536);
        let client;
        const server = http.createServer((req, res) => {
          req.on('end', () => {
            assert.equal(req.readableLength, 0);
            clearTimeout(deadline);
            client.destroy();
            server.close();
          });
          res.end('ok');
        });
        server.listen(0, '127.0.0.1', () => {
          client = net.connect({
            port: server.address().port, host: '127.0.0.1', allowHalfOpen: true,
          }, () => client.write(
            'POST / HTTP/1.1\r\nHost: localhost\r\nContent-Length: ' + body.length + '\r\n\r\n',
          ));
          client.once('data', () => client.write(body));
        });
        "#,
    );
}

#[test]
fn net_server_closes_after_unread_socket_reaches_eof() {
    Fixture::new().check(
        r#"
        const net = require('node:net');
        const deadline = setTimeout(() => { throw Error('server did not close'); }, 2000);
        const server = net.createServer((socket) => {
          socket.end();
          server.close(() => clearTimeout(deadline));
        });
        server.listen(0, '127.0.0.1', () => {
          net.connect(server.address().port, '127.0.0.1').resume();
        });
        "#,
    );
}

#[test]
fn net_batches_corked_writes_and_retains_read_buffers_across_half_close() {
    Fixture::new().check(
        r#"
        const assert = require('node:assert/strict');
        const net = require('node:net');
        const deadline = setTimeout(() => { throw Error('TCP transfer did not finish'); }, 5000);
        const first = Buffer.alloc(70000, 0x61);
        const second = Buffer.alloc(70000, 0x62);
        const callbacks = [];
        const server = net.createServer({ allowHalfOpen: true, pauseOnConnect: true, noDelay: true }, (socket) => {
          assert.equal(socket.remoteFamily, 'IPv4');
          assert.equal(socket.address().port, server.address().port);
          assert.equal(socket.setKeepAlive(true, 1000).setNoDelay(), socket);
          const received = [];
          socket.on('data', (chunk) => received.push(chunk));
          socket.on('end', () => {
            assert(Buffer.concat(received).equals(Buffer.concat([first, second])));
            assert.equal(socket.writableEnded, false);
            setImmediate(() => socket.end('ack'));
          });
          socket.setTimeout(25, () => {
            assert(socket.isPaused());
            assert.equal(received.length, 0);
            socket.setTimeout(0);
            socket.resume();
          });
        });
        server.listen(0, '127.0.0.1', () => {
          const client = net.connect({ port: server.address().port, host: '127.0.0.1', highWaterMark: 1024 });
          client.setNoDelay().setKeepAlive(true);
          const reply = [];
          client.on('data', (chunk) => reply.push(chunk));
          client.on('end', () => {
            assert.equal(Buffer.concat(reply).toString(), 'ack');
            assert.deepEqual(callbacks, [1, 2]);
          });
          client.on('close', () => server.close(() => clearTimeout(deadline)));
          client.on('connect', () => {
            client.cork();
            assert.equal(client.write(first, (err) => { assert.ifError(err); callbacks.push(1); }), false);
            assert.equal(client.write(second, (err) => { assert.ifError(err); callbacks.push(2); }), false);
            client.once('drain', () => client.end());
            client.uncork();
          });
        });
        "#,
    );
}

#[test]
#[cfg(target_os = "linux")]
fn net_connects_when_kernel_rejects_keepalive_delay() {
    Fixture::new().check(
        r#"
        const net = require('node:net');
        const deadline = setTimeout(() => { throw Error('connect did not fire'); }, 2000);
        const server = net.createServer((socket) => socket.resume());
        server.listen(0, '127.0.0.1', () => {
          const socket = net.connect({
            host: '127.0.0.1',
            port: server.address().port,
            keepAlive: true,
            keepAliveInitialDelay: 100_000_000,
          }, () => {
            socket.end();
            server.close(() => clearTimeout(deadline));
          });
          socket.resume();
        });
        "#,
    );
}

#[test]
fn net_reports_ipv6_addresses_on_connected_and_accepted_sockets() {
    if std::net::TcpListener::bind(("::1", 0)).is_err() {
        return;
    }
    Fixture::new().check(
        r#"
        const assert = require('node:assert/strict');
        const net = require('node:net');
        const deadline = setTimeout(() => { throw Error('IPv6 connection did not finish'); }, 3000);
        const server = net.createServer((socket) => {
          assert.equal(socket.localFamily, 'IPv6');
          assert.equal(socket.remoteAddress, '::1');
          socket.end();
        });
        server.listen(0, '::1', () => {
          const client = net.connect(server.address().port, '::1', () => {
            assert.equal(client.localAddress, '::1');
            assert.equal(client.remoteFamily, 'IPv6');
            assert.equal(client.remotePort, server.address().port);
          });
          client.resume();
          client.on('close', () => server.close(() => clearTimeout(deadline)));
        });
        "#,
    );
}

#[test]
fn destroying_http_server_response_closes_the_connection() {
    Fixture::new().check(
        r#"
        const http = require('node:http');
        const deadline = setTimeout(() => { throw Error('connection did not close'); }, 2000);
        const server = http.createServer((req, res) => res.destroy());
        server.listen(0, '127.0.0.1', () => {
          const req = http.get('http://127.0.0.1:' + server.address().port);
          req.on('error', (err) => {
            check(err.code === 'ECONNRESET', 'client sees closed connection');
            server.close(() => clearTimeout(deadline));
          });
        });
        "#,
    );
}

#[test]
fn http_end_uses_default_encoding_for_content_length() {
    Fixture::new().check(
        r#"
        const assert = require('node:assert/strict');
        const http = require('node:http');
        const deadline = setTimeout(() => { throw Error('encoded exchange did not finish'); }, 3000);
        const server = http.createServer(async (req, res) => {
          assert.equal(req.headers['content-length'], '1');
          const chunks = [];
          for await (const chunk of req) chunks.push(chunk);
          assert.deepEqual([...Buffer.concat(chunks)], [233]);
          res.setDefaultEncoding('latin1');
          res.end('é', '');
        });
        server.listen(0, '127.0.0.1', () => {
          const req = http.request('http://127.0.0.1:' + server.address().port, { method: 'POST' }, async (res) => {
            assert.equal(res.headers['content-length'], '1');
            const chunks = [];
            for await (const chunk of res) chunks.push(chunk);
            assert.deepEqual([...Buffer.concat(chunks)], [233]);
            server.close(() => clearTimeout(deadline));
          });
          req.setDefaultEncoding('latin1').end('é');
        });
        "#,
    );
}

#[test]
fn http_request_honors_pre_aborted_and_in_flight_signals() {
    Fixture::new().check(
        r#"
        const http = require('node:http');
        const deadline = setTimeout(() => { throw Error('request did not abort'); }, 2000);
        const cause = Error('canceled');
        const controller = new AbortController();
        let received = 0;
        const server = http.createServer((req) => {
          check(++received === 1 && req.url === '/live', 'only live request reaches server');
          req.socket.once('end', () => req.socket.end());
          controller.abort(cause);
        });
        function checkAbort(err) {
          check(err.name === 'AbortError' && err.code === 'ABORT_ERR' && err.cause === cause, 'AbortError');
        }
        server.listen(0, '127.0.0.1', () => {
          const origin = 'http://127.0.0.1:' + server.address().port;
          const aborted = http.get(origin + '/pre', { signal: AbortSignal.abort(cause) });
          aborted.on('socket', () => { throw Error('pre-aborted request acquired a socket'); });
          aborted.on('error', (err) => {
            checkAbort(err);
            const live = http.request(origin + '/live', { signal: controller.signal });
            let sawAbort = false;
            live.on('error', (err) => { checkAbort(err); sawAbort = true; });
            live.on('close', () => {
              check(sawAbort, 'in-flight request emitted AbortError');
              server.close(() => clearTimeout(deadline));
            });
            live.end();
          });
        });
        "#,
    );
}

#[test]
fn aborting_after_http_response_end_leaves_request_complete() {
    Fixture::new().check(
        r#"
        const http = require('node:http');
        const controller = new AbortController();
        const deadline = setTimeout(() => { throw Error('response did not complete'); }, 2000);
        const server = http.createServer((req, res) => res.end('complete'));
        server.listen(0, '127.0.0.1', () => {
          const url = 'http://127.0.0.1:' + server.address().port;
          http.get(url, { signal: controller.signal }, (res) => {
            res.once('end', () => {
              controller.abort();
              server.close(() => clearTimeout(deadline));
            });
            res.resume();
          });
        });
        "#,
    );
}

#[test]
fn eval_uses_commonjs_require_and_preserves_script_arguments() {
    let fixture = Fixture::new();
    fixture.write("message.cjs", "module.exports = 'hello';");
    let output = fixture.run(&[
        "--no-use-env-proxy",
        "-e",
        "console.log(require('./message.cjs'), process.argv[1])",
        "argument",
    ]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(stdout(&output), "hello argument\n");
    let output = fixture.run(&["-pe", "const greeting = require('./message.cjs'); greeting"]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(stdout(&output), "hello\n");
}

#[test]
fn eval_input_type_selects_commonjs_or_esm() {
    let fixture = Fixture::new();
    fixture.write("message.mjs", "export default 'hello';");
    let output = fixture.run(&[
        "--input-type=module",
        "--eval",
        "import message from './message.mjs'; await Promise.resolve(); console.log(message, import.meta.main, typeof require, process.argv[1]);",
        "argument",
    ]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(stdout(&output), "hello true undefined argument\n");
    let output = fixture.run(&[
        "--input-type",
        "commonjs",
        "--eval",
        "console.log(typeof require, process.execArgv[1]);",
    ]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(stdout(&output), "function commonjs\n");
    let output = fixture.run(&["--input-type=module", "-pe", "1"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(stderr(&output).contains("--print cannot be used with ESM input"));
}

#[test]
fn dropped_fetch_bodies_release_connections_while_the_runtime_is_alive() {
    use std::{
        io::{BufRead, BufReader, Read, Write},
        net::TcpListener,
        process::Stdio,
        thread,
        time::Duration,
    };

    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let address = listener.local_addr().unwrap().to_string();
    let fixture = Fixture::new();
    fixture.write(
        "main.mjs",
        r#"
      const refs = [];
      for (let i = 0; i < 12; i++) {
        const response = await fetch('http://' + process.argv[2]);
        if (response.status !== 200) throw new Error('bad status');
        refs.push(new WeakRef(response.body));
      }
      for (let i = 0; i < 8; i++) {
        const pressure = Array.from({ length: 16 }, () => new Array(200000).fill(i));
        await new Promise(resolve => setTimeout(resolve, 5));
      }
      console.log(refs.filter(ref => ref.deref()).length);
      setTimeout(() => {}, 5000);
    "#,
    );
    let mut child = Command::new(env!("CARGO_BIN_EXE_oden3"))
        .current_dir(&fixture.0)
        .args(["main.mjs", &address])
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let result = thread::scope(|scope| {
        let server = scope.spawn(|| {
            let mut sockets = Vec::new();
            for _ in 0..12 {
                let (socket, _) = listener.accept().unwrap();
                socket
                    .set_read_timeout(Some(Duration::from_secs(1)))
                    .unwrap();
                let mut socket = BufReader::new(socket);
                loop {
                    let mut line = String::new();
                    assert_ne!(socket.read_line(&mut line).unwrap(), 0);
                    if line == "\r\n" {
                        break;
                    }
                }
                let mut socket = socket.into_inner();
                socket
                    .write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Length: 1000000\r\nConnection: close\r\n\r\nx",
                    )
                    .unwrap();
                sockets.push(socket);
            }
            sockets
        });
        let mut line = String::new();
        BufReader::new(child.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        let mut sockets = server.join().unwrap();
        let live: usize = line.trim().parse().unwrap();
        assert!(live < sockets.len() / 2, "garbage collection did not run");
        let mut closed = 0;
        for socket in &mut sockets {
            socket.set_nonblocking(true).unwrap();
            if matches!(socket.read(&mut [0]), Ok(0)) {
                closed += 1;
            }
        }
        (closed, sockets.len() - live)
    });
    assert!(
        child.try_wait().unwrap().is_none(),
        "runtime already exited"
    );
    child.kill().unwrap();
    child.wait().unwrap();
    assert!(
        result.0 >= result.1,
        "only {} of {} collected bodies released their connections",
        result.0,
        result.1
    );
}

#[test]
fn wintertc_fetch_streams_http_and_cancels_requests() {
    use std::{
        io::{BufRead, BufReader, Read, Write},
        net::TcpListener,
        sync::mpsc,
        thread,
        time::{Duration, Instant},
    };

    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = listener.local_addr().unwrap();
    let server = thread::spawn(move || {
        let (release, released) = mpsc::channel();
        let mut released = Some(released);
        let mut handlers = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(5);
        while handlers.len() < 8 {
            let (socket, _) = match listener.accept() {
                Ok(socket) => socket,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    assert!(Instant::now() < deadline, "HTTP requests did not arrive");
                    thread::sleep(Duration::from_millis(5));
                    continue;
                }
                Err(error) => panic!("{error}"),
            };
            socket.set_nonblocking(false).unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let mut io = BufReader::new(socket);
            let mut line = String::new();
            io.read_line(&mut line).unwrap();
            let mut request = line.split_whitespace();
            let method = request.next().unwrap().to_owned();
            let path = request.next().unwrap().to_owned();
            let mut headers = std::collections::HashMap::new();
            loop {
                line.clear();
                io.read_line(&mut line).unwrap();
                if line == "\r\n" || line.is_empty() {
                    break;
                }
                let (name, value) = line.split_once(':').unwrap();
                headers.insert(name.to_lowercase(), value.trim().to_owned());
            }
            let mut body = vec![
                0;
                headers
                    .get("content-length")
                    .map_or(0, |value| value.parse().unwrap())
            ];
            io.read_exact(&mut body).unwrap();
            let mut socket = io.into_inner();
            let send = release.clone();
            let recv = (path == "/stream").then(|| released.take().unwrap());
            handlers.push(thread::spawn(move || {
                match path.as_str() {
                    "/redirect" => {
                        assert_eq!(method, "POST");
                        assert_eq!(body, b"a=b+c");
                        socket.write_all(b"HTTP/1.1 303 See Other\r\nLocation: /result\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
                    }
                    "/result" => {
                        assert_eq!(method, "GET");
                        assert!(body.is_empty());
                        assert!(!headers.contains_key("content-type"));
                        socket.write_all(b"HTTP/1.1 200 OK\r\nSet-Cookie: a=1\r\nSet-Cookie: b=2\r\nContent-Length: 7\r\nConnection: close\r\n\r\n{\"x\":1}").unwrap();
                    }
                    "/echo" => {
                        write!(socket, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nContent-Type: {}\r\nConnection: close\r\n\r\n", body.len(), headers["content-type"]).unwrap();
                        socket.write_all(&body).unwrap();
                    }
                    "/stream" => {
                        socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 6\r\nConnection: close\r\n\r\nabc").unwrap();
                        recv.unwrap().recv_timeout(Duration::from_secs(3)).unwrap();
                        socket.write_all(b"def").unwrap();
                    }
                    "/release" => {
                        send.send(()).unwrap();
                        socket.write_all(b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n").unwrap();
                    }
                    "/slow" => thread::sleep(Duration::from_millis(300)),
                    "/hold" => {
                        socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\nConnection: close\r\n\r\n").unwrap();
                        thread::sleep(Duration::from_millis(300));
                    }
                    _ => panic!("Unexpected HTTP route: {path}"),
                }
            }));
        }
        for handler in handlers {
            handler.join().unwrap();
        }
    });

    let fixture = Fixture::new();
    fixture.write("main.mjs", r#"
      import assert from 'node:assert/strict';
      const origin = 'http://' + process.argv[2];
      const response = await fetch(new Request(origin + '/redirect', {
        method: 'post', body: new URLSearchParams({ a: 'b c' }),
      }));
      assert.strictEqual(response.status, 200);
      assert.strictEqual(response.statusText, 'OK');
      assert.strictEqual(response.url, origin + '/result');
      assert.strictEqual(response.redirected, true);
      assert.deepStrictEqual(response.headers.getSetCookie(), ['a=1', 'b=2']);
      assert.throws(() => response.headers.set('x', 'no'), TypeError);
      assert.deepStrictEqual(await response.clone().json(), { x: 1 });
      assert.strictEqual(response.bodyUsed, false);
      assert.strictEqual(await response.text(), '{"x":1}');
      assert.strictEqual(response.bodyUsed, true);
      await assert.rejects(response.text(), TypeError);

      const form = new FormData();
      form.append('field', 'hi');
      form.append('file', new Blob([new Uint8Array([0, 255])], { type: 'application/test' }), 'fixture');
      const echoed = await (await fetch(origin + '/echo', { method: 'POST', body: form })).formData();
      assert.strictEqual(echoed.get('field'), 'hi');
      assert.strictEqual(echoed.get('file').name, 'fixture');
      assert.deepStrictEqual([...await echoed.get('file').bytes()], [0, 255]);

      const stream = await fetch(origin + '/stream');
      assert(stream.body instanceof ReadableStream);
      const reader = stream.body.getReader();
      const first = await reader.read();
      assert.strictEqual(new TextDecoder().decode(first.value), 'abc');
      const release = await fetch(origin + '/release');
      assert.strictEqual(release.body, null);
      const last = await reader.read();
      assert.strictEqual(new TextDecoder().decode(last.value), 'def');
      assert.strictEqual((await reader.read()).done, true);

      await assert.rejects(fetch(origin + '/slow', { signal: AbortSignal.timeout(100) }), { name: 'TimeoutError' });
      const ac = new AbortController();
      const held = await fetch(origin + '/hold', { signal: ac.signal });
      const reading = held.text();
      const reason = new Error('cancelled');
      ac.abort(reason);
      await assert.rejects(reading, error => error === reason);
      const idle = new AbortController();
      const unread = await fetch(origin + '/hold', { signal: idle.signal });
      const unreadClone = unread.clone();
      const idleReader = unread.body.getReader();
      const clonedReader = unreadClone.body.getReader();
      idle.abort(reason);
      await assert.rejects(idleReader.closed, error => error === reason);
      await assert.rejects(clonedReader.closed, error => error === reason);
      assert.strictEqual(unread.bodyUsed, false);
      const rejectedRead = idleReader.read();
      assert.strictEqual(unread.bodyUsed, true);
      await assert.rejects(rejectedRead, error => error === reason);
      idleReader.releaseLock();
      assert.throws(() => unread.clone(), TypeError);
      await assert.rejects(unread.text(), TypeError);
      console.log('fetch http ok');
    "#);
    let output = fixture.run(&["main.mjs", &address.to_string()]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(stdout(&output), "fetch http ok\n");
    server.join().unwrap();
}

#[test]
fn wintertc_fetch_keeps_uploading_after_early_response_headers() {
    let output = Fixture::new().check(
        r#"
const assert = require('node:assert/strict');
const { createServer } = require('node:net');
const { once } = require('node:events');
const encoder = new TextEncoder();
const sockets = new Set();
let finishUpload;
const received = new Promise(resolve => { finishUpload = resolve; });
let finishValidation;
const validated = new Promise(resolve => { finishValidation = resolve; });
const server = createServer(socket => {
  sockets.add(socket);
  socket.on('close', () => sockets.delete(socket));
  let request = '';
  let replied = false;
  socket.on('data', chunk => {
    request += chunk.toString();
    if (!replied && request.includes('\r\n\r\n')) {
      replied = true;
      if (request.startsWith('POST /reject ')) {
        socket.end('HTTP/1.1 413 Content Too Large\r\nContent-Length: 7\r\nConnection: close\r\n\r\ntoo big');
      } else if (request.startsWith('POST /overload ')) {
        socket.pause();
        socket.write('HTTP/1.1 413 Content Too Large\r\nContent-Length: 8388608\r\nConnection: close\r\n\r\n');
        socket.end(Buffer.alloc(8388608, 0x61));
      } else if (request.startsWith('POST /validate ')) {
        socket.write('HTTP/1.1 422 Unprocessable Content\r\nContent-Length: 3\r\n\r\nbad');
      } else socket.write('HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok');
    }
    if (request.endsWith('0\r\n\r\n')) {
      if (request.startsWith('POST /validate ')) finishValidation(request);
      else finishUpload(request);
      request = '';
      replied = false;
    }
  });
});
(async () => {
  server.listen(0, '127.0.0.1');
  await once(server, 'listening');
  let finished = false;
  let cancelled = false;
  let finishProducing;
  const canFinish = new Promise(resolve => { finishProducing = resolve; });
  const body = new ReadableStream({
    async start(controller) {
      controller.enqueue(encoder.encode('first'));
      await canFinish;
      if (cancelled) return;
      controller.enqueue(encoder.encode('last'));
      finished = true;
      controller.close();
    },
    cancel() { cancelled = true; },
  });
  const watchdog = setTimeout(() => { throw new Error('Upload did not finish'); }, 5000);
  try {
    const response = await fetch('http://127.0.0.1:' + server.address().port, {
      method: 'POST', duplex: 'half', body, signal: AbortSignal.timeout(2500),
    });
    assert.equal(finished, false);
    assert.equal(cancelled, false);
    assert.equal(await response.text(), 'ok');
    await response.body.cancel();
    finishProducing();
    assert.match(await received, /4\r\nlast\r\n0\r\n\r\n$/);
    let cancelRejectedUpload;
    const rejectedUploadCancelled = new Promise(resolve => { cancelRejectedUpload = resolve; });
    const rejectedUpload = new ReadableStream({
      start(controller) { controller.enqueue(encoder.encode('first')); },
      cancel() { cancelRejectedUpload(); },
    });
    const rejected = await fetch('http://127.0.0.1:' + server.address().port + '/reject', {
      method: 'POST', duplex: 'half', body: rejectedUpload, signal: AbortSignal.timeout(2500),
    });
    assert.equal(rejected.status, 413);
    assert.equal(await rejected.text(), 'too big');
    await rejectedUploadCancelled;
    let validationCancelled = false;
    let finishProducingValidation;
    const canFinishValidation = new Promise(resolve => { finishProducingValidation = resolve; });
    const validationUpload = new ReadableStream({
      async start(controller) {
        controller.enqueue(encoder.encode('first'));
        await canFinishValidation;
        if (validationCancelled) return;
        controller.enqueue(encoder.encode('last'));
        controller.close();
      },
      cancel() { validationCancelled = true; },
    });
    const result = await fetch('http://127.0.0.1:' + server.address().port + '/validate', {
      method: 'POST', duplex: 'half', body: validationUpload, signal: AbortSignal.timeout(2500),
    });
    assert.equal(result.status, 422);
    assert.equal(await result.text(), 'bad');
    assert.equal(validationCancelled, false);
    finishProducingValidation();
    assert.match(await validated, /4\r\nlast\r\n0\r\n\r\n$/);

    let chunks = 0;
    let cancelLargeUpload;
    const largeUploadCancelled = new Promise(resolve => { cancelLargeUpload = resolve; });
    const largeUpload = new ReadableStream({
      pull(controller) {
        controller.enqueue(new Uint8Array(1024 * 1024));
        if (++chunks === 32) controller.close();
      },
      cancel() { cancelLargeUpload(); },
    });
    const overloaded = await fetch('http://127.0.0.1:' + server.address().port + '/overload', {
      method: 'POST', duplex: 'half', body: largeUpload, signal: AbortSignal.timeout(2500),
    });
    assert.equal(overloaded.status, 413);
    assert.equal((await overloaded.bytes()).byteLength, 8388608);
    await largeUploadCancelled;
    assert(chunks < 32);
    console.log('fetch handled early responses');
  } finally {
    clearTimeout(watchdog);
    for (const socket of sockets) socket.destroy();
    server.close();
  }
})().catch(error => { console.error(error); process.exitCode = 1; });
"#,
    );
    assert_eq!(stdout(&output), "fetch handled early responses\n");
}

#[test]
fn wintertc_fetch_terminates_interrupted_uploads_without_eof() {
    let output = Fixture::new().check(
        r#"
const assert = require('node:assert/strict');
const { createServer } = require('node:net');
const { once } = require('node:events');
const encoder = new TextEncoder();

async function check(interrupt) {
  let capture;
  const received = new Promise(resolve => { capture = resolve; });
  const sockets = new Set();
  const server = createServer(socket => {
    sockets.add(socket);
    let request = '';
    let replied = false;
    socket.on('error', () => {});
    socket.on('close', () => {
      sockets.delete(socket);
      capture(request);
    });
    socket.on('data', chunk => {
      request += chunk.toString();
      if (!replied && request.endsWith('5\r\nfirst\r\n')) {
        replied = true;
        socket.write(interrupt === 'cancel'
          ? 'HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\nab'
          : 'HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok');
      }
      if (request.endsWith('0\r\n\r\n')) capture(request);
    });
  });
  server.listen(0, '127.0.0.1');
  const watchdog = setTimeout(() => { throw new Error('Interrupted upload did not close: ' + interrupt); }, 5000);
  let streamController;
  let cancelSource;
  const cancelled = new Promise(resolve => { cancelSource = resolve; });
  const body = new ReadableStream({
    start(controller) {
      streamController = controller;
      controller.enqueue(encoder.encode('first'));
    },
    cancel(reason) { cancelSource(reason); },
  });
  const abort = new AbortController();
  const reason = new Error(interrupt);
  try {
    await once(server, 'listening');
    const response = await fetch('http://127.0.0.1:' + server.address().port, {
      method: 'POST', duplex: 'half', body, signal: abort.signal,
    });
    if (interrupt === 'cancel') {
      const reader = response.body.getReader();
      assert.deepEqual(await reader.read(), { value: encoder.encode('ab'), done: false });
      await reader.cancel(reason);
      assert.equal(await cancelled, reason);
    } else {
      assert.equal(await response.text(), 'ok');
      if (interrupt === 'abort') {
        abort.abort(reason);
        assert.equal(await cancelled, reason);
      } else streamController.error(reason);
    }
    assert.match(await received, /\r\n5\r\nfirst\r\n$/);
  } finally {
    clearTimeout(watchdog);
    for (const socket of sockets) socket.destroy();
    server.close();
  }
}
(async () => {
  for (const interrupt of ['abort', 'error', 'cancel']) await check(interrupt);
  console.log('interrupted uploads did not send EOF');
})().catch(error => { console.error(error); process.exitCode = 1; });
"#,
    );
    assert_eq!(stdout(&output), "interrupted uploads did not send EOF\n");
}

#[test]
fn wintertc_fetch_uploads_incrementally_and_checks_integrity() {
    let output = Fixture::new().check(
        r#"
const assert = require('node:assert/strict');
const { createHash } = require('node:crypto');
const { createServer } = require('node:http');
const { once } = require('node:events');
const encoder = new TextEncoder();
const reason = new Error('stop upload');
const timeout = () => AbortSignal.timeout(3000);
let sawFirst;
let cancelled;
const first = new Promise(resolve => { sawFirst = resolve; });
const server = Oden.serve({ port: 0, async fetch(request) {
  switch (new URL(request.url).pathname) {
    case '/upload': {
      const reader = request.body.getReader();
      const chunks = [];
      for (;;) {
        const { value, done } = await reader.read();
        if (done) break;
        chunks.push(Buffer.from(value));
        sawFirst();
      }
      return new Response(Buffer.concat(chunks));
    }
    case '/redirect': return Response.redirect(new URL('/target', request.url), 303);
    case '/retry': return Response.redirect(new URL('/target', request.url), 307);
    case '/target': return new Response(request.method);
    case '/referer': return new Response(request.headers.get('referer') ?? 'none');
    case '/referrer-redirect': return new Response(null, { status: 302, headers: {
      location: '/referer', 'referrer-policy': 'no-referrer',
    } });
    case '/referrer-strip': return new Response(null, { status: 302, headers: {
      location: '/referrer-relax', 'referrer-policy': 'no-referrer',
    } });
    case '/referrer-relax': return new Response(null, { status: 302, headers: {
      location: crossOrigin, 'referrer-policy': 'unsafe-url',
    } });
    case '/abort': return new Response(await request.text());
    default: return new Response('hello');
  }
} });
let crossOrigin;
(async () => {
  try {
    const url = new URL('/upload', server.url);
    const stream = new ReadableStream({
      async start(controller) {
        controller.enqueue(new Uint8Array());
        controller.enqueue(encoder.encode('first'));
        await first;
        controller.enqueue(encoder.encode(' second'));
        controller.close();
      },
    });
    const request = new Request(url, { method: 'POST', duplex: 'half', body: stream });
    assert.equal(request.body, stream);
    assert.equal(await (await fetch(request, { signal: timeout() })).text(), 'first second');
    assert.equal(request.bodyUsed, true);
    const upload = () => ({
      method: 'POST', duplex: 'half', signal: timeout(),
      body: new ReadableStream({ start(c) { c.enqueue(encoder.encode('body')); c.close(); } }),
    });
    assert.equal(await (await fetch(new URL('/redirect', server.url), upload())).text(), 'GET');
    await assert.rejects(fetch(new URL('/retry', server.url), upload()), TypeError);

    const controller = new AbortController();
    const stalled = new ReadableStream({
      start(c) { c.enqueue(encoder.encode('first')); },
      cancel(error) { cancelled = error; },
    });
    const pending = fetch(new URL('/abort', server.url), {
      method: 'POST', duplex: 'half', body: stalled, signal: controller.signal,
    });
    setTimeout(() => controller.abort(reason), 20);
    await assert.rejects(pending, error => error === reason);
    assert.equal(cancelled, reason);
    let earlyCancelled;
    const unread = new ReadableStream({ cancel(error) { earlyCancelled = error; } });
    const unreadRequest = new Request(url, { method: 'POST', duplex: 'half', body: unread });
    await assert.rejects(fetch(unreadRequest, { signal: AbortSignal.abort(reason) }), error => error === reason);
    assert.equal(earlyCancelled, reason);
    assert.equal(unread.locked, false);

    const sha256 = createHash('sha256').update('hello').digest('base64');
    const sha512 = createHash('sha512').update('else').digest('base64');
    const strongest = createHash('sha512').update('hello').digest('base64url');
    const verified = await fetch(server.url, { integrity: 'sha256-' + sha256 });
    assert.equal(verified.bodyUsed, false);
    assert.equal(await verified.text(), 'hello');
    assert.equal(await (await fetch('data:,hello', { integrity: 'sha512-' + strongest })).text(), 'hello');
    await assert.rejects(fetch(server.url, { integrity: 'sha256-' + sha256 + ' sha512-' + sha512 }), TypeError);
    await assert.rejects(fetch(server.url, { method: 'HEAD', integrity: 'sha256-' + sha256 }), TypeError);
    await assert.rejects(fetch(server.url, { mode: 'same-origin', cache: 'only-if-cached' }), TypeError);
    const referrer = new URL('/source?x=1#secret', server.url);
    assert.equal(await (await fetch(new URL('/referer', server.url), { referrer })).text(),
      new URL('/source?x=1', server.url).href);
    assert.equal(await (await fetch(new URL('/referrer-redirect', server.url), { referrer })).text(), 'none');
    const http = createServer((request, response) => {
      response.writeHead(200, 'Custom reason');
      response.end(request.url === '/referer' ? request.headers.referer ?? 'none' : 'ok');
    });
    http.listen(0, '127.0.0.1');
    await once(http, 'listening');
    try {
      const custom = await fetch('http://127.0.0.1:' + http.address().port);
      assert.equal(custom.statusText, 'Custom reason');
      assert.equal(await custom.text(), 'ok');
      crossOrigin = 'http://127.0.0.1:' + http.address().port + '/referer';
      assert.equal(await (await fetch(new URL('/referrer-strip', server.url), { referrer })).text(), 'none');
    } finally { http.close(); }
    console.log('fetch upload and integrity ok');
  } finally { await server.stop(); }
})().catch(error => { console.error(error); process.exitCode = 1; });
"#,
    );
    assert_eq!(stdout(&output), "fetch upload and integrity ok\n");
}

#[test]
fn wintertc_fetch_guards_and_parses_multipart_parameters() {
    let output = Fixture::new().check(
        r#"
const assert = require('node:assert/strict');
const url = 'https://example.test/';
const request = new Request(url, { headers: {
  'content-length': '999', 'sec-fetch-mode': 'navigate', 'x-method-override': 'GET, TRACE', 'x-ok': 'yes',
} });
assert.deepEqual([...request.headers], [['x-ok', 'yes']]);
request.headers.set('host', 'other.test');
assert.equal(request.headers.has('host'), false);
const noCors = new Request(url, { method: 'POST', mode: 'no-cors', headers: {
  accept: 'x'.repeat(120), 'x-extra': 'no', 'content-type': 'application/json', range: 'bytes=0-2',
}, body: 'text' });
noCors.headers.append('accept', 'way too long');
assert.equal(noCors.headers.get('accept'), 'x'.repeat(120));
assert.equal(noCors.headers.get('content-type'), 'text/plain;charset=UTF-8');
assert.equal(noCors.headers.has('x-extra'), false);
assert.equal(noCors.headers.has('range'), false);
const duplicateEntries = [
  ['accept', 'x'.repeat(64)], ['accept', 'y'.repeat(63)],
  ['accept-language', 'a'.repeat(64)], ['accept-language', 'b'.repeat(62)],
];
const duplicates = new Headers(duplicateEntries);
const filtered = new Request(url, { mode: 'no-cors', headers: duplicates });
assert.equal(filtered.headers.get('accept'), null);
assert.equal(filtered.headers.get('accept-language'), duplicates.get('accept-language'));
assert.equal(filtered.headers.get('accept-language').length, 128);
const copiedDuplicates = new Request(new Request(url, { headers: duplicateEntries }), { mode: 'no-cors' });
assert.equal(copiedDuplicates.headers.get('accept'), 'x'.repeat(64));
assert.equal(copiedDuplicates.headers.get('accept-language'), duplicates.get('accept-language'));
duplicates[Symbol.iterator] = function* () { yield ['accept', 'custom']; };
assert.equal(new Request(url, { mode: 'no-cors', headers: duplicates }).headers.get('accept'), 'custom');
noCors.clone().headers.append('content-language', 'fr-FR');
const copied = new Request(request, { mode: 'no-cors' });
assert.equal(copied.headers.has('x-ok'), false);
assert.throws(() => new Request(url, { method: 'POST', body: new ReadableStream() }), TypeError);
assert.throws(() => new Request(url, { method: 'POST', mode: 'no-cors', duplex: 'half', body: new ReadableStream() }), TypeError);
assert.throws(() => new Request(url, { method: 'POST', keepalive: true, duplex: 'half', body: new ReadableStream() }), TypeError);
assert.throws(() => new Request(url, { duplex: 'full' }), TypeError);
assert.throws(() => new Request(url, { referrerPolicy: 'invalid' }), TypeError);
assert.throws(() => new Request(url, { referrer: '/relative-with-no-base' }), TypeError);
assert.equal(new Request(url, { referrer: 'https://example.test' }).referrer, url);
assert.equal(new Request(url, null).method, 'GET');
assert.throws(() => new Request(url, { window: {} }), TypeError);
assert.equal(request.isReloadNavigation, false);
assert.equal(request.isHistoryNavigation, false);
assert.equal(Object.prototype.toString.call(request), '[object Request]');
const response = new Response(null, { headers: { 'set-cookie2': 'filtered', 'set-cookie': 'explicit=1' } });
response.headers.append('set-cookie2', 'filtered again');
assert.deepEqual([...response.headers], [['set-cookie', 'explicit=1']]);
assert.throws(() => Response.redirect(url).clone().headers.delete('location'), TypeError);
const headers = new Headers({ a: 'a', c: 'c' });
const iterator = headers.entries();
assert.deepEqual(iterator.next().value, ['a', 'a']);
headers.set('b', 'b');
assert.deepEqual([...iterator], [['b', 'b'], ['c', 'c']]);
assert.throws(() => new Headers(['ab']), TypeError);
assert.throws(() => new Headers().forEach(null), TypeError);
(async () => {
  const multipart = [
    'preamble', '--the-boundary ', 'Content-Disposition: form-data; name=field', '',
    '\ufeffvalue', '--the-boundary--false-delimiter',
    '--the-boundary', 'Content-Disposition: form-data; name=file; filename="a\\";b.txt"', '',
    'content', '--the-boundary--', 'epilogue',
  ].join('\r\n');
  const form = await new Response(multipart, { headers: {
    'content-type': 'Multipart/Form-Data; boundary="the-boundary"',
  } }).formData();
  assert.equal(form.get('field'), '\ufeffvalue\r\n--the-boundary--false-delimiter');
  assert.equal(form.get('file').name, 'a";b.txt');
  assert.equal(form.get('file').type, 'text/plain');
  assert.equal(await form.get('file').text(), 'content');
  const encoded = await new Response('?name=value', { headers: {
    'content-type': 'application/x-www-form-urlencoded',
  } }).formData();
  assert.equal(encoded.get('?name'), 'value');
  assert.equal(await (await fetch('data:,ok', { method: 'POST' })).text(), 'ok');
  assert.equal((await fetch('data:,ok', { method: 'HEAD' })).body, null);
  console.log('fetch guards and multipart ok');
})().catch(error => { console.error(error); process.exitCode = 1; });
"#,
    );
    assert_eq!(stdout(&output), "fetch guards and multipart ok\n");
}

#[test]
fn wintertc_url_web_platform_tests() {
    let output = Command::new(env!("CARGO_BIN_EXE_oden3"))
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/url-wpt.cjs"
        ))
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}\n{}",
        stdout(&output),
        stderr(&output)
    );
    print!("{}", stdout(&output));
}

#[test]
fn wintertc_url_interfaces() {
    Fixture::new().check(r#"
      const assert = require('node:assert/strict');
      const urlModule = require('node:url');
      assert.strictEqual(urlModule.URL, URL);
      assert.strictEqual(urlModule.URLSearchParams, URLSearchParams);
      assert.strictEqual(urlModule.URLPattern, URLPattern);
      class CustomException extends DOMException {
        #name = 'CustomException';
        get name() { return this.#name; }
      }
      const exception = new CustomException('message', 'AbortError');
      assert.strictEqual(exception.name, 'CustomException');
      assert.strictEqual(exception.code, DOMException.ABORT_ERR);
      for (const method of ['append', 'delete', 'get', 'getAll', 'has', 'set', 'forEach']) {
        assert.throws(() => new URLSearchParams()[method](), TypeError);
      }
      assert.throws(() => new URLSearchParams(['ab']), TypeError);
      assert.throws(() => new URLSearchParams().forEach({}), TypeError);
      assert.throws(() => URLSearchParams.prototype.entries.call({}), TypeError);
      assert.strictEqual(URLSearchParams.prototype[Symbol.iterator], URLSearchParams.prototype.entries);
      const fn = Object.assign(() => {}, { a: 1, b: 2 });
      assert.strictEqual(new URLSearchParams(fn).toString(), 'a=1&b=2');
      const error = new Error('getter');
      assert.throws(() => new URLSearchParams(Object.defineProperty(fn, 'c', {
        enumerable: true, get() { throw error; },
      })), (thrown) => thrown === error);
      const url = new URL('https://example.org/?before=%20');
      const params = url.searchParams;
      url.href = { toString: () => 'https://example.net/?%EF%BB%BFx=2' };
      assert.strictEqual(params, url.searchParams);
      assert.strictEqual(params.get('\uFEFFx'), '2');
      const idna = '\u2D0D\u{3F8CD}\uA868\u05AE.\u2D1E';
      url.hostname = idna;
      assert.strictEqual(url.hostname, 'xn--5cb172r175fug38a.xn--mlj');
      assert.strictEqual(URL.canParse('https://' + idna), true);
      assert.strictEqual(URL.parse('https://example.com', 'https://' + idna).hostname, 'example.com');
      params.toString = () => 'wrong';
      params.append('z', 'a b');
      assert.strictEqual(url.search, '?%EF%BB%BFx=2&z=a+b');
      const localFile = new URL('http://localhost/');
      localFile.protocol = 'file:';
      localFile.search = '?a';
      localFile.hash = '#b';
      localFile.searchParams.append('c', 'd');
      assert.strictEqual(localFile.href, 'file://localhost/?a=&c=d#b');
      const pattern = new URLPattern({ pathname: '/docs/:id([\\w&&[^a-z]]+)/:tab?' });
      assert.strictEqual(pattern.hasRegExpGroups, true);
      const match = pattern.exec('https://example.org/docs/123');
      assert.deepStrictEqual(match.pathname.groups, { id: '123', tab: undefined });
      assert.strictEqual(pattern.test('https://example.org/docs/abc'), false);
      const custom = new URLPattern({ protocol: 'custom', pathname: '/:id' });
      assert.deepStrictEqual(custom.exec('custom:/a/b').pathname.groups, { id: 'a/b' });
      const customRegexp = new URLPattern({ protocol: 'custom', pathname: '/:id(.+?)' });
      assert.strictEqual(customRegexp.pathname, '/:id(.+?)');
      assert.strictEqual(customRegexp.hasRegExpGroups, true);
      assert.deepStrictEqual(customRegexp.exec('custom:/a/b').pathname.groups, { id: 'a/b' });
      const customWildcard = new URLPattern({ protocol: 'custom', pathname: '/:id([^]+?)' });
      assert.strictEqual(customWildcard.pathname, '/:id');
      assert.strictEqual(customWildcard.hasRegExpGroups, false);
      const wildcards = new URLPattern({ search: '([^]+?)', hash: ':id([^]+?):tail' });
      assert.strictEqual(wildcards.search, '([^]+?)');
      assert.strictEqual(wildcards.hash, ':id:tail');
      assert.strictEqual(wildcards.hasRegExpGroups, false);
      assert.deepStrictEqual(wildcards.exec('https://example.org/?one#xy').hash.groups,
        { id: 'x', tail: 'y' });
      const mixed = new URLPattern({ hash: ':id([.+?]):tail((?:.+?))' });
      assert.strictEqual(mixed.hash, ':id([.+?]):tail((?:.+?))');
      assert.strictEqual(mixed.hasRegExpGroups, true);
      assert.deepStrictEqual(mixed.exec('https://example.org/#.xy').hash.groups,
        { id: '.', tail: 'xy' });
      assert.strictEqual(new URLPattern({ protocol: '{}', pathname: ':id([^]+?)' })
        .hasRegExpGroups, false);
      assert.strictEqual(new URLPattern({ pathname: '/:id([^]+?)' }).hasRegExpGroups, true);
      assert.strictEqual(new URLPattern({ protocol: '(custom|https)', pathname: '/:id' })
        .test('custom:/a/b'), false);
      for (const relative of [
        new URLPattern('item', 'https://a/(x)/'),
        new URLPattern({ pathname: 'item', baseURL: 'https://a/(x)/' }),
      ]) {
        assert.strictEqual(relative.pathname, '/\\(x\\)/item');
        assert.strictEqual(relative.test('https://a/(x)/item'), true);
        assert.strictEqual(relative.test('https://a/x/item'), false);
      }
      assert.strictEqual(new URLPattern().test(), true);
    "#);
}

#[test]
fn node_url_domain_conversion_coerces_input_and_parses_hostname() {
    Fixture::new().check(
        r#"
      const assert = require('node:assert/strict');
      const { domainToASCII, domainToUnicode } = require('node:url');
      for (const convert of [domainToASCII, domainToUnicode]) {
        assert.strictEqual(convert(null), 'null');
        assert.strictEqual(convert(undefined), 'undefined');
        assert.strictEqual(convert('exam\tple.com/path?q'), 'example.com');
        assert.strictEqual(convert('a@b'), '');
        assert.throws(() => convert(), { code: 'ERR_MISSING_ARGS' });
        assert.throws(() => convert(Symbol()), TypeError);
      }
      assert.strictEqual(domainToASCII({ toString: () => 'españa.es' }), 'xn--espaa-rta.es');
      assert.strictEqual(domainToUnicode('xn--espaa-rta.es'), 'españa.es');
    "#,
    );
}

#[test]
fn wintertc_fetch_data_and_web_globals() {
    let output = Fixture::new().check(r#"
      const assert = require('node:assert/strict');
      (async () => {
        const headers = new Headers([['B', '  a  '], ['b', 'b'], ['set-cookie', 'a=1'], ['Set-Cookie', 'b=2']]);
        assert.deepStrictEqual([...headers], [['b', 'a, b'], ['set-cookie', 'a=1'], ['set-cookie', 'b=2']]);
        assert.throws(() => headers.set('not valid', 'x'), TypeError);
        assert.throws(() => headers.set('x', 'one\r\ntwo'), TypeError);
        assert.throws(() => headers.append('x'), TypeError);
        assert.throws(() => headers.has(), TypeError);
        assert.strictEqual(headers.has('B'), true);
        const data = await fetch('data:text/plain;base64,aGkl#fragment');
        assert.strictEqual(await data.text(), 'hi%');
        assert.strictEqual(data.headers.get('content-type'), 'text/plain');
        assert.strictEqual(await (await fetch('data:,a%20b')).text(), 'a b');
        assert.deepStrictEqual([...await (await fetch('data:,%00%ff')).bytes()], [0, 255]);
        await assert.rejects(fetch('data:text/plain;base64,A'), TypeError);
        await assert.rejects(fetch('file:///never'), TypeError);
        await assert.rejects(fetch('data:,unused', { signal: AbortSignal.abort() }), { name: 'AbortError' });
        assert.strictEqual(Response.error().status, 0);
        assert.strictEqual(Response.redirect('https://example.com').headers.get('location'), 'https://example.com/');
        assert.deepStrictEqual(await Response.json({ a: 1 }).json(), { a: 1 });
        assert.throws(() => new Response('', { status: 204 }), TypeError);
        const body = new ReadableStream({ start(controller) {
          controller.enqueue(new Uint8Array([1]));
          controller.enqueue(new Uint8Array([2]));
          controller.close();
        } });
        const bodyReader = body.getReader();
        assert.throws(() => new Response(body), TypeError);
        await bodyReader.read();
        bodyReader.releaseLock();
        assert.throws(() => new Response(body), TypeError);
        const fresh = new ReadableStream({ start(controller) {
          controller.enqueue(new Uint8Array([3]));
          controller.close();
        } });
        assert.deepStrictEqual([...await new Response(fresh).bytes()], [3]);

        assert.strictEqual(atob('I A=='), ' ');
        assert.strictEqual(btoa('\xff'), '/w==');
        assert.throws(() => btoa('€'), { name: 'InvalidCharacterError' });
        const encoder = new TextEncoder();
        const utf8 = encoder.encode('😀');
        const decoder = new TextDecoder();
        assert.strictEqual(decoder.decode(utf8.subarray(0, 1), { stream: true }), '');
        assert.strictEqual(decoder.decode(utf8.subarray(1)), '😀');
        assert.deepStrictEqual(encoder.encodeInto('x😀', new Uint8Array(3)), { read: 1, written: 1 });
        assert.throws(() => new TextDecoder('utf8', { fatal: true }).decode(new Uint8Array([255])), TypeError);
        assert.strictEqual(new TextDecoder('latin1').decode(new Uint8Array([0x80])), '€');

        const object = { map: new Map([['key', new Uint8Array([4])]]) };
        object.self = object;
        const copied = structuredClone(object);
        assert.notStrictEqual(copied, object);
        assert.strictEqual(copied.self, copied);
        assert.strictEqual(copied.map.get('key')[0], 4);
        assert.throws(() => structuredClone(() => {}), { name: 'DataCloneError' });
        const original = new Error('getter failed');
        assert.throws(() => structuredClone({ get value() { throw original; } }), error => error === original);
        const transfer = new ArrayBuffer(2, { maxByteLength: 4 });
        const transferView = new Uint8Array(transfer);
        transferView[0] = 12;
        assert.throws(() => structuredClone({ transfer, fn() {} }, { transfer: [transfer] }), { name: 'DataCloneError' });
        assert.strictEqual(transfer.byteLength, 2);
        const moved = structuredClone({ transfer, transferView }, { transfer: [transfer] });
        assert.strictEqual(transfer.byteLength, 0);
        assert.strictEqual(moved.transferView.buffer, moved.transfer);
        assert.strictEqual(moved.transfer.maxByteLength, 4);
        assert.strictEqual(moved.transferView[0], 12);
        assert.match(crypto.randomUUID(), /^[\da-f]{8}-[\da-f]{4}-4[\da-f]{3}-[89ab][\da-f]{3}-[\da-f]{12}$/);
        assert.throws(() => crypto.getRandomValues(new Uint8Array(65537)), { name: 'QuotaExceededError' });
        const url = new URL('https://example.com/?before=%20#hash');
        assert.strictEqual(url.searchParams.get('before'), ' ');
        url.searchParams.append('after', 'a b');
        assert.strictEqual(url.href, 'https://example.com/?before=+&after=a+b#hash');
        const params = url.searchParams;
        url.search = '?fresh=%20';
        url.hash = '#new';
        url.pathname = '/a b';
        assert.strictEqual(url.href, 'https://example.com/a%20b?fresh=%20#new');
        assert.strictEqual(params, url.searchParams);
        assert.deepStrictEqual([...params], [['fresh', ' ']]);
        url.href = 'https://example.net/?k=v';
        assert.deepStrictEqual([...params], [['k', 'v']]);
        const controller = new AbortController();
        const combined = AbortSignal.any([controller.signal, AbortSignal.timeout(1000)]);
        let count = 0;
        const order = [];
        const nested = AbortSignal.any([combined, controller.signal]);
        controller.signal.addEventListener('abort', () => {
          assert.strictEqual(combined.reason, 'reason');
          assert.strictEqual(nested.reason, 'reason');
          order.push('source');
        });
        nested.addEventListener('abort', () => order.push('nested'));
        combined.onabort = () => assert.fail('replaced abort handler');
        combined.addEventListener('abort', event => {
          assert.strictEqual(event.isTrusted, true);
          order.push('listener');
          count++;
        }, { once: true });
        combined.onabort = () => order.push('handler');
        const target = new EventTarget();
        target.addEventListener('change', () => assert.fail('removed listener'), { signal: combined });
        controller.abort('reason');
        assert.strictEqual(combined.reason, 'reason');
        assert.strictEqual(count, 1);
        assert.deepStrictEqual(order, ['source', 'handler', 'listener', 'nested']);
        target.dispatchEvent(new Event('change'));
        const blobReader = new Blob(['hi']).stream().getReader({ mode: 'byob' });
        assert.deepStrictEqual([...(await blobReader.read(new Uint8Array(2))).value], [104, 105]);
        const transform = new TransformStream({ transform(value, controller) { controller.enqueue(value * 2); } });
        const values = [];
        await new ReadableStream({ start(controller) { controller.enqueue(3); controller.close(); } })
          .pipeThrough(transform).pipeTo(new WritableStream({ write(value) { values.push(value); } }));
        assert.deepStrictEqual(values, [6]);
        console.log('fetch web ok');
      })();
    "#);
    assert_eq!(stdout(&output), "fetch web ok\n");
}

#[test]
fn wintertc_events_and_dom_exceptions() {
    Fixture::new().check(r#"
      const assert = require('node:assert/strict');
      const constants = Object.keys(DOMException);
      assert.strictEqual(constants.length, 25);
      for (const [index, key] of constants.entries()) {
        assert.deepStrictEqual(Object.getOwnPropertyDescriptor(DOMException.prototype, key), {
          value: index + 1, writable: false, enumerable: true, configurable: false
        });
        assert.strictEqual(DOMException[key], index + 1);
      }
      assert.strictEqual(new DOMException('', 'DataCloneError').code, DOMException.DATA_CLONE_ERR);

      const target = new EventTarget();
      const event = new CustomEvent('before', { composed: true, detail: 1, cancelable: true });
      event.preventDefault();
      event.stopImmediatePropagation();
      event.initCustomEvent('test', true, true, 2);
      assert.strictEqual(event.composed, true);
      assert.strictEqual(event.bubbles, true);
      assert.strictEqual(event.detail, 2);
      assert.strictEqual(event.cancelBubble, false);
      assert.strictEqual(event.returnValue, true);

      const order = [];
      const controller = new AbortController();
      target.addEventListener('test', () => order.push('bubble'), { once: true });
      target.addEventListener('test', () => assert.fail('aborted listener'), { signal: controller.signal });
      target.addEventListener('test', received => {
        assert.strictEqual(received, event);
        assert.strictEqual(event.eventPhase, Event.AT_TARGET);
        assert.strictEqual(event.currentTarget, target);
        event.preventDefault();
        event.returnValue = false;
        assert.strictEqual(event.returnValue, true);
        order.push('capture');
      }, { passive: true, capture: true, once: true });
      target.addEventListener('test', () => {
        controller.abort();
        event.stopPropagation();
        event.cancelBubble = false;
        order.push('stop');
      }, { once: true, capture: true });
      target.addEventListener('test', () => order.push('still capture'), { once: true, capture: true });
      assert.strictEqual(target.dispatchEvent(event), true);
      assert.deepStrictEqual(order, ['capture', 'stop', 'still capture']);
      assert.strictEqual(event.cancelBubble, false);
      assert.strictEqual(event.currentTarget, null);
      assert.strictEqual(target.dispatchEvent(event), true);

      const bubbling = new EventTarget();
      const objectListener = { handleEvent(received) {
        assert.strictEqual(this, objectListener);
        received.cancelBubble = true;
        received.cancelBubble = false;
        received.initCustomEvent('ignored', false, false, 3);
        assert.strictEqual(received.type, 'test');
        assert.strictEqual(received.detail, 2);
        order.push('object');
      } };
      bubbling.addEventListener('test', objectListener, { once: true });
      bubbling.addEventListener('test', objectListener);
      bubbling.addEventListener('test', function (received) {
        assert.strictEqual(this, bubbling);
        assert.strictEqual(received.cancelBubble, true);
        received.returnValue = false;
        received.returnValue = true;
        received.stopImmediatePropagation();
        order.push('normal');
      }, { once: true });
      bubbling.addEventListener('test', () => order.push('last'));
      assert.strictEqual(bubbling.dispatchEvent(event), false);
      assert.strictEqual(event.defaultPrevented, true);
      assert.strictEqual(event.cancelBubble, false);
      event.initEvent('test', false, true);
      assert.strictEqual(event.target, null);
      assert.strictEqual(event.defaultPrevented, false);
      assert.strictEqual(bubbling.dispatchEvent(event), true);
      assert.deepStrictEqual(order, ['capture', 'stop', 'still capture', 'bubble', 'object', 'normal', 'last']);

      const recursive = new EventTarget();
      recursive.addEventListener('test', received => {
        assert.throws(() => recursive.dispatchEvent(received), { name: 'InvalidStateError' });
        recursive.dispatchEvent(new Event('test'));
      }, { once: true });
      recursive.dispatchEvent(event);
      assert.throws(() => target.addEventListener('test'), TypeError);
      assert.throws(() => target.removeEventListener('test'), TypeError);
    "#);
}

#[test]
fn wintertc_blob_file_form_data_and_base64() {
    let output = Fixture::new().check(r#"
      const assert = require('node:assert/strict');
      const { EOL } = require('node:os');
      (async () => {
        const raw = 'a\rb\r\nc\nd';
        const endings = 'native';
        assert.strictEqual(await new Blob([raw]).text(), raw);
        assert.strictEqual(await new Blob([raw, new Uint8Array([13]), new Blob(['\r\n'])], { endings }).text(),
          ['a', 'b', 'c', 'd'].join(EOL) + '\r\r\n');
        assert.throws(() => new Blob([], { endings: 'invalid' }), TypeError);
        const file = new File([raw], 'example.txt', { endings, lastModified: 42, type: 'TEXT/PLAIN' });
        assert.strictEqual(await file.text(), ['a', 'b', 'c', 'd'].join(EOL));
        assert.strictEqual(file.type, 'text/plain');
        for (const [key, value] of [['name', 'example.txt'], ['lastModified', 42]]) {
          assert.strictEqual(Object.hasOwn(file, key), false);
          assert.strictEqual(Object.getOwnPropertyDescriptor(File.prototype, key).get.call(file), value);
          assert.strictEqual(Reflect.set(file, key, 0), false);
        }
        assert.throws(() => new File([]), TypeError);
        const form = new FormData();
        for (const name of ['append', 'delete', 'get', 'getAll', 'has', 'set', 'forEach']) {
          assert.throws(() => form[name](), TypeError);
        }
        assert.throws(() => form.append('x'), TypeError);
        assert.throws(() => form.set('x'), TypeError);
        assert.deepStrictEqual([...form], []);
        form.append('x', file);
        form.append('x', undefined);
        assert.deepStrictEqual(form.getAll('x'), [file, 'undefined']);
        form.set('x', new Blob(['x']), 'x.txt');
        assert.strictEqual(form.get('x').name, 'x.txt');
        assert.throws(() => atob(), TypeError);
        assert.throws(() => btoa(), TypeError);
        assert.strictEqual(btoa(undefined), 'dW5kZWZpbmVk');
        assert.strictEqual(atob('dW5kZWZpbmVk'), 'undefined');
        console.log('blobs and base64 ok');
      })();
    "#);
    assert_eq!(stdout(&output), "blobs and base64 ok\n");
}

#[test]
fn wintertc_performance_console_and_timer_globals() {
    let output = Fixture::new().check(
        r#"
      const assert = require('node:assert/strict');
      assert.strictEqual(performance, require('node:perf_hooks').performance);
      assert.ok(performance instanceof Performance);
      assert.ok(performance instanceof EventTarget);
      assert.throws(() => new Performance(), TypeError);
      assert.deepStrictEqual(performance.toJSON(), { timeOrigin: performance.timeOrigin });
      performance.addEventListener('time', event => event.preventDefault());
      assert.strictEqual(performance.dispatchEvent(new Event('time', { cancelable: true })), false);

      assert.strictEqual(console, require('node:console'));
      assert.strictEqual(Object.prototype.toString.call(console), '[object console]');
      console.debug('debug %d', 2);
      console.dir({ key: 1 });
      console.dirxml('dirxml');
      let customCalls = 0;
      const customDir = { [require('node:util').inspect.custom]() {
        customCalls++;
        return 'custom dir';
      } };
      console.dir(customDir);
      assert.strictEqual(customCalls, 0);
      console.dir(customDir, { customInspect: true });
      assert.strictEqual(customCalls, 1);
      console.table([{ value: 2, hidden: 3 }], ['value']);
      console.count();
      console.count();
      console.countReset();
      console.count();
      console.group('outer');
      console.groupCollapsed('inner');
      console.log('nested');
      console.groupEnd();
      console.log('less nested');
      console.clear();
      console.log('unindented');
      console.time('work');
      console.timeLog('work', 'progress');
      console.timeEnd('work');
      console.timeLog('work');
      console.trace('marker %d', 1);

      (async () => {
        const timers = require('node:timers');
        assert.throws(() => timers.setTimeout('0'), { code: 'ERR_INVALID_ARG_TYPE' });
        assert.throws(() => timers.setInterval('0'), { code: 'ERR_INVALID_ARG_TYPE' });
        assert.throws(() => setTimeout(), TypeError);
        await new Promise(resolve => {
          const local = 1;
          globalThis.finishTimer = resolve;
          const handle = setTimeout('finishTimer(typeof local)');
          assert.ok(+handle > 0);
          assert.strictEqual(typeof handle.ref, 'function');
        }).then(result => assert.strictEqual(result, 'undefined'));
        await new Promise(resolve => {
          globalThis.finishTimer = resolve;
          setTimeout('let timeoutBinding = 41; const timerIncrement = 1;');
          setTimeout('finishTimer(++timeoutBinding + timerIncrement)');
        }).then(result => assert.strictEqual(result, 43));
        assert.strictEqual(Object.hasOwn(globalThis, 'timeoutBinding'), false);
        await new Promise(resolve => setTimeout((...args) => {
          assert.deepStrictEqual(args, [1, 2]);
          resolve();
        }, 0, 1, 2));
        clearInterval(+setTimeout('throw new Error("cleared timeout ran")', 5));
        clearTimeout(+setInterval('throw new Error("cleared interval ran")', 5));
        let ticks = 0;
        await new Promise(resolve => {
          globalThis.intervalTick = () => {
            if (++ticks === 2) {
              clearInterval(+timer);
              resolve();
            }
          };
          const timer = setInterval('intervalTick()', 5);
        });
        assert.strictEqual(ticks, 2);
        console.log('timers ok');
      })();
    "#,
    );
    let out = stdout(&output);
    assert!(out.starts_with("debug 2\n{ key: 1 }\ndirxml\n"), "{out}");
    assert_eq!(out.lines().filter(|line| *line == "custom dir").count(), 1);
    assert!(out.contains("│ (index) │ value │"), "{out}");
    assert!(
        out.contains("default: 1\ndefault: 2\ndefault: 1\n"),
        "{out}"
    );
    assert!(
        out.contains("outer\n  inner\n    nested\n  less nested\nunindented\n"),
        "{out}"
    );
    assert!(out.ends_with("timers ok\n"), "{out}");
    assert!(
        out.lines()
            .any(|line| line.starts_with("work: ") && line.ends_with("ms progress")),
        "{out}"
    );
    assert!(
        out.lines()
            .any(|line| line.starts_with("work: ") && line.ends_with("ms")),
        "{out}"
    );
    assert!(
        stderr(&output).starts_with("Timer 'work' does not exist\nTrace: marker 1\n"),
        "{}",
        stderr(&output)
    );
}

#[test]
fn event_iterator_and_promise_timers_clean_up_listeners_and_handles() {
    let output = Fixture::new().check(r#"
      const assert = require('node:assert/strict');
      const { on, once, EventEmitter, getEventListeners } = require('node:events');
      const timers = require('node:timers/promises');
      (async () => {
        const emitter = new EventEmitter();
        const iterator = on(emitter, 'data', { close: ['end'] });
        emitter.emit('data', 1, 2);
        emitter.emit('end');
        assert.deepStrictEqual(await iterator.next(), { value: [1, 2], done: false });
        assert.strictEqual((await iterator.next()).done, true);
        assert.strictEqual(emitter.listenerCount('data'), 0);
        const ac = new AbortController();
        const reason = new Error('cancelled');
        const waiting = once(emitter, 'other', { signal: ac.signal });
        ac.abort(reason);
        await assert.rejects(waiting, error => error.code === 'ABORT_ERR' && error.cause === reason);
        assert.strictEqual(getEventListeners(ac.signal, 'abort').length, 0);
        assert.strictEqual(await timers.setImmediate(42), 42);
        assert.strictEqual(await timers.setTimeout(), undefined);
        await assert.rejects(timers.setTimeout('1'), { code: 'ERR_INVALID_ARG_TYPE' });
        const aborter = new AbortController();
        const timeout = timers.setTimeout(10000, null, { signal: aborter.signal });
        aborter.abort(reason);
        await assert.rejects(timeout, { name: 'AbortError', cause: reason });
        assert.strictEqual(getEventListeners(aborter.signal, 'abort').length, 0);
        const interval = timers.setInterval(1, 'tick');
        assert.deepStrictEqual(await interval.next(), { value: 'tick', done: false });
        assert.strictEqual((await interval.return()).done, true);
        assert(!process.getActiveResourcesInfo().includes('Timeout'));
        console.log('events and promise timers ok');
      })();
    "#);
    assert_eq!(stdout(&output), "events and promise timers ok\n");
}

#[test]
fn timer_handles_control_liveness_and_immediate_batches() {
    let f = Fixture::new();
    f.check(
        r#"
      const assert = require('node:assert/strict');
      const seen = [];
      const canceled = setTimeout(() => assert.fail('cleared timer'), 1);
      clearTimeout(+canceled);
      const late = setTimeout(() => assert.fail('cleared later timer'), 60000);
      clearTimeout(String(+late));
      const disposed = setImmediate(() => assert.fail('disposed immediate'));
      disposed[Symbol.dispose]();
      assert.strictEqual(disposed.hasRef(), false);
      setTimeout(() => assert.fail('unreferenced timer'), 60000).unref();
      let repeats = 0;
      const renewed = setTimeout(function() {
        assert.strictEqual(this, renewed);
        if (++repeats === 1) this.refresh();
      }, 1);
      assert.strictEqual(renewed.unref().hasRef(), false);
      assert.strictEqual(renewed.ref(), renewed);
      setImmediate(function() {
        seen.push('first');
        setImmediate(() => seen.push('nested'));
        setTimeout(() => seen.push('timer'), 1);
        const until = Date.now() + 3;
        while (Date.now() < until) {}
      });
      setImmediate(() => seen.push('second'));
      process.on('beforeExit', () => {
        setImmediate(() => assert.fail('unreferenced immediate')).unref();
      });
      process.on('exit', () => {
        assert.strictEqual(repeats, 2);
        assert.deepStrictEqual(seen, ['first', 'second', 'timer', 'nested']);
      });
    "#,
    );
}

#[test]
#[cfg(unix)]
fn child_process_exit_reports_signal_name() {
    let output = Fixture::new().check(
        r#"
      const assert = require('node:assert/strict');
      const { spawn } = require('node:child_process');
      const child = spawn(process.execPath, ['-e', 'setTimeout(() => {}, 1000)']);
      child.on('exit', (code, signal) => {
        assert.strictEqual(code, null);
        assert.strictEqual(signal, 'SIGUSR2');
        assert.strictEqual(child.signalCode, 'SIGUSR2');
        console.log(signal);
      });
      assert(child.kill('SIGUSR2'));
    "#,
    );
    assert_eq!(stdout(&output), "SIGUSR2\n");
}

#[test]
fn child_process_commands_and_oden3_children() {
    let f = Fixture::new();
    f.write(
        "child.js",
        "process.stdout.write(process.env.CHILD_TEST + ':' + process.argv[2]);\n\
         process.stderr.write('child stderr');\n\
         process.exitCode = Number(process.argv[3] || 0);",
    );
    f.write("parent.js", "process.stdout.write(String(process.ppid));");
    f.check(
        r#"
      const assert = require('node:assert/strict');
      const cp = require('node:child_process');
      process.env.CHILD_TEST = 'parent env';
      const result = cp.spawnSync(process.execPath, ['child.js', 'sync', '7']);
      assert.strictEqual(result.status, 7);
      assert.strictEqual(result.signal, null);
      assert.strictEqual(result.stdout.toString(), 'parent env:sync');
      assert.strictEqual(result.stderr.toString(), 'child stderr');
      if (process.platform === 'linux') {
        const { stdout, status } = cp.spawnSync(process.execPath, ['parent.js'], { encoding: 'utf8' });
        assert.strictEqual(status, 0);
        assert.strictEqual(Number(stdout), process.pid);
      }
      const failed = cp.spawnSync('./missing-command');
      assert.strictEqual(failed.error.code, 'ENOENT');
      assert.strictEqual(failed.status, null);
      assert.strictEqual(cp.execSync('echo shell', { encoding: 'utf8' }).trim(), 'shell');
      if (process.platform !== 'win32') {
        const result = cp.spawnSync('printf', ['%s', , 'custom-shell'], { shell: '/bin/sh', encoding: 'utf8' });
        assert.strictEqual(result.stdout, 'custom-shell');
      } else {
        require('node:fs').writeFileSync('child input.txt', 'quoted argument');
        assert.strictEqual(cp.execSync('type "child input.txt"', { encoding: 'utf8' }), 'quoted argument');
      }
      assert.throws(() => cp.execSync('echo shell', { maxBuffer: 1 }), { code: 'ENOBUFS' });
      const seen = [];
      const child = cp.fork('child.js', ['fork'], { silent: true, env: { CHILD_TEST: 'custom' } });
      assert(child.pid > 0);
      let stdout = '', stderr = '';
      child.stdout.setEncoding('utf8').on('data', data => { stdout += data; });
      child.stderr.on('data', data => { stderr += data.toString(); });
      child.on('exit', (status, signal) => {
        assert.strictEqual(status, 0);
        assert.strictEqual(signal, null);
        seen.push('exit');
      });
      child.on('close', () => {
        assert.strictEqual(stdout, 'custom:fork');
        assert.strictEqual(stderr, 'child stderr');
        seen.push('close');
      });
      cp.exec('echo async', (error, stdout, stderr) => {
        assert.strictEqual(error, null);
        assert.strictEqual(stdout.trim(), 'async');
        assert.strictEqual(stderr, '');
        seen.push('exec');
      });
      cp.spawn('./missing-command').on('error', error => {
        assert.strictEqual(error.code, 'ENOENT');
        seen.push('error');
      });
      process.on('exit', () => {
        assert(seen.indexOf('exit') < seen.indexOf('close'));
        assert.deepStrictEqual(seen.sort(), ['close', 'error', 'exec', 'exit']);
      });
    "#,
    );
}

#[test]
fn node_test_runs_async_cases_and_propagates_failures() {
    let f = Fixture::new();
    let output = f.check(
        r#"
      const assert = require('node:assert/strict');
      const { test, describe, it } = require('node:test');
      assert.strictEqual(require('node:module').isBuiltin('test'), false);
      assert.strictEqual(require('node:module').isBuiltin('node:test'), true);
      const seen = [];
      describe('group', () => {
        it('promise case', async t => {
          await new Promise(resolve => setTimeout(resolve, 5));
          await t.test('nested', () => seen.push('nested'));
        });
        it('callback case', (_, done) => setImmediate(() => { seen.push('callback'); done(); }));
        it.skip('skipped', () => assert.fail());
      });
      test('sequence', () => assert.deepStrictEqual(seen, ['nested', 'callback']));
      process.on('exit', () => assert.deepStrictEqual(seen, ['nested', 'callback']));
    "#,
    );
    assert!(stderr(&output).is_empty());
    f.write(
        "fail.mjs",
        r#"
      import test, { it } from 'node:test';
      if (test !== it) throw Error('different exports');
      test('async failure', async () => { throw Error('case failed'); });
      it('unfinished', () => new Promise(() => {}));
    "#,
    );
    let output = f.run(&["fail.mjs"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(stderr(&output).contains("not ok - async failure\nError: case failed"));
    assert!(stderr(&output).contains("Test did not finish before the event loop became idle"));
}

#[test]
fn node_test_runs_hooks_and_restores_local_mocks() {
    Fixture::new().check(
        r#"
      const assert = require('node:assert/strict');
      const { test, suite, before, after, beforeEach, afterEach, assert: assertions } = require('node:test');
      const seen = [];
      const target = { greet(name) { return 'hello ' + name; }, value: 1 };
      const original = target.greet;
      before(t => seen.push(t.fullName));
      beforeEach(t => seen.push('before ' + t.name));
      afterEach(t => seen.push('after ' + t.name));
      after(async () => {
        await new Promise(resolve => setImmediate(resolve));
        seen.push('root cleanup');
      });
      assertions.register('isContext', function (context) {
        assert.strictEqual(this, context);
      });
      suite('group', { concurrency: 2 }, () => {
        before(() => seen.push('suite setup'));
        after(() => seen.push('suite cleanup'));
        test('slow', async t => {
          t.plan(3);
          t.assert.isContext(t);
          const mock = t.mock.method(target, 'greet', () => 'mocked');
          t.mock.property(target, 'value', 2);
          t.after(() => { assert.strictEqual(target.value, 2); });
          t.assert.strictEqual(target.greet('world'), 'mocked');
          await t.waitFor(() => {
            if (!seen.includes('fast body')) throw new Error('waiting');
          }, { interval: 1, timeout: 100 });
          t.assert.lastCalledWith(mock, 'world');
        });
        test('fast', t => {
          seen.push('fast body');
          t.skip('skipped after setup');
        });
        test.skip('static skip', () => assert.fail('must not run'));
      });
      test({ name: 'parent', fn: async t => {
        await t.test('child', t => {
          assert.strictEqual(t.fullName, 'parent > child');
          assert.strictEqual(t.signal.aborted, false);
        });
      } });
      test('deferred plan', t => {
        t.plan(1, { wait: 100 });
        setImmediate(() => t.assert.ok(true));
      });
      process.on('exit', () => {
        assert.strictEqual(target.greet, original);
        assert.strictEqual(target.value, 1);
        assert.strictEqual(seen[0], '<root>');
        assert.strictEqual(seen.at(-1), 'root cleanup');
        assert(!seen.includes('before static skip'));
        assert(seen.includes('after fast'));
        assert(seen.indexOf('suite cleanup') > seen.indexOf('after slow'));
        assert(seen.indexOf('before child') > seen.indexOf('before parent'));
      });
    "#,
    );
}

#[test]
fn node_test_run_streams_file_results_without_failing_the_caller() {
    let f = Fixture::new();
    f.write(
        "child.mjs",
        r#"
      import { test } from 'node:test';
      test.only('ordinary test', () => {});
      test.only('matching expected failure', { expectFailure: /expected error/ }, () => { throw Error('expected error'); });
      test.only('unexpected success', { expectFailure: true }, () => {});
      test('skipped', { skip: true, todo: true }, () => { throw Error('not reached'); });
      test('excluded by only', () => { throw Error('not reached'); });
    "#,
    );
    f.check(
        r#"
      const assert = require('node:assert/strict');
      const { run } = require('node:test');
      const stream = run({ files: ['child.mjs'], only: true });
      const listenerNames = [];
      stream.on('test:pass', data => listenerNames.push(data.name));
      (async () => {
        const events = [];
        for await (const event of stream) events.push(event);
        assert.deepStrictEqual(listenerNames, ['ordinary test', 'matching expected failure', 'skipped', 'excluded by only']);
        assert.strictEqual(events.find(e => e.type === 'test:pass' && e.data.name === 'excluded by only').data.skip, true);
        const skipped = events.find(e => e.type === 'test:pass' && e.data.name === 'skipped');
        assert.strictEqual(skipped.data.skip, true);
        assert.strictEqual(skipped.data.todo, undefined);
        const failure = events.find(e => e.type === 'test:fail');
        assert.strictEqual(failure.data.name, 'unexpected success');
        assert.strictEqual(failure.data.details.error.failureType, 'expectedFailure');
        assert.strictEqual(failure.data.details.error.code, 'ERR_TEST_FAILURE');
        assert.strictEqual(events.at(-1).data.success, false);
      })();
    "#,
    );
}

#[test]
fn node_test_run_does_not_forward_print_eval_to_children() {
    let f = Fixture::new();
    f.write(
        "child.cjs",
        "require('node:test').test('child test from file', () => {});",
    );
    let output = f.run(&[
        "-pe",
        r#"
        if (process.env.NODE_TEST_CONTEXT === 'child-v8') throw new Error('eval reached test child');
        void (async () => {
          const { run } = require('node:test');
          const files = [require('node:path').resolve('child.cjs')];
          for await (const event of run({ files })) {
            if (event.type === 'test:pass') console.log(event.data.name);
          }
        })();
        "#,
    ]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert!(
        stdout(&output)
            .lines()
            .any(|line| line == "child test from file"),
        "{}",
        stdout(&output)
    );
}

#[test]
fn worker_entry_does_not_dispatch_test_cli() {
    let f = Fixture::new();
    f.write(
        "test/cwd.js",
        "console.log('unexpected cwd test'); require('node:test').test('cwd test', () => {});",
    );
    f.write(
        "main.js",
        r#"
        const assert = require('node:assert/strict');
        const { Worker } = require('node:worker_threads');
        const worker = new Worker('--test');
        let failure;
        worker.on('error', error => { failure = error; });
        worker.on('exit', code => {
          assert.strictEqual(code, 1);
          assert.match(failure?.message ?? '', /ENOENT|no such file/i);
          console.log('worker load failed');
        });
        "#,
    );
    let output = f.run(&["main.js"]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(stdout(&output), "worker load failed\n");
}

#[test]
fn eval_workers_honor_input_type() {
    let fixture = Fixture::new();
    let output = fixture.run(&[
        "--input-type=module",
        "-e",
        r#"
        import { Worker } from 'node:worker_threads';
        const sources = [
          ["import { isMainThread } from 'node:worker_threads'; console.log(isMainThread);", {}],
          ["console.log(typeof require);",
            { execArgv: ['--input-type', 'commonjs'] }],
        ];
        for (const [source, options] of sources) {
          const worker = new Worker(source, { eval: true, stdout: true, ...options });
          const exit = new Promise((resolve, reject) => worker.on('exit', resolve).on('error', reject));
          for await (const chunk of worker.stdout) {
            process.stdout.write(chunk);
          }
          const code = await exit;
          if (code !== 0) throw new Error('Worker exited with ' + code);
        }
        "#,
    ]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(stdout(&output), "false\nfunction\n");
}

#[test]
fn esm_eval_workers_emit_runtime_errors_before_exit() {
    let fixture = Fixture::new();
    let output = fixture.run(&[
        "--input-type=module",
        "-e",
        r#"
        import assert from 'node:assert/strict';
        import { Worker } from 'node:worker_threads';
        Object.freeze(Error.prototype);
        Object.freeze(TypeError.prototype);
        const worker = new Worker(
          "await Promise.resolve(); throw Object.assign(new TypeError('worker boom'), { name: 'WorkerTypeError', code: 'ERR_WORKER_TEST' });",
          { eval: true },
        );
        const errors = [];
        worker.on('error', error => errors.push(error));
        worker.on('exit', code => {
          assert.strictEqual(code, 1);
          assert.strictEqual(errors.length, 1);
          assert.strictEqual(errors[0].constructor, TypeError);
          assert.strictEqual(errors[0].name, 'WorkerTypeError');
          assert.strictEqual(errors[0].message, 'worker boom');
          assert.strictEqual(errors[0].code, 'ERR_WORKER_TEST');
          assert.match(errors[0].stack, /^WorkerTypeError: worker boom\n/);
          console.log('error before exit');
        });
        "#,
    ]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(stdout(&output), "error before exit\n");
}

#[test]
fn worker_exec_argv_can_disable_inherited_preloads() {
    let f = Fixture::new();
    f.write(
        "preload.cjs",
        r#"
        const { Worker, isMainThread } = require('node:worker_threads');
        const assert = require('node:assert/strict');
        globalThis.preloaded = true;
        if (isMainThread) {
          const skipped = new Worker(`
            const assert = require('node:assert/strict');
            assert.deepStrictEqual(process.execArgv, []);
            assert.strictEqual(globalThis.preloaded, undefined);
            console.log('skipped');
          `, { eval: true, execArgv: [] });
          const inherited = new Worker(`
            const assert = require('node:assert/strict');
            assert.deepStrictEqual(process.execArgv, ['--require', './preload.cjs']);
            assert.strictEqual(globalThis.preloaded, true);
            console.log('inherited');
          `, { eval: true });
          for (const worker of [skipped, inherited]) {
            worker.on('error', error => { throw error; });
            worker.on('exit', code => assert.strictEqual(code, 0));
          }
        }
        "#,
    );
    f.write("main.cjs", "");
    let output = f.run(&["--require", "./preload.cjs", "main.cjs"]);
    assert!(output.status.success(), "{}", stderr(&output));
    let mut lines: Vec<_> = stdout(&output).lines().collect();
    lines.sort_unstable();
    assert_eq!(lines, ["inherited", "skipped"]);
}

#[test]
fn node_test_cli_forwards_runtime_flags_to_child_processes() {
    let f = Fixture::new();
    f.write(
        "flags.js",
        r#"
        const { strictEqual, deepStrictEqual } = require('node:assert');
        require('node:test').test('runtime flags', () => {
          strictEqual(typeof gc, 'function');
          deepStrictEqual(process.execArgv, ['--expose-gc', '--no-warnings']);
        });
        "#,
    );
    let output = f.run(&[
        "--expose-gc",
        "--no-warnings",
        "--test",
        "--test-reporter=tap",
        "flags.js",
    ]);
    assert!(output.status.success(), "{}", stdout(&output));
    assert!(stdout(&output).contains("ok 1 - runtime flags"));
}

#[test]
fn node_test_root_after_can_close_a_live_interval() {
    let f = Fixture::new();
    f.write(
        "root-after.js",
        r#"
        const { before, after, test } = require('node:test');
        let interval;
        setTimeout(() => process.exit(1), 2000).unref();
        before(() => { interval = setInterval(() => {}, 10); });
        after(() => { clearInterval(interval); console.log('cleaned up'); });
        test('case', () => {});
        "#,
    );
    let output = f.run(&["--test-timeout=1000", "root-after.js"]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert!(stdout(&output).contains("cleaned up"));
}

#[test]
fn node_test_suite_timeout_does_not_start_queued_children() {
    let f = Fixture::new();
    f.write(
        "suite-timeout.js",
        r#"
        const { after, suite, test } = require('node:test');
        suite('timed suite', { timeout: 20, concurrency: 1 }, () => {
          after(() => console.log('suite cleanup'));
          test('slow case', () => new Promise(resolve => setTimeout(resolve, 80)));
          test('queued case', () => console.log('ran queued body'));
        });
        "#,
    );
    let output = f.run(&["--test", "--test-reporter=tap", "suite-timeout.js"]);
    assert_eq!(output.status.code(), Some(1));
    let report = stdout(&output);
    assert!(report.contains("suite cleanup") && report.contains("test timed out after 20ms"));
    assert!(!report.contains("ran queued body"), "{report}");
    assert!(report.contains("not ok 1 - queued case"), "{report}");
    assert!(
        report.contains("failureType: 'cancelledByParent'"),
        "{report}"
    );
}

#[test]
fn node_test_queued_cancellations_honor_selection_and_directives() {
    let f = Fixture::new();
    f.write(
        "queued.js",
        r#"
        const { suite, test } = require('node:test');
        const expected = failureType => ({ match: { failureType } });
        const body = () => console.log('ran queued body');
        suite('timed suite', { timeout: 20, expectFailure: expected('testTimeoutFailure') }, () => {
          test.only('slow', { expectFailure: /slow finished/ }, async () => {
            await new Promise(resolve => setTimeout(resolve, 80));
            throw new Error('slow finished');
          });
          test.only('matching cancellation', { expectFailure: expected('cancelledByParent') }, body);
          test.only('mismatched cancellation', { expectFailure: /different/ }, body);
          test.only('skipped child', { skip: 'skip reason' }, body);
          test.only('todo child', { todo: 'todo reason', expectFailure: /different/ }, body);
          test('unselected child', { expectFailure: /different/ }, body);
        });
        "#,
    );
    let output = f.run(&["--test", "--test-only", "--test-reporter=tap", "queued.js"]);
    let report = stdout(&output);
    assert_eq!(output.status.code(), Some(1), "{report}");
    assert!(
        report.contains("not ok 2 - mismatched cancellation # EXPECTED FAILURE"),
        "{report}"
    );
    assert!(!report.contains("unselected child"), "{report}");

    let output = f.run(&[
        "--test",
        "--test-only",
        "--test-name-pattern=^(slow|matching cancellation|skipped child|todo child)$",
        "--test-reporter=tap",
        "queued.js",
    ]);
    let report = stdout(&output);
    assert!(output.status.success(), "{report}");
    assert!(!report.contains("mismatched cancellation"), "{report}");
    assert!(!report.contains("ran queued body"), "{report}");
    assert!(
        report.contains("ok 1 - matching cancellation # EXPECTED FAILURE"),
        "{report}"
    );
    assert!(
        report.contains("ok 2 - skipped child # SKIP skip reason"),
        "{report}"
    );
    assert!(
        report.contains("not ok 3 - todo child # TODO todo reason"),
        "{report}"
    );
    assert!(report.contains("# fail 0\n"), "{report}");
}

#[test]
fn node_test_children_inherit_suite_expected_failures() {
    let f = Fixture::new();
    f.write(
        "expected.js",
        r#"
        const { after, suite, test } = require('node:test');
        suite('expected suite', { expectFailure: 'known bug' }, () => {
          after(() => { throw new Error('suite bug'); });
          test('expected child', () => { throw new Error('child bug'); });
        });
        "#,
    );
    let output = f.run(&["--test", "--test-reporter=tap", "expected.js"]);
    assert!(output.status.success(), "{}", stdout(&output));
    assert!(stdout(&output).contains("ok 1 - expected child # EXPECTED FAILURE known bug"));
}

#[test]
fn node_test_accepts_an_empty_expected_failure_label() {
    let f = Fixture::new();
    f.write(
        "empty-label.js",
        r#"
        const { test } = require('node:test');
        test('empty label', { expectFailure: '' }, () => { throw new Error('known bug'); });
        "#,
    );
    let output = f.run(&["--test", "--test-reporter=tap", "empty-label.js"]);
    assert!(output.status.success(), "{}", stdout(&output));
    assert!(stdout(&output).contains("ok 1 - empty label # EXPECTED FAILURE\n"));
}

#[test]
fn node_test_cli_filters_space_separated_ancestor_names() {
    let f = Fixture::new();
    f.write(
        "full-name.js",
        r#"
        const { suite, test } = require('node:test');
        suite('parent > literal', () => {
          test('child', t => console.log('matched ' + t.fullName));
          test('sibling', () => { throw new Error('unmatched'); });
        });
        "#,
    );
    let output = f.run(&[
        "--test",
        "--test-name-pattern=^parent > literal child$",
        "full-name.js",
    ]);
    assert!(output.status.success(), "{}", stdout(&output));
    assert!(stdout(&output).contains("matched parent > literal > child"));
}

#[test]
fn node_test_runs_ancestor_after_each_before_local_after() {
    Fixture::new().check(
        r#"
        const assert = require('node:assert/strict');
        const { afterEach, test } = require('node:test');
        const order = [];
        afterEach(() => order.push('afterEach'));
        test('case', t => t.after(() => order.push('t.after')));
        process.on('exit', () => assert.deepStrictEqual(order, ['afterEach', 't.after']));
        "#,
    );
}

#[test]
fn node_test_cli_discovers_and_filters_files_with_multiple_reporters() {
    let f = Fixture::new();
    f.write(
        "tests/alpha.test.mjs",
        r#"
        import { suite, test } from 'node:test';
        suite('group', () => {
          test('selected <case>', t => t.diagnostic('# done'));
          test('selected but skipped', () => { throw Error('skip pattern not applied'); });
          test('not matched', () => { throw Error('name pattern not applied'); });
        });
        "#,
    );
    f.write(
        "node_modules/example/test.mjs",
        "throw Error('dependency ran');",
    );
    f.write("tests/ignored.mjs", "throw Error('unmatched script ran');");
    let output = f.run(&[
        "--test",
        "--test-name-pattern=selected",
        "--test-skip-pattern",
        "skipped",
        "--test-reporter=tap",
        "--test-reporter-destination=stdout",
        "--test-reporter",
        "junit",
        "--test-reporter-destination",
        "results.xml",
    ]);
    assert!(output.status.success(), "{}", stderr(&output));
    let tap = stdout(&output);
    assert!(tap.starts_with("TAP version 13\n"));
    assert!(tap.contains("ok 1 - selected <case>") && tap.contains("# tests 1"));
    assert!(!tap.contains("not matched") && !tap.contains("selected but skipped"));
    let xml = fs::read_to_string(f.0.join("results.xml")).unwrap();
    assert!(xml.contains("name=\"selected &lt;case>\" time=\""));
    assert!(xml.contains("classname=\"group\" file=\""));
    assert!(xml.contains("\t\t<!-- # done -->"));
    assert!(tap.contains("    # \\# done\n    1..1\n"));

    let output = f.run(&["--test", "missing.test.js"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(stderr(&output).starts_with("Could not find"));
}

#[test]
fn node_test_cli_discovers_typescript() {
    let f = Fixture::new();
    for (file, label) in [
        ("tests/entry.test.ts", "ts"),
        ("tests/test-entry.mts", "mts"),
        ("test/nested/entry.cts", "cts"),
        ("tests/test-.ts", "empty-suffix"),
        ("tests/entry_test.mts", "underscore"),
        ("tests/test.cts", "exact"),
    ] {
        f.write(
            file,
            &format!(r#"const label: string = "{label}"; console.log("discovered " + label);"#),
        );
    }
    f.write("tests/ignored.ts", "throw Error('unmatched script ran');");
    for file in [
        "tests/test.setup.ts",
        "tests/test_config.ts",
        "tests/.hidden.test.ts",
        ".hidden/test-entry.ts",
        "test/.hidden/entry.ts",
    ] {
        f.write(file, "throw Error('unmatched script ran');");
    }
    let output = f.run(&["--test"]);
    assert!(output.status.success(), "{}\n{}", stdout(&output), stderr(&output));
    for label in ["ts", "mts", "cts", "empty-suffix", "underscore", "exact"] {
        assert!(stdout(&output).contains(&format!("discovered {label}")), "{}", stdout(&output));
    }
}

#[test]
fn node_test_cli_discovers_tests_in_a_parent_directory() {
    let f = Fixture::new();
    f.write("child/.keep", "");
    f.write("tests/entry.test.ts", "const value: number = 42; console.log('found', value);");
    f.write("tests/.hidden.test.ts", "throw Error('hidden file ran');");
    let output = Command::new(env!("CARGO_BIN_EXE_oden3"))
        .current_dir(f.0.join("child"))
        .args(["--test", "../tests"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{}\n{}", stdout(&output), stderr(&output));
    assert!(stdout(&output).contains("found 42"), "{}", stdout(&output));
}

#[test]
fn node_test_cli_timeout_applies_per_test_not_per_file() {
    let f = Fixture::new();
    f.write(
        "each-timeout.js",
        r#"
        const { after, test } = require('node:test');
        const delay = ms => new Promise(resolve => setTimeout(resolve, ms));
        after(() => console.log('cleaned up'));
        for (let i = 0; i < 3; i++) test('within budget ' + i, () => delay(50));
        test('timeout override', { timeout: 1000 }, () => delay(150));
        "#,
    );
    let output = f.run(&["--test", "--test-timeout=100", "each-timeout.js"]);
    assert!(output.status.success(), "{}", stdout(&output));
    let report = stdout(&output);
    assert!(report.contains("within budget 2") && report.contains("timeout override"));
    assert!(report.contains("cleaned up"));
}

#[test]
fn node_test_cli_runs_concurrent_files_and_reports_failures() {
    let f = Fixture::new();
    for (file, mine, other) in [("alpha.mjs", "1", "2"), ("beta.mjs", "2", "1")] {
        f.write(
            file,
            &format!(
                r#"
                import {{ existsSync, writeFileSync }} from 'node:fs';
                import {{ test }} from 'node:test';
                test('wait for peer {mine}', async t => {{
                  t.assert.strictEqual(t.workerId, Number(process.env.NODE_TEST_WORKER_ID));
                  writeFileSync('ready-{mine}', '');
                  await t.waitFor(() => {{ t.assert.ok(existsSync('ready-{other}')); }}, {{ timeout: 2000 }});
                  if (Number({mine}) === 2) throw Error('child failure');
                }});
                "#
            ),
        );
    }
    let output = f.run(&[
        "--test",
        "--test-concurrency=2",
        "--test-reporter=dot",
        "alpha.mjs",
        "beta.mjs",
    ]);
    assert_eq!(output.status.code(), Some(1));
    assert!(stderr(&output).is_empty(), "{}", stderr(&output));
    let report = stdout(&output);
    assert!(report.starts_with(".X\n") || report.starts_with("X.\n"));
    assert!(report.contains("child failure") && !report.contains("waitFor() timed out"));
}

#[test]
fn event_emitter_listener_lifecycle() {
    let f = Fixture::new();
    f.check(
        r#"
      const assert = require('node:assert/strict');
      const EventEmitter = require('node:events');
      const emitter = new EventEmitter().setMaxListeners(1);
      const name = Symbol('work');
      const first = () => {};
      const second = () => {};
      const changes = [];
      process.once('warning', warning => {
        assert.strictEqual(warning.name, 'MaxListenersExceededWarning');
        assert.strictEqual(warning.emitter, emitter);
        assert.strictEqual(warning.type, name);
        assert.strictEqual(warning.count, 2);
        changes.push('warned');
      });
      emitter.on('newListener', (event, listener) => {
        if (event === name) changes.push(listener);
      });
      emitter.on('removeListener', (event, listener) => {
        if (event === name) changes.push(listener);
      });
      emitter.once(name, first).on(name, second);
      assert.deepStrictEqual(emitter.listeners(name), [first, second]);
      assert.strictEqual(EventEmitter.listenerCount(emitter, name), 2);
      emitter.removeAllListeners(name);
      assert.deepStrictEqual(changes, [first, second, second, first]);
      assert.deepStrictEqual(emitter.listeners(name), []);
      const error = new Error('failed');
      const errorOrder = [];
      emitter.once(EventEmitter.errorMonitor, value => errorOrder.push(value));
      emitter.once('error', () => errorOrder.push('handled'));
      emitter.emit('error', error);
      assert.deepStrictEqual(errorOrder, [error, 'handled']);
      process.on('exit', () => assert.deepStrictEqual(changes, [first, second, second, first, 'warned']));
    "#,
    );
}

#[test]
fn process_exit_events_and_warnings() {
    let f = Fixture::new();
    let output = f.check(
        r#"
      const assert = require('node:assert/strict');
      const seen = [];
      process.on('warning', (warning) => {
        assert.strictEqual(warning.name, 'CustomWarning');
        assert.strictEqual(warning.code, 'TEST');
        seen.push(warning.message);
      });
      process.on('beforeExit', (code) => {
        assert.strictEqual(code, 0);
        seen.push('beforeExit');
        if (seen.length === 2) setImmediate(() => seen.push('immediate'));
        else process.nextTick(() => seen.push('tick'));
      });
      process.on('exit', (code) => {
        assert.strictEqual(code, 0);
        assert.deepStrictEqual(seen, ['warning', 'beforeExit', 'immediate', 'beforeExit', 'tick']);
        console.log('exit once');
        process.exit(0);
      });
      process.emitWarning('warning', { type: 'CustomWarning', code: 'TEST' });
      assert.deepStrictEqual(seen, []);
    "#,
    );
    assert_eq!(stdout(&output), "exit once\n");
}

#[test]
fn fork_does_not_inherit_eval_source() {
    let f = Fixture::new();
    f.write("child.js", "console.log(process.execArgv.join(','));");
    let script = r#"
      const assert = require('node:assert/strict');
      if (process.argv.length !== 1) process.exit(99);
      const child = require('node:child_process').fork('child.js');
      child.on('exit', code => assert.strictEqual(code, 0));
    "#;
    for args in [
        vec!["--no-warnings", "-e", script],
        vec!["--no-warnings", "--eval", script],
        vec!["--no-warnings", &format!("--eval={script}")],
    ] {
        let output = f.run(&args);
        assert!(output.status.success(), "{}", stderr(&output));
        assert_eq!(stdout(&output), "--no-warnings\n");
    }
}

#[test]
fn worker_abort_on_uncaught_flag_does_not_abort_parent() {
    let f = Fixture::new();
    f.write(
        "worker.js",
        "require('node:v8').setFlagsFromString('--abort-on-uncaught-exception'); throw Error('worker failed');",
    );
    f.check(
        r#"
      const assert = require('node:assert/strict');
      const { Worker } = require('node:worker_threads');
      const worker = new Worker('./worker.js');
      let failed = false;
      worker.on('error', error => {
        assert.match(error.message, /worker failed/);
        failed = true;
      });
      worker.on('exit', code => {
        assert.strictEqual(code, 1);
        assert.ok(failed);
      });
      process.on('exit', () => assert.ok(failed));
    "#,
    );
}

#[test]
fn process_accepts_space_separated_title_and_warning_file() {
    let f = Fixture::new();
    f.write("main.js", "console.log(process.title); process.emitWarning('redirected');");
    let out = f.run(&[
        "--title", "my title", "--redirect-warnings", "warnings.log", "main.js",
    ]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(stdout(&out), "my title\n");
    assert!(stderr(&out).is_empty(), "{}", stderr(&out));
    assert!(fs::read_to_string(f.0.join("warnings.log")).unwrap().contains("Warning: redirected"));
}

#[test]
#[cfg(unix)]
fn abort_on_uncaught_bypasses_exception_listener() {
    use std::os::unix::process::ExitStatusExt;
    let f = Fixture::new();
    let out = f.run(&[
        "--abort-on-uncaught-exception",
        "-e",
        "process.on('uncaughtException', () => { throw Error('listener'); }); throw Error('original');",
    ]);
    assert_eq!(out.status.signal(), Some(libc::SIGABRT), "{}", stderr(&out));
    assert!(stderr(&out).contains("Error: original"), "{}", stderr(&out));
}

#[test]
fn process_options_do_not_consume_following_flags_as_values() {
    let f = Fixture::new();
    for flag in ["--title", "--redirect-warnings"] {
        let out = f.run(&[flag, "--no-warnings", "-e", "console.log('ran')"]);
        assert!(!out.status.success());
        assert!(stdout(&out).is_empty());
        assert!(stderr(&out).contains(&format!("{flag} requires an argument")));
    }
}

#[test]
fn fork_inherits_exec_argv_when_null() {
    let f = Fixture::new();
    f.write("child.js", "console.log(process.execArgv.join(','));");
    let out = f.run(&[
        "--no-warnings",
        "-e",
        "require('node:child_process').fork('child.js', { execArgv: null });",
    ]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(stdout(&out), "--no-warnings\n");
}

#[test]
fn global_error_listener_can_prevent_abort_on_uncaught() {
    let f = Fixture::new();
    let out = f.run(&[
        "--abort-on-uncaught-exception",
        "-e",
        r#"
      addEventListener('error', event => {
        console.log(event.error.message);
        event.preventDefault();
      });
      process.on('uncaughtException', () => console.log('unexpected listener'));
      setTimeout(() => { throw Error('handled timer'); }, 1);
    "#,
    ]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(stdout(&out), "handled timer\n");
}

#[test]
fn process_redirects_warnings_with_an_event_listener() {
    let f = Fixture::new();
    let out = f.run(&[
        "--redirect-warnings=warnings.log",
        "-e",
        "process.on('warning', warning => console.log(warning.message)); process.emitWarning('redirected');",
    ]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(stdout(&out), "redirected\n");
    assert!(stderr(&out).is_empty(), "{}", stderr(&out));
    assert!(
        fs::read_to_string(f.0.join("warnings.log"))
            .unwrap()
            .contains("Warning: redirected")
    );
}

#[test]
fn process_env_define_property_requires_value() {
    let f = Fixture::new();
    f.check(
        r#"
      const assert = require('node:assert/strict');
      const attributes = { configurable: true, enumerable: true, writable: true };
      process.env.ODEN_TEST_VALUE = 'original';
      assert.throws(() => Object.defineProperty(process.env, 'ODEN_TEST_VALUE', attributes),
        { code: 'ERR_INVALID_OBJECT_DEFINE_PROPERTY' });
      assert.strictEqual(process.env.ODEN_TEST_VALUE, 'original');
      Object.defineProperty(process.env, 'ODEN_TEST_VALUE', { ...attributes, value: undefined });
      assert.strictEqual(process.env.ODEN_TEST_VALUE, 'undefined');
    "#,
    );
}

#[test]
fn process_exit_code_validation_and_before_exit_errors() {
    let f = Fixture::new();
    let output = f.check(
        r#"
      const assert = require('node:assert/strict');
      assert.throws(() => { process.exitCode = ''; }, { code: 'ERR_INVALID_ARG_TYPE' });
      assert.throws(() => { process.exitCode = 0.5; }, { code: 'ERR_OUT_OF_RANGE' });
      process.exitCode = '12';
      assert.strictEqual(process.exitCode, 12);
      process.on('beforeExit', (code) => {
        assert.strictEqual(code, 12);
        throw new Error('beforeExit failed');
      });
      process.on('exit', (code) => {
        assert.strictEqual(code, 1);
        process.exitCode = 0;
        console.log('exit listener ran');
      });
    "#,
    );
    assert_eq!(stdout(&output), "exit listener ran\n");
    assert!(stderr(&output).contains("Error: beforeExit failed"));
}

#[test]
#[cfg(unix)]
fn process_execve_replaces_current_process_without_exit_events() {
    let f = Fixture::new();
    let output = f.check(
        r#"
      const assert = require('node:assert/strict');
      if (process.argv[2] === 'replaced') {
        assert.strictEqual(process.env.ODEN_EXECVE_TEST, String(process.pid));
        assert.strictEqual(process.env.ODEN3_TEST, undefined);
        console.log('replaced');
      } else {
        process.on('exit', () => { throw new Error('unexpected exit event'); });
        process.execve(process.execPath, ['custom-argv0', __filename, 'replaced'], {
          ODEN_EXECVE_TEST: String(process.pid),
        });
        assert.fail('execve returned');
      }
    "#,
    );
    assert_eq!(stdout(&output), "replaced\n");
}

#[test]
#[cfg(target_os = "linux")]
fn process_linux_signal_aliases_and_constants() {
    let f = Fixture::new();
    f.check(
        r#"
      const assert = require('node:assert/strict');
      const { signals } = require('node:os').constants;
      assert.strictEqual(signals.SIGIOT, signals.SIGABRT);
      assert.strictEqual(signals.SIGPOLL, signals.SIGIO);
      for (const signal of ['SIGIOT', 'SIGPOLL', 'SIGPWR', ...('SIGSTKFLT' in signals ? ['SIGSTKFLT'] : [])]) {
        assert.ok(Number.isInteger(signals[signal]));
        assert.throws(() => process.kill(2147483647, signal), { code: 'ESRCH' });
      }
    "#,
    );
}

#[test]
#[cfg(target_os = "linux")]
fn node_main_preload_bootstraps_common_without_mocking_test_imports() {
    let f = Fixture::new();
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/node_compat");
    let tree = root.join("node-main/test");
    f.write(
        "main.cjs",
        r#"
      const assert = require('node:assert/strict');
      const path = require('node:path');
      const commonDir = path.join(process.env.NODE_TEST_DIR, 'common');
      const common = require(commonDir);
      const tmpdir = require(path.join(commonDir, 'tmpdir.js'));
      assert.strictEqual(tmpdir.path, path.join(process.env.NODE_TEST_DIR, '.tmp.0'));
      assert.strictEqual(typeof common.enoughTestMem, 'boolean');
      assert.strictEqual(typeof common.hasIPv6, 'boolean');
      common.mustCall(() => {})();
      common.mustNotCall();
      assert.strictEqual(typeof require('node:net').createConnection, 'function');
      assert.strictEqual(require('node:worker_threads').isMainThread, true);
      const previous = process.umask(0o077);
      assert.strictEqual(previous, 0o022);
      assert.strictEqual(process.umask(), 0o077);
      process.umask(previous);
      process.chdir(process.env.NODE_TEST_DIR);
      assert.strictEqual(process.cwd(), process.env.NODE_TEST_DIR);
      assert.throws(() => process.chdir('__not_a_directory__'), { code: 'ENOENT' });
    "#,
    );
    let output = Command::new(env!("CARGO_BIN_EXE_oden3"))
        .current_dir(&f.0)
        .env_clear()
        .env("NODE_TEST_DIR", tree)
        .env("NODE_SKIP_FLAG_CHECK", "1")
        .env("ODEN3_PRELOAD", root.join("node-main-preload.cjs"))
        .arg("main.cjs")
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", stderr(&output));
}

#[test]
fn process_timing_resources_and_uncaught_callbacks() {
    let f = Fixture::new();
    f.check(
        r#"
      const assert = require('node:assert/strict');
      const start = process.hrtime();
      const ns = process.hrtime.bigint();
      const uptime = process.uptime();
      const seen = [];
      const types = () => process.getActiveResourcesInfo();
      process.on('uncaughtExceptionMonitor', (e, origin) => {
        assert.strictEqual(origin, 'uncaughtException');
        seen.push('monitor:' + e.message);
      });
      process.on('uncaughtException', (e) => seen.push('event:' + e.message));
      process.setUncaughtExceptionCaptureCallback((e) => {
        seen.push('capture:' + e.message);
        process.setUncaughtExceptionCaptureCallback(null);
      });
      assert.strictEqual(process.hasUncaughtExceptionCaptureCallback(), true);
      process.nextTick(() => { throw Error('tick'); });
      queueMicrotask(() => { throw Error('microtask'); });
      queueMicrotask(() => seen.push('microtask continued'));
      let count = 0;
      const timer = setInterval(() => {
        assert(types().includes('Timeout'));
        if (++count === 1) throw Error('interval');
        clearInterval(+timer);
        assert(!types().includes('Timeout'));
        assert(process.hrtime.bigint() >= ns);
        assert(process.hrtime(start)[1] >= 0);
        assert(process.uptime() >= uptime);
        assert.deepStrictEqual(seen, [
          'monitor:entry', 'capture:entry', 'monitor:tick', 'event:tick',
          'monitor:microtask', 'event:microtask', 'microtask continued',
          'monitor:interval', 'event:interval',
        ]);
      }, 1);
      process.unref(timer);
      assert(!types().includes('Timeout'));
      process.ref(timer);
      assert(types().includes('Timeout'));
      throw Error('entry');
    "#,
    );
}

#[test]
fn process_memory_usage_and_diagnostic_reports() {
    let f = Fixture::new();
    f.check(
        r#"
      const assert = require('node:assert/strict');
      const fs = require('node:fs');
      const initial = process.memoryUsage();
      assert(process.memoryUsage.rss() > 0);
      assert(initial.rss > 0 && initial.heapTotal >= initial.heapUsed && initial.heapUsed > 0);
      const array = new ArrayBuffer(4 * 1024 * 1024);
      const bytes = Buffer.alloc(array.byteLength);
      const later = process.memoryUsage();
      assert(later.arrayBuffers >= initial.arrayBuffers + array.byteLength + bytes.length);
      assert(later.external >= later.arrayBuffers);

      const error = Object.assign(new Error('diagnostic'), { code: 'EXAMPLE' });
      const report = process.report.getReport(error);
      assert.strictEqual(report.header.processId, process.pid);
      assert.strictEqual(report.header.trigger, 'GetReport');
      assert.strictEqual(report.header.filename, null);
      assert.strictEqual(report.javascriptStack.message, 'Error: diagnostic');
      assert.strictEqual(report.javascriptStack.errorProperties.code, 'EXAMPLE');
      assert(report.javascriptStack.stack.length > 0);
      assert(report.javascriptHeap.memoryLimit > 0 && report.resourceUsage.rss > 0);
      assert('environmentVariables' in report && 'networkInterfaces' in report.header);
      assert.throws(() => process.report.getReport('invalid'), { code: 'ERR_INVALID_ARG_TYPE' });
      process.report.directory = 'reports';
      fs.mkdirSync('reports');
      process.report.filename = 'runtime.json';
      process.report.excludeEnv = true;
      process.report.excludeNetwork = true;
      process.report.compact = true;
      assert.strictEqual(process.report.writeReport(error), 'runtime.json');
      const contents = fs.readFileSync('reports/runtime.json', 'utf8');
      const written = JSON.parse(contents);
      assert.strictEqual(contents.trim().split('\n').length, 1);
      assert.strictEqual(written.header.filename, 'runtime.json');
      assert.strictEqual(written.header.trigger, 'WriteReport');
      assert(!('environmentVariables' in written) && !('networkInterfaces' in written.header));
        "#,
    );
    f.write(
        "fatal.cjs",
        "process.report.reportOnUncaughtException = true; process.report.filename = 'uncaught.json'; throw Error('fatal');",
    );
    let output = f.run(&["fatal.cjs"]);
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    let report = std::fs::read_to_string(f.0.join("uncaught.json")).unwrap();
    assert!(report.contains("\"trigger\": \"Exception\"") && report.contains("Error: fatal"));
}

#[test]
fn esm_entry_exceptions_reach_process_handlers_once() {
    let f = Fixture::new();
    f.write(
        "entry.mjs",
        "import assert from 'node:assert/strict';
         const origins = [];
         process.on('uncaughtExceptionMonitor', (error, origin) => origins.push(origin));
         process.on('unhandledRejection', () => assert.fail('entry rejection leaked'));
         process.setUncaughtExceptionCaptureCallback(error => assert.strictEqual(error.message, 'entry'));
         setTimeout(() => assert.deepStrictEqual(origins, ['unhandledRejection']), 5);
         await Promise.resolve();
         throw Error('entry');",
    );
    let output = f.run(&["entry.mjs"]);
    assert!(output.status.success(), "{}", stderr(&output));
}

#[test]
fn commonjs_wrapper_can_start_with_a_newline() {
    let f = Fixture::new();
    f.write("dep.cjs", "module.exports = value;");
    f.check(
        r#"
        const assert = require('node:assert/strict');
        const Module = require('node:module');
        Module.wrapper[0] = '\n' + Module.wrapper[0] + 'const value = 42;';
        assert.strictEqual(require('./dep.cjs'), 42);
        "#,
    );
}

#[test]
fn typescript_modules_and_type_stripping() {
    let f = Fixture::new();
    f.write("types.ts", "export type Value = number;");
    f.write(
        "esm.mts",
        "import type { Value } from './types.ts'; export const result: Value = 42;",
    );
    f.write("cjs.cts", "const n: number = 42; exports.result = n;");
    f.write("ambiguous.ts", "const n: number = 42; module.exports = n;");
    f.write("cjs-entry.ts", "const n: number = 41; console.log(n + 1);");
    f.write(
        "entry.ts",
        "import { result } from './esm.mts'; import cjs from './cjs.cts'; console.log(result, cjs.result);",
    );
    f.write("scoped/package.json", r#"{"type":"module"}"#);
    f.write(
        "scoped/entry.ts",
        "const n: number = 42; console.log(import.meta.url.endsWith('/entry.ts'), n);",
    );
    for (entry, expected) in [
        ("cjs-entry.ts", "42\n"),
        ("entry.ts", "42 42\n"),
        ("scoped/entry.ts", "true 42\n"),
    ] {
        let output = f.run(&[entry]);
        assert!(output.status.success(), "{}", stderr(&output));
        assert_eq!(stdout(&output), expected);
    }
    f.check(
        r#"
      const assert = require('node:assert/strict');
      const { stripTypeScriptTypes } = require('node:module');
      assert.equal(process.features.typescript, 'strip');
      assert.equal(require('./cjs.cts').result, 42);
      assert.equal(require('./ambiguous.ts'), 42);
      assert.equal(require('./esm.mts').result, 42);
      assert.equal(stripTypeScriptTypes('const x: number = 1;'), 'const x         = 1;');
      assert.equal(stripTypeScriptTypes('const x: number = 1;', { sourceUrl: 'foo.ts' }),
        'const x         = 1;\n\n//# sourceURL=foo.ts');
      assert.throws(() => stripTypeScriptTypes({}), { code: 'ERR_INVALID_ARG_TYPE' });
      assert.throws(() => stripTypeScriptTypes('', { mode: 'invalid' }), { code: 'ERR_INVALID_ARG_VALUE' });
      assert.throws(() => stripTypeScriptTypes('', { sourceMap: true }), { code: 'ERR_INVALID_ARG_VALUE' });
      assert.throws(() => stripTypeScriptTypes('enum N { A }'),
        { name: 'SyntaxError', code: 'ERR_UNSUPPORTED_TYPESCRIPT_SYNTAX' });
      assert.throws(() => stripTypeScriptTypes('const a: ='),
        { name: 'SyntaxError', code: 'ERR_INVALID_TYPESCRIPT_SYNTAX' });
      const result = stripTypeScriptTypes('enum N { A }; globalThis.answer = N.A;', {
        mode: 'transform', sourceMap: true, sourceUrl: '日本語.ts',
      });
      eval(result);
      assert.equal(globalThis.answer, 0);
      const inline = /sourceMappingURL=data:application\/json;base64,([^\n]+)/.exec(result)[1];
      const map = JSON.parse(Buffer.from(inline, 'base64').toString());
      assert.deepEqual(map.sources, ['日本語.ts']);
      assert.ok(map.mappings.length > 0);
    "#,
    );
}

#[test]
fn module_builtin_create_require() {
    let f = Fixture::new();
    f.write("peer/value.js", "module.exports = { id: 42 };");
    f.write("extra/shared/index.js", "module.exports = 'shared';");
    f.check(
        r#"
      const assert = require('node:assert/strict');
      const mod = require('node:module');
      const { pathToFileURL } = require('node:url');
      const path = require('node:path');
      const target = path.join(__dirname, 'peer', '日本語.js');
      const req = mod.createRequire(pathToFileURL(target));
      assert.strictEqual(req('./value'), require('./peer/value'));
      const directory = path.dirname(target) + path.sep;
      assert.strictEqual(mod.createRequire(pathToFileURL(directory))('./value'), req('./value'));
      assert.strictEqual(mod.createRequire(directory)('./value'), req('./value'));
      assert.strictEqual(req.cache, require.cache);
      assert.strictEqual(req.main, require.main);
      assert.deepStrictEqual(req.resolve.paths('./value'), [path.dirname(target)]);
      assert.strictEqual(req.resolve.paths('node:fs'), null);
      assert.strictEqual(mod.isBuiltin('node:module'), true);
      assert.strictEqual(mod.isBuiltin('node:nonexistent'), false);
      assert.throws(() => mod.createRequire('./relative.js'), { code: 'ERR_INVALID_ARG_VALUE' });
      process.env.NODE_PATH = path.join(__dirname, 'extra');
      mod._initPaths();
      assert.strictEqual(req('shared'), 'shared');
      assert.strictEqual(mod.globalPaths[0], process.env.NODE_PATH);
      process.env.NODE_PATH = path.join('missing') + path.sep + '..' + path.sep + 'extra';
      mod._initPaths();
      assert.strictEqual(req.resolve('shared'), path.join(__dirname, 'extra', 'shared', 'index.js'));
    "#,
    );
}

#[test]
fn module_source_maps() {
    let f = Fixture::new();
    let map = r#"{"version":3,"sources":["original.ts"],"names":["original"],"mappings":"AASEA"}"#;
    f.write(
        "entry.cjs",
        "module.exports = new Error('mapped'); //# sourceMappingURL=entry.cjs.map\n//# sourceURL=https://example.test/entry.cjs\n",
    );
    f.write("entry.cjs.map", map);
    f.write(
        "entry.mjs",
        &format!("export default new Error('mapped'); //# sourceMappingURL=data:application/json,{map}\n//# sourceURL=https://example.test/entry.mjs\n"),
    );
    f.write(
        "alias.mjs",
        "export default new Error('alias');\n//# sourceMappingURL=alias.mjs.map\n",
    );
    f.write("alias.mjs.map", &map.replace("original.ts", "alias.ts"));
    f.write(
        "literal.cjs",
        "module.exports = `\n//# sourceMappingURL=entry.cjs.map\n`;\n",
    );
    f.write(
        "last.cjs",
        "module.exports = 42; //# sourceMappingURL=missing.map\n//# sourceMappingURL=entry.cjs.map\n",
    );
    f.write(
        "node_modules/pkg/index.js",
        "module.exports = 42;\n//# sourceMappingURL=../../entry.cjs.map\n",
    );
    f.write(
        "main.mjs",
        r#"
        import assert from 'node:assert/strict';
        import Module, { SourceMap, findSourceMap, getSourceMapsSupport, setSourceMapsSupport } from 'node:module';
        import { appendFileSync } from 'node:fs';
        import { fileURLToPath } from 'node:url';
        const require = Module.createRequire(import.meta.url);
        const payload = { version: 3, sources: ['original.ts'], names: ['original'], mappings: 'AASEA,C;AACA' };
        const lengths = [32, 36];
        const sm = new SourceMap(payload, { lineLengths: lengths });
        assert.deepStrictEqual(sm.payload, payload);
        assert.notStrictEqual(sm.payload, payload);
        assert.deepStrictEqual(sm.lineLengths, lengths);
        assert.notStrictEqual(sm.lineLengths, lengths);
        assert.deepStrictEqual(sm.findOrigin(1, 1), {
          name: 'original', fileName: 'original.ts', lineNumber: 10, columnNumber: 3
        });
        assert.deepStrictEqual(sm.findOrigin(1, 2), {});
        assert.strictEqual(sm.findEntry(1, 5).originalLine, 10);
        assert.strictEqual(process.versions.modules, String(process.config.variables.node_module_version));
        assert.strictEqual(getSourceMapsSupport().enabled, true);
        assert.strictEqual(process.sourceMapsEnabled, true);
        assert.strictEqual(findSourceMap(require.resolve('./entry.cjs')), undefined);

        setSourceMapsSupport(true);
        require('pkg');
        assert.strictEqual(getSourceMapsSupport().nodeModules, false);
        assert.strictEqual(findSourceMap(require.resolve('pkg')), undefined);
        const error = require('./entry.cjs');
        require('./literal.cjs');
        require('./last.cjs');
        assert.strictEqual(findSourceMap(require.resolve('./literal.cjs')), undefined);
        assert.strictEqual(findSourceMap(require.resolve('./last.cjs')).findEntry(0, 0).name, 'original');
        const esm = new URL('./entry.mjs', import.meta.url);
        const esmError = (await import(esm.href)).default;
        const original = new URL('./original.ts', import.meta.url);
        assert.strictEqual(findSourceMap(esm.href).findEntry(0, 0).originalSource, original.href);
        assert.strictEqual(findSourceMap('https://example.test/entry.mjs'), findSourceMap(esm.href));
        assert.strictEqual(findSourceMap(require.resolve('./entry.cjs')).findEntry(0, 0).name, 'original');
        assert.strictEqual(findSourceMap('https://example.test/entry.cjs'), findSourceMap(require.resolve('./entry.cjs')));
        const alias = new URL('./alias.mjs', import.meta.url);
        const aliasSource = new URL('./alias.ts', import.meta.url);
        appendFileSync(fileURLToPath(alias), '//# sourceURL=' + esm.href + '\n');
        const aliasError = (await import(alias.href)).default;
        assert.strictEqual(findSourceMap(esm.href).findEntry(0, 0).originalSource, original.href);
        assert.strictEqual(findSourceMap(alias.href).findEntry(0, 0).originalSource, aliasSource.href);
        assert.ok(aliasError.stack.includes(fileURLToPath(aliasSource) + ':10:3'), aliasError.stack);
        assert.ok(error.stack.includes(fileURLToPath(original) + ':10:3)'), error.stack);
        assert.ok(esmError.stack.includes(fileURLToPath(original) + ':10:3'), esmError.stack);
        process.setSourceMapsEnabled(false);
        assert.strictEqual(getSourceMapsSupport().enabled, false);
        assert.strictEqual(process.sourceMapsEnabled, false);
        "#,
    );
    let output = f.run(&["--enable-source-maps", "main.mjs"]);
    assert!(output.status.success(), "{}", stderr(&output));
    let eval = format!(
        "console.log(new Error('mapped').stack);\n//# sourceURL=https://example.test/eval.js\n//# sourceMappingURL=data:application/json,{map}"
    );
    let output = f.run(&["--enable-source-maps", "-e", &eval]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert!(
        stdout(&output).contains("https://example.test/original.ts:10:3"),
        "{}",
        stdout(&output)
    );
    f.write("cli-eval.map", &map.replace("original.ts", "cli-eval.ts"));
    let eval_with_preload = r#"
        const assert = require('node:assert/strict');
        const stack = new Error('eval').stack;
        const preloadStack = require('./entry.cjs').stack;
        const map = require('node:module').findSourceMap(require.resolve('./entry.cjs'));
        assert.ok(stack.includes('cli-eval.ts:10:3'), stack);
        assert.ok(preloadStack.includes('original.ts:10:3'), preloadStack);
        assert.ok(map.payload.sources[0].endsWith('/original.ts'));
        //# sourceURL=./entry.cjs
        //# sourceMappingURL=cli-eval.map
    "#;
    for flag in ["-e", "-pe"] {
        let output = f.run(&[
            "--enable-source-maps",
            "-r",
            "./entry.cjs",
            flag,
            eval_with_preload,
        ]);
        assert!(output.status.success(), "{flag}: {}", stderr(&output));
    }
}

#[test]
fn small_node_builtins() {
    let f = Fixture::new();
    f.check(r#"
      const assert = require('node:assert/strict');
      const fs = require('node:fs');
      const path = require('node:path');
      const qs = require('node:querystring');
      const url = require('node:url');
      assert.strictEqual(path.win32, require('node:path/win32'));
      assert.strictEqual(path.win32.normalize('C:/one/../two'), 'C:\\two');
      assert.strictEqual(path.win32.normalize('CON:foo/../bar'), '.\\CON:bar');
      assert.strictEqual(path.win32.normalize('LpT5:/../../item'), '.\\LpT5:..\\..\\item');
      assert.strictEqual(path.win32.normalize('COM10:'), '.\\COM10:');
      assert.strictEqual(path.win32.normalize('COM9.'), '.\\COM9.');
      assert.strictEqual(path.win32.normalize('C:COM1:'), 'C:COM1:');
      assert.strictEqual(path.win32.relative('C:/one', 'c:/two'), '..\\two');
      assert.strictEqual(path.win32.join('\\\\server\\share', 'one', '..', 'two'), '\\\\server\\share\\two');
      assert.strictEqual(path.posix.normalize('a//\ud800/./name'), 'a/\ud800/name');
      assert.strictEqual(path.posix.basename('/x/\ud800.ext', '.ext'), '\ud800');
      assert.strictEqual(path.win32.win32, path.win32);
      assert.deepStrictEqual(path.win32.parse('C:/a/\ud800.txt'),
        { root: 'C:/', dir: 'C:/a', base: '\ud800.txt', name: '\ud800', ext: '.txt' });
      const parsed = qs.parse('__proto__=safe&a=one+two&a=%ff');
      assert.strictEqual(Object.getPrototypeOf(parsed), null);
      assert.deepStrictEqual(parsed.a, ['one two', '�']);
      assert.strictEqual(qs.stringify(parsed), '__proto__=safe&a=one%20two&a=%EF%BF%BD');
      assert.strictEqual(qs.parse('name==+\ud800||last==ignored', '||', '==', { maxKeys: 1 }).name, ' \ud800');
      assert.strictEqual(qs.parse('name=a+b', '&', '=', {
        decodeURIComponent: (part) => part.toUpperCase(),
      }).NAME, 'A%20B');
      assert.strictEqual(qs.escape('é &'), '%C3%A9%20%26');
      assert.throws(() => qs.escape('\ud800'), URIError);
      assert.strictEqual(new URL('../x?q=1#top', 'https://example.org/a/b').href, 'https://example.org/x?q=1#top');
      assert.strictEqual(URL.canParse('not a URL'), false);
      const file = url.pathToFileURL(__filename);
      assert.strictEqual(url.fileURLToPath(file), __filename);
      assert.strictEqual(url.pathToFileURL(process.platform === 'win32' ? 'C:\\é #%\\' : '/é #?%/').href,
        process.platform === 'win32' ? 'file:///C:/%C3%A9%20%23%25/' : 'file:///%C3%A9%20%23%3F%25/');
      if (process.platform === 'win32') {
        assert.strictEqual(url.fileURLToPath('file://server/share/a%20b'), '\\\\server\\share\\a b');
        assert.throws(() => url.fileURLToPath('file:///C:/a%5Cb'), { code: 'ERR_INVALID_FILE_URL_PATH' });
        assert.throws(() => url.fileURLToPath('file:///a'), { code: 'ERR_INVALID_FILE_URL_PATH' });
      }
      assert.throws(() => url.fileURLToPath('file:///a%2Fb'), { code: 'ERR_INVALID_FILE_URL_PATH' });
      assert.throws(() => url.fileURLToPath('file:///%ff'), URIError);
      assert.strictEqual(fs.existsSync(file), true);
      let calls = 0;
      fs.exists(file, (value) => { assert.strictEqual(value, true); ++calls; });
      fs.exists(new URL('https://example.org'), (value) => { assert.strictEqual(value, false); ++calls; });
      assert.strictEqual(calls, 0);
      setImmediate(() => assert.strictEqual(calls, 2));
    "#);
}

#[test]
fn commonjs_resolution_and_cache() {
    let f = Fixture::new();
    f.write(
        "x.js",
        "exports.value = 42; exports.fromPeer = require('./peer').value;",
    );
    f.write("peer.js", "exports.value = require('./x').value + 1;");
    f.write("dir/index.js", "module.exports = __dirname;");
    f.write("data.json", "\u{feff}{\"ok\":true}");
    f.write("node_modules/@some/pkg/package.json", r#"{"main":"./lib"}"#);
    f.write(
        "node_modules/@some/pkg/lib/index.js",
        "module.exports = 'main';",
    );
    f.write(
        "node_modules/@some/pkg/extra.js",
        "module.exports = 'subpath';",
    );
    f.write(
        "node_modules/fallback/package.json",
        r#"{"main":"missing.js"}"#,
    );
    f.write("node_modules/fallback/index.json", r#"{"found":true}"#);
    f.write(
        "child/wrapper",
        "#!/usr/bin/env oden3\nmodule.exports = require('@some/pkg');",
    );
    f.write(
        "invalid.js",
        "global.attempts = (global.attempts || 0) + 1; throw Error('retry');",
    );
    #[cfg(unix)]
    std::os::unix::fs::symlink("x.js", f.0.join("alias.js")).unwrap();

    let output = f.check(r#"
        const path = require('node:path');
        const x = require('./x');
        check(x.value === 42 && x.fromPeer === 43, 'circular require');
        check(x === require('./x.js'), 'cache equality');
        if (require('fs').existsSync('./alias.js')) check(x === require('./alias'), 'realpath cache');
        check(require.resolve('./x') === path.join(__dirname, 'x.js'), 'require.resolve');
        check(require.cache[require.resolve('./x')].loaded, 'cache entry');
        check(require('./dir') === path.join(__dirname, 'dir'), 'directory index');
        check(require('./data').ok, 'JSON BOM');
        check(require('./child/wrapper') === 'main', 'ancestor package main and shebang');
        check(require('@some/pkg/extra') === 'subpath', 'package subpath');
        check(require('fallback').found, 'package index fallback');
        check(require(__filename) === exports && module === require.main, 'main module');
        check(this === exports && module.filename === __filename, 'wrapper bindings');
        check(path === require('path') && path === require(process.platform === 'win32' ? 'node:path/win32' : 'node:path/posix'), 'builtin alias');
        if (process.platform === 'win32') {
            check(x === require('.\\x') && x === require(path.join(__dirname, 'x.js')), 'Windows module paths');
        }
        for (let n = 0; n < 2; n++) {
            try { require('./invalid'); throw Error('bad'); }
            catch (error) { check(error.message === 'retry', 'failed require'); }
        }
        check(global.attempts === 2, 'failed modules not cached');
        for (const [request, code] of [['missing', 'MODULE_NOT_FOUND'], ['node:not-real', 'ERR_UNKNOWN_BUILTIN_MODULE']]) {
            try { require(request); throw Error('bad'); }
            catch (error) { check(error.code === code, request); }
        }
        console.log('commonjs ok');
    "#);
    assert_eq!(stdout(&output), "commonjs ok\n");
}

#[test]
fn filesystem_path_and_buffers() {
    let f = Fixture::new();
    let output = f.check(r#"
        const fs = require('fs');
        const path = require('path/posix');
        const { Buffer: B } = require('node:buffer');
        check(B === Buffer, 'Buffer global');
        check(path.join('a', 'b', '..', 'c/') === 'a/c/', 'join');
        const nativePath = require('node:path');
        check(nativePath.resolve('.', 'data') === nativePath.join(process.cwd(), 'data'), 'resolve');
        check(path.relative('/a/b/c', '/a/d') === '../../d', 'relative');
        check(path.normalize('a/../') === './' && path.isAbsolute('/a'), 'normalize');
        check(path.dirname('foo//bar//') === 'foo/' && path.basename('/a/b.txt', '.txt') === 'b', 'dirname and basename');
        check(path.extname('.env') === '' && path.parse('/a/b.txt').name === 'b', 'extname and parse');
        check(path.format({ dir: '/a', name: 'b', ext: 'txt' }) === '/a/b.txt', 'format');
        check(fs.mkdirSync('data/nested', {recursive: true}) === 'data', 'mkdir');
        check(fs.existsSync('data/nested') && fs.statSync('data').isDirectory(), 'dir stat');
        const file = 'data/a';
        fs.writeFileSync(file, 'こんにちは');
        const text = fs.readFileSync(file);
        check(Buffer.isBuffer(text) && text.toString() === 'こんにちは', 'read buffer');
        check(fs.readFileSync(file, {encoding: 'utf8'}) === 'こんにちは', 'read encoding');
        const stat = fs.statSync(file);
        check(stat.isFile() && stat.size === 15 && stat.mtime instanceof Date, 'file stat');
        check(fs.readdirSync('data').join(',') === 'a,nested', 'readdir');
        check(!fs.existsSync('missing'), 'exists missing');
        const b = Buffer.concat([Buffer.from('00ff', 'hex'), Buffer.alloc(2, 'A')]);
        check(b.slice(1).toString('hex') === 'ff4141', 'binary buffer operations');
        fs.writeFileSync(file, b.subarray(1, 3));
        check(fs.readFileSync(file, 'hex') === 'ff41', 'binary subarray offset');
        fs.writeFileSync('empty', '');
        check(fs.readFileSync('empty').length === 0, 'empty file');
        check(fs.promises === require('node:fs/promises'), 'promises alias');
        (async () => {
            await fs.promises.writeFile('data/b', b);
            check((await fs.promises.readFile('data/b', 'hex')) === '00ff4141', 'async binary I/O');
            try { await fs.promises.readFile('missing'); throw Error('bad'); }
            catch (error) { check(error.code === 'ENOENT' && error.path === 'missing', 'I/O rejection'); }
            console.log('fs ok');
        })();
    "#);
    assert_eq!(stdout(&output), "fs ok\n");
}

#[test]
fn path_namespaces_and_globs() {
    let f = Fixture::new();
    f.check(r#"
        const assert = require('node:assert/strict');
        const posix = require('node:path/posix');
        const win = require('node:path/win32');
        const path = require('node:path');
        assert.strictEqual(path, process.platform === 'win32' ? win : posix);
        assert.deepStrictEqual(posix.parse('///'), {root: '/', dir: '/', base: '', ext: '', name: ''});
        assert.strictEqual(win.toNamespacedPath('\\\\?\\c:\\Windows/System'), '\\\\?\\c:\\Windows\\System');
        assert.strictEqual(win.toNamespacedPath('\\\\server\\share'), '\\\\?\\UNC\\server\\share\\');
        assert.strictEqual(posix.toNamespacedPath('/x/y'), '/x/y');
        assert(win.matchesGlob('src\\nested\\app.js', 'src/**/app.[jt]s'));
        assert(posix.matchesGlob('src/app.ts', 'src/*.{js,ts}'));
        assert(!posix.matchesGlob('src/nested/app.ts', 'src/*.ts'));
        assert.throws(() => win.matchesGlob('src', null), {code: 'ERR_INVALID_ARG_TYPE'});
    "#);
}

#[test]
fn process_builtins_and_event_loop() {
    let f = Fixture::new();
    let output = f.check(r#"
        const util = require('node:util');
        const os = require('os');
        const timers = require('node:timers');
        const { EventEmitter } = require('events');
        check(process === require('node:process') && console === require('console'), 'globals');
        check(process.argv[1] === __filename && process.argv[2] === 'argument', 'argv');
        check(require('node:fs').realpathSync(process.cwd()) === __dirname &&
          process.env.ODEN3_TEST === 'found', 'cwd and env');
        process.env.TEST_SET = 123;
        check(process.env.TEST_SET === '123', 'env string coercion');
        check(process.platform === os.platform() && process.arch === os.arch(), 'os identity');
        if (process.platform === 'linux') check(os.type() === 'Linux' && os.EOL === '\n', 'os type');
        check(os.homedir() && os.hostname() && os.tmpdir() && os.availableParallelism() >= 1, 'os basics');
        check(util.format('%s %d %j %%', 'a', 2, { b: 3 }) === 'a 2 {"b":3} %', 'format');
        const circular = { name: 'a' };
        circular.self = circular;
        check(util.inspect(circular).includes('[Circular *1]'), 'inspect');
        const e = new EventEmitter();
        const fired = [];
        const listener = (value) => fired.push('on' + value);
        e.on('x', listener).prependOnceListener('x', (value) => fired.push('once' + value));
        check(e.listenerCount('x') === 2 && e.emit('x', 1), 'event listeners');
        e.emit('x', 2);
        e.off('x', listener);
        check(!e.emit('x', 3) && fired.join(',') === 'once1,on1,on2', 'events order and removal');
        process.stdout.write(Buffer.from('stdout\n'));
        process.stderr.write('stderr\n');
        console.log('log %d', 1);
        console.info('info');
        console.error('error');
        console.warn('warn');

        const order = [];
        Promise.resolve().then(() => {
            order.push('promise');
            process.nextTick(() => order.push('nested tick'));
        });
        process.nextTick(() => order.push('tick'));
        queueMicrotask(() => order.push('microtask'));
        const resolved = util.promisify((x, cb) => process.nextTick(cb, null, x + 1));
        resolved(3).then((result) => check(result === 4, 'promisify'));
        timers.clearTimeout(setTimeout(() => { throw Error('cleared timeout fired'); }, 1));
        timers.clearImmediate(setImmediate(() => { throw Error('cleared immediate fired'); }));
        let count = 0;
        const id = setInterval(() => { if (++count === 2) clearInterval(id); }, 1);
        const immediate = new Promise((done) => setImmediate(done, 'immediate'));
        const timer = new Promise((done) => setTimeout(done, 10, 'timer'));
        Promise.all([immediate, timer]).then((values) => {
            check(values.join(',') === 'immediate,timer', 'timer callback args');
            check(order.join(',') === 'tick,promise,microtask,nested tick', 'checkpoint order');
            console.log('loop ok');
        });
        process.onNeverUsed = new Promise(() => {});
    "#);
    assert_eq!(stdout(&output), "stdout\nlog 1\ninfo\nloop ok\n");
    assert_eq!(stderr(&output), "stderr\nerror\nwarn\n");
}

#[test]
fn console_assert_formats_failed_checks() {
    let f = Fixture::new();
    let output = f.check(
        r#"
      console.assert(true, 'ignored');
      console.assert(false);
      console.assert(false, Symbol('hello'));
      console.assert(false, 'expected %d', 42);
    "#,
    );
    assert_eq!(stdout(&output), "");
    assert_eq!(
        stderr(&output),
        "Assertion failed\nAssertion failed: Symbol(hello)\nAssertion failed: expected 42\n"
    );
}

#[test]
fn console_trace_handles_custom_stack_formatters() {
    let output = Fixture::new().check(
        r#"
      Error.prepareStackTrace = (_, frames) => frames;
      function caller() { console.trace('custom %d', 42); }
      caller();
      Error.prepareStackTrace = () => Object.create(null);
      console.trace('non-coercible');
      Error.prepareStackTrace = () => { throw new Error('formatter error'); };
      console.trace('failed formatter');
    "#,
    );
    let error = stderr(&output);
    assert!(error.starts_with("Trace: custom 42\ncaller ("), "{error}");
    assert!(
        error.ends_with("Trace: non-coercible\nTrace: failed formatter\n"),
        "{error}"
    );
}

#[test]
fn package_script_listing_and_missing_script() {
    let f = Fixture::new();
    f.write("package.json", r#"{"scripts":{"b":"exit 4","a":"exit 0"}}"#);
    let output = f.run(&["--no-warnings", "--run"]);
    let listing = "Available scripts are:\n  b: exit 4\n  a: exit 0\n";
    assert_eq!(output.status.code(), Some(9));
    assert_eq!(stderr(&output), listing);
    let output = f.run(&["--run", "missing"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(stderr(&output).starts_with("Missing script: \"missing\" for "));
    assert!(stderr(&output).ends_with(listing));
    assert_eq!(
        f.run(&["--run", "b", "--no-warnings"]).status.code(),
        Some(4)
    );
}

#[cfg(unix)]
#[test]
fn package_script_forwards_literal_arguments_from_package_directory() {
    let f = Fixture::new();
    f.write("package.json", r#"{"scripts":{"test":"printf '%s\\n'"}}"#);
    fs::create_dir(f.0.join("sub")).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_oden3"))
        .current_dir(f.0.join("sub"))
        .args(["--run", "test", "--", "two words", "a'b", "$(printf bad)"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(stdout(&output), "two words\na'b\n$(printf bad)\n");
}

#[test]
fn package_script_accepts_equals_form() {
    let f = Fixture::new();
    f.write("package.json", r#"{"scripts":{"build":"exit 4"}}"#);
    let output = f.run(&["--no-warnings", "--run=build"]);
    assert_eq!(output.status.code(), Some(4), "{}", stderr(&output));
    let output = f.run(&["--run=missing"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(stderr(&output).starts_with("Missing script: \"missing\" for "));
    let output = f.run(&["--run="]);
    assert_eq!(output.status.code(), Some(9));
    assert_eq!(stderr(&output), "Available scripts are:\n  build: exit 4\n");
    let output = f.run(&["--run=", "build"]);
    assert_eq!(output.status.code(), Some(9));
    assert_eq!(stderr(&output), "Available scripts are:\n  build: exit 4\n");
}

#[test]
#[cfg(unix)]
fn package_script_receives_signals_at_the_runner_pid() {
    use std::io::{BufRead, BufReader};
    use std::os::unix::process::ExitStatusExt;
    use std::process::Stdio;

    let f = Fixture::new();
    f.write(
        "package.json",
        r#"{"scripts":{"test":"exec sh -c 'echo $$; exec sleep 30'"}}"#,
    );
    let mut child = Command::new(env!("CARGO_BIN_EXE_oden3"))
        .current_dir(&f.0)
        .args(["--run", "test"])
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut ready = String::new();
    BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut ready)
        .unwrap();
    let script_pid: u32 = ready.trim().parse().unwrap();
    assert_eq!(
        unsafe { libc::kill(script_pid as libc::pid_t, libc::SIGTERM) },
        0
    );
    let status = child.wait().unwrap();
    assert_eq!(script_pid, child.id());
    assert_eq!(status.signal(), Some(libc::SIGTERM));
}

#[test]
fn abort_signal_timeout_ignores_weak_listeners_when_tracking_refs() {
    let f = Fixture::new();
    f.write(
        "main.cjs",
        r#"
        const { kWeakHandler } = require('internal/event_target');
        const [kind, mode] = process.argv.slice(2);
        const source = AbortSignal.timeout(mode === 'strong' ? 10 : 1000);
        const signal = kind === 'dependent' ? AbortSignal.any([source]) : source;
        const owner = {};
        if (mode !== 'empty') {
          signal.addEventListener('abort', () => {}, { [kWeakHandler]: owner });
        }
        const strong = () => console.log('strong listener fired');
        if (mode === 'strong' || mode === 'removed') {
          signal.addEventListener('abort', strong);
        }
        if (mode === 'removed') signal.removeEventListener('abort', strong);
        process.on('exit', () => {
          console.log(signal.aborted);
          void owner;
        });
        "#,
    );
    for kind in ["direct", "dependent"] {
        for (mode, expected) in [
            ("empty", "false\n"),
            ("weak", "false\n"),
            ("strong", "strong listener fired\ntrue\n"),
            ("removed", "false\n"),
        ] {
            let output = f.run(&["--expose-internals", "main.cjs", kind, mode]);
            assert!(
                output.status.success(),
                "{kind}/{mode}: {}",
                stderr(&output)
            );
            assert_eq!(stdout(&output), expected, "{kind}/{mode}");
        }
    }
}

#[test]
fn node_event_target_emits_custom_events_for_web_listeners() {
    let f = Fixture::new();
    let output = f.run(&[
        "--expose-internals",
        "-e",
        r#"
        const assert = require('node:assert/strict');
        const { NodeEventTarget } = require('internal/event_target');
        const target = new NodeEventTarget();
        assert.strictEqual(target.emit('data'), false);
        const payload = {};
        const eventDetails = [];
        const values = [];
        target.addEventListener('data', event => {
          assert.ok(event instanceof CustomEvent);
          eventDetails.push(event.detail);
        });
        target.on('data', value => values.push(value));
        assert.strictEqual(target.emit('data', payload), true);
        assert.strictEqual(target.emit('data'), true);
        assert.deepStrictEqual(eventDetails, [payload, null]);
        assert.deepStrictEqual(values, [payload, undefined]);
        "#,
    ]);
    assert!(output.status.success(), "{}", stderr(&output));
}

#[test]
fn inspect_error_properties_without_invoking_accessors() {
    let f = Fixture::new();
    f.check(
        r#"
      const { inspect } = require('node:util');
      const err = new Error('outer', { cause: new TypeError('inner') });
      err.detail = 'custom';
      const output = inspect(err);
      check(output.includes("detail: 'custom'"), 'enumerable property');
      check(output.includes('[cause]: TypeError: inner'), 'non-enumerable cause');
      Object.defineProperty(err, 'cause', { get() { throw new Error('getter called'); } });
      check(inspect(err).includes('[cause]: [Getter]'), 'cause accessor');
      const cyc = new Error('cycle');
      cyc.cause = cyc;
      check(inspect(cyc).includes('[Circular *1]'), 'circular cause');
      inspect.defaultOptions.colors = true;
      check(inspect(42) === '\x1b[33m42\x1b[39m', 'default ANSI color');
      inspect.styles.number = 'green';
      check(inspect(42) === '\x1b[32m42\x1b[39m', 'custom style');
      check(inspect(42, { colors: false }) === '42', 'per-call option');
      const styled = { [inspect.custom](depth, options) { return options.stylize('styled', 'number'); } };
      check(inspect(styled, { colors: false }) === 'styled', 'plain custom style');
      check(inspect(styled, { colors: true }) === '\x1b[32mstyled\x1b[39m', 'ANSI custom style');
    "#,
    );
}

#[test]
fn console_dir_and_assertions_do_not_call_custom_inspect_by_default() {
    let output = Fixture::new().check(
        r#"
        const assert = require('node:assert/strict');
        const { inspect } = require('node:util');
        const value = { key: 42, [inspect.custom]() { throw new Error('custom hook'); } };
        console.dir(value);
        assert.throws(() => console.dir(value, { customInspect: true }), /custom hook/);
        assert.throws(() => assert.strictEqual(value, 42), { code: 'ERR_ASSERTION' });
        "#,
    );
    assert!(stdout(&output).contains("key: 42"), "{}", stdout(&output));
}

#[test]
fn error_stacks_and_exit_status() {
    let f = Fixture::new();
    let errors = [
        ("throw Error('boom');", "Error: boom"),
        (
            "setTimeout(() => { throw Error('boom'); }, 1);",
            "Error: boom",
        ),
        (
            "queueMicrotask(() => { throw Error('boom'); });",
            "Error: boom",
        ),
        (
            "process.nextTick(() => { throw Error('boom'); });",
            "Error: boom",
        ),
        (
            "Promise.reject(Error('boom'));",
            "Unhandled promise rejection: Error: boom",
        ),
        ("\n#broken", "SyntaxError:"),
    ];
    for (script, expected) in errors {
        f.write("main.js", script);
        let output = f.run(&["main.js"]);
        assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
        assert!(stderr(&output).contains(expected), "{}", stderr(&output));
        assert!(stderr(&output).contains("main.js:"), "{}", stderr(&output));
    }

    f.write("main.js", "process.nextTick(() => {\n  missingName;\n});\n");
    let output = f.run(&["main.js"]);
    assert_eq!(output.status.code(), Some(1));
    let diagnostic = stderr(&output);
    assert!(
        diagnostic.contains("main.js:2\n  missingName;\n  ^\n"),
        "{diagnostic}"
    );
    assert!(
        diagnostic.contains("process.processTicksAndRejections"),
        "{diagnostic}"
    );

    f.write(
        "main.js",
        "const { Buffer } = require('node:buffer');\n\
         require('node:assert').strictEqual(Buffer.name, 'Buffer');\n\
         require('node:assert').strictEqual(Buffer.alloc.length, 1);\n\
         Buffer.alloc(-1);",
    );
    let output = f.run(&["main.js"]);
    assert_eq!(output.status.code(), Some(1));
    let diagnostic = stderr(&output);
    assert!(
        diagnostic.contains("validateBufferSize (oden3:builtins:"),
        "{diagnostic}"
    );
    assert!(diagnostic.contains("main.js:4:"), "{diagnostic}");

    f.write("main.js", "require('node:fs').createReadStream('missing');");
    let output = f.run(&["main.js"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(
        stderr(&output).contains("Error: ENOENT"),
        "{}",
        stderr(&output)
    );

    f.write("main.js", "const p = Promise.reject('handled'); queueMicrotask(() => p.catch(() => console.log('handled'))); process.exitCode = 7;");
    let output = f.run(&["main.js"]);
    assert_eq!(output.status.code(), Some(7), "{}", stderr(&output));
    assert_eq!(stdout(&output), "handled\n");

    f.write(
        "main.js",
        "setTimeout(() => console.log('unexpected'), 1); process.exit(9);",
    );
    let output = f.run(&["main.js"]);
    assert_eq!(output.status.code(), Some(9));
    assert!(stdout(&output).is_empty());

    let output = f.run(&[]);
    assert_eq!(output.status.code(), Some(1));
    assert!(stderr(&output).contains("Usage: oden3"));
}

#[test]
fn esm_static_imports_and_top_level_await() {
    let f = Fixture::new();
    f.write("pkg/legacy.cjs", "globalThis.legacyLoads = (globalThis.legacyLoads ?? 0) + 1; module.exports = { value: require('./number') };");
    f.write("pkg/number.js", "module.exports = 40;");
    f.write(
        "pkg/peer.mjs",
        "import { readCount } from './dep.mjs'; export const readThroughCycle = () => readCount();",
    );
    f.write(
        "pkg/dep.mjs",
        r#"
        import { readThroughCycle } from './peer.mjs';
        import legacy from './legacy.cjs';
        import { setTimeout } from 'node:timers';
        await new Promise((resolve) => setTimeout(resolve, 3));
        export let count = legacy.value;
        export const readCount = () => count;
        export const increment = () => ++count;
        export { readThroughCycle };
        export default legacy;
    "#,
    );
    f.write(
        "forward.mjs",
        "export { default as legacy, count, increment, readThroughCycle } from './pkg/dep.mjs';",
    );
    f.write("message.txt", "ready");
    f.write("main.mjs", r#"
        import { legacy, count, increment, readThroughCycle } from './forward.mjs';
        import path, { join } from 'path';
        import * as prefixedPath from 'node:path';
        import { readFile } from 'node:fs/promises';
        import { EventEmitter } from 'events';
        import { Buffer as B } from 'node:buffer';
        if (count !== 40 || increment() !== 41 || count !== 41 || readThroughCycle() !== 41) throw Error('live bindings');
        if (typeof require !== 'undefined' || typeof module !== 'undefined') throw Error('ESM bindings');
        if (path !== prefixedPath.default || join !== path.join || new EventEmitter().emit('missing')) throw Error('builtins');
        if (B !== Buffer || legacy.value !== 40 || globalThis.legacyLoads !== 1) throw Error('commonjs bridge');
        const filename = join(process.cwd(), 'message.txt');
        const [message, missing, second] = await Promise.all([
          readFile(filename, 'utf8'),
          readFile(filename + '.missing').then(() => 'unexpected', (error) => error.code),
          readFile(filename, 'utf8'),
        ]);
        if (missing !== 'ENOENT' || second !== message) throw Error('concurrent filesystem promises');
        console.log(message, count, process.argv[2]);
    "#);
    let output = f.run(&["main.mjs", "arg"]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(stdout(&output), "ready 41 arg\n");
}

#[test]
fn esm_imports_statically_detected_commonjs_exports() {
    let f = Fixture::new();
    f.write(
        "legacy.cjs",
        r#"
        const read = () => 42;
        module.exports = { read };
        module.exports.value = 7;
        if (false) module.exports.absent = true;
        // module.exports.notReal = true;
        "#,
    );
    f.write(
        "main.mjs",
        r#"
        import legacy, { read, value, absent } from './legacy.cjs';
        if (read() !== 42 || value !== 7 || absent !== undefined) throw Error('named imports');
        legacy.value = 8;
        if (value !== 7) throw Error('synthetic binding must be a snapshot');
        const namespace = await import('./legacy.cjs');
        if (namespace.default !== legacy || 'notReal' in namespace) throw Error('CJS namespace');
        "#,
    );
    let output = f.run(&["main.mjs"]);
    assert!(output.status.success(), "{}", stderr(&output));
}

#[test]
fn esm_dynamic_imports_and_shared_cache() {
    let f = Fixture::new();
    f.write(
        "dir/legacy.js",
        "globalThis.loads = (globalThis.loads ?? 0) + 1; module.exports = { key: 7 };",
    );
    f.write(
        "dir/eager.mjs",
        r#"
        export const self = import('./eager.mjs');
        await new Promise((resolve) => setImmediate(resolve));
        export const answer = 42;
    "#,
    );
    f.write(
        "dir/failing.mjs",
        "await Promise.resolve(); throw Error('rejected evaluation');",
    );
    f.write("dir/bad.mjs", "export const = 1;");
    f.write("dir/start.cjs", r#"
        const legacy = require('./legacy');
        module.exports = async () => {
            const a = import('./eager.mjs');
            const b = import('./eager.mjs');
            const [one, two] = await Promise.all([a, b]);
            if (one !== two || await one.self !== one || one.answer !== 42) throw Error('dynamic TLA/cache');
            if ((await import('./legacy.js')).default !== legacy || globalThis.loads !== 1) throw Error('shared CJS cache');
            if (await import('path') !== await import('node:path')) throw Error('builtin namespace cache');
            try { await import('./missing.mjs'); throw Error('not rejected'); }
            catch (error) { if (error.code !== 'ERR_MODULE_NOT_FOUND') throw error; }
            for (let i = 0; i < 2; i++) {
                try { await import('./failing.mjs'); throw Error('not rejected'); }
                catch (error) { if (error.message !== 'rejected evaluation') throw error; }
            }
            try { await import('./bad.mjs'); throw Error('not rejected'); }
            catch (error) { if (!(error instanceof SyntaxError)) throw error; }
            console.log('dynamic ok');
        };
    "#);
    f.write("main.js", "require('./dir/start.cjs')();");
    f.write(
        "main.mjs",
        "const { default: start } = await import('./dir/start.cjs'); await start();",
    );
    for entry in ["main.js", "main.mjs"] {
        let output = f.run(&[entry]);
        assert!(output.status.success(), "{}", stderr(&output));
        assert_eq!(stdout(&output), "dynamic ok\n");
    }
}

#[test]
fn global_and_process_have_node_type_tags() {
    Fixture::new().check(
        r#"
        const assert = require('node:assert');
        for (const [value, tag] of [[globalThis, 'global'], [process, 'process']]) {
          assert.strictEqual(Object.prototype.toString.call(value), '[object ' + tag + ']');
          const fake = Object.assign(Object.create(Object.getPrototypeOf(value)), value);
          assert.notDeepEqual(fake, value);
          assert.notDeepStrictEqual(fake, value);
        }
        "#,
    );
}

#[test]
fn esm_json_attributes_and_module_urls() {
    let f = Fixture::new();
    f.write("value.json", r#"{"answer":42}"#);
    f.write("counter.mjs", "export const marker = {};");
    f.write(
        "main.mjs",
        r#"
        import assert from 'node:assert/strict';
        import data from './value.json' with { type: 'json' };
        import { createRequire } from 'node:module';
        assert.equal(data, createRequire(import.meta.url)('./value.json'));
        assert.equal(data.answer, 42);
        await assert.rejects(import('./value.json'), { code: 'ERR_IMPORT_ATTRIBUTE_MISSING' });
        await assert.rejects(import('./value.json', { with: { type: 'other' } }), {
            code: 'ERR_IMPORT_ATTRIBUTE_UNSUPPORTED'
        });
        const one = await import('./counter.mjs?one');
        assert.equal(one, await import('./counter.mjs?one'));
        assert.notEqual(one.marker, (await import('./counter.mjs#two')).marker);
        assert.equal((await import('data:text/javascript,export%20default%2042')).default, 42);
    "#,
    );
    let output = f.run(&["main.mjs"]);
    assert!(output.status.success(), "{}", stderr(&output));
}

#[test]
fn synchronous_module_hooks_chain_and_load_sources() {
    let f = Fixture::new();
    f.write("main.cjs", r#"
        const assert = require('node:assert/strict');
        const { registerHooks } = require('node:module');
        const calls = [];
        const inner = registerHooks({
            resolve(id, context, next) {
                calls.push('inner ' + id);
                if (id.startsWith('virtual:')) return { url: id, shortCircuit: true };
                return next(id, context);
            },
            load(url, context, next) {
                switch (url) {
                    case 'virtual:esm': return { format: 'module', source: 'export const n = 42', shortCircuit: true };
                    case 'virtual:cjs': return { format: 'commonjs', source: 'exports.n = 42', shortCircuit: true };
                    case 'virtual:tla': return { format: 'module', source: 'await 0', shortCircuit: true };
                    case 'virtual:bad': return { format: 'commonjs', source: 42, shortCircuit: true };
                    default: return next(url, context);
                }
            }
        });
        const outer = registerHooks({
            resolve(id, context, next) {
                calls.push('outer ' + id);
                assert.ok(context.parentURL.endsWith('/main.cjs'));
                return next(id, context);
            }
        });
        assert.equal(require('virtual:esm').n, 42);
        assert.deepEqual(calls, ['outer virtual:esm', 'inner virtual:esm']);
        assert.equal(require('virtual:cjs').n, 42);
        assert.throws(() => require('virtual:tla'), { code: 'ERR_REQUIRE_ASYNC_MODULE' });
        assert.throws(() => require('virtual:bad'), { code: 'ERR_INVALID_RETURN_PROPERTY_VALUE' });
        outer[Symbol.dispose]();
        inner.deregister();
        assert.throws(() => require('virtual:cjs'), { code: 'MODULE_NOT_FOUND' });
    "#);
    let output = f.run(&["main.cjs"]);
    assert!(output.status.success(), "{}", stderr(&output));
}

#[test]
fn synchronous_load_hooks_run_before_typescript_entry_stripping() {
    let f = Fixture::new();
    f.write("package.json", r#"{"type":"module"}"#);
    f.write("hook.cjs", r#"
        const { registerHooks } = require('node:module');
        registerHooks({
            load(url, context, nextLoad) {
                const format = url.endsWith('/entry.ts') ? 'module' :
                    url.endsWith('/entry.cts') ? 'commonjs' : undefined;
                if (format === undefined) return nextLoad(url, context);
                console.log('load', format);
                return { format, source: 'console.log("hooked")', shortCircuit: true };
            },
        });
    "#);
    for (entry, format) in [("entry.ts", "module"), ("entry.cts", "commonjs")] {
        f.write(entry, "enum NeedsTransformation { Value }");
        let output = f.run(&["--require", "./hook.cjs", entry]);
        assert!(output.status.success(), "{}", stderr(&output));
        assert_eq!(stdout(&output), format!("load {format}\nhooked\n"));
    }
}

#[test]
fn synchronous_load_hooks_reload_ambiguous_typescript_es_module_entries() {
    let f = Fixture::new();
    f.write("entry.ts", "export const value: number = 42;");
    f.write("hook.cjs", r#"
        require('node:module').registerHooks({
            load(url, context, nextLoad) {
                if (!url.endsWith('/entry.ts')) return nextLoad(url, context);
                if (context.conditions.includes('require')) {
                    console.log('require load');
                    return nextLoad(url, context);
                }
                if (!context.conditions.includes('import')) throw Error('missing import condition');
                return {
                    format: 'module',
                    source: 'console.log("import load")',
                    shortCircuit: true,
                };
            },
        });
    "#);
    let output = f.run(&["--require", "./hook.cjs", "entry.ts"]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(stdout(&output), "require load\nimport load\n");
}

#[test]
fn synchronous_load_hooks_get_typescript_entry_conditions() {
    let f = Fixture::new();
    f.write("package.json", r#"{"type":"commonjs"}"#);
    f.write("hook.cjs", r#"
        const assert = require('node:assert/strict');
        require('node:module').registerHooks({
            load(url, context, nextLoad) {
                if (url.endsWith('/entry.cts') || url.endsWith('/entry.ts')) {
                    assert.ok(context.conditions.includes('require'));
                    assert.ok(!context.conditions.includes('import'));
                } else if (url.endsWith('/entry.mts')) {
                    assert.ok(context.conditions.includes('import'));
                    assert.ok(!context.conditions.includes('require'));
                }
                return nextLoad(url, context);
            },
        });
    "#);
    for entry in ["entry.cts", "entry.ts", "entry.mts"] {
        f.write(entry, "const value: number = 42; console.log(value);");
        let output = f.run(&["--require", "./hook.cjs", entry]);
        assert!(output.status.success(), "{}", stderr(&output));
        assert_eq!(stdout(&output), "42\n");
    }
}

#[test]
fn synchronous_load_hooks_can_return_typescript_sources() {
    let f = Fixture::new();
    f.write("hook.cjs", r#"
        require('node:module').registerHooks({
            load(url, context, nextLoad) {
                const format = url.endsWith('/entry.cts') ? 'commonjs-typescript' :
                    url.endsWith('/entry.mts') ? 'module-typescript' : undefined;
                if (format === undefined) return nextLoad(url, context);
                return {
                    format,
                    source: 'const value: number = 42; console.log(value);',
                    shortCircuit: true,
                };
            },
        });
    "#);
    for entry in ["entry.cts", "entry.mts"] {
        f.write(entry, "throw Error('original source ran');");
        let output = f.run(&["--require", "./hook.cjs", entry]);
        assert!(output.status.success(), "{}", stderr(&output));
        assert_eq!(stdout(&output), "42\n");
    }
}

#[test]
fn esm_named_imports_follow_commonjs_reexports() {
    let f = Fixture::new();
    f.write("entry.cjs", "module.exports = require('./middle.cjs');");
    f.write("middle.cjs", "module.exports = require('./impl.cjs');");
    f.write(
        "impl.cjs",
        "exports.answer = 42; if (false) module.exports = require('./entry.cjs');",
    );
    f.write(
        "main.mjs",
        "import { answer } from './entry.cjs'; if (answer !== 42) throw Error('reexport');",
    );
    let output = f.run(&["main.mjs"]);
    assert!(output.status.success(), "{}", stderr(&output));
}

#[test]
fn esm_commonjs_reexports_reuse_hook_source() {
    let f = Fixture::new();
    f.write("entry.cjs", "module.exports = require('./impl.cjs');");
    f.write("other.cjs", "module.exports = require('./impl.cjs');");
    f.write("impl.cjs", "throw new Error('load hook did not run');");
    f.write(
        "main.mjs",
        r#"
        import assert from 'node:assert/strict';
        import { registerHooks } from 'node:module';
        const url = new URL('./impl.cjs', import.meta.url).href;
        let loads = 0;
        registerHooks({
            resolve(name, context, next) {
                const result = next(name, context);
                return result.url === url ? { ...result, format: 'commonjs' } : result;
            },
            load(name, context, next) {
                if (name !== url) return next(name, context);
                const source = ++loads === 1 ? 'exports.answer = 42;' : 'exports.changed = true;';
                return { format: 'commonjs', source, shortCircuit: true };
            }
        });
        const { answer } = await import('./entry.cjs');
        assert.equal(answer, 42);
        assert.equal((await import('./other.cjs')).answer, 42);
        assert.equal(loads, 1);
        "#,
    );
    let output = f.run(&["main.mjs"]);
    assert!(output.status.success(), "{}", stderr(&output));
}

#[test]
fn esm_load_cache_distinguishes_import_types_for_one_url() {
    let f = Fixture::new();
    f.write(
        "main.mjs",
        r#"
        import assert from 'node:assert/strict';
        import { registerHooks } from 'node:module';
        const url = new URL('./dual.mjs', import.meta.url).href;
        let loads = 0;
        registerHooks({
            resolve(name, context, next) {
                return name === 'dual' ? { url, shortCircuit: true } : next(name, context);
            },
            load(name, context, next) {
                if (name !== url) return next(name, context);
                loads++;
                return context.importAttributes.type === 'json'
                    ? { format: 'json', source: '{"answer":42}', shortCircuit: true }
                    : { format: 'module', source: 'export default 9', shortCircuit: true };
            }
        });
        const js = await import('dual');
        const json = await import('dual', { with: { type: 'json' } });
        assert.equal(js.default, 9);
        assert.equal(json.default.answer, 42);
        assert.equal(await import('dual'), js);
        assert.equal(await import('dual', { with: { type: 'json' } }), json);
        assert.equal(loads, 2);
    "#,
    );
    let output = f.run(&["main.mjs"]);
    assert!(output.status.success(), "{}", stderr(&output));
}

#[test]
fn esm_json_and_commonjs_are_distinct_at_file_urls_with_queries() {
    let f = Fixture::new();
    f.write(
        "main.mjs",
        r#"
        import assert from 'node:assert/strict';
        import { registerHooks } from 'node:module';
        const url = new URL('./dual.cjs?hook', import.meta.url).href;
        registerHooks({
            resolve(name, context, next) {
                return name === 'dual' ? { url, shortCircuit: true } : next(name, context);
            },
            load(name, context, next) {
                if (name !== url) return next(name, context);
                return context.importAttributes?.type === 'json'
                    ? { format: 'json', source: '{"json":42}', shortCircuit: true }
                    : { format: 'commonjs', source: 'exports.answer = 9;', shortCircuit: true };
            }
        });
        const order = process.argv[2] === 'json-first' ? ['json', 'cjs'] : ['cjs', 'json'];
        for (const format of order) {
            if (format === 'json') {
                const ns = await import('dual', { with: { type: 'json' } });
                assert.deepEqual(ns.default, { json: 42 });
            } else {
                const ns = await import('dual');
                assert.deepEqual(ns.default, { answer: 9 });
                assert.equal(ns.answer, 9);
            }
        }
    "#,
    );
    for order in ["json-first", "cjs-first"] {
        let output = f.run(&["main.mjs", order]);
        assert!(output.status.success(), "{}", stderr(&output));
    }
}

#[test]
fn esm_data_urls_keep_query_text_in_module_source() {
    let f = Fixture::new();
    f.write(
        "main.mjs",
        r#"
        import assert from 'node:assert/strict';
        import result from 'data:text/javascript,export default true?42:0#ignored';
        import data from 'data:application/json,{"value":"a?b%23c"}#ignored' with { type: 'json' };
        assert.equal(result, 42);
        assert.equal(data.value, 'a?b#c');
    "#,
    );
    let output = f.run(&["main.mjs"]);
    assert!(output.status.success(), "{}", stderr(&output));
}

#[test]
fn esm_import_meta_is_bound_to_the_defining_module() {
    let f = Fixture::new();
    f.write(
        "nested # %/dep.mjs",
        "export const meta = import.meta; export const { resolve } = import.meta;",
    );
    f.write(
        "node_modules/sample/package.json",
        r#"{"exports":{"require":"./cjs.cjs","import":"./esm.mjs"}}"#,
    );
    f.write(
        "node_modules/sample/cjs.cjs",
        "throw Error('wrong condition');",
    );
    f.write(
        "node_modules/sample/esm.mjs",
        "throw Error('resolution loaded a module');",
    );
    f.write(
        "main.mjs",
        r#"
        import assert from 'node:assert/strict';
        import { dirname, join } from 'node:path';
        import { fileURLToPath, pathToFileURL } from 'node:url';
        import { meta, resolve } from './nested # %/dep.mjs';

        assert.strictEqual(Object.getPrototypeOf(import.meta), null);
        assert.strictEqual(import.meta, import.meta);
        assert.deepStrictEqual(Object.getOwnPropertyDescriptor(import.meta, 'url'), {
          value: pathToFileURL(process.argv[1]).href, writable: true, enumerable: true, configurable: true,
        });
        assert.strictEqual(import.meta.filename, process.argv[1]);
        assert.strictEqual(import.meta.dirname, dirname(process.argv[1]));
        assert.strictEqual(import.meta.main, true);
        assert.strictEqual(meta.main, false);
        assert.strictEqual(meta.filename, join(import.meta.dirname, 'nested # %', 'dep.mjs'));
        assert.strictEqual(meta.dirname, dirname(meta.filename));
        assert.strictEqual(fileURLToPath(meta.url), meta.filename);
        assert(meta.url.endsWith('/nested%20%23%20%25/dep.mjs'));
        assert.strictEqual(resolve.name, 'resolve');
        assert.strictEqual(resolve.length, 1);
        assert.throws(() => new resolve('./dep.mjs'), TypeError);
        assert.throws(() => resolve(Symbol()), TypeError);
        assert.throws(() => resolve('not-an-installed-package'), TypeError);
        assert.strictEqual(resolve({ toString: () => '../main.mjs' }), import.meta.url);
        assert.strictEqual(resolve('./not there?#part'), new URL('./not there?#part', meta.url).href);
        assert.strictEqual(resolve('/root/item'), new URL('/root/item', meta.url).href);
        assert.strictEqual(resolve('https://EXAMPLE.com/foo/../bar'), 'https://example.com/bar');
        assert.strictEqual(resolve('data:text/javascript,export{}'), 'data:text/javascript,export{}');
        assert.strictEqual(resolve('path'), 'node:path');
        assert.strictEqual(resolve('node:path'), 'node:path');
        assert.strictEqual(resolve('sample'), pathToFileURL(join(import.meta.dirname, 'node_modules/sample/esm.mjs')).href);
        assert.strictEqual((await import(import.meta.resolve('./nested%20%23%20%25/dep.mjs'))).meta, meta);
        meta.url = 'changed';
        assert.strictEqual(resolve('../main.mjs'), import.meta.url);
        console.log('import.meta ok');
        "#,
    );
    let output = f.run(&["main.mjs"]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(stdout(&output), "import.meta ok\n");

    f.write(
        "main.cjs",
        "import('./nested # %/dep.mjs').then(({ meta }) => console.log(meta.main));",
    );
    let output = f.run(&["main.cjs"]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(stdout(&output), "false\n");
}

#[test]
fn esm_errors_and_idle_top_level_await() {
    let f = Fixture::new();
    f.write("legacy.cjs", "throw Error('CJS evaluation failed');");
    f.write("dep.mjs", "export const present = 1;");
    for (source, expected, code) in [
        ("import './missing.mjs';", "Cannot import module", 1),
        (
            "import { missing } from './dep.mjs';",
            "does not provide an export",
            1,
        ),
        ("import './legacy.cjs';", "CJS evaluation failed", 1),
        (
            "await Promise.reject(Error('top-level error'));",
            "Error: top-level error",
            1,
        ),
        (
            "await new Promise(() => {});",
            "Unsettled top-level await",
            13,
        ),
    ] {
        f.write("main.mjs", source);
        let output = f.run(&["main.mjs"]);
        assert_eq!(output.status.code(), Some(code), "{}", stderr(&output));
        assert!(stderr(&output).contains(expected), "{}", stderr(&output));
    }
    f.write("main.js", "require('./dep.mjs');");
    let output = f.run(&["main.js"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(stderr(&output).contains("Unsupported module type"));
}

#[test]
fn filesystem_operations_across_sync_callbacks_and_promises() {
    let f = Fixture::new();
    let output = f.check(r#"
      const fs = require('node:fs');
      const p = require('node:fs/promises');
      const { pathToFileURL } = require('node:url');
      const { join } = require('node:path');
      const assert = require('node:assert/strict');
      (async () => {
        const dir = await p.mkdtemp('sample-');
        assert(dir.startsWith('sample-') && dir.length === 13);
        const file = join(dir, 'item');
        await p.writeFile(pathToFileURL(file), 'hello');
        let iterated = false;
        const chunks = (async function* () { iterated = true; yield 'replacement'; })();
        await assert.rejects(p.writeFile(file, chunks, { encoding: 'invalid' }), { code: 'ERR_UNKNOWN_ENCODING' });
        assert.strictEqual(iterated, false);
        assert.strictEqual(fs.readFileSync(file, 'utf8'), 'hello');
        const fd = fs.openSync(file, fs.constants.O_RDWR);
        const read = Buffer.alloc(5);
        assert.strictEqual(fs.readSync(fd, read, 1, 3, 1), 3);
        assert.strictEqual(read.toString('hex'), '00656c6c00');
        assert.strictEqual(fs.writeSync(fd, 'O', 4), 1);
        assert(fs.fstatSync(fd) instanceof fs.Stats);
        assert.strictEqual(fs.fstatSync(fd, { bigint: true }).size, 5n);
        fs.closeSync(fd);
        assert.throws(() => fs.fstatSync(fd), {code: 'EBADF', syscall: 'fstat'});
        const handle = await p.open(file, 'a+');
        await handle.appendFile('!');
        assert.strictEqual((await handle.stat()).size, 6);
        assert.strictEqual((await handle.stat({ bigint: true })).size, 6n);
        assert.strictEqual((await handle.read({position: 4, length: 2})).buffer.subarray(0, 2).toString(), 'O!');
        await handle.sync();
        await handle.close();
        await new Promise((resolve, reject) => fs.readFile(file, 'utf8', (err, data) => {
          if (err) return reject(err);
          assert.strictEqual(data, 'hellO!');
          resolve();
        }));
        await p.truncate(file, 5);
        await p.utimes(file, 100, new Date(200000));
        assert.strictEqual((await p.stat(file)).mtimeMs, 200000);
        assert.strictEqual((await p.stat(file, { bigint: true })).mtimeMs, 200000n);
        await p.access(file, fs.constants.R_OK);
        await p.chmod(file, '600');
        if (process.platform !== 'win32') assert.strictEqual(fs.statSync(file).mode & 0o777, 0o600);
        const [dirent] = await p.readdir(dir, {withFileTypes: true});
        assert(dirent instanceof fs.Dirent && dirent.isFile());
        const entries = [];
        for await (const entry of await p.opendir(dir)) entries.push(entry.name);
        assert.deepStrictEqual(entries, ['item']);
        if (process.platform !== 'win32') {
          const link = join(dir, 'link');
          fs.symlinkSync('item', link);
          assert(fs.lstatSync(link).isSymbolicLink());
          assert(fs.lstatSync(link, { bigint: true }).isSymbolicLink());
          assert.strictEqual(fs.readlinkSync(link), 'item');
          assert.strictEqual(fs.realpathSync(link), fs.realpathSync(file));
          await p.unlink(link);
        }
        assert.throws(() => fs.copyFileSync(file, file), {code: 'EINVAL'});
        await p.copyFile(file, join(dir, 'copy'));
        await p.rename(join(dir, 'copy'), join(dir, 'next'));
        await p.cp(dir, dir + '-copy', {recursive: true});
        assert.strictEqual(fs.readFileSync(join(dir + '-copy', 'next'), 'utf8'), 'hellO');
        await p.rm(dir, {recursive: true});
        await p.rm(dir + '-copy', {recursive: true});
        await p.mkdir(dir);
        await p.rmdir(dir);
        await p.rm(dir, {force: true});
        try {
          await p.stat(file);
          throw Error('missing error');
        } catch (error) {
          assert.strictEqual(error.code, 'ENOENT');
          assert.strictEqual(error.errno, -2);
          assert.strictEqual(error.syscall, 'stat');
          assert.strictEqual(error.path, file);
        }
        console.log('filesystem ops ok');
      })();
    "#);
    assert_eq!(stdout(&output), "filesystem ops ok\n");
}

#[test]
#[cfg(unix)]
fn filesystem_cp_does_not_follow_destination_symlinks() {
    let f = Fixture::new();
    f.check(
        r#"
      const fs = require('node:fs');
      const assert = require('node:assert/strict');
      fs.writeFileSync('source', 'new');
      fs.writeFileSync('target', 'old');
      fs.symlinkSync('target', 'dest');
      fs.cpSync('source', 'dest');
      assert.strictEqual(fs.lstatSync('dest').isFile(), true);
      assert.strictEqual(fs.readFileSync('dest', 'utf8'), 'new');
      assert.strictEqual(fs.readFileSync('target', 'utf8'), 'old');
      fs.mkdirSync('source-dir');
      fs.writeFileSync('source-dir/child', 'value');
      fs.mkdirSync('target-dir');
      fs.symlinkSync('target-dir', 'dest-dir');
      assert.throws(() => fs.cpSync('source-dir', 'dest-dir', { recursive: true }), { code: 'ENOTDIR' });
      assert.strictEqual(fs.lstatSync('dest-dir').isSymbolicLink(), true);
      assert.strictEqual(fs.existsSync('target-dir/child'), false);
    "#,
    );
}

#[test]
fn filesystem_filtered_cp_normalizes_child_filter_paths() {
    let f = Fixture::new();
    f.check(
        r#"
      const fs = require('node:fs');
      const { join } = require('node:path');
      const assert = require('node:assert/strict');
      fs.mkdirSync('source');
      fs.writeFileSync('source/entry', 'content');
      (async () => {
        for (const [copy, dest] of [[fs.cpSync, 'sync-copy'], [fs.promises.cp, 'async-copy']]) {
          const calls = [];
          await copy('./source', './' + dest, {
            recursive: true,
            filter(src, dst) { calls.push([src, dst]); return true; }
          });
          assert.deepStrictEqual(calls, [
            ['./source', './' + dest],
            [join('source', 'entry'), join(dest, 'entry')],
          ]);
        }
      })();
    "#,
    );
}

#[test]
#[cfg(unix)]
fn filesystem_filtered_cp_preserves_symlink_path_components() {
    let f = Fixture::new();
    f.check(
        r#"
      const fs = require('node:fs');
      const assert = require('node:assert/strict');
      fs.mkdirSync('data/nested', { recursive: true });
      fs.symlinkSync('data/nested', 'link');
      fs.writeFileSync('data/entry', 'content');
      const options = { recursive: true, filter: () => true };
      (async () => {
        fs.cpSync('link/..', 'sync-copy', options);
        await fs.promises.cp('link/..', 'async-copy', options);
        for (const dir of ['sync-copy', 'async-copy']) {
          assert.strictEqual(fs.readFileSync(dir + '/entry', 'utf8'), 'content');
        }
        console.log('copy ok');
      })();
    "#,
    );
}

#[test]
#[cfg(unix)]
fn filesystem_cp_preserves_destination_symlink_if_source_is_unreadable() {
    use std::os::unix::fs::PermissionsExt;

    let f = Fixture::new();
    f.write("source", "new");
    let source = f.0.join("source");
    fs::set_permissions(&source, fs::Permissions::from_mode(0o000)).unwrap();
    let Err(error) = fs::File::open(source) else {
        return;
    };
    assert_eq!(error.kind(), std::io::ErrorKind::PermissionDenied);
    f.check(
        r#"
      const fs = require('node:fs');
      const assert = require('node:assert/strict');
      fs.writeFileSync('target', 'old');
      fs.symlinkSync('target', 'dest');
      assert.throws(() => fs.cpSync('source', 'dest'), { code: 'EACCES' });
      assert.strictEqual(fs.readlinkSync('dest'), 'target');
      assert.strictEqual(fs.readFileSync('dest', 'utf8'), 'old');
    "#,
    );
}

#[test]
#[cfg(unix)]
fn filesystem_cp_symlink_onto_itself_preserves_the_link() {
    let f = Fixture::new();
    f.check(
        r#"
      const fs = require('node:fs');
      const assert = require('node:assert/strict');
      fs.symlinkSync('missing-target', 'link');
      for (const dest of ['link', './link']) {
        assert.throws(() => fs.cpSync('link', dest), { code: 'EINVAL' });
        assert.strictEqual(fs.readlinkSync('link'), 'missing-target');
      }
    "#,
    );
}

#[test]
#[cfg(unix)]
fn child_process_stdio_works_with_streams() {
    let output = Fixture::new().check(
        r#"
      const assert = require('node:assert/strict');
      const { spawn, exec } = require('node:child_process');
      const { Readable, Writable } = require('node:stream');
      const { pipeline } = require('node:stream/promises');
      const { once } = require('node:events');
      (async () => {
        const child = spawn('/bin/cat');
        assert(child.stdout instanceof Readable);
        assert(child.stdin instanceof Writable);
        const closed = once(child, 'close');
        const send = pipeline(Readable.from(Array.from({length: 32}, () => Buffer.alloc(32768, 65))), child.stdin);
        child.stdout.pause();
        await new Promise(resolve => setTimeout(resolve, 20));
        assert(child.stdout.readableLength <= child.stdout.readableHighWaterMark + 65536);
        let size = 0;
        for await (const data of child.stdout) {
          assert(data.every(value => value === 65));
          size += data.length;
        }
        await send;
        assert.strictEqual(size, 1024 * 1024);
        assert.deepStrictEqual(await closed, [0, null]);
        await new Promise((resolve, reject) => {
          const command = exec('echo callback', (error, out) => {
            if (error) return reject(error);
            assert.strictEqual(out, 'callback\n');
            resolve();
          });
          command.stdout.setEncoding('utf8');
        });
        console.log('child stdio ok');
      })();
    "#,
    );
    assert_eq!(stdout(&output), "child stdio ok\n");
}

#[test]
fn node_streams_backpressure_composition_and_decoding() {
    let output = Fixture::new().check(
        r#"
      const assert = require('node:assert/strict');
      const { Readable, Writable, Duplex, Transform, PassThrough, pipeline, finished } = require('node:stream');
      const promises = require('node:stream/promises');
      const { StringDecoder } = require('node:string_decoder');
      (async () => {
        const output = [];
        const sink = new Writable({
          objectMode: true, highWaterMark: 1,
          write(value, encoding, callback) { setImmediate(() => { output.push(value); callback(); }); }
        });
        const map = new Transform({ objectMode: true, transform(value, encoding, cb) { cb(null, value.n * 2); } });
        const pass = new PassThrough({ objectMode: true });
        assert(pass instanceof Duplex);
        assert(pass instanceof Readable);
        assert(pass instanceof Writable);
        let drains = 0;
        sink.on('drain', () => drains++);
        const finishedSink = new Promise((resolve, reject) => finished(sink, error => error ? reject(error) : resolve()));
        await new Promise((resolve, reject) => {
          pipeline(Readable.from([{ n: 1 }, { n: 2 }, { n: 3 }]), map, pass, sink, error => error ? reject(error) : resolve());
        });
        await finishedSink;
        assert(drains > 0);
        assert.deepStrictEqual(output, [2, 4, 6]);
        const broken = new Transform({ transform(chunk, encoding, callback) { callback(new Error('broken')); } });
        await assert.rejects(promises.pipeline(Readable.from([Buffer.from('x')]), broken,
          new Writable({ write(chunk, encoding, callback) { callback(); } })), /broken/);
        const pass2 = new PassThrough();
        const completed = promises.finished(pass2);
        pass2.resume();
        pass2.end('done');
        await completed;
        for (const encoding of ['utf8', 'utf16le', 'base64', 'base64url']) {
          const decoder = new StringDecoder(encoding);
          const input = Buffer.from('💩e', encoding === 'utf16le' ? encoding : 'utf8');
          let decoded = '';
          for (let i = 0; i < input.length; i++) decoded += decoder.write(input.subarray(i, i + 1));
          assert.strictEqual(decoded + decoder.end(), input.toString(encoding));
        }
        const decoder = new StringDecoder('utf8');
        assert.strictEqual(decoder.write(Uint8Array.of(0xf0, 0x9f)), '');
        assert.strictEqual(decoder.end(), '�');
        assert.strictEqual(decoder.end(new DataView(Uint8Array.of(65).buffer)), 'A');
        for (const bytes of [[0xe0, 0x80, 65], [0xed, 0xa0, 65], [0xf4, 0x90, 0x80, 65], [0xe1, 0x80, 65]]) {
          const input = Buffer.from(bytes);
          for (let i = 1; i < input.length; i++) {
            assert.strictEqual(decoder.write(input.subarray(0, i)) + decoder.end(input.subarray(i)),
              input.toString('utf8'));
          }
        }
        console.log('streams and decoder ok');
      })();
    "#,
    );
    assert_eq!(stdout(&output), "streams and decoder ok\n");
}

#[test]
fn native_crypto_and_zlib_support_sync_callback_and_stream_forms() {
    let output = Fixture::new().check(
        r#"
      const assert = require('node:assert/strict');
      const crypto = require('node:crypto');
      const zlib = require('node:zlib');
      const { Readable, Writable } = require('node:stream');
      const { pipeline } = require('node:stream/promises');
      const { promisify } = require('node:util');
      (async () => {
        for (const [name, expected] of Object.entries({
          md5: '900150983cd24fb0d6963f7d28e17f72',
          sha1: 'a9993e364706816aba3e25717850c26c9cd0d89d',
          sha256: 'ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad',
          sha512: 'ddaf35a193617abacc417349ae20413112e6fa4e89a97ea20a9eeee64b55d39a2192992a274fc1a836ba3c23a3feebbd454d4423643ce80e2a9ac94fa54ca49f',
        })) {
          const hash = crypto.createHash(name);
          assert.strictEqual(hash.update('a').update(Buffer.from('bc')).digest('hex'), expected);
          assert.throws(() => hash.update('z'), { code: 'ERR_CRYPTO_HASH_FINALIZED' });
        }
        const hmac = crypto.createHmac('sha256', 'key');
        assert.strictEqual(hmac.update('The quick brown fox jumps over the lazy dog').digest('hex'),
          'f7bc83f430538424b13298e6aa6fb143ef4d59a14946175997479dbc2d1a3cd8');
        assert.strictEqual(crypto.pbkdf2Sync('password', 'salt', 1, 20, 'sha1').toString('hex'),
          '0c60c80f961f0e71f3a9b524af6012062fe037a6');
        assert.strictEqual((await promisify(crypto.scrypt)('', '', 64, { N: 16, r: 1, p: 1 })).toString('hex'),
          '77d6576238657b203b19ca42c18a0497f16b4844e3074ae8dfdffa3fede21442fcd0069ded0948f8326a753a0fc81f17e8d3e0fb2e0d3628cf35e20c38d18906');
        assert.strictEqual(crypto.timingSafeEqual(Buffer.from('foo'), Buffer.from('foo')), true);
        assert.strictEqual(crypto.timingSafeEqual(new DataView(Uint8Array.of(1).buffer), Uint8Array.of(0)), false);
        assert.throws(() => crypto.timingSafeEqual(Buffer.alloc(1), Buffer.alloc(2)),
          { code: 'ERR_CRYPTO_TIMING_SAFE_EQUAL_LENGTH' });
        assert.strictEqual((await promisify(crypto.randomBytes)(16)).length, 16);
        assert.strictEqual(await promisify(crypto.randomInt)(-1, 0), -1);
        assert.match(crypto.randomUUID(), /^[\da-f]{8}-[\da-f]{4}-4[\da-f]{3}-[89ab][\da-f]{3}-[\da-f]{12}$/);
        const bytes = new Uint8Array(4);
        assert.strictEqual(crypto.webcrypto.getRandomValues(bytes), bytes);
        assert.strictEqual(crypto.webcrypto, globalThis.crypto);
        const input = Buffer.from('hello compression '.repeat(100));
        assert.strictEqual(zlib.inflateSync(zlib.deflateSync(input)).toString(), input.toString());
        const compressed = await promisify(zlib.gzip)(input);
        assert.strictEqual((await promisify(zlib.gunzip)(compressed)).toString(), input.toString());
        assert.throws(() => zlib.gunzipSync(compressed.subarray(0, -2)), { code: 'Z_BUF_ERROR' });
        assert.throws(() => zlib.gunzipSync(compressed, { maxOutputLength: 10 }), { code: 'ERR_BUFFER_TOO_LARGE' });
        const pieces = [];
        await pipeline(Readable.from([input.subarray(0, 10), input.subarray(10)]),
          zlib.createGzip(), zlib.createGunzip(),
          new Writable({ write(chunk, encoding, callback) { pieces.push(chunk); callback(); } }));
        assert.deepStrictEqual(Buffer.concat(pieces), input);
        const deflated = zlib.deflateSync(input);
        const inflate = zlib.createInflate();
        const pending = [];
        inflate.on('data', chunk => pending.push(chunk));
        const ended = require('node:stream/promises').finished(inflate);
        await new Promise((resolve, reject) => inflate.write(deflated.subarray(0, -4),
          error => error ? reject(error) : resolve()));
        assert.deepStrictEqual(Buffer.concat(pending), input);
        inflate.end(deflated.subarray(-4));
        await ended;
        const reason = new Error('already aborted');
        const options = { signal: AbortSignal.abort(reason) };
        const aborted = [zlib.createGzip(options), crypto.createHash('sha256', options),
          crypto.createHmac('sha256', 'key', options)];
        const errors = await Promise.all(aborted.map(stream => new Promise(resolve => stream.on('error', resolve))));
        for (const error of errors) {
          assert.strictEqual(error.name, 'AbortError');
          assert.strictEqual(error.code, 'ABORT_ERR');
          assert.strictEqual(error.cause, reason);
        }
        for (const [stream, expected] of [
          [aborted[1], 'ca978112ca1bbdcafac231b39a23dc4da786eff8147c4e72b9807785afee48bb'],
          [aborted[2], '780c3db4ce3de5b9e55816fba98f590631d96c075271b26976238d5f4444219b'],
        ]) {
          assert.strictEqual(stream.destroyed, true);
          assert.strictEqual(stream.update('a').digest('hex'), expected);
        }
        console.log('crypto and compression ok');
      })();
    "#,
    );
    assert_eq!(stdout(&output), "crypto and compression ok\n");
}

#[test]
fn web_crypto_supports_aes_gcm_and_digests() {
    let output = Fixture::new().check(
        r#"
      const assert = require('node:assert/strict');
      const { subtle } = globalThis.crypto;
      assert.strictEqual(subtle, require('node:crypto').subtle);
      assert.ok(subtle instanceof SubtleCrypto);
      assert.strictEqual(Object.getOwnPropertyDescriptor(globalThis, 'CryptoKey').enumerable, false);
      assert.strictEqual(Object.getOwnPropertyDescriptor(globalThis, 'SubtleCrypto').enumerable, false);
      (async () => {
        await assert.rejects(subtle.generateKey('AES-GCM', true, ['encrypt']), TypeError);
        const hex = bytes => Buffer.from(bytes).toString('hex');
        const key = await subtle.generateKey({ name: 'aes-gcm', length: 256 }, true, ['encrypt', 'decrypt']);
        assert.ok(key instanceof CryptoKey);
        assert.strictEqual(key.type, 'secret');
        assert.deepStrictEqual(key.algorithm, { name: 'AES-GCM', length: 256 });
        assert.deepStrictEqual(key.usages, ['encrypt', 'decrypt']);
        assert.strictEqual(key.extractable, true);
        assert.strictEqual((await subtle.exportKey('raw', key)).byteLength, 32);
        const data = Uint8Array.of(99, 97, 98, 99, 99).subarray(1, 4);
        assert.strictEqual(hex(await subtle.digest({ name: 'sha-256' }, data)),
          'ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad');
        const iv = new Uint8Array(12);
        const rawKey = new Uint8Array(16);
        const imported = await subtle.importKey('raw', rawKey, 'AES-GCM', true, ['encrypt']);
        rawKey.fill(1);
        const exported = new Uint8Array(await subtle.exportKey('raw', imported));
        assert.deepStrictEqual(exported, new Uint8Array(16));
        exported.fill(2);
        const cipherText = await subtle.encrypt({ name: 'AES-GCM', iv }, imported, new Uint8Array());
        assert.strictEqual(hex(cipherText), '58e2fccefa7e3061367f1d57a4e7455a');
        await assert.rejects(subtle.decrypt({ name: 'AES-GCM', iv }, imported, cipherText), { name: 'InvalidAccessError' });
        const privateKey = await subtle.importKey('raw', new Uint8Array(16), 'AES-GCM', false, ['decrypt']);
        assert.strictEqual((await subtle.decrypt({ name: 'AES-GCM', iv }, privateKey, cipherText)).byteLength, 0);
        await assert.rejects(subtle.exportKey('raw', privateKey), { name: 'InvalidAccessError' });
        const params = { name: 'AES-GCM', iv, additionalData: Uint8Array.of(42), tagLength: 128 };
        const encrypted = await subtle.encrypt(params, key, data);
        assert.deepStrictEqual(new Uint8Array(await subtle.decrypt(params, key, encrypted)), data);
        await assert.rejects(subtle.decrypt({ ...params, additionalData: Uint8Array.of(0) }, key, encrypted), { name: 'OperationError' });
        console.log('web crypto ok');
      })();
    "#,
    );
    assert_eq!(stdout(&output), "web crypto ok\n");
}

#[test]
fn web_crypto_never_iterates_private_key_arguments_in_js() {
    let output = Fixture::new().check(
        r#"
      const assert = require('node:assert/strict');
      const { subtle } = crypto;
      (async () => {
        const key = await subtle.generateKey({ name: 'AES-GCM', length: 128 }, false, ['encrypt']);
        const iterator = Array.prototype[Symbol.iterator];
        let observed = false;
        Array.prototype[Symbol.iterator] = function () {
          if (this.length === 5 && this[0] === true && this[1] instanceof Uint8Array &&
              this[1].length === 16 && this[2] instanceof Uint8Array && this[2].length === 12) {
            observed = true;
          }
          return iterator.call(this);
        };
        try {
          await subtle.encrypt({ name: 'AES-GCM', iv: new Uint8Array(12) }, key, new Uint8Array());
        } finally {
          Array.prototype[Symbol.iterator] = iterator;
        }
        assert.strictEqual(observed, false);
        console.log('private key stayed internal');
      })();
    "#,
    );
    assert_eq!(stdout(&output), "private key stayed internal\n");
}

#[test]
fn web_crypto_private_material_is_not_thenable() {
    let output = Fixture::new().check(
        r#"
      const assert = require('node:assert/strict');
      const { subtle } = crypto;
      (async () => {
        const base = await subtle.importKey('raw', Uint8Array.of(1), 'HKDF', false, ['deriveKey']);
        const params = { name: 'HKDF', salt: new Uint8Array(), info: new Uint8Array(), hash: 'SHA-256' };
        const aes = { name: 'AES-GCM', length: 128 };
        const cipher = { name: 'AES-GCM', iv: new Uint8Array(12) };
        const wrapping = await subtle.generateKey(aes, false, ['wrapKey', 'unwrapKey']);
        const wrapped = await subtle.wrapKey('raw', await subtle.generateKey(aes, true, ['encrypt']), wrapping, cipher);
        const kem = 'ML-KEM-512';
        const { publicKey, privateKey } = await subtle.generateKey(kem, false, ['encapsulateKey', 'decapsulateKey']);
        let lookups = 0;
        Object.defineProperty(Uint8Array.prototype, 'then', {
          configurable: true,
          get() { lookups++; return undefined; }
        });
        Object.defineProperty(ArrayBuffer.prototype, 'then', {
          configurable: true,
          get() { lookups++; return undefined; }
        });
        Object.defineProperty(Object.prototype, 'then', {
          configurable: true,
          get() { if (this.sharedKey instanceof Uint8Array) lookups++; }
        });
        try {
          await subtle.generateKey('Ed25519', false, ['sign']);
          await subtle.deriveKey(params, base, aes, false, ['encrypt']);
          await subtle.unwrapKey('raw', wrapped, wrapping, cipher, aes, false, ['encrypt']);
          const { ciphertext } = await subtle.encapsulateKey(kem, publicKey, 'AES-GCM', false, ['encrypt']);
          await subtle.decapsulateKey(kem, privateKey, ciphertext, 'AES-GCM', false, ['decrypt']);
        } finally {
          delete Uint8Array.prototype.then;
          delete ArrayBuffer.prototype.then;
          delete Object.prototype.then;
        }
        assert.equal(lookups, 0);
        console.log('private material stayed internal');
      })();
    "#,
    );
    assert_eq!(stdout(&output), "private material stayed internal\n");
}

#[test]
fn web_crypto_keys_survive_structured_clone_and_message_port() {
    let output = Fixture::new().check(
        r#"
      const assert = require('node:assert/strict');
      const { once } = require('node:events');
      const { MessageChannel } = require('node:worker_threads');
      const { subtle } = crypto;
      (async () => {
        const key = await subtle.generateKey({ name: 'AES-GCM', length: 256 }, false, ['encrypt', 'decrypt']);
        key.expando = 'not cloned';
        const input = { keys: [key, key] };
        input.self = input;
        const cloned = structuredClone(input);
        assert.strictEqual(cloned.self, cloned);
        const [first, second] = cloned.keys;
        assert.ok(first instanceof CryptoKey);
        assert.notStrictEqual(first, key);
        assert.strictEqual(first, second);
        assert.strictEqual(first.expando, undefined);
        assert.deepStrictEqual(first.algorithm, key.algorithm);
        assert.deepStrictEqual(first.usages, key.usages);
        assert.strictEqual(first.extractable, false);
        await assert.rejects(subtle.exportKey('raw', first), { name: 'InvalidAccessError' });
        const { port1, port2 } = new MessageChannel();
        const message = once(port2, 'message');
        port1.postMessage({ key: first });
        const [{ key: received }] = await message;
        assert.ok(received instanceof CryptoKey);
        assert.notStrictEqual(received, first);
        await assert.rejects(subtle.exportKey('raw', received), { name: 'InvalidAccessError' });
        const params = { name: 'AES-GCM', iv: new Uint8Array(12) };
        const ciphertext = await subtle.encrypt(params, received, Uint8Array.of(42));
        assert.deepStrictEqual(new Uint8Array(await subtle.decrypt(params, key, ciphertext)), Uint8Array.of(42));
        port1.close();
        port2.close();
        console.log('CryptoKey cloned without exporting');
      })();
    "#,
    );
    assert_eq!(stdout(&output), "CryptoKey cloned without exporting\n");
}

#[test]
fn web_crypto_symmetric_keys_and_derivation() {
    let output = Fixture::new().check(
        r#"
      const assert = require('node:assert/strict');
      const { webcrypto } = require('node:crypto');
      assert.strictEqual(webcrypto, crypto);
      assert.ok(crypto instanceof Crypto);
      assert.match(crypto.randomUUID(), /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/);
      const hex = data => Buffer.from(data).toString('hex');
      const { subtle } = crypto;
      (async () => {
        const partial = await subtle.importKey('raw', Uint8Array.of(255),
          { name: 'HMAC', hash: 'SHA-256', length: 1 }, true, ['sign']);
        assert.deepStrictEqual(new Uint8Array(await subtle.exportKey('raw', partial)), Uint8Array.of(128));
        const reordered = await subtle.generateKey({ name: 'HMAC', hash: 'SHA-256' }, true, ['verify', 'sign', 'verify']);
        assert.deepStrictEqual(reordered.usages, ['sign', 'verify']);
        assert.deepStrictEqual((await subtle.exportKey('jwk', reordered)).key_ops, ['sign', 'verify']);
        const hkdf = await subtle.importKey('raw', Buffer.alloc(22, 0x0b), 'HKDF', false, ['deriveKey', 'deriveBits']);
        const params = { name: 'hkdf', hash: 'SHA-256', salt: Buffer.from('000102030405060708090a0b0c', 'hex'),
          info: Buffer.from('f0f1f2f3f4f5f6f7f8f9', 'hex') };
        assert.strictEqual(hex(await subtle.deriveBits(params, hkdf, 336)),
          '3cb25f25faacd57a90434f64d0362f2a2d2d0a90cf1a5a4c5db02d56ecc4c5bf34007208d5b887185865');
        await assert.rejects(subtle.exportKey('raw', hkdf), { name: 'NotSupportedError' });
        const pw = await subtle.importKey('raw', Buffer.from('password'), 'PBKDF2', false, ['deriveBits']);
        assert.strictEqual(hex(await subtle.deriveBits({ name: 'PBKDF2', hash: 'SHA-256',
          salt: Buffer.from('salt'), iterations: 2 }, pw, 256)),
          'ae4d0c95af6b46d32d0adff928f06dd02a303f8ef3c251dfd6e2d85a95474c43');
        const aes = await subtle.deriveKey(params, hkdf, { name: 'AES-CBC', length: 192 }, true, ['encrypt', 'decrypt']);
        const msg = Buffer.from('web crypto');
        const cbc = { name: 'AES-CBC', iv: new Uint8Array(16) };
        assert.strictEqual(hex(await subtle.decrypt(cbc, aes, await subtle.encrypt(cbc, aes, msg))), hex(msg));
        const kek = await subtle.importKey('raw', Buffer.from('000102030405060708090a0b0c0d0e0f', 'hex'),
          'AES-KW', false, ['wrapKey', 'unwrapKey']);
        const kek192 = await subtle.generateKey({ name: 'AES-KW', length: 192 }, false, ['wrapKey', 'unwrapKey']);
        const key = await subtle.importKey('raw', Buffer.from('00112233445566778899aabbccddeeff', 'hex'),
          'AES-GCM', true, ['encrypt']);
        const wrapped = await subtle.wrapKey('raw', key, kek, 'AES-KW');
        assert.strictEqual(hex(wrapped), '1fa68b0a8112b447aef34bd8fb5a7b829d3e862371d2cfe5');
        const wrapped192 = await subtle.wrapKey('raw', key, kek192, 'AES-KW');
        const unwrapped = await subtle.unwrapKey('raw', wrapped192, kek192, 'AES-KW', 'AES-GCM', true, ['encrypt']);
        assert.deepStrictEqual(await subtle.exportKey('jwk', unwrapped), await subtle.exportKey('jwk', key));
        const hmac = await subtle.importKey('raw', Buffer.alloc(20, 0x0b),
          { name: 'HMAC', hash: 'SHA-256' }, false, ['sign', 'verify']);
        const hi = Buffer.from('Hi There');
        const sig = await subtle.sign('HMAC', hmac, hi);
        assert.strictEqual(hex(sig), 'b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7');
        assert.strictEqual(await subtle.verify('HMAC', hmac, sig, hi), true);
        assert.strictEqual(await subtle.verify('HMAC', hmac, sig, msg), false);
        console.log('symmetric Web Crypto ok');
      })();
    "#,
    );
    assert_eq!(stdout(&output), "symmetric Web Crypto ok\n");
}

#[test]
fn web_crypto_rsa_does_not_round_modulus_length() {
    let output = Fixture::new().check(
        r#"
      const assert = require('node:assert/strict');
      (async () => {
        await assert.rejects(crypto.subtle.generateKey({
          name: 'RSA-PSS', hash: 'SHA-256', modulusLength: 1025,
          publicExponent: Uint8Array.of(1, 0, 1),
        }, false, ['sign']), { name: 'OperationError' });
        console.log('RSA modulus length preserved');
      })();
    "#,
    );
    assert_eq!(stdout(&output), "RSA modulus length preserved\n");
}

#[test]
fn web_crypto_asymmetric_formats_signatures_and_agreement() {
    let output = Fixture::new().check(
        r#"
      const assert = require('node:assert/strict');
      const { subtle } = crypto;
      const msg = Uint8Array.of(11, 23, 42);
      (async () => {
        for (const alg of [
          { name: 'Ed25519' },
          { name: 'Ed448', context: Uint8Array.of(1, 2, 3) },
          { name: 'ECDSA', namedCurve: 'P-256', hash: 'SHA-256' },
          { name: 'ECDSA', namedCurve: 'P-384', hash: 'SHA-384' },
          { name: 'ECDSA', namedCurve: 'P-521', hash: 'SHA-512' },
          { name: 'RSA-PSS', hash: 'SHA-256', modulusLength: 1024, publicExponent: Uint8Array.of(1, 0, 1), saltLength: 24 },
          { name: 'RSA-PSS', hash: 'SHA-1', modulusLength: 1024, publicExponent: Uint8Array.of(1, 0, 1), saltLength: 20 },
          { name: 'RSASSA-PKCS1-v1_5', hash: 'SHA-256', modulusLength: 1024, publicExponent: Uint8Array.of(3) },
        ]) {
          const { privateKey, publicKey } = await subtle.generateKey(alg, true, ['sign', 'verify']);
          const spki = await subtle.exportKey('spki', publicKey);
          const pkcs8 = await subtle.exportKey('pkcs8', privateKey);
          const jwk = await subtle.exportKey('jwk', privateKey);
          if (alg.name === 'RSA-PSS' && alg.hash === 'SHA-1') {
            assert.equal(jwk.alg, 'PS1');
            await assert.rejects(subtle.importKey('jwk', { ...jwk, alg: 'PS256' }, alg, false, ['sign']),
              { name: 'DataError' });
          }
          assert.equal(publicKey.type, 'public');
          assert.equal(privateKey.type, 'private');
          const signer = await subtle.importKey('jwk', jwk, alg, false, ['sign']);
          const verifier = await subtle.importKey('spki', spki, alg, true, ['verify']);
          const sig = await subtle.sign(alg, structuredClone(signer), msg);
          assert.strictEqual(await subtle.verify(alg, verifier, sig, msg), true);
          if (alg.name === 'Ed448') {
            const raw = await subtle.exportKey('raw', publicKey);
            const imported = await subtle.importKey('raw', raw, alg, true, ['verify']);
            assert.strictEqual(await subtle.verify(alg, imported, sig, msg), true);
            assert.strictEqual(await subtle.verify('Ed448', imported, sig, msg), false);
            await assert.rejects(subtle.sign({ name: 'Ed448', context: new Uint8Array(256) }, signer, msg),
              { name: 'OperationError' });
          }
          assert.strictEqual(await subtle.verify(alg, publicKey, sig, Uint8Array.of(0)), false);
          await assert.rejects(subtle.sign(alg, verifier, msg), { name: 'InvalidAccessError' });
          assert.deepStrictEqual(await subtle.exportKey('jwk', await subtle.importKey('pkcs8', pkcs8, alg, true, ['sign'])), jwk);
          assert.strictEqual(Reflect.ownKeys(signer).length, 0);
          assert.strictEqual(signer.algorithm, signer.algorithm);
          assert.strictEqual(signer.usages, signer.usages);
        }
        const identity = new Uint8Array(32);
        identity[0] = 1;
        const smallOrderKey = await subtle.importKey('raw', identity, 'Ed25519', false, ['verify']);
        const smallOrderSignature = new Uint8Array(64);
        smallOrderSignature.set(identity);
        assert.strictEqual(await subtle.verify('Ed25519', smallOrderKey, smallOrderSignature, msg), false);
        for (const alg of [{ name: 'X25519' }, { name: 'X448' }, ...['P-256', 'P-384', 'P-521'].map(namedCurve => ({ name: 'ECDH', namedCurve }))]) {
          const a = await subtle.generateKey(alg, false, ['deriveBits']);
          const b = await subtle.generateKey(alg, false, ['deriveBits']);
          const publicRaw = await subtle.exportKey('raw', b.publicKey);
          const publicB = await subtle.importKey('raw', publicRaw, alg, true, []);
          assert.deepStrictEqual(await subtle.deriveBits({ ...alg, public: publicB }, a.privateKey),
            await subtle.deriveBits({ ...alg, public: a.publicKey }, b.privateKey));
          if (alg.name === 'X448') {
            const lowOrder = await subtle.importKey('raw', new Uint8Array(56), alg, false, []);
            await assert.rejects(subtle.deriveBits({ ...alg, public: lowOrder }, a.privateKey),
              { name: 'OperationError' });
          }
        }
        const oaep = { name: 'RSA-OAEP', hash: 'SHA-256', modulusLength: 1024, publicExponent: Uint8Array.of(1, 0, 1) };
        const keys = await subtle.generateKey(oaep, false, ['encrypt', 'decrypt']);
        oaep.label = Uint8Array.of(7, 9);
        const encrypted = await subtle.encrypt(oaep, keys.publicKey, msg);
        assert.deepStrictEqual(new Uint8Array(await subtle.decrypt(oaep, keys.privateKey, encrypted)), msg);
        await assert.rejects(subtle.decrypt('RSA-OAEP', keys.privateKey, encrypted), { name: 'OperationError' });
        console.log('asymmetric Web Crypto ok');
      })();
    "#,
    );
    assert_eq!(stdout(&output), "asymmetric Web Crypto ok\n");
}

#[test]
fn web_crypto_post_quantum_keys() {
    let output = Fixture::new().check(
        r#"
      const assert = require('node:assert/strict');
      const { subtle } = crypto;
      (async () => {
        for (const [name, seedSize, publicSize, outputSize] of [
          ['ML-DSA-44',   32, 1312, 2420],
          ['ML-DSA-65',   32, 1952, 3309],
          ['ML-DSA-87',   32, 2592, 4627],
          ['ML-KEM-512',  64,  800,  768],
          ['ML-KEM-768',  64, 1184, 1088],
          ['ML-KEM-1024', 64, 1568, 1568],
        ]) {
          const kem = seedSize === 64;
          const publicUses = kem ? ['encapsulateKey', 'encapsulateBits'] : ['verify'];
          const privateUses = kem ? ['decapsulateKey', 'decapsulateBits'] : ['sign'];
          const { publicKey, privateKey } = await subtle.generateKey(name.toLowerCase(), true, [...privateUses, ...publicUses]);
          assert.deepStrictEqual(privateKey.algorithm, { name });
          assert.deepStrictEqual(publicKey.usages, publicUses);
          assert.deepStrictEqual(privateKey.usages, privateUses);
          const raw = await subtle.exportKey('raw-public', publicKey);
          const seed = await subtle.exportKey('raw-seed', privateKey);
          const spki = await subtle.exportKey('spki', publicKey);
          const pkcs8 = await subtle.exportKey('pkcs8', privateKey);
          const jwk = await subtle.exportKey('jwk', privateKey);
          assert.strictEqual(raw.byteLength, publicSize);
          assert.strictEqual(seed.byteLength, seedSize);
          assert.strictEqual(jwk.kty, 'AKP');
          assert.strictEqual(jwk.alg, name);
          assert.deepStrictEqual(Buffer.from(jwk.pub, 'base64url'), Buffer.from(raw));
          assert.deepStrictEqual(Buffer.from(jwk.priv, 'base64url'), Buffer.from(seed));
          const importedPublic = await subtle.importKey('raw-public', raw, name, false, publicUses);
          const derPublic = await subtle.importKey('spki', spki, name, true, publicUses);
          for (const [format, data] of [['jwk', jwk], ['raw-seed', seed], ['pkcs8', pkcs8]]) {
            const imported = await subtle.importKey(format, data, name, false, privateUses);
            await assert.rejects(subtle.exportKey('raw-seed', imported), { name: 'InvalidAccessError' });
            const derived = await subtle.getPublicKey(imported, publicUses);
            assert.strictEqual(derived.type, 'public');
            assert.strictEqual(derived.extractable, true);
            assert.deepStrictEqual(await subtle.exportKey('spki', derived), spki);
          }
          await assert.rejects(subtle.getPublicKey(publicKey, publicUses), { name: 'InvalidAccessError' });
          await assert.rejects(subtle.getPublicKey(privateKey, privateUses), { name: 'SyntaxError' });
          await assert.rejects(subtle.importKey('raw-seed', new Uint8Array(seedSize - 1), name, true, privateUses),
            { name: 'DataError' });
          await assert.rejects(subtle.importKey('jwk', { ...jwk, pub: 'AA' }, name, true, privateUses),
            { name: 'DataError' });
          const jwkPublic = await subtle.exportKey('jwk', publicKey);
          assert.ok(!Object.hasOwn(jwkPublic, 'priv'));
          assert.deepStrictEqual(await subtle.exportKey('spki', await subtle.importKey('jwk', jwkPublic, name, true, publicUses)), spki);
          if (kem) {
            const { sharedKey, ciphertext } = await subtle.encapsulateBits(name, importedPublic);
            assert.strictEqual(sharedKey.byteLength, 32);
            assert.strictEqual(ciphertext.byteLength, outputSize);
            assert.deepStrictEqual(await subtle.decapsulateBits(name, privateKey, ciphertext), sharedKey);
            await assert.rejects(subtle.decapsulateBits(name, privateKey, ciphertext.slice(1)), { name: 'OperationError' });
            const altered = new Uint8Array(ciphertext.slice(0));
            altered[0] ^= 1;
            assert.notDeepStrictEqual(await subtle.decapsulateBits(name, privateKey, altered), sharedKey);
            await assert.rejects(subtle.encapsulateBits(name, privateKey), { name: 'InvalidAccessError' });
            const bitsOnly = await subtle.getPublicKey(privateKey, ['encapsulateBits']);
            await assert.rejects(subtle.encapsulateKey(name, bitsOnly, 'AES-GCM', false, ['encrypt']),
              { name: 'InvalidAccessError' });
            const wrapped = await subtle.encapsulateKey(name, derPublic, 'AES-GCM', true, ['encrypt']);
            const recovered = await subtle.decapsulateKey(name, privateKey, wrapped.ciphertext, 'AES-GCM', true, ['decrypt']);
            assert.deepStrictEqual(recovered.algorithm, { name: 'AES-GCM', length: 256 });
            assert.deepStrictEqual(await subtle.exportKey('raw-secret', recovered),
              await subtle.exportKey('raw-secret', wrapped.sharedKey));
          } else {
            const msg = Uint8Array.of(11, 23, 42);
            const alg = { name, context: Uint8Array.of(1, 2, 3) };
            const signature = await subtle.sign(alg, structuredClone(privateKey), msg);
            assert.strictEqual(signature.byteLength, outputSize);
            assert.strictEqual(await subtle.verify(alg, importedPublic, signature, msg), true);
            assert.strictEqual(await subtle.verify(name, derPublic, signature, msg), false);
            assert.strictEqual(await subtle.verify(alg, derPublic, signature.slice(1), msg), false);
            await assert.rejects(subtle.sign({ name, context: new Uint8Array(256) }, privateKey, msg),
              { name: 'OperationError' });
          }
        }
        console.log('post-quantum Web Crypto ok');
      })();
    "#,
    );
    assert_eq!(stdout(&output), "post-quantum Web Crypto ok\n");
}

#[test]
fn stream_abort_listener_resists_stop_immediate_propagation() {
    let output = Fixture::new().check(
        r#"
      const assert = require('node:assert/strict');
      const { PassThrough, addAbortSignal } = require('node:stream');
      const { finished } = require('node:stream/promises');
      (async () => {
        const controller = new AbortController();
        const signal = controller.signal;
        const order = [];
        signal.addEventListener('abort', event => { order.push('first'); event.stopImmediatePropagation(); });
        const stream = addAbortSignal(signal, new PassThrough());
        const done = finished(stream);
        signal.addEventListener('abort', () => order.push('last'));
        controller.abort();
        assert.strictEqual(stream.destroyed, true);
        assert.deepStrictEqual(order, ['first']);
        await assert.rejects(done, { code: 'ABORT_ERR' });
        console.log('abort propagation ok');
      })();
    "#,
    );
    assert_eq!(stdout(&output), "abort propagation ok\n");
}

#[test]
fn decompression_accepts_node_compatible_trailing_bytes() {
    let output = Fixture::new().check(
        r#"
      const assert = require('node:assert/strict');
      const zlib = require('node:zlib');
      const { once } = require('node:events');
      (async () => {
        for (const [encode, decode, create, chunks, expected] of [
          [zlib.deflateSync, zlib.inflateSync, zlib.createInflate, [Buffer.of(77)], 'hello'],
          [zlib.deflateRawSync, zlib.inflateRawSync, zlib.createInflateRaw, [Buffer.of(77)], 'hello'],
          [zlib.gzipSync, zlib.gunzipSync, zlib.createGunzip, [zlib.gzipSync('world'), Buffer.of(0), Buffer.of(77)], 'helloworld'],
        ]) {
          const input = encode('hello');
          assert.strictEqual(decode(Buffer.concat([input, ...chunks])).toString(), expected);
          const stream = create();
          const data = [];
          stream.on('data', chunk => data.push(chunk));
          const done = once(stream, 'end');
          stream.write(input);
          for (const chunk of chunks) stream.write(chunk);
          stream.end();
          await done;
          assert.strictEqual(Buffer.concat(data).toString(), expected);
          for (const sameChunk of [true, false]) {
            const ending = create({ readableHighWaterMark: 1 });
            const readableEnd = once(ending, 'end');
            const tail = Buffer.of(create === zlib.createGunzip ? 0 : 77);
            ending.write(sameChunk ? Buffer.concat([input, tail]) : input);
            if (!sameChunk) {
              ending.resume();
              await new Promise(resolve => setImmediate(resolve));
              assert.strictEqual(ending.readableEnded, false);
              ending.write(tail);
            } else {
              ending.resume();
            }
            await readableEnd;
            assert.strictEqual(ending.writableEnded, false);
            ending.end();
          }
        }
        assert.throws(() => zlib.gunzipSync(Buffer.concat([zlib.gzipSync('hello'), Buffer.alloc(16, 77)])),
          { code: 'Z_DATA_ERROR' });
        console.log('trailing input ok');
      })();
    "#,
    );
    assert_eq!(stdout(&output), "trailing input ok\n");
}

#[test]
fn brotli_compression_sync_async_and_streaming() {
    let output = Fixture::new().check(
        r#"
      const assert = require('node:assert/strict');
      const z = require('node:zlib');
      const { Readable, Writable } = require('node:stream');
      const { pipeline } = require('node:stream/promises');
      const { promisify } = require('node:util');
      (async () => {
        const input = Buffer.from('Brotli compresses UTF-8: Ω 🦀\n'.repeat(512));
        const c = z.constants;
        const params = {
          [c.BROTLI_PARAM_QUALITY]: 3, [c.BROTLI_PARAM_LGWIN]: 16,
          [c.BROTLI_PARAM_MODE]: c.BROTLI_MODE_TEXT, [c.BROTLI_PARAM_SIZE_HINT]: input.length,
        };
        const options = { params };
        const compressed = z.brotliCompressSync(input, options);
        assert(compressed.length < input.length);
        assert.deepStrictEqual(z.brotliDecompressSync(compressed), input);
        assert.deepStrictEqual(await promisify(z.brotliDecompress)(await promisify(z.brotliCompress)(input, options)), input);
        assert.deepStrictEqual(await z.brotliDecompress(await z.brotliCompress(input, options)), input);
        assert.throws(() => z.brotliDecompressSync(compressed.subarray(0, -1)), { code: 'Z_BUF_ERROR' });
        await assert.rejects(z.brotliDecompress(compressed, { maxOutputLength: 8 }), { code: 'ERR_BUFFER_TOO_LARGE' });
        assert.throws(() => z.brotliCompressSync(input, { maxOutputLength: 1 }), { code: 'ERR_BUFFER_TOO_LARGE' });
        assert.throws(() => z.createBrotliCompress({ params: { 1000: 0 } }), { code: 'ERR_BROTLI_INVALID_PARAM' });
        for (const [source, ...stages] of [
          [[input.subarray(0, 1024), input.subarray(1024)], z.createBrotliCompress(options), z.createBrotliDecompress()],
          [Array.from(compressed, byte => Buffer.of(byte)), z.createBrotliDecompress()],
        ]) {
          const output = [];
          await pipeline(Readable.from(source), ...stages,
            new Writable({ write(chunk, encoding, callback) { output.push(chunk); callback(); } }));
          assert.deepStrictEqual(Buffer.concat(output), input);
        }
        console.log('Brotli ok');
      })();
    "#,
    );
    assert_eq!(stdout(&output), "Brotli ok\n");
}

#[test]
fn brotli_decoder_flush_drains_output_without_finishing() {
    let output = Fixture::new().check(
        r#"
      const assert = require('node:assert/strict');
      const { once } = require('node:events');
      const z = require('node:zlib');
      (async () => {
        const input = Buffer.from('hello world '.repeat(2000));
        const encoder = z.createBrotliCompress();
        const decoder = z.createBrotliDecompress();
        const chunks = [];
        encoder.pipe(decoder);
        decoder.on('data', chunk => chunks.push(chunk));
        encoder.write(input);
        await new Promise(resolve => encoder.flush(resolve));
        await new Promise(resolve => decoder.flush(resolve));
        assert.deepStrictEqual(Buffer.concat(chunks), input);
        const ended = once(decoder, 'end');
        encoder.end();
        await ended;
        assert.deepStrictEqual(Buffer.concat(chunks), input);
        console.log('Brotli flush ok');
      })();
    "#,
    );
    assert_eq!(stdout(&output), "Brotli flush ok\n");
}

#[test]
fn zlib_stream_constructors_ignore_encoding() {
    let output = Fixture::new().check(
        r#"
      const assert = require('node:assert/strict');
      const { once } = require('node:events');
      const z = require('node:zlib');
      (async () => {
        for (const [create, decompress] of [
          [z.createBrotliCompress, z.brotliDecompressSync],
          [z.createGzip, z.gunzipSync],
        ]) {
          const stream = create({ encoding: 'utf8' });
          const chunks = [];
          stream.on('data', chunk => {
            assert(Buffer.isBuffer(chunk));
            chunks.push(chunk);
          });
          const ended = once(stream, 'end');
          stream.end('binary output');
          await ended;
          assert.strictEqual(decompress(Buffer.concat(chunks)).toString(), 'binary output');
        }
        console.log('binary zlib streams ok');
      })();
    "#,
    );
    assert_eq!(stdout(&output), "binary zlib streams ok\n");
}

#[test]
fn zlib_one_shot_info_returns_buffer_and_finished_engine() {
    let output = Fixture::new().check(
        r#"
      const assert = require('node:assert/strict');
      const { promisify } = require('node:util');
      const z = require('node:zlib');
      (async () => {
        const options = { info: true };
        const input = Buffer.from('zlib info');
        const name = type => type[0].toLowerCase() + type.slice(1);
        const check = (result, type, consumed) => {
          assert(Buffer.isBuffer(result.buffer));
          assert(result.engine instanceof z[type]);
          assert.strictEqual(result.engine.bytesWritten, consumed);
          assert.strictEqual(result.engine._closed, true);
          return result.buffer;
        };
        for (const [enc, dec, suffix] of [
          ['BrotliCompress', 'BrotliDecompress', 1],
          ['Deflate', 'Inflate', 1],
          ['DeflateRaw', 'InflateRaw', 1],
          ['Gzip', 'Gunzip', 0],
        ]) {
          const compressed = check(z[name(enc) + 'Sync'](input, options), enc, input.length);
          const padded = Buffer.concat([compressed, Buffer.alloc(3, suffix)]);
          assert.deepStrictEqual(check(z[name(dec) + 'Sync'](padded, options), dec, compressed.length), input);
          const asyncResult = await promisify(z[name(enc)])(input, options);
          assert.strictEqual(asyncResult.engine.readableEnded, true);
          assert.deepStrictEqual(check(asyncResult, enc, input.length), compressed);
          assert.deepStrictEqual(check(await promisify(z[name(dec)])(padded, options), dec, compressed.length), input);
        }
        assert.deepStrictEqual(check(await z.brotliCompress(input, options), 'BrotliCompress', input.length),
          z.brotliCompressSync(input));
        console.log('zlib info ok');
      })();
    "#,
    );
    assert_eq!(stdout(&output), "zlib info ok\n");
}

#[test]
fn zlib_async_info_callback_can_observe_engine_close() {
    let output = Fixture::new().check(
        r#"
      const assert = require('node:assert/strict');
      const z = require('node:zlib');
      (async () => {
        for (const compress of [z.brotliCompress, z.gzip]) {
          for (const options of [
            { info: true },
            { info: true, autoDestroy: false },
            { info: true, emitClose: false },
          ]) {
            await new Promise((resolve, reject) => {
              compress('close ordering', options, (error, { engine } = {}) => {
                if (error) return reject(error);
                assert.strictEqual(engine.closed, true);
                assert.strictEqual(engine.destroyed, true);
                assert.strictEqual(engine.writableFinished, true);
                const events = ['callback'];
                engine.on('close', () => events.push('close'));
                setImmediate(() => {
                  assert.deepStrictEqual(events, options.emitClose === false ? ['callback'] : ['callback', 'close']);
                  resolve();
                });
              });
            });
          }
        }
        console.log('zlib close ordering ok');
      })();
    "#,
    );
    assert_eq!(stdout(&output), "zlib close ordering ok\n");
}

#[test]
fn zlib_async_info_reports_destroy_errors_before_close() {
    let output = Fixture::new().check(
        r#"
      const assert = require('node:assert/strict');
      const z = require('node:zlib');
      (async () => {
        for (const delayed of [false, true]) {
          const failure = new Error('destroy failed');
          const events = [];
          await new Promise(resolve => {
            z.brotliCompress('destroy hook', {
              info: true,
              destroy(error, done) {
                if (delayed) setImmediate(() => done(failure));
                else done(failure);
              },
            }, (error, result) => {
              if (error) {
                assert.strictEqual(error, failure);
                assert.strictEqual(result, undefined);
                events.push('error');
                return;
              }
              events.push('success');
              assert.strictEqual(result.engine.writableFinished, true);
              result.engine.once('close', () => {
                events.push('close');
                resolve();
              });
            });
          });
          assert.deepStrictEqual(events, ['success', 'error', 'close']);
        }
        const compressed = Buffer.concat([z.brotliCompressSync('trailing'), Buffer.of(1)]);
        await new Promise((resolve, reject) => {
          z.brotliDecompress(compressed, { info: true }, (error, result) => {
            if (error) return reject(error);
            assert.strictEqual(result.buffer.toString(), 'trailing');
            assert.strictEqual(result.engine.writableFinished, false);
            result.engine.once('close', resolve);
          });
        });
        console.log('zlib destroy ordering ok');
      })();
    "#,
    );
    assert_eq!(stdout(&output), "zlib destroy ordering ok\n");
}

#[test]
fn inflate_ends_after_one_zero_watermark_read() {
    let output = Fixture::new().check(
        r#"
      const assert = require('node:assert/strict');
      const zlib = require('node:zlib');
      const stream = zlib.createInflate({ readableHighWaterMark: 0 });
      let writes = 0;
      let ends = 0;
      stream.on('end', () => ends++);
      stream.once('readable', () => {
        assert.strictEqual(stream.read().toString(), 'hello');
        setImmediate(() => {
          assert.strictEqual(writes, 1);
          assert.strictEqual(ends, 1);
          assert.strictEqual(stream.writableEnded, false);
          console.log('zero-watermark inflate ended');
        });
      });
      stream.write(Buffer.concat([zlib.deflateSync('hello'), Buffer.of(77)]), error => {
        assert.ifError(error);
        writes++;
      });
    "#,
    );
    assert_eq!(stdout(&output), "zero-watermark inflate ended\n");
}

#[test]
fn filesystem_write_stream_accepts_array_buffer_views() {
    let output = Fixture::new().check(
        r#"
      const fs = require('node:fs');
      const assert = require('node:assert/strict');
      const { finished } = require('node:stream/promises');
      (async () => {
        const bytes = Uint8Array.of(0, 1, 2, 3, 4);
        const sink = fs.createWriteStream('output');
        const complete = finished(sink);
        sink.write(new Uint16Array(bytes.buffer, 2, 1));
        sink.end(new DataView(bytes.buffer, 1, 2));
        await complete;
        assert.deepStrictEqual([...fs.readFileSync('output')], [2, 3, 1, 2]);
        console.log('binary views ok');
      })();
    "#,
    );
    assert_eq!(stdout(&output), "binary views ok\n");
}

#[test]
fn filesystem_streams_pipe_ranges_and_close() {
    let f = Fixture::new();
    f.write("source", "0123456789");
    let output = f.check(
        r#"
      const fs = require('node:fs');
      const assert = require('node:assert/strict');
      const source = fs.createReadStream('source', {start: 2, end: 7, highWaterMark: 2});
      const output = fs.createWriteStream('output');
      source.on('error', (error) => { throw error; });
      output.on('error', (error) => { throw error; });
      source.pipe(output);
      output.on('close', () => {
        assert.strictEqual(source.bytesRead, 6);
        assert.strictEqual(output.bytesWritten, 6);
        assert.strictEqual(fs.readFileSync('output', 'utf8'), '234567');
        fs.createReadStream('missing').on('error', (error) => {
          assert.strictEqual(error.code, 'ENOENT');
          console.log('streams ok');
        });
      });
    "#,
    );
    assert_eq!(stdout(&output), "streams ok\n");
}

#[test]
fn filesystem_write_stream_starts_at_requested_offset() {
    let f = Fixture::new();
    f.write("output", "abcdefgh");
    let output = f.check(
        r#"
      const fs = require('node:fs');
      const assert = require('node:assert/strict');
      const stream = fs.createWriteStream('output', { flags: 'r+', start: 2 });
      stream.write('XY');
      stream.end('Z');
      stream.on('close', () => {
        assert.strictEqual(stream.bytesWritten, 3);
        assert.strictEqual(fs.readFileSync('output', 'utf8'), 'abXYZfgh');
        console.log('positioned write ok');
      });
    "#,
    );
    assert_eq!(stdout(&output), "positioned write ok\n");
}

#[test]
fn filesystem_read_stream_carries_utf8_across_chunks() {
    let f = Fixture::new();
    let output = f.check(
        r#"
      const fs = require('node:fs');
      const assert = require('node:assert/strict');
      const prefix = 'A💩éZ';
      const bytes = Buffer.concat([Buffer.from(prefix), Buffer.from([0xe2, 0x82])]);
      fs.writeFileSync('input', bytes);
      (async () => {
        for (const size of [1, 2]) {
          let text = '';
          const stream = fs.createReadStream('input', { highWaterMark: size, encoding: 'utf-8' });
          if (size === 2) stream.setEncoding('utf8');
          await new Promise((resolve, reject) => {
            stream.on('data', chunk => { assert.notStrictEqual(chunk, ''); text += chunk; });
            stream.on('end', resolve).on('error', reject);
          });
          assert.strictEqual(text, prefix + '�');
          assert.strictEqual(stream.bytesRead, bytes.length);
        }
        console.log('utf8 stream ok');
      })();
    "#,
    );
    assert_eq!(stdout(&output), "utf8 stream ok\n");
}

#[test]
#[cfg(unix)]
fn filesystem_buffer_paths_keep_non_utf8_bytes() {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};

    let f = Fixture::new();
    fs::write(f.0.join(OsStr::from_bytes(b"raw-\xff")), "content").unwrap();
    let output = f.check(
        r#"
      const fs = require('node:fs');
      const assert = require('node:assert/strict');
      const source = Buffer.from([114, 97, 119, 45, 255]);
      const dest = Buffer.from([110, 101, 119, 45, 254]);
      assert.strictEqual(fs.readFileSync(source, 'utf8'), 'content');
      assert.strictEqual(fs.existsSync(source), true);
      assert.throws(() => fs.statSync(Buffer.from([0])), { code: 'ERR_INVALID_ARG_VALUE' });
      (async () => {
        await fs.promises.rename(source, dest);
        assert.strictEqual(fs.existsSync(source), false);
        assert.strictEqual(await fs.promises.readFile(dest, 'utf8'), 'content');
        fs.mkdirSync('source');
        const rawEntry = Buffer.concat([Buffer.from('source/'), dest]);
        fs.renameSync(dest, rawEntry);
        const [entry] = fs.readdirSync('source', { encoding: 'buffer' });
        assert.deepStrictEqual(entry, dest);
        const sourceDir = fs.opendirSync('source', { encoding: 'buffer' });
        assert.deepStrictEqual(sourceDir.readSync().name, dest);
        sourceDir.closeSync();
        const options = { recursive: true, filter: () => true };
        fs.cpSync('source', 'sync-copy', options);
        await fs.promises.cp('source', 'async-copy', options);
        for (const dir of ['sync-copy/', 'async-copy/']) {
          const copied = Buffer.concat([Buffer.from(dir), dest]);
          assert.strictEqual(fs.readFileSync(copied, 'utf8'), 'content');
        }
        fs.renameSync(rawEntry, dest);
        console.log('buffer paths ok');
      })();
    "#,
    );
    assert_eq!(stdout(&output), "buffer paths ok\n");
    assert_eq!(
        fs::read_to_string(f.0.join(OsStr::from_bytes(b"new-\xfe"))).unwrap(),
        "content"
    );
}

#[test]
#[cfg(unix)]
fn filesystem_utimes_does_not_open_fifo_for_reading() {
    use std::time::{Duration, Instant};

    let f = Fixture::new();
    assert!(
        Command::new("mkfifo")
            .current_dir(&f.0)
            .arg("fifo")
            .status()
            .unwrap()
            .success()
    );
    f.write(
        "main.js",
        r#"
      const fs = require('node:fs');
      const assert = require('node:assert/strict');
      fs.utimesSync('fifo', 123.25, 456.5);
      const stat = fs.statSync('fifo');
      assert.strictEqual(stat.atimeMs, 123250);
      assert.strictEqual(stat.mtimeMs, 456500);
    "#,
    );
    let mut child = Command::new(env!("CARGO_BIN_EXE_oden3"))
        .current_dir(&f.0)
        .arg("main.js")
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            assert!(status.success());
            break;
        }
        if Instant::now() >= deadline {
            child.kill().unwrap();
            child.wait().unwrap();
            panic!("utimesSync blocked on a FIFO with no writer");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn add_abort_listener_exceptions_do_not_stop_notification() {
    Fixture::new().check(
        r#"
      const assert = require('node:assert/strict');
      const { addAbortListener } = require('node:events');
      const controller = new AbortController();
      const seen = [];
      process.on('uncaughtException', (error) => seen.push(error.message));
      controller.signal.addEventListener('abort', (event) => event.stopImmediatePropagation());
      addAbortListener(controller.signal, () => { throw Error('listener'); });
      addAbortListener(controller.signal, (event) => {
        assert.strictEqual(event.target, controller.signal);
        seen.push('notified');
      });
      controller.abort();
      seen.push('returned');
      process.on('exit', () => {
        assert.deepStrictEqual(seen, ['notified', 'returned', 'listener']);
      });
    "#,
    );
}

#[test]
fn readline_async_iterator_receives_input_errors() {
    let output = Fixture::new().check(
        r#"
      const assert = require('node:assert/strict');
      const input = require('node:fs').createReadStream('missing.txt');
      const lines = require('node:readline').createInterface({ input });
      (async () => {
        await assert.rejects(async () => {
          for await (const line of lines) assert.fail(line);
        }, { code: 'ENOENT' });
        lines.close();
        assert.strictEqual(input.listenerCount('error'), 0);
        console.log('caught');
      })();
    "#,
    );
    assert_eq!(stdout(&output), "caught\n");
}

#[test]
fn rejection_handlers_drain_next_ticks_before_exit() {
    let output = Fixture::new().check(
        r#"
      const assert = require('node:assert/strict');
      process.once('beforeExit', () => Promise.reject(new Error('boom')));
      process.once('uncaughtException', (error, origin) => {
        assert.strictEqual(error.message, 'boom');
        assert.strictEqual(origin, 'unhandledRejection');
        process.nextTick(() => console.log('tick'));
      });
    "#,
    );
    assert_eq!(stdout(&output), "tick\n");
}

#[test]
fn async_rejections_reach_process_listeners() {
    let f = Fixture::new();
    let output = f.check(
        r#"
      const promise = (async () => { throw Error('rejected'); })();
      process.on('unhandledRejection', (reason, rejected) => {
        check(rejected === promise && reason.message === 'rejected', 'rejection arguments');
        console.log('handled');
      });
    "#,
    );
    assert_eq!(stdout(&output), "handled\n");
}

#[test]
fn wintertc_global_scope_reports_errors_and_rejections() {
    let f = Fixture::new();
    let output = f.check(
        r#"
      check(self === globalThis && globalThis instanceof EventTarget, 'global scope');
      check(navigator instanceof Navigator && navigator.userAgent === 'oden3', 'navigator');
      check(onerror === null && onunhandledrejection === null && onrejectionhandled === null, 'handlers');
      const events = [];
      addEventListener('error', (event) => {
        check(event instanceof ErrorEvent && event.isTrusted && event.filename.endsWith('main.js'), 'error event');
        events.push(event.error.message);
        event.preventDefault();
      });
      onerror = (message, filename, lineno, colno, error) => { events.push(message); };
      reportError(new Error('reported'));
      setTimeout(() => { throw new Error('timer'); });
      queueMicrotask(() => { throw new Error('microtask'); });
      onunhandledrejection = (event) => {
        check(event instanceof PromiseRejectionEvent && event.promise === promise, 'rejection event');
        events.push('unhandled ' + event.reason);
        return false;
      };
      addEventListener('rejectionhandled', (event) => events.push('handled ' + event.reason));
      process.on('rejectionHandled', (rejected) => events.push('process ' + (rejected === promise)));
      const promise = Promise.reject('R');
      setTimeout(() => promise.catch(() => {}), 20);
      setTimeout(() => console.log(events.join('|')), 50);
    "#,
    );
    assert_eq!(
        stdout(&output),
        "reported|Uncaught Error: reported|microtask|Uncaught Error: microtask|unhandled R|timer|Uncaught Error: timer|handled R|process true\n"
    );
    f.write(
        "nested.js",
        r#"
      const seen = [];
      addEventListener('error', (event) => { seen.push(event.error.message); event.preventDefault(); });
      addEventListener('unhandledrejection', (event) => { event.preventDefault(); throw new Error('listener'); });
      Promise.reject(1);
      const bad = new Error('bad stack');
      Object.defineProperty(bad, 'stack', { get() { throw new Error('stack'); } });
      setTimeout(() => { throw bad; });
      setTimeout(() => console.log(seen.join('|')), 20);
    "#,
    );
    let output = f.run(&["nested.js"]);
    assert_eq!(
        stdout(&output),
        "listener|bad stack\n",
        "{}",
        stderr(&output)
    );
    f.write("fatal.js", "addEventListener('error', () => {}); reportError(new Error('fatal')); console.log('continued');");
    let output = f.run(&["fatal.js"]);
    assert!(!output.status.success());
    assert_eq!(stdout(&output), "continued\n");
}

#[test]
fn package_self_resolution_precedes_explicit_require_paths() {
    let f = Fixture::new();
    f.write(
        "package.json",
        r#"{"name":"self-pkg","exports":"./entry.cjs"}"#,
    );
    f.write("entry.cjs", "");
    f.write("other/node_modules/self-pkg/index.js", "");
    f.write("other/node_modules/dependency/index.js", "");
    f.check(
        r#"
        const assert = require('node:assert/strict');
        const path = require('node:path');
        const explicit = { paths: ['./other'] };
        assert.strictEqual(require.resolve('self-pkg', explicit), path.join(__dirname, 'entry.cjs'));
        assert.strictEqual(require.resolve('self-pkg', { paths: [] }), path.join(__dirname, 'entry.cjs'));
        assert.strictEqual(require.resolve('dependency', explicit),
                           path.join(__dirname, 'other/node_modules/dependency/index.js'));
        "#,
    );
}

#[test]
fn package_exports_and_scoped_module_types() {
    let f = Fixture::new();
    f.write("node_modules/pkg/package.json", r#"{
        "name": "pkg", "type": "module", "main": "./private.cjs",
        "exports": {
            ".": { "node": { "import": "./entry.js", "require": "./entry.cjs" }, "default": "./private.cjs" },
            "./features/*": "./lib/*.js",
            "./features/private": null,
            "./ordered": { "default": "./private.cjs", "require": "./entry.cjs" },
            "./invalid": "../outside.js",
            "./missing": "./entry"
        }
    }"#);
    f.write(
        "node_modules/pkg/entry.js",
        "export { value as default } from 'pkg/features/sum';",
    );
    f.write("node_modules/pkg/lib/sum.js", "export const value = 42;");
    f.write("node_modules/pkg/entry.cjs", "module.exports = 'require';");
    f.write(
        "node_modules/pkg/private.cjs",
        "module.exports = 'private';",
    );
    f.write(
        "node_modules/pkg/lib/private.js",
        "export const value = 'private';",
    );
    f.write(
        "node_modules/shorthand/package.json",
        r#"{"exports":"./index.js"}"#,
    );
    f.write(
        "node_modules/shorthand/index.js",
        "module.exports = 'root';",
    );
    f.write("app/package.json", r#"{"type":"module"}"#);
    f.write("app/legacy/package.json", r#"{"type":"commonjs"}"#);
    f.write("app/legacy/index.js", "module.exports = 'nested';");
    f.write(
        "node_modules/deep/package.json",
        &format!(
            r#"{{"exports":{}"./index.js"{}}}"#,
            "[".repeat(80_000),
            "]".repeat(80_000)
        ),
    );
    f.write(
        "app/main.js",
        r#"
        import assert from 'node:assert/strict';
        import pkg from 'pkg';
        import { value } from 'pkg/features/sum';
        import legacy from './legacy/index.js';
        import shorthand from 'shorthand';
        assert.deepEqual([pkg, value, legacy, shorthand], [42, 42, 'nested', 'root']);
        assert.equal((await import('pkg')).default, 42);
        try { await import('pkg/features/private'); assert.fail(); }
        catch (error) { assert.equal(error.code, 'ERR_PACKAGE_PATH_NOT_EXPORTED'); }
        assert.throws(() => import.meta.resolve('pkg/features/private'), (error) =>
          error instanceof TypeError &&
          error.code === 'ERR_PACKAGE_PATH_NOT_EXPORTED' &&
          error.message.startsWith('Package subpath ./features/private is not exported by '));
        assert.throws(() => import.meta.resolve('pkg/invalid'), (error) =>
          error instanceof TypeError && error.code === 'ERR_INVALID_PACKAGE_TARGET');
        console.log('package esm ok');
    "#,
    );
    let output = f.run(&["app/main.js"]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(stdout(&output), "package esm ok\n");

    let output = f.check(
        r#"
        const assert = require('node:assert/strict');
        assert.equal(require('pkg'), 'require');
        assert.equal(require('pkg/ordered'), 'private');
        assert.equal(require('shorthand'), 'root');
        assert.throws(() => require('pkg/private.cjs'), {code: 'ERR_PACKAGE_PATH_NOT_EXPORTED'});
        assert.throws(() => require('pkg/features/sum'), {code: 'ERR_REQUIRE_ESM'});
        assert.throws(() => require('pkg/invalid'), {code: 'ERR_INVALID_PACKAGE_TARGET'});
        assert.throws(() => require('pkg/missing'), {code: 'MODULE_NOT_FOUND'});
        assert.throws(() => require('deep'), RangeError);
        assert.throws(() => require('./app/main.js'), {code: 'ERR_REQUIRE_ESM'});
        import('pkg').then((ns) => {
            assert.equal(ns.default, 42);
            console.log('package cjs ok');
        });
    "#,
    );
    assert_eq!(stdout(&output), "package cjs ok\n");
}

#[test]
fn buffer_string_slices_use_array_buffer_view_byte_ranges() {
    Fixture::new().check(
        r#"
      const assert = require('node:assert/strict');
      const backing = Uint8Array.from([0, 0, 65, 66, 67, 68, 0, 0]).buffer;
      for (const view of [new Uint16Array(backing, 2, 2), new DataView(backing, 2, 4)]) {
        assert.strictEqual(Buffer.prototype.latin1Slice.call(view, 0, 4), 'ABCD');
        assert.strictEqual(Buffer.prototype.hexSlice.call(view, 1, 3), '4243');
      }
    "#,
    );
}

#[test]
fn buffer_numeric_methods_and_copy() {
    let f = Fixture::new();
    f.check(
        r#"
      const assert = require('node:assert/strict');
      const { Buffer, SlowBuffer } = require('node:buffer');
      const storage = SlowBuffer(24);
      const buffer = storage.subarray(2);
      assert.strictEqual(buffer.writeUint16LE(0x1234), 2);
      assert.strictEqual(buffer.readUInt16BE(), 0x3412);
      assert.strictEqual(storage[2], 0x34);
      assert.strictEqual(buffer.writeIntBE(-0x123456789a, 2, 5), 7);
      assert.strictEqual(buffer.readIntBE(2, 5), -0x123456789a);
      buffer.writeFloatBE(1.5, 7);
      assert.strictEqual(buffer.readFloatBE(7), 1.5);
      buffer.writeBigInt64LE(-0x123456789abcdefn, 11);
      assert.strictEqual(buffer.readBigInt64LE(11), -0x123456789abcdefn);
      assert.strictEqual(buffer.readBigUint64LE(11), 2n ** 64n - 0x123456789abcdefn);
      assert.throws(() => buffer.writeUInt8(256), { code: 'ERR_OUT_OF_RANGE' });
      assert.throws(() => buffer.readDoubleBE(20), { code: 'ERR_OUT_OF_RANGE' });
      assert.throws(() => Buffer.alloc(1).readUInt32BE(), { code: 'ERR_BUFFER_OUT_OF_BOUNDS' });
      const copied = Buffer.from([1, 2, 3, 4]);
      assert.strictEqual(copied.copy(copied, 1, 0, 3), 3);
      assert.deepStrictEqual([...copied], [1, 1, 2, 3]);
      assert.strictEqual(copied.fill('cafe', 'hex').toString('hex'), 'cafecafe');
      assert.strictEqual(copied.fill(copied.subarray(1, 3)).toString('hex'), 'fecafeca');
      assert.strictEqual(Buffer.allocUnsafeSlow(2).length, 2);
    "#,
    );
}

#[test]
fn buffer_writes_searches_and_swaps() {
    let f = Fixture::new();
    f.check(
        r#"
      const { Buffer } = require('node:buffer');
      const assert = require('node:assert/strict');
      const buf = Buffer.alloc(7, 0xff);
      assert.strictEqual(Buffer.alloc(2, 'é', null).toString('hex'), 'c3a9');
      assert.strictEqual(Buffer.alloc(2).fill('é', 0, 2, null).toString('hex'), 'c3a9');
      assert.strictEqual(buf.write('a€', 0, 3), 1);
      assert.strictEqual(buf.write('øa', 2, 3, 'ucs2'), 2);
      assert.strictEqual(buf.toString('hex'), '61fff800ffffff');
      assert.strictEqual(buf.toString('utf-16le', 2, 5), 'ø');
      assert.strictEqual(Buffer.from('\ud800', 'utf16le').toString('ucs2'), '\ud800');
      assert.strictEqual(Buffer.from(' YW-J_ g=ignored', 'base64').toString('base64url'), 'YW-J_g');
      class Packet extends Buffer {}
      for (const [input, encoding] of [['hello', 'utf8'], ['68656c6c6f', 'hex'], ['aGVsbG8=', 'base64']]) {
        const packet = Packet.from(input, encoding);
        assert.strictEqual(Object.getPrototypeOf(packet), Packet.prototype);
        assert.strictEqual(packet.toString(), 'hello');
      }
      class WholePacket extends Buffer { constructor(bytes) { super(bytes); } }
      const first = WholePacket.from('hello');
      const second = WholePacket.from('world');
      assert.strictEqual(first.toString(), 'hello');
      assert.strictEqual(second.toString(), 'world');
      assert.notStrictEqual(first.buffer, second.buffer);
      const word = Buffer.from('abba', 'ucs2');
      assert.strictEqual(word.indexOf('bb', 1, 'ucs2'), 2);
      assert.strictEqual(word.lastIndexOf('a', 'ucs2'), 6);
      assert(word.includes(Buffer.from('bb', 'ucs2'), 0, 'ucs2'));
      assert.strictEqual(word.compare(Buffer.from('bb', 'ucs2'), 0, 4, 2, 6), 0);
      assert.strictEqual(word.subarray(0, 4).swap32().toString('hex'), '00620061');
      assert.strictEqual(word.subarray(0, 4).parent, word.buffer);
      const storage = new SharedArrayBuffer(2);
      Buffer.from(storage).write('xy');
      assert.deepStrictEqual([...new Uint8Array(storage)], [120, 121]);
      assert.strictEqual(Buffer.from(storage).lastIndexOf('y', 1), 1);
      const shared = new SharedArrayBuffer(4 * 1024 * 1024);
      const whole = Buffer.from(shared);
      const view = Buffer.from(shared, 2, whole.length - 4);
      whole.write('ab');
      whole.write('ab', whole.length - 2);
      assert.strictEqual(view.indexOf('ab'), -1);
      assert.strictEqual(view.lastIndexOf('ab'), -1);
      view.write('ab', view.length - 2);
      assert.strictEqual(view.indexOf('ab'), view.length - 2);
      assert.strictEqual(view.lastIndexOf('ab', view.length - 3), -1);
      const haystack = Buffer.alloc(4 * 1024 * 1024, 44).subarray(1);
      const tail = haystack.length - 512;
      haystack[tail - 1] = 0;
      for (let i = tail; i < haystack.length; i++) {
        assert.strictEqual(haystack.indexOf(',', i), i);
        assert.strictEqual(haystack.lastIndexOf(',', i), i);
      }
      assert.strictEqual(haystack.indexOf('\0', tail), -1);
    "#,
    );
}

#[test]
fn assert_async_errors_and_call_tracking() {
    let f = Fixture::new();
    f.check(
        r#"
      const assert = require('node:assert/strict');
      const tracker = new assert.CallTracker();
      const obj = { f: tracker.calls(function f(n) { return n * 2; }, 1) };
      assert.throws(() => tracker.verify(), /Expected the f function/);
      assert.strictEqual(obj.f(4), 8);
      const calls = tracker.getCalls(obj.f);
      assert.strictEqual(calls[0].thisArg, obj);
      assert.deepStrictEqual(calls[0].arguments, [4]);
      assert(Object.isFrozen(calls[0].arguments));
      tracker.verify();
      tracker.reset();
      assert.strictEqual(tracker.getCalls(obj.f).length, 0);
      const original = new Error('no good');
      assert.throws(() => assert.ifError(original), { actual: original, operator: 'ifError' });
      assert.ifError(undefined);
      let finished = false;
      (async () => {
        await assert.rejects(() => Promise.reject(original), { message: /good$/ });
        await assert.rejects(assert.rejects(Promise.resolve()), { operator: 'rejects' });
        await assert.rejects(assert.doesNotReject(Promise.reject(original), /different/), (err) => err === original);
        await assert.doesNotReject(async () => {});
        finished = true;
      })();
      process.on('exit', () => assert(finished));
    "#,
    );
}

#[test]
fn assertions_distinguish_self_references_from_independent_longer_cycles() {
    Fixture::new().check(
        r#"
        const assert = require('node:assert');
        const { isDeepStrictEqual } = require('node:util');
        const self = {};
        self.next = self;
        const longer = { next: {} };
        longer.next.next = longer;
        assert.notDeepEqual(self, longer);
        assert.notDeepStrictEqual(self, longer);
        assert.strictEqual(isDeepStrictEqual(longer, self), false);
        assert.throws(() => assert.partialDeepStrictEqual(self, longer), assert.AssertionError);
        assert.deepStrictEqual(self, { next: { next: self } });
        "#,
    );
}

#[test]
fn assert_accepts_native_errors_from_a_vm_context() {
    Fixture::new().check(
        r#"
      const assert = require('node:assert/strict');
      const vm = require('node:vm');
      const error = new vm.runInNewContext("new SyntaxError('cross-realm')");
      assert.strictEqual(error instanceof Error, false);
      assert.throws(() => assert.ok(false, error), thrown => thrown === error);
    "#,
    );
}

#[test]
fn assertions_throw_proxy_wrapped_error_messages_unchanged() {
    Fixture::new().check(
        r#"
        const assert = require('node:assert');
        const error = new Proxy(new Error('wrapped'), {});
        for (const fail of [
          () => assert.strictEqual(1, 2, error),
          () => assert.ok(false, error),
          () => assert.match('a', /b/, error),
        ]) {
          assert.throws(fail, thrown => thrown === error);
        }
        "#,
    );
}

#[test]
fn assert_matches_exception_types_and_reports_mismatches() {
    Fixture::new().check(
        r#"
      const assert = require('node:assert');
      const vm = require('node:vm');
      const foreign = vm.runInNewContext("Object.assign(new Error('foreign error'), { code: 'ERR_FOREIGN' })");
      const throwForeign = () => { throw foreign; };
      assert.throws(throwForeign, /foreign error/);
      assert.throws(() => assert.throws(throwForeign, /ERR_FOREIGN/),
        error => error.code === 'ERR_ASSERTION' && error.actual === foreign);
      const error = new TypeError('wrong type');
      const throwError = () => { throw error; };
      assert.throws(() => assert.throws(throwError, RangeError), {
        operator: 'throws',
        message: 'The error is expected to be an instance of "RangeError". Received "TypeError"\n\nError message:\n\nwrong type',
        generatedMessage: true
      });
      assert.throws(() => assert.doesNotThrow(throwError, TypeError), {
        operator: 'doesNotThrow',
        message: 'Got unwanted exception.\nActual message: "wrong type"'
      });
      assert.throws(() => assert.doesNotThrow(throwError, RangeError), thrown => thrown === error);
    "#,
    );
}

#[test]
fn buffer_inspect_and_assert_compatibility() {
    let f = Fixture::new();
    let output = f.check(r#"
        const assert = require('assert');
        const strict = require('node:assert/strict');
        const { inspect } = require('node:util');
        assert.equal('1', 1);
        strict.throws(() => strict.equal('1', 1), strict.AssertionError);
        assert.throws(() => strict.strictEqual(0, -0), { code: 'ERR_ASSERTION', operator: 'strictEqual' });
        assert.throws(() => assert.fail('example'), /example/);
        assert.strictEqual(assert.strict, strict);
        assert.deepStrictEqual(new Map([[{ id: 1 }, new Set([2, 3])]]), new Map([[{ id: 1 }, new Set([3, 2])]]));
        const a = {}, b = {};
        a.self = a;
        b.self = b;
        assert.deepStrictEqual(a, b);
        assert.notDeepStrictEqual([,], [undefined]);
        assert.deepEqual({ score: '3' }, { score: 3 });
        assert.deepEqual(new Set([1, '1']), new Set(['1', '01']));
        const looseMap = new Map([[1, 0], ['1', 0]]);
        const coercedMap = new Map([['1', 0], ['01', 0]]);
        assert.deepEqual(looseMap, coercedMap);
        assert.deepEqual(coercedMap, looseMap);
        const sharedKey = { k: 0 };
        assert.deepEqual(
          new Map([[sharedKey, 0], [{ k: '' }, 0]]),
          new Map([[{ k: '0' }, 0], [sharedKey, 0]]),
        );
        assert.notDeepEqual(new Set([false, '']), new Set([0, '0']));
        assert.notDeepEqual(
          new Map([[false, 0], ['', 0]]),
          new Map([[0, 0], ['0', 0]]),
        );
        assert.deepEqual(new Set([false, true, '']), new Set([1, 0, '0']));
        assert.deepEqual(
          new Map([[false, 0], [true, 0], ['', 0]]),
          new Map([[1, 0], [0, 0], ['0', 0]]),
        );
        assert.notDeepEqual(
          new Map([[false, 0], [true, 0], ['', 0]]),
          new Map([[1, 0], [0, 1], ['0', 0]]),
        );
        assert.notDeepEqual(Float32Array.of(1), Float64Array.of(1));
        strict.throws(() => strict.deepEqual({ score: '3' }, { score: 3 }), assert.AssertionError);
        assert.partialDeepStrictEqual({ scores: [1, 2, 3], extra: true }, { scores: [1, 3] });
        assert.partialDeepStrictEqual(Uint16Array.of(256, 1, 512), Uint16Array.of(256, 512));
        assert.throws(() => assert.partialDeepStrictEqual([1, 2, 3], [3, 1]), assert.AssertionError);
        assert.notDeepStrictEqual(new Error('x'), new Error('x', { cause: undefined }));
        for (const Collection of [Map, Set]) {
          const first = Collection === Map ? [[1, 1]] : [1];
          const second = Collection === Map ? [[1, 2]] : [2];
          const proxy = new Proxy(new Collection(first), {});
          const real = new Collection(second);
          assert.notDeepStrictEqual(proxy, real);
          assert.notDeepStrictEqual(real, proxy);
        }

        const bytes = Buffer.from([0, 251, 255]);
        assert.strictEqual(bytes.toString('base64'), 'APv/');
        assert.strictEqual(bytes.toString('base64url', 1), '-_8');
        assert(Buffer.from(' -_8 \n', 'base64').equals(bytes.subarray(1)));
        assert.strictEqual(Buffer.from('Zg==stuff', 'base64').toString(), 'f');
        assert.strictEqual(Buffer.from('éÿ', 'latin1').toString('hex'), 'e9ff');
        assert.strictEqual(Buffer.from('e9ff', 'hex').toString('binary'), 'éÿ');
        assert.strictEqual(Buffer.from([0xe9]).toString('ascii'), 'i');
        assert.strictEqual(Buffer.byteLength(bytes.buffer), 3);
        assert(Buffer.isEncoding('BASE64URL'));
        assert(!Buffer.isEncoding('other'));
        const slice = bytes.slice(1);
        slice[0] = 1;
        assert.strictEqual(bytes[1], 1);
        assert(Buffer.concat([slice, Uint8Array.of(2)], 4).equals(Uint8Array.of(1, 255, 2, 0)));
        assert.strictEqual(Buffer.compare(slice, Uint8Array.of(1)), 1);
        assert.strictEqual(require('fs').writeFileSync('bytes', '-_8', 'base64url'), undefined);
        assert.strictEqual(require('fs').readFileSync('bytes', 'hex'), 'fbff');

        assert.strictEqual(inspect(a), '<ref *1> { self: [Circular *1] }');
        const custom = { [inspect.custom](depth, options, inspectAgain) {
          assert.strictEqual(this, custom);
          assert.strictEqual(inspectAgain, inspect);
          return options.stylize('depth: ' + depth, 'number');
        } };
        assert.strictEqual(inspect({ custom }), '{ custom: depth: 1 }');
        assert.strictEqual(inspect(custom, { depth: null }), 'depth: null');
        assert.match(inspect(custom, { customInspect: false }), /Function/);
        const hookError = new Error('custom inspection failed');
        const throwingHook = { [inspect.custom]() { throw hookError; } };
        assert.throws(() => strict.strictEqual(throwingHook, 1), { code: 'ERR_ASSERTION' });
        assert.throws(() => strict.deepStrictEqual(1, { throwingHook }), { code: 'ERR_ASSERTION' });
        assert.throws(() => assert.match('text', throwingHook), { code: 'ERR_INVALID_ARG_TYPE' });
        assert.throws(() => Buffer.from(Object.assign(function invalid() {}, throwingHook)),
          { code: 'ERR_INVALID_ARG_TYPE' });
        assert.throws(() => Buffer.from(Object.assign(Object.create(null), throwingHook)), error => error === hookError);
        assert.strictEqual(inspect({ [inspect.custom]: () => ({ shown: true }) }), '{ shown: true }');
        assert.strictEqual(inspect({ [inspect.custom]: () => undefined }), 'undefined');
        assert.strictEqual(inspect(new Proxy({ x: 5 }, {
          get() { throw Error('unexpected property read'); },
        })), '{ x: 5 }');
        bytes[inspect.custom] = () => 'custom buffer';
        assert.strictEqual(inspect(bytes), 'custom buffer');
        assert.strictEqual(bytes.inspect(), '<Buffer 00 01 ff>');
        assert.strictEqual(inspect([, 1,,]), '[ <1 empty item>, 1, <1 empty item> ]');
        assert.strictEqual(inspect({ get value() { throw Error('getter'); } }), '{ value: [Getter] }');
        assert.strictEqual(inspect({ a: { b: 1 } }, { depth: 0 }), '{ a: [Object] }');
        assert.strictEqual(inspect(new Map([['a', new Set([1, 2])]]), { maxArrayLength: 1 }),
          "Map(1) { 'a' => Set(2) { 1, ... 1 more item } }");
        assert.strictEqual(inspect({ 'odd key': '\ud800' }, { breakLength: 8 }),
          "{\n  'odd key': '\ud800'\n}");
        const handler = { get() { throw new Error('proxy trap called'); } };
        const proxy = new Proxy({ answer: 42 }, handler);
        assert.strictEqual(inspect(proxy), '{ answer: 42 }');
        assert.strictEqual(inspect(proxy, { showProxy: true }), 'Proxy [ { answer: 42 }, { get: [Function: get] } ]');
        assert.strictEqual(inspect(1234567.1234567, { numericSeparator: true }), '1_234_567.123_456_7');
        const detached = new ArrayBuffer(4);
        detached.transfer();
        assert.strictEqual(inspect(detached), 'ArrayBuffer { (detached), byteLength: 0 }');
        assert.strictEqual(inspect({ b: detached }, { depth: 0 }), '{ b: [ArrayBuffer] }');
        assert.strictEqual(inspect({ b: new ArrayBuffer(2) }, { depth: 0 }), '{ b: [ArrayBuffer] }');
        assert.strictEqual(inspect({ b: new SharedArrayBuffer(2) }, { depth: 0 }), '{ b: [SharedArrayBuffer] }');
        assert.strictEqual(inspect({ [inspect.custom](depth, options, render) {
          assert.strictEqual(depth, 0);
          assert.strictEqual(render, inspect);
          assert.strictEqual(options.stylize('plain', 'string'), 'plain');
          return { custom: true };
        } }, { depth: 0 }), '{ custom: true }');
        console.log({ "1st": 'a', nested: [1, 2] }, new Map([[1, new Set([2])]]));
    "#);
    assert_eq!(
        stdout(&output),
        "{ '1st': 'a', nested: [ 1, 2 ] } Map(1) { 1 => Set(1) { 2 } }\n"
    );
}

#[test]
fn http2_and_tty_type_checks_leave_http1_and_piped_stdin_unchanged() {
    let fixture = Fixture::new();
    fixture.write(
        "main.mjs",
        r#"
      import assert from 'node:assert/strict';
      import { ServerResponse } from 'node:http';
      import { Http2ServerResponse } from 'node:http2';
      import { ReadStream } from 'node:tty';
      assert.strictEqual(Object.create(ServerResponse.prototype) instanceof Http2ServerResponse, false);
      if (!process.stdin.isTTY) assert.strictEqual(process.stdin instanceof ReadStream, false);
    "#,
    );
    let output = fixture.run(&["main.mjs"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn net_server_close_releases_listener_before_rebinding() {
    let output = Fixture::new().check(
        r#"
      const net = require('node:net');
      const probe = net.createServer();
      const server = net.createServer();
      probe.listen(0, '0.0.0.0', () => {
        const { port } = probe.address();
        probe.close(() => {
          server.listen(port, '127.0.0.1', () => {
            server.close(() => console.log('rebound'));
          });
        });
      });
    "#,
    );
    assert_eq!(stdout(&output), "rebound\n");
}

#[test]
fn dgram_send_then_close_delivers_datagram_and_calls_back_first() {
    let fixture = Fixture::new();
    let output = fixture.check(
        r#"
        const assert = require('node:assert/strict');
        const { createSocket } = require('node:dgram');
        const { once } = require('node:events');
        (async () => {
          const timer = setTimeout(() => { throw Error('UDP send stalled'); }, 2500);
          const server = createSocket('udp4');
          server.bind(0, '127.0.0.1');
          await once(server, 'listening');
          const client = createSocket('udp4');
          client.connect(server.address().port, '127.0.0.1');
          await once(client, 'connect');
          const packet = once(server, 'message');
          const closed = once(client, 'close');
          let sent = false;
          client.send('queued', (err, size) => {
            assert.ifError(err);
            assert.equal(size, 6);
            sent = true;
          });
          client.close();
          await closed;
          assert(sent);
          const [data] = await packet;
          assert.equal(data.toString(), 'queued');
          const sync = createSocket({
            type: 'udp4',
            lookup: (host, family, callback) => callback(null, '127.0.0.1', 4),
          });
          const listening = once(sync, 'listening');
          sync.bind(0, '127.0.0.1');
          await listening;
          const resolved = once(server, 'message');
          const syncClosed = once(sync, 'close');
          sent = false;
          sync.send('resolved', server.address().port, 'lookup.test', (err, size) => {
            assert.ifError(err);
            assert.equal(size, 8);
            sent = true;
          });
          sync.close();
          await syncClosed;
          assert(sent);
          assert.equal((await resolved)[0].toString(), 'resolved');
          server.close();
          clearTimeout(timer);
          console.log('UDP send before close');
        })().catch(err => process.nextTick(() => { throw err; }));
        "#,
    );
    assert_eq!(stdout(&output).trim(), "UDP send before close");
}

#[test]
fn dgram_close_does_not_wait_for_or_deliver_sends_in_lookup() {
    let fixture = Fixture::new();
    let output = fixture.check(
        r#"
        const assert = require('node:assert/strict');
        const { createSocket } = require('node:dgram');
        const { once } = require('node:events');
        (async () => {
          const timer = setTimeout(() => { throw Error('UDP close stalled'); }, 2500);
          const server = createSocket('udp4');
          const received = [];
          server.on('message', data => received.push(data.toString()));
          server.bind(0, '127.0.0.1');
          await once(server, 'listening');
          const port = server.address().port;
          let resolveLookup;
          const client = createSocket({
            type: 'udp4',
            lookup: (host, options, callback) => {
              if (host === 'lookup.test') resolveLookup = callback;
              else callback(null, host, 4);
            },
          });
          const listening = once(client, 'listening');
          client.bind(0, '127.0.0.1');
          await listening;
          client.send('resolving', port, 'lookup.test', (err) => { assert(err); });
          assert.equal(typeof resolveLookup, 'function');
          const closed = once(client, 'close');
          client.close();
          await closed;
          resolveLookup(null, '127.0.0.1', 4);
          await new Promise(resolve => setTimeout(resolve, 50));
          assert.deepEqual(received, []);
          server.close();
          clearTimeout(timer);
          console.log('UDP close during lookup');
        })().catch(err => process.nextTick(() => { throw err; }));
        "#,
    );
    assert_eq!(stdout(&output).trim(), "UDP close during lookup");
}

#[test]
fn dgram_preserves_packet_boundaries_and_peer_metadata() {
    let fixture = Fixture::new();
    let output = fixture.check(
        r#"
        const assert = require('node:assert/strict');
        const { createSocket } = require('node:dgram');
        const { once } = require('node:events');
        async function exercise(type, host, family) {
          const server = createSocket({ type, ipv6Only: type === 'udp6' });
          server.bind(0, host);
          await once(server, 'listening');
          const peer = server.address();
          const client = createSocket(type);
          client.connect(peer.port, host);
          await once(client, 'connect');
          assert.equal(client.remoteAddress().port, peer.port);
          const data = [Buffer.from('first'), Buffer.alloc(0), Buffer.alloc(60000, 42), Buffer.from('last')];
          const received = [];
          const complete = once(server, 'close');
          server.on('message', (packet, info) => {
            assert.equal(info.address, host);
            assert.equal(info.family, family);
            assert.equal(info.port, client.address().port);
            assert.equal(info.size, packet.length);
            received.push(packet);
            if (received.length === data.length) server.close();
          });
          for (const packet of data) {
            await new Promise((resolve, reject) => client.send(packet, (err, size) => {
              if (err) reject(err);
              else { assert.equal(size, packet.length); resolve(); }
            }));
          }
          await complete;
          assert.deepEqual(received, data);
          client.close();
        }
        (async () => {
          const timer = setTimeout(() => { throw Error('UDP exchange stalled'); }, 3000);
          await exercise('udp4', '127.0.0.1', 'IPv4');
          await exercise('udp6', '::1', 'IPv6');
          clearTimeout(timer);
          console.log('UDP packets');
        })().catch((err) => { process.nextTick(() => { throw err; }); });
        "#,
    );
    assert_eq!(stdout(&output).trim(), "UDP packets");
}

#[cfg(target_os = "linux")]
#[test]
fn dgram_receives_ipv4_multicast_on_the_loopback_interface() {
    let fixture = Fixture::new();
    let output = fixture.check(
        r#"
        const assert = require('node:assert/strict');
        const { createSocket } = require('node:dgram');
        const { once } = require('node:events');
        (async () => {
          const timer = setTimeout(() => { throw Error('Multicast stalled'); }, 3000);
          const group = '239.255.42.1';
          const receiver = createSocket({ type: 'udp4', reuseAddr: true });
          receiver.addMembership(group, '127.0.0.1');
          const sender = createSocket('udp4');
          sender.bind(0, '127.0.0.1');
          await once(sender, 'listening');
          sender.setMulticastInterface('127.0.0.1');
          sender.setMulticastTTL(1);
          sender.setMulticastLoopback(true);
          sender.send('multicast', receiver.address().port, group);
          const [data, peer] = await once(receiver, 'message');
          assert.equal(data.toString(), 'multicast');
          assert.equal(peer.address, '127.0.0.1');
          receiver.dropMembership(group, '127.0.0.1');
          sender.close();
          receiver.close();
          clearTimeout(timer);
          console.log('UDP multicast');
        })().catch((err) => { process.nextTick(() => { throw err; }); });
        "#,
    );
    assert_eq!(stdout(&output).trim(), "UDP multicast");
}

#[test]
fn dns_hostname_resolution() {
    let f = Fixture::new();
    let output = f.check(
        r#"
        const assert = require('node:assert/strict');
        const dgram = require('node:dgram');
        const dns = require('node:dns').promises;
        const net = require('node:net');
        const { once } = require('node:events');

        (async () => {
          const timeout = setTimeout(() => { throw new Error('DNS test timed out'); }, 5000);
          assert.deepEqual(await dns.lookup('127.0.0.1', { all: true, family: 6 }),
                           [{ address: '127.0.0.1', family: 4 }]);
          for (const hostname of ['127.1', '127.0.1', '0177.0.0.01', '0x7f000001', '2130706433']) {
            assert.deepEqual(await dns.lookup(hostname, { all: true }),
                             [{ address: '127.0.0.1', family: 4 }]);
          }
          await assert.rejects(dns.lookup('127.1', { family: 6 }), { code: 'ENOTFOUND' });
          const loopbacks = await dns.lookup('localhost', { all: true, order: 'ipv4first' });
          assert.deepEqual(loopbacks[0], { address: '127.0.0.1', family: 4 });
          assert.deepEqual(await dns.lookup('localhost', { family: 4 }), loopbacks[0]);
          await assert.rejects(dns.lookup('does-not-exist.invalid.'), {
            code: 'ENOTFOUND', syscall: 'getaddrinfo', hostname: 'does-not-exist.invalid.',
          });

          const fixture = dgram.createSocket('udp4');
          fixture.on('message', (query, peer) => {
            let questionEnd = 12;
            while (query[questionEnd]) questionEnd += 1 + query[questionEnd];
            questionEnd += 5;
            const header = Buffer.from(query.subarray(0, 12));
            header.writeUInt16BE(0x8180, 2);
            header.writeUInt16BE(1, 6);
            header.writeUInt16BE(0, 10);
            const type = query.readUInt16BE(questionEnd - 4);
            const data = type === 12 ? Buffer.from('\x07fixture\x04test\0', 'ascii')
                                     : Buffer.from([192, 0, 2, 42]);
            const answer = Buffer.from([0xc0, 12, 0, type, 0, 1, 0, 0, 0, 30, 0, data.length]);
            fixture.send(Buffer.concat([header, query.subarray(12, questionEnd), answer, data]),
                         peer.port, peer.address);
          });
          fixture.bind(0, '127.0.0.1');
          await once(fixture, 'listening');
          const resolver = new dns.Resolver();
          resolver.setServers([`127.0.0.1:${fixture.address().port}`]);
          assert.deepEqual(await resolver.resolve4('fixture.test', { ttl: true }),
                           [{ address: '192.0.2.42', ttl: 30 }]);
          assert.deepEqual(await resolver.reverse('127.0.0.1'), ['fixture.test']);
          const silent = dgram.createSocket('udp4');
          silent.bind(0, '127.0.0.1');
          await once(silent, 'listening');
          resolver.setServers([
            `127.0.0.1:${silent.address().port}`,
            `127.0.0.1:${fixture.address().port}`,
          ]);
          assert.deepEqual(await resolver.resolve4('fixture.test'), ['192.0.2.42']);
          silent.close();
          fixture.close();

          const tcp = net.createServer(socket => socket.end());
          tcp.listen(0, 'localhost');
          await once(tcp, 'listening');
          const socket = net.connect({ host: 'localhost', port: tcp.address().port });
          await once(socket, 'connect');
          socket.destroy();
          tcp.close();

          let port;
          const server = Oden.serve({
            hostname: 'localhost', port: 0, onListen: (info) => { port = info.port; },
            fetch: () => new Response('ok'),
          });
          assert.equal(await (await fetch(`http://localhost:${port}/`)).text(), 'ok');
          server.shutdown();
          clearTimeout(timeout);
          console.log('DNS hostname resolution');
        })().catch(err => { process.nextTick(() => { throw err; }); });
        "#,
    );
    assert_eq!(stdout(&output).trim(), "DNS hostname resolution");
}

#[test]
#[cfg(windows)]
fn dns_lookup_without_system_root() {
    let output = Command::new(env!("CARGO_BIN_EXE_oden3"))
        .env_remove("SystemRoot")
        .args([
            "-e",
            r#"
            const timeout = setTimeout(() => { throw new Error('DNS lookup did not settle'); }, 5000);
            require('node:dns').lookup('localhost', (err, address) => {
              clearTimeout(timeout);
              if (err) throw err;
              console.log(address);
            });
            "#,
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", stderr(&output));
    assert!(matches!(stdout(&output).trim(), "127.0.0.1" | "::1"));
}

#[test]
fn network_dns_dgram_ipc_and_tls_basics() {
    let f = Fixture::new();
    f.write(
        "ipc-child.js",
        r#"
        process.on('message', (msg) => {
          process.send({ echo: msg.value + 1 });
          process.disconnect();
        });
        process.send({ ready: true });
        "#,
    );
    f.check(
        r#"
      const assert = require('node:assert/strict');
      const net = require('node:net');
      const dgram = require('node:dgram');
      const dns = require('node:dns');
      const https = require('node:https');
      const os = require('node:os');
      const cp = require('node:child_process');
      const path = require('node:path');

      // os.networkInterfaces
      const ifaces = os.networkInterfaces();
      assert.strictEqual(typeof ifaces, 'object');

      // dns.lookup for literal IP and result order
      dns.setDefaultResultOrder('ipv4first');
      assert.strictEqual(dns.getDefaultResultOrder(), 'ipv4first');
      dns.lookup('127.0.0.1', (err, addr, fam) => {
        assert.ifError(err);
        assert.strictEqual(addr, '127.0.0.1');
        assert.strictEqual(fam, 4);
      });

      // TCP echo via node:net
      const tcpServer = net.createServer((sock) => {
        sock.on('data', (chunk) => sock.end(chunk));
      });
      tcpServer.listen(0, '127.0.0.1', () => {
        const client = net.createConnection({ host: '127.0.0.1', port: tcpServer.address().port });
        const chunks = [];
        client.on('data', (c) => chunks.push(c));
        client.on('end', () => {
          assert.strictEqual(Buffer.concat(chunks).toString(), 'ping');
          tcpServer.close();
        });
        client.write('ping');
      });

      // UDP echo via node:dgram
      const udpServer = dgram.createSocket('udp4');
      udpServer.on('message', (msg, rinfo) => {
        assert.strictEqual(msg.toString(), 'hello-udp');
        udpServer.close();
      });
      udpServer.bind(0, '127.0.0.1', () => {
        const udpClient = dgram.createSocket('udp4');
        udpClient.send('hello-udp', udpServer.address().port, '127.0.0.1', (err) => {
          assert.ifError(err);
          udpClient.close();
        });
      });

      // fork IPC
      const child = cp.fork(path.join(process.cwd(), 'ipc-child.js'));
      let sawEcho = false;
      child.on('message', (msg) => {
        if (msg.ready) child.send({ value: 41 });
        if (msg.echo !== undefined) {
          assert.strictEqual(msg.echo, 42);
          sawEcho = true;
        }
      });
      child.on('exit', (code) => {
        assert.strictEqual(code, 0);
        assert.strictEqual(sawEcho, true);
      });

      // https tlsClientError when server has no cert
      const tlsServer = https.createServer();
      let sawTlsErr = false;
      tlsServer.on('tlsClientError', (err, sock) => {
        assert.ok(err);
        assert.ok(sock.localPort > 0);
        assert.ok(sock.remotePort > 0);
        sawTlsErr = true;
      });
      tlsServer.listen(0, '127.0.0.1', () => {
        const req = https.request({ hostname: '127.0.0.1', port: tlsServer.address().port });
        req.on('error', () => {
          assert.strictEqual(sawTlsErr, true);
          tlsServer.close();
        });
        req.end();
      });
    "#,
    );
}

#[test]
fn web_stream_byob_rejects_short_reads_after_close_is_requested() {
    let output = Fixture::new().check(r#"
      const assert = require('node:assert/strict');
      (async () => {
        const stream = new ReadableStream({
          type: 'bytes',
          start(controller) {
            controller.enqueue(new Uint8Array([1, 2, 3]));
            controller.close();
          },
        });
        const reader = stream.getReader({ mode: 'byob' });
        assert.deepStrictEqual([...(await reader.read(new Uint8Array(2), { min: 2 })).value], [1, 2]);
        const reason = await reader.read(new Uint8Array(4), { min: 2 }).catch(error => error);
        assert.ok(reason instanceof TypeError);
        await assert.rejects(reader.closed, error => error === reason);
        console.log('short BYOB read rejected');
      })().catch(error => { console.error(error); process.exitCode = 1; });
    "#);
    assert_eq!(stdout(&output), "short BYOB read rejected\n");
}

#[test]
fn web_stream_byte_tee_isolates_incomplete_elements_at_close() {
    let output = Fixture::new().check(r#"
      const assert = require('node:assert/strict');
      (async () => {
        let source;
        const stream = new ReadableStream({ type: 'bytes', start(controller) { source = controller; } });
        const [left, right] = stream.tee();
        const byob = left.getReader({ mode: 'byob' });
        const plain = right.getReader();
        const partial = assert.rejects(byob.read(new Uint16Array(1)), TypeError);
        const byte = plain.read();
        source.enqueue(new Uint8Array([42]));
        assert.deepStrictEqual([...(await byte).value], [42]);
        const end = plain.read();
        source.close();
        source.byobRequest?.respond(0);
        await partial;
        assert.deepStrictEqual(await end, { value: undefined, done: true });
        await plain.closed;
        console.log('tee branch closed independently');
      })().catch(error => { console.error(error); process.exitCode = 1; });
    "#);
    assert_eq!(stdout(&output), "tee branch closed independently\n");
}

#[test]
fn web_stream_pipe_waits_for_a_write_in_an_erroring_sink() {
    let output = Fixture::new().check(r#"
      const assert = require('node:assert/strict');
      (async () => {
        const reason = new Error('controller error');
        const entered = Promise.withResolvers();
        const gate = Promise.withResolvers();
        let canceled;
        let settled = false;
        const source = new ReadableStream({
          start(controller) { controller.enqueue('chunk'); },
          cancel(error) { canceled = error; },
        });
        const sink = new WritableStream({
          write(chunk, controller) {
            controller.error(reason);
            entered.resolve();
            return gate.promise;
          },
        });
        const piping = assert.rejects(source.pipeTo(sink), error => error === reason).then(() => { settled = true; });
        await entered.promise;
        await new Promise(resolve => setTimeout(resolve, 0));
        assert.strictEqual(canceled, undefined);
        assert.strictEqual(settled, false);
        assert.ok(source.locked && sink.locked);
        gate.reject(new Error('later write error'));
        await piping;
        assert.strictEqual(canceled, reason);
        assert.ok(!source.locked && !sink.locked);
        console.log('pipe waited for the erroring sink');
      })().catch(error => { console.error(error); process.exitCode = 1; });
    "#);
    assert_eq!(stdout(&output), "pipe waited for the erroring sink\n");
}

#[test]
fn web_stream_pipe_keeps_locks_until_the_last_write_settles_after_source_closes() {
    let output = Fixture::new().check(
        r#"
      const assert = require('node:assert/strict');
      (async () => {
        for (const preventClose of [false, true]) {
          const reason = new Error('controller error during final write');
          const entered = Promise.withResolvers();
          const gate = Promise.withResolvers();
          let settled = false;
          const source = new ReadableStream({
            start(controller) {
              controller.enqueue('last chunk');
              controller.close();
            },
          });
          const sink = new WritableStream({
            write(chunk, controller) {
              assert.strictEqual(chunk, 'last chunk');
              controller.error(reason);
              entered.resolve();
              return gate.promise;
            },
          });
          const pipe = source.pipeTo(sink, { preventClose });
          const done = preventClose ? pipe : assert.rejects(pipe, error => error === reason);
          const observed = done.then(() => { settled = true; });
          await entered.promise;
          await new Promise(resolve => setTimeout(resolve, 0));
          assert.strictEqual(settled, false);
          assert.ok(source.locked && sink.locked);
          gate.resolve();
          await observed;
          assert.ok(!source.locked && !sink.locked);
        }
        console.log('pipe kept locks until the final write settled');
      })().catch(error => { console.error(error); process.exitCode = 1; });
    "#,
    );
    assert_eq!(
        stdout(&output),
        "pipe kept locks until the final write settled\n"
    );
}

#[test]
fn web_stream_pipe_abort_waits_for_the_write_that_aborted_it() {
    let output = Fixture::new().check(r#"
      const assert = require('node:assert/strict');
      (async () => {
        for (const preventAbort of [false, true]) {
          const abort = new AbortController();
          const reason = new Error('abort during write');
          const entered = Promise.withResolvers();
          const gate = Promise.withResolvers();
          const events = [];
          let settled = false;
          const source = new ReadableStream({
            start(controller) { controller.enqueue('chunk'); },
            cancel(error) {
              assert.strictEqual(error, reason);
              events.push('cancel');
            },
          });
          const sink = new WritableStream({
            write() {
              abort.abort(reason);
              entered.resolve();
              return gate.promise.then(() => { events.push('write finished'); });
            },
            abort(error) {
              assert.strictEqual(error, reason);
              events.push('abort');
            },
          });
          const piping = assert.rejects(source.pipeTo(sink, { signal: abort.signal, preventAbort }),
            error => error === reason).then(() => { settled = true; });
          await entered.promise;
          await new Promise(resolve => setTimeout(resolve, 0));
          assert.deepStrictEqual(events, []);
          assert.strictEqual(settled, false);
          assert.ok(source.locked && sink.locked);
          gate.resolve();
          await piping;
          assert.deepStrictEqual(events, preventAbort ? ['write finished', 'cancel'] : ['write finished', 'abort', 'cancel']);
          assert.ok(!source.locked && !sink.locked);
        }
        console.log('pipe abort waited for the write');
      })().catch(error => { console.error(error); process.exitCode = 1; });
    "#);
    assert_eq!(stdout(&output), "pipe abort waited for the write\n");
}

#[test]
fn web_stream_pipe_rejects_a_destination_with_an_erroring_close_in_flight() {
    let output = Fixture::new().check(r#"
      const assert = require('node:assert/strict');
      (async () => {
        const entered = Promise.withResolvers();
        const gate = Promise.withResolvers();
        let controller;
        let canceled;
        const sink = new WritableStream({
          start(value) { controller = value; },
          close() { entered.resolve(); return gate.promise; },
        });
        const writer = sink.getWriter();
        const closing = writer.close();
        await entered.promise;
        writer.releaseLock();
        controller.error(new Error('error during close'));
        const source = new ReadableStream({ cancel(error) { canceled = error; } });
        const piping = assert.rejects(source.pipeTo(sink), error => error instanceof TypeError && error === canceled);
        gate.resolve();
        await closing;
        await piping;
        assert.ok(!source.locked && !sink.locked);
        console.log('pipe rejected the closing destination');
      })().catch(error => { console.error(error); process.exitCode = 1; });
    "#);
    assert_eq!(stdout(&output), "pipe rejected the closing destination\n");
}

#[test]
fn web_streams_handle_byob_backpressure_and_cancellation() {
    let output = Fixture::new().check(r#"
      const assert = require('node:assert/strict');
      (async () => {
        let source;
        const stream = new ReadableStream({ type: 'bytes', start(c) { source = c; } });
        const [left, right] = stream.tee();
        const one = left.getReader({ mode: 'byob' });
        const two = right.getReader();
        const buffer = new ArrayBuffer(8);
        const pending = one.read(new Uint16Array(buffer, 2, 2), { min: 2 });
        assert.strictEqual(buffer.byteLength, 0);
        const chunk = new Uint8Array([1, 2, 3, 4]);
        source.enqueue(chunk);
        assert.strictEqual(chunk.byteLength, 0);
        source.close();
        const { value, done } = await pending;
        assert.strictEqual(done, false);
        assert.strictEqual(value.byteOffset, 2);
        assert.deepStrictEqual([...new Uint8Array(value.buffer, 2, 4)], [1, 2, 3, 4]);
        assert.deepStrictEqual([...(await two.read()).value], [1, 2, 3, 4]);
        assert.strictEqual((await one.read(new Uint8Array(1))).done, true);
        assert.strictEqual((await two.read()).done, true);

        const transformed = new TransformStream({ transform(chunk, controller) { controller.enqueue(chunk * 2); } });
        const writer = transformed.writable.getWriter();
        const written = writer.write(21);
        assert.strictEqual(writer.desiredSize, 0);
        const reader = transformed.readable.getReader();
        assert.deepStrictEqual(await reader.read(), { value: 42, done: false });
        await written;
        await writer.ready;
        await writer.close();
        assert.deepStrictEqual(await reader.read(), { value: undefined, done: true });

        const signal = new AbortController();
        const reason = new Error('stop');
        const canceled = [];
        const input = new ReadableStream({ cancel(value) { canceled.push(value); } }, { highWaterMark: 0 });
        const output = new WritableStream({ abort(value) { canceled.push(value); } });
        const piped = input.pipeTo(output, { signal: signal.signal });
        signal.abort(reason);
        await assert.rejects(piped, error => error === reason);
        assert.deepStrictEqual(canceled, [reason, reason]);
        assert.strictEqual(input.locked, false);
        assert.strictEqual(output.locked, false);

        const response = new Response('body');
        const bodyReader = response.body.getReader();
        await bodyReader.read();
        bodyReader.releaseLock();
        assert.strictEqual(response.bodyUsed, true);
        await assert.rejects(response.text(), TypeError);
        console.log('web streams ok');
      })().catch(error => { console.error(error); process.exitCode = 1; });
    "#);
    assert_eq!(stdout(&output), "web streams ok\n");
}

#[test]
fn web_text_encoding_streams() {
    let output = Fixture::new().check(r#"
      const assert = require('node:assert/strict');
      async function collect(stream) {
        const chunks = [];
        const reader = stream.getReader();
        for (;;) {
          const { value, done } = await reader.read();
          if (done) break;
          chunks.push(value);
        }
        return chunks;
      }
      function concatBytes(chunks) {
        const total = chunks.reduce((n, c) => n + c.byteLength, 0);
        const out = new Uint8Array(total);
        let offset = 0;
        for (const c of chunks) { out.set(c, offset); offset += c.byteLength; }
        return out;
      }
      async function pipeChunks(chunks, transform) {
        const readable = new ReadableStream({
          start(controller) {
            for (const chunk of chunks) controller.enqueue(chunk);
            controller.close();
          },
        });
        return collect(readable.pipeThrough(transform));
      }
      (async () => {
        const tes = new TextEncoderStream();
        assert.strictEqual(tes.encoding, 'utf-8');
        assert.ok(tes.readable instanceof ReadableStream);
        assert.ok(tes.writable instanceof WritableStream);
        assert.strictEqual(Object.prototype.toString.call(tes), '[object TextEncoderStream]');

        const encoded = await pipeChunks(['hello ', '世界', ''], tes);
        assert.ok(encoded.every(c => c instanceof Uint8Array && !Buffer.isBuffer(c)));
        assert.strictEqual(encoded.length, 2);
        assert.strictEqual(new TextDecoder().decode(concatBytes(encoded)), 'hello 世界');

        // Split surrogate pairs across chunks (including empty chunk in between)
        const pairBytes = concatBytes(await pipeChunks(['\uD83D', '', '\uDE00'], new TextEncoderStream()));
        assert.deepStrictEqual([...pairBytes], [0xf0, 0x9f, 0x98, 0x80]);

        // Lone high surrogate followed by ASCII
        const highAscii = concatBytes(await pipeChunks(['\uD83D', 'a'], new TextEncoderStream()));
        assert.deepStrictEqual([...highAscii], [0xef, 0xbf, 0xbd, 0x61]);

        // Consecutive high surrogates followed by low surrogate
        const doubleHigh = concatBytes(await pipeChunks(['\uD83D', '\uD83D', '\uDE00'], new TextEncoderStream()));
        assert.deepStrictEqual([...doubleHigh], [0xef, 0xbf, 0xbd, 0xf0, 0x9f, 0x98, 0x80]);

        // Trailing high surrogate at EOF
        const trailingHigh = concatBytes(await pipeChunks(['\uD83D'], new TextEncoderStream()));
        assert.deepStrictEqual([...trailingHigh], [0xef, 0xbf, 0xbd]);

        // Lone low surrogate
        const loneLow = concatBytes(await pipeChunks(['\uDE00'], new TextEncoderStream()));
        assert.deepStrictEqual([...loneLow], [0xef, 0xbf, 0xbd]);

        // Coercion and Symbol rejection
        const coerced = concatBytes(await pipeChunks([123, null, undefined, { toString: () => '!' }], new TextEncoderStream()));
        assert.strictEqual(new TextDecoder().decode(coerced), '123nullundefined!');
        await assert.rejects(pipeChunks([Symbol('x')], new TextEncoderStream()), TypeError);

        // TextDecoderStream basics & options
        const tds = new TextDecoderStream();
        assert.strictEqual(tds.encoding, 'utf-8');
        assert.strictEqual(tds.fatal, false);
        assert.strictEqual(tds.ignoreBOM, false);
        assert.ok(tds.readable instanceof ReadableStream);
        assert.ok(tds.writable instanceof WritableStream);
        assert.strictEqual(Object.prototype.toString.call(tds), '[object TextDecoderStream]');
        assert.throws(() => new TextDecoderStream('not-an-encoding'), RangeError);
        assert.throws(() => new TextDecoderStream('utf-8', 'bad'), TypeError);
        assert.strictEqual(new TextDecoderStream('utf-8', null).encoding, 'utf-8');

        // Multi-byte UTF-8 split byte-by-byte
        const emojiBytes = new TextEncoder().encode('A€😀');
        const decodedParts = await pipeChunks([...emojiBytes].map(b => new Uint8Array([b])), tds);
        assert.strictEqual(decodedParts.join(''), 'A€😀');

        // BOM stripping (split across chunks) vs ignoreBOM: true
        const strippedBom = await pipeChunks(
          [new Uint8Array([0xef, 0xbb]), new Uint8Array([0xbf, 0x61])],
          new TextDecoderStream('utf-8'),
        );
        assert.strictEqual(strippedBom.join(''), 'a');
        const keptBom = await pipeChunks(
          [new Uint8Array([0xef, 0xbb, 0xbf, 0x61])],
          new TextDecoderStream('utf-8', { ignoreBOM: true }),
        );
        assert.strictEqual(keptBom.join(''), '\uFEFFa');

        // fatal: true vs fatal: false on invalid and truncated sequences
        await assert.rejects(
          pipeChunks([new Uint8Array([0xff])], new TextDecoderStream('utf-8', { fatal: true })),
          TypeError,
        );
        await assert.rejects(
          pipeChunks([new Uint8Array([0xe2, 0x82])], new TextDecoderStream('utf-8', { fatal: true })),
          TypeError,
        );
        const nonFatalTrunc = await pipeChunks([new Uint8Array([0xe2, 0x82])], new TextDecoderStream('utf-8'));
        assert.strictEqual(nonFatalTrunc.join(''), '\uFFFD');

        // Non-UTF-8 encoding (utf-16le) split across chunks
        const utf16 = await pipeChunks(
          [new Uint8Array([0x41]), new Uint8Array([0x00, 0x42, 0x00])],
          new TextDecoderStream('utf-16le'),
        );
        assert.strictEqual(utf16.join(''), 'AB');

        // BufferSource variants (ArrayBuffer, DataView, subarray) and non-BufferSource rejection
        const backing = new Uint8Array([0, 0x68, 0x69, 0]);
        const fromViews = await pipeChunks(
          [backing.subarray(1, 2), new DataView(backing.buffer, 2, 1), new Uint8Array([0x21]).buffer],
          new TextDecoderStream(),
        );
        assert.strictEqual(fromViews.join(''), 'hi!');
        await assert.rejects(pipeChunks(['not-bytes'], new TextDecoderStream()), TypeError);

        // Full round-trip
        const roundTrip = await collect(
          new ReadableStream({
            start(controller) {
              controller.enqueue('WinterTC ');
              controller.enqueue('\uD83D');
              controller.enqueue('\uDE80 日本語');
              controller.close();
            },
          }).pipeThrough(new TextEncoderStream()).pipeThrough(new TextDecoderStream()),
        );
        assert.strictEqual(roundTrip.join(''), 'WinterTC 🚀 日本語');

        console.log('text encoding streams ok');
      })();
    "#);
    assert_eq!(stdout(&output), "text encoding streams ok\n");
}

#[test]
fn web_compression_streams() {
    let output = Fixture::new().check(r#"
      const assert = require('node:assert/strict');
      const zlib = require('node:zlib');
      async function collectBytes(stream) {
        const chunks = [];
        const reader = stream.getReader();
        for (;;) {
          const { value, done } = await reader.read();
          if (done) break;
          assert.ok(value instanceof Uint8Array && !Buffer.isBuffer(value));
          chunks.push(value);
        }
        const total = chunks.reduce((n, c) => n + c.byteLength, 0);
        const out = new Uint8Array(total);
        let offset = 0;
        for (const c of chunks) { out.set(c, offset); offset += c.byteLength; }
        return out;
      }
      async function pipeBytes(chunks, transform) {
        const readable = new ReadableStream({
          start(controller) {
            for (const chunk of chunks) controller.enqueue(chunk);
            controller.close();
          },
        });
        return collectBytes(readable.pipeThrough(transform));
      }
      (async () => {
        // Constructor validation
        for (const Cls of [CompressionStream, DecompressionStream]) {
          assert.throws(() => new Cls(), TypeError);
          assert.throws(() => new Cls(''), TypeError);
          assert.throws(() => new Cls('invalid'), TypeError);
          assert.throws(() => new Cls('br'), TypeError);
          assert.throws(() => new Cls(null), TypeError);
          assert.throws(() => new Cls('toString'), TypeError);
          assert.throws(() => new Cls('__proto__'), TypeError);
          assert.throws(() => new Cls(Symbol('gzip')), TypeError);
          const inst = new Cls({ toString: () => 'gzip' });
          assert.ok(inst.readable instanceof ReadableStream);
          assert.ok(inst.writable instanceof WritableStream);
          assert.strictEqual(Object.prototype.toString.call(inst), `[object ${Cls.name}]`);
          await inst.readable.cancel();
        }

        const formats = [
          ['gzip', zlib.gzipSync, zlib.gunzipSync],
          ['deflate', zlib.deflateSync, zlib.inflateSync],
          ['deflate-raw', zlib.deflateRawSync, zlib.inflateRawSync],
          ['brotli', zlib.brotliCompressSync, zlib.brotliDecompressSync],
        ];
        const encoder = new TextEncoder();
        const decoder = new TextDecoder();
        const largeText = 'WinterTC compression stream test 0123456789 日本語\n'.repeat(3000);
        const largeBytes = encoder.encode(largeText);

        for (const [format, nodeCompress, nodeDecompress] of formats) {
          // Empty input round-trip
          const emptyCompressed = await pipeBytes([], new CompressionStream(format));
          assert.ok(emptyCompressed.byteLength > 0);
          const emptyDecompressed = await pipeBytes([emptyCompressed], new DecompressionStream(format));
          assert.strictEqual(emptyDecompressed.byteLength, 0);

          // Small text & interop with node:zlib
          const sample = encoder.encode('hello ' + format + ' world!');
          const compressed = await pipeBytes([sample.subarray(0, 5), new Uint8Array(0), sample.subarray(5)], new CompressionStream(format));
          assert.strictEqual(nodeDecompress(compressed).toString(), 'hello ' + format + ' world!');

          // Byte-by-byte decompression of node:zlib output
          const nodeOut = new Uint8Array(nodeCompress(sample));
          const byteByByte = await pipeBytes([...nodeOut].map(b => new Uint8Array([b])), new DecompressionStream(format));
          assert.strictEqual(decoder.decode(byteByByte), 'hello ' + format + ' world!');

          // Large multi-chunk round-trip
          const largeChunks = [];
          for (let i = 0; i < largeBytes.length; i += 16384) largeChunks.push(largeBytes.subarray(i, i + 16384));
          const largeCompressed = await pipeBytes(largeChunks, new CompressionStream(format));
          assert.ok(largeCompressed.byteLength < largeBytes.byteLength);
          const largeDecompressed = await pipeBytes([largeCompressed], new DecompressionStream(format));
          assert.strictEqual(decoder.decode(largeDecompressed), largeText);

          // BufferSource variants (ArrayBuffer, DataView)
          const buf = encoder.encode('abcd');
          const viewCompressed = await pipeBytes([buf.subarray(0, 2).buffer.slice(0, 2), new DataView(buf.buffer, 2, 2)], new CompressionStream(format));
          assert.strictEqual(decoder.decode(await pipeBytes([viewCompressed], new DecompressionStream(format))), 'abcd');

          // Non-BufferSource rejection
          await assert.rejects(pipeBytes(['string'], new CompressionStream(format)), TypeError);
          await assert.rejects(pipeBytes(['string'], new DecompressionStream(format)), TypeError);

          // Decompression error cases: empty, truncated, corrupt, trailing junk (same chunk & next chunk)
          await assert.rejects(pipeBytes([], new DecompressionStream(format)), TypeError);
          await assert.rejects(pipeBytes([compressed.subarray(0, compressed.byteLength - 1)], new DecompressionStream(format)), TypeError);
          await assert.rejects(pipeBytes([new Uint8Array([0xde, 0xad, 0xbe, 0xef, 0x00, 0x01])], new DecompressionStream(format)), TypeError);

          const withZeroJunk = new Uint8Array(compressed.byteLength + 1);
          withZeroJunk.set(compressed);
          withZeroJunk[compressed.byteLength] = 0x00;
          await assert.rejects(pipeBytes([withZeroJunk], new DecompressionStream(format)), TypeError);
          await assert.rejects(pipeBytes([compressed, new Uint8Array([0x00])], new DecompressionStream(format)), TypeError);

          const withJunk = new Uint8Array(compressed.byteLength + 2);
          withJunk.set(compressed);
          withJunk[compressed.byteLength] = 0x4d;
          withJunk[compressed.byteLength + 1] = 0x4e;
          await assert.rejects(pipeBytes([withJunk], new DecompressionStream(format)), TypeError);
          await assert.rejects(pipeBytes([compressed, new Uint8Array([0x4d])], new DecompressionStream(format)), TypeError);
        }

        // Concatenated gzip members must be rejected per Compression Streams Standard (single gzip member)
        const gz1 = new Uint8Array(zlib.gzipSync('hello '));
        const gz2 = new Uint8Array(zlib.gzipSync('gzip'));
        const concatGzip = new Uint8Array(gz1.byteLength + gz2.byteLength);
        concatGzip.set(gz1);
        concatGzip.set(gz2, gz1.byteLength);
        await assert.rejects(pipeBytes([concatGzip], new DecompressionStream('gzip')), TypeError);
        await assert.rejects(pipeBytes([gz1, gz2], new DecompressionStream('gzip')), TypeError);

        // Response body pipeline: text -> TextEncoderStream -> CompressionStream -> DecompressionStream -> TextDecoderStream
        const res = new Response('piped through all four streams! 🎉');
        const pipeline = res.body
          .pipeThrough(new CompressionStream('gzip'))
          .pipeThrough(new DecompressionStream('gzip'))
          .pipeThrough(new TextDecoderStream());
        const reader = pipeline.getReader();
        let text = '';
        for (;;) {
          const { value, done } = await reader.read();
          if (done) break;
          text += value;
        }
        assert.strictEqual(text, 'piped through all four streams! 🎉');

        console.log('compression streams ok');
      })();
    "#);
    assert_eq!(stdout(&output), "compression streams ok\n");
}

#[test]
fn wpt_webidl_conformance() {
    let output = Fixture::new().check(r#"
      'use strict';
      const assert = require('node:assert/strict');
      (async () => {
        const cryptoDesc = Object.getOwnPropertyDescriptor(globalThis, 'crypto');
        assert.strictEqual(typeof cryptoDesc.get, 'function');
        assert.strictEqual(cryptoDesc.get.name, 'get crypto');
        assert.throws(() => cryptoDesc.get.call({}), TypeError);

        const perfDesc = Object.getOwnPropertyDescriptor(globalThis, 'performance');
        assert.strictEqual(typeof perfDesc.get, 'function');
        assert.strictEqual(typeof perfDesc.set, 'function');
        assert.throws(() => perfDesc.get.call({}), TypeError);
        assert.throws(() => perfDesc.set.call({}, 1), TypeError);

        assert.throws(() => structuredClone(new URL('https://example.com/')), DOMException);
        assert.throws(() => structuredClone(new URLSearchParams('a=1')), DOMException);

        const domErr = new DOMException('boom', 'DOMStringSizeError');
        assert.strictEqual(domErr.code, 0);
        assert.strictEqual(Error.isError(domErr), true);
        assert.strictEqual(Object.getPrototypeOf(DOMException), Function.prototype);
        assert.strictEqual(Object.hasOwn(domErr, 'message'), false);
        assert.strictEqual(Object.prototype.toString.call(domErr), '[object DOMException]');

        assert.throws(() => new Blob(new Date()), TypeError);
        assert.strictEqual(await new Blob(['abcd']).slice(1.5, 3.5).text(), 'cd');
        const tsReader = new Blob(['hello']).textStream().getReader();
        assert.strictEqual((await tsReader.read()).value, 'hello');

        const ev = new Event('x');
        assert.strictEqual(ev.target, null);
        assert.strictEqual(ev.srcElement, null);
        assert.strictEqual(Object.getOwnPropertyDescriptor(ev, 'isTrusted').configurable, false);
        assert.throws(() => new EventTarget().addEventListener('x', () => {}, { signal: null }), TypeError);

        let sizeThis = 'unset';
        const ws = new WritableStream({}, { size() { 'use strict'; sizeThis = this; return 1; } });
        await ws.getWriter().write('a');
        assert.strictEqual(sizeThis, undefined);
        assert.throws(() => Object.getOwnPropertyDescriptor(ByteLengthQueuingStrategy.prototype, 'highWaterMark').get.call({}), TypeError);

        const sab = new SharedArrayBuffer(4);
        const cs = new CompressionStream('gzip');
        const csWriter = cs.writable.getWriter();
        const csRead = cs.readable.getReader().read().catch(() => {});
        await assert.rejects(csWriter.write(new Uint8Array(sab)), TypeError);
        await csRead;

        console.log('wpt webidl ok');
      })().catch((e) => { console.error(e); process.exitCode = 1; });
    "#);
    assert_eq!(stdout(&output), "wpt webidl ok\n");
}
