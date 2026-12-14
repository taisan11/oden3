import path from 'node:path';
import shim from './bun/shim.cjs';
Object.assign(globalThis, shim);
const entry = path.resolve(process.argv[2]);
globalThis.__filename = entry;
globalThis.__dirname = path.dirname(entry);
await import('./' + process.argv[2]);
