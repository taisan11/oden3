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
  'fetch.js',
  'http.js',
  'network.js',
  'serve.js',
  'websocket.js',
]) {
  emit(name, read(`src/${name}`));
}

emit('test_builtin.js', `(function () {
  const makeTestReporters = ${read('src/test_reporters.js')};
  return ${read('src/test_builtin.js')};
})()`);
emit('web.js', `(function (makeWebCrypto) {
  return ${read('src/web.js')};
})(${read('src/webcrypto.js')})`);
emit('web_streams.js', `(function () {
${read('src/vendor/web-streams-polyfill/dist/polyfill.js')}
})`);
emit('cjs_lexer.js', read('src/vendor/cjs-module-lexer/lexer.js'));

const streamModules = [
  'readable-stream/lib/internal/shims/process.js',
  'readable-stream/lib/internal/streams/add-abort-signal.js',
  'readable-stream/lib/internal/streams/buffer_list.js',
  'readable-stream/lib/internal/streams/compose.js',
  'readable-stream/lib/internal/streams/destroy.js',
  'readable-stream/lib/internal/streams/duplex.js',
  'readable-stream/lib/internal/streams/duplexify.js',
  'readable-stream/lib/internal/streams/end-of-stream.js',
  'readable-stream/lib/internal/streams/from.js',
  'readable-stream/lib/internal/streams/legacy.js',
  'readable-stream/lib/internal/streams/operators.js',
  'readable-stream/lib/internal/streams/passthrough.js',
  'readable-stream/lib/internal/streams/pipeline.js',
  'readable-stream/lib/internal/streams/readable.js',
  'readable-stream/lib/internal/streams/state.js',
  'readable-stream/lib/internal/streams/transform.js',
  'readable-stream/lib/internal/streams/utils.js',
  'readable-stream/lib/internal/streams/writable.js',
  'readable-stream/lib/internal/validators.js',
  'readable-stream/lib/ours/errors.js',
  'readable-stream/lib/ours/primordials.js',
  'readable-stream/lib/ours/util.js',
  'readable-stream/lib/ours/util/inspect.js',
  'readable-stream/lib/stream.js',
  'readable-stream/lib/stream/promises.js',
  'string_decoder/lib/string_decoder.js',
].map(path => `${JSON.stringify(path)}: function(require, module, exports) {
${read(`src/vendor/${path}`)}
}`);
emit('node_streams.js', `${read('src/vendor/node_streams.js')}({${streamModules.join(',')}})`);
