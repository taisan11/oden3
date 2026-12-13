import { mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { minifySync } from 'rolldown/utils';

const outDir = join(process.argv[2], 'runtime-js');
mkdirSync(outDir, { recursive: true });

function read(path) {
  console.log(`cargo:rerun-if-changed=${path}`);
  return readFileSync(path, 'utf8');
}

function emit(name, source) {
  // These are classic V8 scripts, many of which return a factory as their completion value.
  // Compression can discard that final expression; keep function/class names for API and stack traces.
  const { code, errors } = minifySync(name, source, {
    module: false,
    compress: false,
    mangle: { keepNames: true },
    codegen: { legalComments: 'inline' },
  });
  if (errors.length) {
    throw new Error(`Failed to minify ${name}:\n${errors.map(error => error.message).join('\n')}`);
  }
  writeFileSync(join(outDir, name), code);
}

for (const name of [
  'async_hooks.js',
  'bootstrap.js',
  'builtins.js',
  'child_process.js',
  'compression_crypto.js',
  'diagnostics_channel.js',
  'fetch.js',
  'http.js',
  'network.js',
  'node_streams.js',
  'serve.js',
]) {
  emit(name, read(`src/js/${name}`));
}

emit('test_builtin.js', `(function () {
  const makeTestReporters = ${read('src/js/test_reporters.js')};
  return ${read('src/js/test_builtin.js')};
})()`);
emit('web.js', `(function (makeWebCrypto) {
  return ${read('src/js/web.js')};
})(${read('src/js/webcrypto.js')})`);
emit('web_streams.js', `(function () {
${read('build/node_modules/web-streams-polyfill/dist/polyfill.js')}
})`);
emit('cjs_lexer.js', read('build/node_modules/cjs-module-lexer/lexer.js'));
