import options from './app.mjs';
import { readFileSync } from 'node:fs';

if (process.argv.includes('--http3')) {
  const fixtures = new URL('../../tests/fixtures/tls/', import.meta.url);
  options.http3 = true;
  options.tls = {
    cert: readFileSync(new URL('server-cert.pem', fixtures)),
    key: readFileSync(new URL('server-key.pem', fixtures)),
  };
}

const server = Oden.serve(options);
console.log(server.port);
