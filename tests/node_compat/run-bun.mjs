import { createRequire, registerHooks } from 'node:module';
import { dirname, resolve, sep } from 'node:path';
import { pathToFileURL } from 'node:url';
import shim from './bun/shim.cjs';
import './bun/preload.cjs';

const filename = resolve(process.argv[2]);
const fixtureRoot = pathToFileURL(resolve('bun') + sep).href;
const fixtureNodeRoot = pathToFileURL(resolve('node') + sep).href;
registerHooks({
  load(url, context, nextLoad) {
    const result = nextLoad(url, context);
    if (result.format !== 'module' ||
        !(url.startsWith(fixtureRoot) || url.startsWith(fixtureNodeRoot))) return result;
    return {
      ...result,
      source: result.source.replace(
        /^\uFEFF?(?:#![^\n]*\n)?/,
        '$&import.meta.dir = import.meta.dirname; import.meta.path = import.meta.filename; ',
      ),
    };
  },
});
process.argv.splice(1, 2, filename);
Object.assign(globalThis, shim, {
  require: createRequire(filename),
  __filename: filename,
  __dirname: dirname(filename),
});
await import(pathToFileURL(filename).href);
