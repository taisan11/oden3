import { spawnSync } from 'node:child_process';
import { lookup, resolve4 } from 'node:dns/promises';
import { once } from 'node:events';
import { connect } from 'node:net';
import { performance } from 'node:perf_hooks';

const domains = ['example.org', 'www.iana.org', 'www.cloudflare.com'];
const clock = async (fn) => {
  const start = performance.now();
  await fn();
  return (performance.now() - start) * 1000;
};
const sample = async (count, fn) => {
  const times = [];
  for (let i = 0; i < count; i++) times.push(await clock(() => fn(i)));
  return times;
};
const row = (label, times) => {
  times.sort((a, b) => a - b);
  const quantile = (p) => times[Math.ceil(times.length * p) - 1].toFixed(1);
  console.log(`${label}: n=${times.length} median=${quantile(0.50)} µs p95=${quantile(0.95)} µs`);
};

if (process.argv[2] === '--cold') {
  console.log(await clock(() => lookup(process.argv[3], { all: true })));
} else {
  // Fresh runtime per sample; the host's DNS stub and upstream caches are not flushed.
  const cold = [];
  for (let i = 0; i < 30; i++) {
    const child = spawnSync(process.execPath, [process.argv[1], '--cold', domains[i % domains.length]], {
      encoding: 'utf8',
    });
    const elapsed = Number(child.stdout?.trim());
    if (child.status !== 0 || !Number.isFinite(elapsed) || !child.stdout?.trim()) {
      throw new Error(child.stderr || 'Cold lookup did not produce a measurement');
    }
    cold.push(elapsed);
  }
  row('Cold process lookup (three real domains)', cold);

  const asLookup = (name) => lookup(name, { all: true });
  await Promise.all(domains.map(asLookup));
  row('Warm lookup (three real domains)', await sample(600, (i) => asLookup(domains[i % domains.length])));
  await Promise.all(domains.map((name) => resolve4(name)));
  row('Warm resolve4 (three real domains)', await sample(150, (i) => resolve4(domains[i % domains.length])));
  row('Localhost lookup', await sample(600, () => asLookup('localhost')));
  row('Parallel warm lookup (batch of 48)', await sample(80, () =>
    Promise.all(Array.from({ length: 48 }, (_, i) => asLookup(domains[i % domains.length])))));

  const server = Oden.serve({ port: 0, fetch: () => new Response('ok') });
  const connectOnce = async () => {
    const socket = connect({ host: 'localhost', port: server.port, family: 4 });
    await once(socket, 'connect');
    socket.destroy();
  };
  const fetchOnce = async () => {
    const response = await fetch(`http://localhost:${server.port}/`, { headers: { connection: 'close' } });
    await response.text();
  };
  try {
    await connectOnce();
    await fetchOnce();
    row('TCP connect (localhost)', await sample(200, connectOnce));
    row('Fetch with new connections (localhost)', await sample(200, fetchOnce));
  } finally {
    await server.shutdown();
  }
}
