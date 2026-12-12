import shim from './bun/shim.cjs';
Object.assign(globalThis, shim);
await import('./' + process.argv[2]);
