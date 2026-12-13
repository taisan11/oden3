import options from './app.mjs';

const server = Oden.serve(options);
console.log(server.port);
