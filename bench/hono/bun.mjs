import options from './app.mjs';

const server = Bun.serve({ ...options, development: false });
console.log(server.port);
