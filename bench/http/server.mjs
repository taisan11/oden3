import * as http from 'node:http';
import * as https from 'node:https';
import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';

function handle(req, res) {
  if (req.url === '/text') {
    res.setHeader('content-type', 'text/plain');
    res.end('Hello, Hono!');
  } else if (req.url === '/json') {
    res.setHeader('content-type', 'application/json');
    res.end(JSON.stringify({ message: 'Hello, Hono!' }));
  } else if (req.url?.startsWith('/users/')) {
    res.setHeader('content-type', 'application/json');
    res.end(JSON.stringify({ id: req.url.slice('/users/'.length) }));
  } else {
    res.statusCode = 404;
    res.end();
  }
}

const fixture = (name) => readFileSync(fileURLToPath(new URL('../../tests/fixtures/tls/' + name, import.meta.url)));
const server = process.argv.includes('--tls')
  ? https.createServer({ key: fixture('server-key.pem'), cert: fixture('server-cert.pem') }, handle)
  : http.createServer(handle);

server.listen(0, '127.0.0.1', () => console.log(server.address().port));
