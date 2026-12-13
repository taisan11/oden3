import { createServer } from 'node:http';

const server = createServer((req, res) => {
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
});

server.listen(0, '127.0.0.1', () => console.log(server.address().port));
