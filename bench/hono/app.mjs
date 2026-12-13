import { Hono } from 'hono';

const app = new Hono();
app.get('/text', (c) => c.text('Hello, Hono!'));
app.get('/json', (c) => c.json({ message: 'Hello, Hono!' }));
app.get('/users/:id', (c) => c.json({ id: c.req.param('id') }));

export default {
  hostname: '127.0.0.1',
  port: 0,
  fetch: app.fetch,
};
