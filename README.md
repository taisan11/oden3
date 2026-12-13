# oden3

`rusty_v8` (Rust の `v8` クレート) を使った、小さな Node.js 互換ランタイムの試作です。
A small experimental Node.js-compatible runtime in Rust, using V8 directly. The built binary does not require Node.js.

## ビルドと実行 / Build and run

Use a current stable Rust toolchain with Cargo and a system linker (verified on Linux x86-64 and Windows x86-64).
The first build downloads the prebuilt rusty_v8 static library from GitHub Releases.
Building the Node-API dependencies also requires C/C++ build tools, CMake, and libclang with its matching headers.
Node.js 22.12 or later and npm are required at build time: Cargo runs Rolldown to minify and embed the runtime JavaScript.

```sh
npm --prefix build ci
cargo build --release --locked
./target/release/oden3 examples/hello.js Rust
cargo test --locked
```

```text
Hello, Rust!
hello.js: …
```

General usage: `oden3 script.js [args...]` or `oden3 script.mjs [args...]`. The script path and arguments are available as `process.argv[1]` and `process.argv.slice(2)`.

Use `oden3 -e '…'` to evaluate a CommonJS snippet. Set `NODE_USE_ENV_PROXY=1` or pass `--use-env-proxy` before the script to opt in to `HTTP_PROXY`, `HTTPS_PROXY`, and `NO_PROXY` for HTTP requests and fetch. `--no-use-env-proxy` overrides the environment opt-in. `http.setGlobalProxyFromEnv()` also configures the default HTTP client and fetch for the current process and returns a restore function. The socket-based HTTP client currently supports plain HTTP, not TLS or keep-alive connection pooling.

On Windows, use the Rust MSVC toolchain, Visual Studio Build Tools with the C++ workload and Windows SDK, and CMake. Run the example with `.\target\release\oden3.exe examples\hello.js Rust`.

## 互換性テスト / Upstream compatibility tests

`cargo test --release --locked --test node_compat -- --nocapture` runs vendored Node.js and Bun fixtures on oden3. Neither upstream runtime is needed. Each fixture gets a fresh working copy, a cleared environment, and a five-second deadline. The enabled fixtures are in `tests/node_compat/enabled.tsv`; `tests/node_compat/known-failures.tsv` records short reason categories and expected diagnostics. Failures include differences in runtime behavior, upstream harness dependencies, and unsupported TypeScript; they are not all missing Node APIs. The manifests reflect Linux x86-64 results. See `NOTICE` for the upstream revisions and fixture adaptations.

Baseline: **234/488 original fixtures pass** (207/390 Node.js and Node-vendored Web Platform Tests, 27/98 Bun). With additional fixtures, **245/500** pass. The remaining 255 are recorded in the known-failure manifest, including the Node.js fixture requiring an allocation over 4 GiB.

### Node.js main test port

A separate snapshot at [Node.js commit `51647ddd843bfb314474f7255260c35199f0f8e7`](https://github.com/nodejs/node/tree/51647ddd843bfb314474f7255260c35199f0f8e7/test) lives in `tests/node_compat/node-main`. It keeps Node's original test scripts, `common/`, `fixtures/` (including WPT data), runner metadata, and the upstream PTY helper. The snapshot does not replace or inflate the original 488-fixture compatibility denominator.

```sh
cargo test --release --locked --test node_compat node_main_compatibility -- --ignored --nocapture
# Or use an already-built runtime:
python3 tests/node_compat/run-node-main.py target/release/oden3
```

The full run is opt-in and requires Linux with unprivileged user namespaces, OverlayFS, Python 3, util-linux (`unshare`, `mount`, `prlimit`), and iproute2. It runs scripts directly with oden3, up to eight at a time, with a five-second default deadline, isolated PID and network namespaces, and a disposable writable overlay per test. The runner maps the current user to UID 0 inside its namespace. It isolates test data and local ports, but is not a sandbox for untrusted scripts. It runs sequential and stress groups serially, compares `.out` files for message and PTY tests, provides PTY `.in` input if present, and treats `known_issues` failures as expected. The internet suite is skipped unless `--internet` is passed to the Python runner; that opt-in allows it to use host networking. Use `--help` for worker and timeout overrides.

`tests/node_compat/node-main-known-failures.tsv` records all non-passing outcomes on Linux. The runner passes supported CLI flags through (`--no-deprecation`, `--no-warnings`, `--expose-gc`, and `--expose_gc`) and blocks scripts requiring other flags. It applies `// Env:` values, sets `NODE_TEST_DIR` inside the overlay, and disables upstream's flag-based respawn. Node's `.status` files are kept as upstream metadata, not evaluated by this runner. WPT is counted by its Node wrapper scripts, not by the individual cases the upstream Node-specific discovery harness would expand. The legacy selected WPT runner remains available.

The vendored `common/` tree is unmodified. The original 2-pass baseline was dominated by `common/index.js` failing at `require('net')`. The runner now uses an opt-in `ODEN3_PRELOAD` CommonJS setup file for process metadata, global enumerability, and the small helper-only imports needed by `common/index.js`, `common/tmpdir.js`, and `async-hooks/init-hooks.js`. Test bodies still get the real runtime modules or fail if a module is missing; the preload does not implement sockets or workers, or advertise OpenSSL support. Tests that explicitly skip for unavailable features are counted as skips, not passes.

Linux baseline by directory (counts are runnable entry points, not support files):

| Suite | Scripts | Pass | Fail | Blocked | Skip | Expected fail | Unexpected pass |
|---|---:|---:|---:|---:|---:|---:|---:|
| abort | 10 | 8 | 1 | 0 | 1 | 0 | 0 |
| async-hooks | 94 | 40 | 32 | 15 | 7 | 0 | 0 |
| client-proxy | 77 | 41 | 3 | 0 | 33 | 0 | 0 |
| es-module | 224 | 45 | 115 | 58 | 6 | 0 | 0 |
| internet | 37 | 0 | 0 | 0 | 37 | 0 | 0 |
| known_issues | 19 | 0 | 0 | 1 | 1 | 15 | 2 |
| message | 11 | 5 | 3 | 3 | 0 | 0 | 0 |
| module-hooks | 62 | 42 | 16 | 4 | 0 | 0 | 0 |
| parallel | 5,376 | 898 | 2,070 | 1,176 | 1,232 | 0 | 0 |
| pseudo-tty | 41 | 2 | 33 | 6 | 0 | 0 | 0 |
| pummel | 71 | 9 | 39 | 4 | 19 | 0 | 0 |
| report | 22 | 0 | 17 | 5 | 0 | 0 | 0 |
| sea | 46 | 0 | 4 | 0 | 42 | 0 | 0 |
| sequential | 128 | 14 | 55 | 18 | 41 | 0 | 0 |
| sqlite | 1 | 0 | 0 | 1 | 0 | 0 | 0 |
| system-ca | 9 | 0 | 0 | 8 | 1 | 0 | 0 |
| test-runner | 115 | 18 | 77 | 3 | 17 | 0 | 0 |
| test426 | 2 | 0 | 1 | 1 | 0 | 0 | 0 |
| tick-processor | 5 | 4 | 1 | 0 | 0 | 0 | 0 |
| trace_events | 17 | 0 | 14 | 1 | 2 | 0 | 0 |
| wasi | 27 | 0 | 27 | 0 | 0 | 0 | 0 |
| wasm-allocation | 4 | 1 | 2 | 1 | 0 | 0 | 0 |
| wpt | 26 | 0 | 23 | 1 | 2 | 0 | 0 |
| **Recorded baseline total** | **6,424** | **1,127** | **2,533** | **1,306** | **1,441** | **15** | **2** |

The ESM loader supports JSON import attributes, JavaScript and JSON data URLs, distinct file URL query/fragment identities, and statically detected CommonJS named exports. `module.registerHooks()` supports synchronous resolve/load chains for import and require, including hook redirects, virtual modules, and deregistration. Require can load synchronous ESM through hooks; without hooks, the previous `ERR_REQUIRE_ESM` behavior remains. Asynchronous `module.register()` hooks and WASM imports are not implemented. Only the two module-suite baselines were refreshed.

Most frequent recorded categories: 1,646 missing builtins/dependencies, 1,330 upstream runtime skips, 1,305 blocked by CLI flags, 498 assertion mismatches, 354 missing APIs/behaviors, 310 syntax/module-format failures. The most frequently missing imports included HTTP, net, worker_threads, and vm.

Excluded whole groups (counts are upstream tracked file entries, not test scripts):

| Group | Files | Reason |
|---|---:|---|
| addons | 179 | Compiled Node addons |
| benchmark | 45 | Node benchmark driver and benchmark tree |
| cctest | 43 | Native C++ runner |
| doctool | 4 | Node documentation build tooling |
| embedding | 22 | Native Node embedding executables |
| ffi | 34 | Native FFI fixture library and Node FFI build |
| fuzzers | 3 | Native C++ fuzz targets |
| js-native-api | 145 | Compiled native addons |
| node-api | 119 | Compiled native addons |
| nop | 1 | Native helper program |
| overlapped-checker | 2 | Native Win32 helper |
| tools | 4 | Tooling test suites |
| v8-updates | 5 | V8 update tooling checks |
| **Total** | **606** | **13 groups** |

## 対応範囲 / Supported subset

- CommonJS: `require`, `module.exports`, `exports`, `__filename`, `__dirname`, `require.resolve`, `require.main`, and module caching (including circular imports). Resolves relative and absolute paths, `.js`/`.json`, directory indexes, and ancestor `node_modules` with `package.json` `main` and index fallback.
- ES modules: `.mjs` and `.js` in a package with `"type": "module"` support static `import`/`export`, re-exports, and top-level `await`. Import file paths with their extensions (for example, `./lib.mjs`). Builtins accept bare and `node:` names with default and named exports. CommonJS files expose `module.exports` as their default export. Dynamic `import()` also works from CommonJS. An entry point stuck in top-level `await` with no work left exits with code 13.
  - [`import.meta`](https://html.spec.whatwg.org/multipage/webappapis.html#hostgetimportmetaproperties) provides the module's `url` and a synchronous `resolve(specifier)`. Resolution returns URLs without loading modules and also recognizes supported Node-style builtins and packages. File modules expose `filename`, `dirname`, and `main` (whether the module is the entry point). Local `file:` URLs without a query or fragment can be imported; resolving other URLs does not enable loading them.
- Packages: CommonJS and ESM honor `package.json` `exports` for package names, including exact and wildcard subpaths, package self-reference, and the `node`, `require`, `import`, and `default` conditions. Package-local `imports` support exact and wildcard aliases to files in the package. Without `exports`, package roots use `main` or an index file. `.cjs` always loads as CommonJS.
- CommonJS `require()` and `process.dlopen()` load native Node-API `.node` addons. Addons execute native code with the runtime's privileges. Verified with Rolldown on Linux x86-64; legacy Node/V8 C++ addons and direct ESM addon imports are not supported.
- Builtins accept bare and `node:` names:
  - `console`: `log`, `info`, `warn`, `error`.
  - `perf_hooks`: monotonic `performance.now()` and epoch-based `performance.timeOrigin`, also available on the global `performance`.
  - `tty`: `isatty(fd)` and standard stream descriptor/TTY detection. `ReadStream` is available for type checks; interactive TTY input is not implemented.
  - `http2`: `Http2ServerResponse` is available for type checks, but HTTP/2 connections and servers are not implemented.
  - `module`: `createRequire` from absolute paths and file URLs, `isBuiltin`, and the list of builtins implemented by oden3. CommonJS also exposes `require.resolve.paths` and searches `NODE_PATH` after local `node_modules`.
  - `process`: `argv`, `argv0`, `pid`, Linux `ppid`, `env`, `exit`, `exitCode`, `cwd`, `chdir`, Unix `umask`, `platform`, `arch`, `execPath`, `nextTick`, `hrtime`, `uptime`, `ref` / `unref`, and `stdout.write` / `stderr.write`. `getActiveResourcesInfo()` tracks referenced timers, immediates, and pending `fs.promises` requests. Supports `beforeExit`, `exit`, and asynchronous warnings. Changes to `env` are inherited by children launched through `child_process`, not applied to the host environment.
  - `child_process`: `spawn`, `spawnSync`, `exec`, `execSync`, `execFile`, `execFileSync`, and `fork` for oden3 scripts. Supports pipe, inherit, and ignore for standard I/O. Piped output uses `Readable` with backpressure; piped input uses `Writable`, but its native queue acknowledges writes before the child reads them. `fork` does not provide IPC or support Node CLI flags. Explicit child termination only supports `SIGKILL` (the default for this subset); timeout and output-limit cancellation terminate only the direct child. `exec` and `execSync` run through a shell.
  - `path`: platform-selected paths, with explicit `path/posix` and `path/win32` variants. Both support `matchesGlob` with wildcards, character classes, and brace alternatives; full minimatch syntax is not supported. Win32 supports namespaced drive and UNC paths.
  - `fs`: synchronous, callback and promise-based file and directory I/O, including descriptor and FileHandle operations, access and metadata, recursive mkdir/rm/cp, symlinks, temporary directories, and file streams based on `Readable` and `Writable`. Async filesystem work runs on Tokio's blocking pool; the V8 event loop settles promises and stays alive while work is pending. File URLs are supported for POSIX and Windows paths. Watchers, BigInt stats, and some file stream options are not implemented.
  - `stream` and `stream/promises`: `Readable`, `Writable`, `Duplex`, `Transform`, `PassThrough`, `Readable.from`, callback and promise forms of `pipeline` and `finished`, object mode, and high-water-mark backpressure. Node/Web stream conversion is not implemented.
  - `string_decoder`: incremental string decoding, including split UTF-8 and UTF-16LE characters and Base64/Base64url groups.
  - `crypto`: Rust-backed MD5, SHA-1, SHA-256 and SHA-512 hashes and HMACs, constant-time equality checks, `randomBytes`, `randomUUID`, `randomInt`, and synchronous and callback-based PBKDF2 and scrypt. Web Crypto is available as `globalThis.crypto` and `node:crypto`'s `webcrypto`, with `getRandomValues`, `randomUUID` and AWS-LC-backed `subtle` operations for SHA-1/256/384/512, AES-CTR/CBC/GCM/KW, HMAC, HKDF, PBKDF2, RSASSA-PKCS1-v1_5, RSA-PSS, RSA-OAEP, ECDSA and ECDH (P-256/384/521), Ed25519, and X25519. Ed448 and X448 use `ed448-goldilocks-plus` because AWS-LC does not provide them. Keys support raw, PKCS#8, SPKI and JWK formats where applicable, and preserve their state through structured cloning.
  - `zlib`: Rust-backed zlib, gzip, raw DEFLATE, and Brotli compression and decompression in sync, callback, and transform-stream forms. Brotli supports `util.promisify` and, as an oden3 extension, returns a promise when called without a callback. Brotli encoder parameters include quality, window size, mode, size hint, block size, and the literal context modeling flag. Streams support `flush()` and output limits; custom dictionaries, large-window Brotli, decoder tuning, and advanced flush modes are not implemented.
  - `querystring`: parse and stringify query strings, including repeated keys and custom delimiters.
  - `url`: global and builtin `URL` support parsing and serialization, with live `URLSearchParams` and setters for `href`, `pathname`, `search` and `hash`. Includes IDNA domain conversion, `urlToHttpOptions`, and `url.format` for WHATWG URLs. `pathToFileURL` and `fileURLToPath` use the host platform's path format. Legacy URL parsing and formatting are not fully supported.
  - `timers`: `setTimeout`, `setInterval`, `setImmediate`, and their clear functions. Handles support `ref()`, `unref()`, `hasRef()`, and disposal; timeout handles also support `refresh()` and numeric coercion. `timers/promises` adds abortable promise timers, interval iteration, and `scheduler.wait`/`scheduler.yield`. Ordering across timers, immediates, and I/O does not reproduce all Node.js event-loop phases.
  - `events`: `EventEmitter` lifecycle events, `EventEmitterAsyncResource`, listener limits and warnings, `errorMonitor`, promise-based `events.once` and async iteration via `events.on`. Static listener inspection and limit helpers also accept Web `EventTarget`. `events.on` does not support watermarks/backpressure yet.
  - `async_hooks`: `AsyncLocalStorage`, `AsyncResource`, execution and trigger identifiers, and `createHook` for promises, timers, immediates, next ticks, microtasks, and explicit resources. Node's internal bindings and native provider coverage are not implemented.
  - `node:test`: synchronous, promise-based, and callback-based tests, suites, and subtests. Includes lifecycle hooks, skip/todo, expected failures, test timeouts, suite and subtest concurrency, context assertions and plans, and function, method, accessor, and property mocks. `oden3 --test [files...]` and `run()` support file discovery, process isolation, name filtering, and file concurrency. Built-in `spec`, `tap`, `dot`, and `junit` reporters are available via `--test-reporter` and `node:test/reporters`. In-process isolation, watch mode, coverage, snapshots, and timer/module mocks are not implemented.
  - `util`: basic `format`, `inspect`, and `promisify`, plus the global `TextEncoder` and `TextDecoder` classes. Inspection handles objects, sparse arrays, Maps, Sets, and circular references, and truncates very large object graphs.
  - `os`: `platform`, `arch`, `hostname`, `homedir`, `tmpdir`, `type`, `availableParallelism`, `endianness`, and read-only `EOL`.
  - `buffer`: callable `Buffer` over `Uint8Array` with UTF-8, UTF-16LE (also `ucs2`), hex, Base64, Base64url, Latin-1 (also `binary`), and ASCII. Includes encoding-aware `write`, `toString`, and searches, ranged comparisons, in-place byte swaps, shared array-buffer views, and endian-aware integer, floating-point, and 64-bit BigInt reads and writes. Also provides `isAscii`, `isUtf8`, size constants, and the global `Blob`, `File`, `atob`, and `btoa`. `allocUnsafe`, `allocUnsafeSlow`, and `SlowBuffer` still return zero-initialized memory.
  - `assert` / `assert/strict`: callable assertions, equality checks, `throws`, `rejects`, `doesNotReject`, `ifError`, `match`, `doesNotMatch`, `fail`, `AssertionError`, and `CallTracker`.
- Timers, `queueMicrotask`, `process.nextTick`, and Promise reactions run until idle. Uncaught exceptions in CommonJS entry code and scheduled callbacks can be handled with `uncaughtException` or a capture callback, and observed with `uncaughtExceptionMonitor`. Unhandled exceptions, ESM entry evaluation failures, and unhandled Promise rejections report errors and exit with status 1.

### WinterTC Web APIs

- Global `fetch`, `Request`, `Response`, and `Headers` follow the [WinterTC Minimum Common API](https://min-common-api.proposal.wintertc.org/) and [WHATWG Fetch](https://fetch.spec.whatwg.org/) model. HTTP and HTTPS run on Tokio via reqwest with Rustls. Supports byte-stream responses and uploads (with `duplex: 'half'`), redirects, `data:` URLs, abort signals, subresource integrity, and body readers for JSON and form encodings.
- Other globals include `Event`, `EventTarget`, `DOMException`, `AbortController`, `AbortSignal`, `TextEncoder`, `TextDecoder`, `atob`/`btoa`, `Blob`/`File`/`FormData`, Web Streams, `structuredClone` for ordinary V8-serializable values with optional `ArrayBuffer` transfers, and `crypto.getRandomValues`/`crypto.randomUUID`.
- There is no document origin or browsing context. Fetch does not enforce browser CORS or send an implicit origin or referrer; `mode: 'no-cors'` still limits request methods and headers. There is no ambient cookie jar: applications can set `Cookie` and read `Set-Cookie` explicitly, and `Response` allows `Set-Cookie` so a server can issue cookies. There is no local HTTP cache partition: requests go to the network, explicit revalidation/bypass modes set HTTP cache headers, and `only-if-cached` fails without a network request.

### HTTP server

```js
const server = Oden.serve({
  port: 3000,
  fetch(request) {
    return new Response(`Hello from ${new URL(request.url).pathname}`);
  },
  onListen({ hostname, port }) {
    console.log(`Listening on ${hostname}:${port}`);
  },
});
```

`Oden.serve(handler)` uses the defaults: HTTP/1.1 on `127.0.0.1:3000`. Set
`hostname` to change the bind address or use `port: 0` to select a free port.
The server exposes `hostname`, the actual `port`, and a `url` (a `URL` object).
Handlers receive a Web `Request` and return a `Response` or a promise for one.
Incoming request bodies and outgoing response bodies stream using Web Streams.

The server keeps the process alive until stopped. `server.stop()` and
`server.shutdown()` both return `server.finished`. Shutdown closes the listener
and waits for active responses to finish. An optional `signal` starts the same
shutdown when aborted. A handler can initiate shutdown, but should not await it
before returning its own response.

See the [Hono benchmark](bench/hono/README.md) to compare `Oden.serve` with
`Bun.serve` using the same app.

### WebSocket

Use the global `new WebSocket(url, protocols?)` for `ws:` and `wss:` clients.
The client supports text and binary messages, `binaryType` (`blob` or
`arraybuffer`), and the standard `open`, `message`, `error`, and `close`
events. Secure connections use Oden's rustls certificate verification.
Set `NODE_EXTRA_CA_CERTS` to a PEM file to trust additional certificate
authorities for WebSocket connections.

```js
Oden.serve({
  fetch(request, server) {
    if (new URL(request.url).pathname === '/echo' &&
        server.upgrade(request, { data: { path: '/echo' } })) return;
    return new Response('Not found', { status: 404 });
  },
  websocket: {
    message(socket, message) {
      socket.send(message); // Incoming binary messages are Uint8Array values.
    },
  },
});
```

An upgrade is opt-in for each request. Validate the path, origin, and any
credentials in `fetch` before calling `server.upgrade`. The optional handlers
are `open(socket)`, `message(socket, message)`, `drain(socket)`, and
`close(socket, code, reason)`. Context passed to `upgrade` is available as
`socket.data`. Stopping the server disconnects active WebSockets.

Not a drop-in replacement for Node.js. JSON imports, import attributes, synchronous `require()` of ES modules, package `imports` aliases, and custom export conditions are not supported. Native addons, the full Node standard library, and native Windows filesystem semantics are also outside the current scope. **Not a sandbox:** scripts can access files and environment variables, make network requests, and launch commands with the permissions of the launching process. Run only trusted scripts.
