// Microbenchmarks for byte/string builtins. Usage: oden3 bench/builtins/run.mjs [filter]
const filter = process.argv[2] ?? '';
const ascii = 'The quick brown fox jumps over the lazy dog. '.repeat(1500); // ~67 KB
const text = 'こんにちは世界、速いランタイム。'.repeat(2000) + ascii;
const bytes = Buffer.from(text);
const asciiBytes = Buffer.from(ascii);
const b64 = bytes.toString('base64');
const hex = bytes.toString('hex');
const needle = Buffer.from('lazy cat');
const small = Buffer.alloc(64);
const scratch = Buffer.alloc(bytes.length & ~7);
const target = new Uint8Array(bytes.length + 16);
const encoder = new TextEncoder();
const decoder = new TextDecoder();
const form = 'a=1&b=%E3%81%82+%E3%81%84&c=' + 'x%20y+z'.repeat(2000);

const cases = {
  'Buffer.from(utf8)': () => Buffer.from(text),
  'Buffer.from(latin1)': () => Buffer.from(ascii, 'latin1'),
  'Buffer.byteLength(utf8)': () => Buffer.byteLength(text),
  'buf.toString(utf8)': () => bytes.toString(),
  'buf.toString(ascii-only utf8)': () => asciiBytes.toString(),
  'buf.toString(latin1)': () => bytes.toString('latin1'),
  'buf.toString(base64)': () => bytes.toString('base64'),
  'Buffer.from(base64)': () => Buffer.from(b64, 'base64'),
  'buf.toString(hex)': () => bytes.toString('hex'),
  'Buffer.from(hex)': () => Buffer.from(hex, 'hex'),
  'buf.write(utf8)': () => target.length && Buffer.prototype.write.call(Buffer.from(target.buffer), text),
  'buf.indexOf(miss)': () => bytes.indexOf(needle),
  'buf.lastIndexOf(miss)': () => bytes.lastIndexOf(needle),
  'Buffer.compare': () => Buffer.compare(bytes, bytes),
  'buf.equals(small)': () => small.equals(small),
  'Buffer.alloc(64K, "abc")': () => Buffer.alloc(65536, 'abc'),
  'buf.fill("xyz")': () => scratch.fill('xyz'),
  'buf.swap32': () => scratch.swap32(),
  'buffer.isUtf8': () => require_buffer.isUtf8(bytes),
  'TextEncoder.encode': () => encoder.encode(text),
  'TextEncoder.encodeInto': () => encoder.encodeInto(text, target),
  'TextDecoder.decode': () => decoder.decode(bytes),
  'btoa': () => btoa(ascii),
  'atob': () => atob(btoa(ascii)),
  'URLSearchParams(parse)': () => new URLSearchParams(form),
  'crypto.randomUUID': () => crypto.randomUUID(),
};
const { createRequire } = await import('node:module');
var require_buffer = createRequire(import.meta.url)('node:buffer');

for (const [name, fn] of Object.entries(cases)) {
  if (!name.includes(filter)) continue;
  for (let i = 0; i < 20; i++) fn();
  let n = 0;
  const start = performance.now();
  let elapsed = 0;
  while (elapsed < 300) {
    for (let i = 0; i < 10; i++) fn();
    n += 10;
    elapsed = performance.now() - start;
  }
  console.log(name.padEnd(30) + (elapsed * 1000 / n).toFixed(2).padStart(12) + ' us/op');
}
