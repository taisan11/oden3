import { once } from 'node:events';
import { resolve } from 'node:path';
import { createInterface } from 'node:readline';
import { Readable } from 'node:stream';

const repo = resolve(import.meta.dir, '../..');
const duration = process.env.DURATION ?? '10s';
const warmup = process.env.WARMUP ?? '2s';
const connections = process.env.CONNECTIONS ?? '50';
const nodeHttp = process.argv.includes('--node-http');
const nodeHttps = process.argv.includes('--node-https');
const scheme = nodeHttps ? 'https' : 'http';
const routes = [
  ['/text', 'text/plain', 'Hello, Hono!'],
  ['/json', 'application/json', '{"message":"Hello, Hono!"}'],
  ['/users/42', 'application/json', '{"id":"42"}'],
];
const runtimes = nodeHttp || nodeHttps ? [
  ['Bun node:' + scheme, process.execPath, '../http/server.mjs'],
  ['Oden node:' + scheme, null, '../http/server.mjs'],
] : [
  ['Bun.serve', process.execPath, 'bun.mjs'],
  ['Oden.serve', null, 'oden.mjs'],
];

async function run(args, capture = false) {
  const proc = Bun.spawn(args, { cwd: repo, stdout: capture ? 'pipe' : 'inherit', stderr: 'inherit' });
  const output = capture ? await new Response(proc.stdout).text() : '';
  if (await proc.exited !== 0) throw new Error(`${args[0]} exited with status ${proc.exitCode}`);
  return output;
}

async function buildOden() {
  const output = await run([
    'cargo', 'build', '--release', '--locked', '--bin', 'oden3', '--message-format=json,json-render-diagnostics',
  ], true);
  for (const line of output.split('\n')) {
    if (!line.startsWith('{')) continue;
    const artifact = JSON.parse(line);
    if (artifact.reason === 'compiler-artifact' && artifact.target.name === 'oden3'
        && artifact.target.kind.includes('bin') && artifact.executable) {
      return artifact.executable;
    }
  }
  throw new Error('Cargo did not report an oden3 executable');
}

async function benchmark(url, time) {
  const output = await run([
    'oha', '--no-tui', '--http-version', '1.1', '--output-format', 'json',
    '--wait-ongoing-requests-after-deadline', ...(nodeHttps ? ['--insecure'] : []),
    '-t', '5s', '-c', connections, '-z', time, url,
  ], true);
  const { summary, latencyPercentiles, statusCodeDistribution, errorDistribution } = JSON.parse(output);
  if (!statusCodeDistribution[200] || Object.keys(statusCodeDistribution).length !== 1
      || Object.keys(errorDistribution).length) {
    throw new Error(`${url}: unexpected oha results: ${JSON.stringify({ statusCodeDistribution, errorDistribution })}`);
  }
  return [
    summary.requestsPerSec.toFixed(2),
    (latencyPercentiles.p50 * 1000).toFixed(3),
    (latencyPercentiles.p99 * 1000).toFixed(3),
  ];
}

if (!/^[1-9][0-9]*$/.test(connections)) throw new Error('CONNECTIONS must be a positive integer');
const ohaVersion = (await run(['oha', '--version'], true)).trim();
console.log(`Bun ${Bun.version} | ${ohaVersion} | HTTP/1.1 | ${connections} connections | ${warmup} warmup | ${duration} measurement`);
const odenExecutable = await buildOden();

const results = [];
process.once('SIGINT', () => process.exit(130));
process.once('SIGTERM', () => process.exit(143));
for (const [name, executable, entry] of runtimes) {
  const server = Bun.spawn([executable ?? odenExecutable, resolve(import.meta.dir, entry),
    ...(nodeHttps ? ['--tls'] : [])], { stdout: 'pipe', stderr: 'inherit' });
  const stop = () => server.kill();
  process.on('exit', stop);
  const lines = createInterface({ input: Readable.fromWeb(server.stdout) });
  try {
    const [port] = await Promise.race([
      once(lines, 'line', { signal: AbortSignal.timeout(5000) }),
      server.exited.then((code) => { throw new Error(`${name} exited before reporting a port (status ${code})`); }),
    ]);
    if (!/^\d+$/.test(port)) throw new Error(`${name} reported an invalid port: ${port}`);
    for (const [path, type, body] of routes) {
      const url = `${scheme}://127.0.0.1:${port}${path}`;
      const response = await fetch(url, {
        signal: AbortSignal.timeout(5000), redirect: 'error',
        ...(nodeHttps ? { tls: { rejectUnauthorized: false } } : {}),
      });
      if (response.status !== 200 || response.headers.get('content-type')?.split(';')[0] !== type
          || await response.text() !== body) {
        throw new Error(`${name} ${path}: unexpected HTTP response`);
      }
    }
    for (const [path] of routes) {
      const url = `${scheme}://127.0.0.1:${port}${path}`;
      console.log(`Benchmarking ${name} ${path}`);
      await benchmark(url, warmup);
      results.push([name, path, ...await benchmark(url, duration)]);
    }
  } finally {
    lines.close();
    stop();
    await server.exited;
    process.off('exit', stop);
  }
}

console.log('\n| Runtime | Route | Requests/s | p50 (ms) | p99 (ms) |');
console.log('| --- | --- | ---: | ---: | ---: |');
for (const row of results) console.log(`| ${row.join(' | ')} |`);
