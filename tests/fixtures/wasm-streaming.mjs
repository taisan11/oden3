import assert from 'node:assert/strict';
import vm from 'node:vm';

const empty = Uint8Array.of(0, 97, 115, 109, 1, 0, 0, 0);
// (module (import "env" "answer" (func (result i32))) (export "answer" (func 0)))
const imported = Uint8Array.of(...empty,
  1, 5, 1, 96, 0, 1, 127,
  2, 14, 1, 3, 101, 110, 118, 6, 97, 110, 115, 119, 101, 114, 0, 0,
  7, 10, 1, 6, 97, 110, 115, 119, 101, 114, 0, 0);
const headers = { 'Content-Type': 'application/wasm' };
const response = (body = empty, init = {}) => new Response(body, { headers, ...init });

const direct = response(empty, { headers: { 'Content-Type': ' \tApplication/Wasm\t ' }, status: 299 });
assert.ok((await WebAssembly.compileStreaming(direct)) instanceof WebAssembly.Module);
assert.equal(direct.bodyUsed, true);

const streamed = response(new ReadableStream({
  start(controller) {
    controller.enqueue(imported.slice(0, 3));
    controller.enqueue(imported.slice(3));
    controller.close();
  },
}));
const { module, instance } = await WebAssembly.instantiateStreaming(Promise.resolve(streamed), {
  env: { answer: () => 42 },
});
assert.ok(module instanceof WebAssembly.Module);
assert.ok(instance instanceof WebAssembly.Instance);
assert.equal(instance.exports.answer(), 42);
assert.equal(streamed.bodyUsed, true);

const fetched = await WebAssembly.compileStreaming(fetch('data:application/wasm;base64,AGFzbQEAAAA='));
assert.ok(fetched instanceof WebAssembly.Module);
assert.ok((await WebAssembly.instantiateStreaming(response())).instance instanceof WebAssembly.Instance);

for (const method of [WebAssembly.compileStreaming, WebAssembly.instantiateStreaming]) {
  for (const source of [undefined, {}, Object.create(Response.prototype), Promise.resolve(null)]) {
    await assert.rejects(method(source), TypeError);
  }
  for (const contentType of [null, 'application/octet-stream', 'application/wasm;',
    'application/wasm; charset=utf-8', 'application/wasm, application/wasm']) {
    const invalid = response(empty, { headers: contentType === null ? {} : { 'Content-Type': contentType } });
    await assert.rejects(method(invalid), TypeError);
    assert.equal(invalid.bodyUsed, false);
  }
  const notOk = response(empty, { status: 404 });
  await assert.rejects(method(notOk), TypeError);
  assert.equal(notOk.bodyUsed, false);
  await assert.rejects(method(Response.error()), TypeError);

  const used = response();
  await used.arrayBuffer();
  await assert.rejects(method(used), TypeError);

  const locked = response();
  const reader = locked.body.getReader();
  await assert.rejects(method(locked), TypeError);
  assert.equal(locked.bodyUsed, false);
  await reader.read();
  reader.releaseLock();
  await assert.rejects(method(locked), TypeError);

  await assert.rejects(method(response(null)), WebAssembly.CompileError);
  await assert.rejects(method(response(Uint8Array.of(1, 2, 3))), WebAssembly.CompileError);

  const reason = new Error('source failure');
  await assert.rejects(method(Promise.reject(reason)), error => error === reason);
  const errored = response(new ReadableStream({ start(controller) { controller.error(reason); } }));
  await assert.rejects(method(errored), error => error === reason);
}

await assert.rejects(WebAssembly.instantiateStreaming(response(imported), { env: {} }), WebAssembly.LinkError);
await assert.rejects(WebAssembly.instantiateStreaming(response(imported)), TypeError);

for (const method of [WebAssembly.compileStreaming, WebAssembly.instantiateStreaming]) {
  const reason = new Error('compile options');
  const options = { get builtins() { throw reason; } };
  const args = method === WebAssembly.compileStreaming ? [options] : [{}, options];
  await assert.rejects(method(response(), ...args), error => error === reason);
}

const sandbox = { assert, response };
assert.ok(await vm.runInNewContext(
  'WebAssembly.compileStreaming(response()).then(module => module instanceof WebAssembly.Module)', sandbox));
await vm.runInContext(`
  (async () => {
    for (const method of [WebAssembly.compileStreaming, WebAssembly.instantiateStreaming]) {
      const valid = method(response());
      assert.ok(valid instanceof Promise);
      await valid;

      const used = response();
      await used.arrayBuffer();
      const locked = response();
      const reader = locked.body.getReader();
      try {
        for (const source of [{}, response('wrong MIME', { headers: {} }),
          response(undefined, { status: 404 }), used, locked]) {
          const p = method(source);
          assert.ok(p instanceof Promise);
          await assert.rejects(p, error => error instanceof TypeError);
        }
      } finally {
        reader.releaseLock();
      }
    }
    await assert.rejects(WebAssembly.instantiateStreaming(response(), null), error => error instanceof TypeError);
  })()
`, sandbox);
assert.ok((await WebAssembly.compileStreaming(response())) instanceof WebAssembly.Module);

console.log('WebAssembly streaming ok');
