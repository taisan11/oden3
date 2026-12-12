# oden3

`rusty_v8` (Rust の `v8` クレート) を使った、小さな Node.js 互換ランタイムの試作です。
A small experimental Node.js-compatible runtime in Rust, using V8 directly. Node.js is not required to build or run it.

## ビルドと実行 / Build and run

Use a current stable Rust toolchain with Cargo and a system linker (verified on Linux x86-64 and Windows x86-64).
The first build downloads the prebuilt rusty_v8 static library from GitHub Releases.

```sh
cargo build --release --locked
./target/release/oden3 examples/hello.js Rust
cargo test --locked
```

```text
Hello, Rust!
hello.js: …
```

General usage: `oden3 script.js [args...]` or `oden3 script.mjs [args...]`. The script path and arguments are available as `process.argv[1]` and `process.argv.slice(2)`.

On Windows, use the Rust MSVC toolchain, Visual Studio Build Tools with the C++ workload and Windows SDK, and CMake. Run the example with `.\target\release\oden3.exe examples\hello.js Rust`.

## 互換性テスト / Upstream compatibility tests

`cargo test --release --locked --test node_compat -- --nocapture` runs vendored Node.js and Bun fixtures on oden3. Neither upstream runtime is needed. Each fixture gets a fresh working copy, a cleared environment, and a five-second deadline. The enabled fixtures are in `tests/node_compat/enabled.tsv`; `tests/node_compat/known-failures.tsv` records short reason categories and expected diagnostics. Failures include differences in runtime behavior, upstream harness dependencies, and unsupported TypeScript; they are not all missing Node APIs. The manifests reflect Linux x86-64 results. See `NOTICE` for the upstream revisions and fixture adaptations.

Baseline: **222/488 original fixtures pass** (196/390 Node.js and Node-vendored Web Platform Tests, 26/98 Bun). With additional fixtures, **231/500** pass. The remaining 269 are recorded in the known-failure manifest, including the Node.js fixture requiring an allocation over 4 GiB.

## 対応範囲 / Supported subset

- CommonJS: `require`, `module.exports`, `exports`, `__filename`, `__dirname`, `require.resolve`, `require.main`, and module caching (including circular imports). Resolves relative and absolute paths, `.js`/`.json`, directory indexes, and ancestor `node_modules` with `package.json` `main` and index fallback.
- ES modules: `.mjs` and `.js` in a package with `"type": "module"` support static `import`/`export`, re-exports, and top-level `await`. Import file paths with their extensions (for example, `./lib.mjs`). Builtins accept bare and `node:` names with default and named exports. CommonJS files expose `module.exports` as their default export. Dynamic `import()` also works from CommonJS. An entry point stuck in top-level `await` with no work left exits with code 13.
  - [`import.meta`](https://html.spec.whatwg.org/multipage/webappapis.html#hostgetimportmetaproperties) provides the module's `url` and a synchronous `resolve(specifier)`. Resolution returns URLs without loading modules and also recognizes supported Node-style builtins and packages. File modules expose `filename`, `dirname`, and `main` (whether the module is the entry point). Local `file:` URLs without a query or fragment can be imported; resolving other URLs does not enable loading them.
- Packages: CommonJS and ESM honor `package.json` `exports` for package names, including exact and wildcard subpaths, package self-reference, and the `node`, `require`, `import`, and `default` conditions. Without `exports`, package roots use `main` or an index file. `.cjs` always loads as CommonJS.
- Builtins accept bare and `node:` names:
  - `console`: `log`, `info`, `warn`, `error`.
  - `module`: `createRequire` from absolute paths and file URLs, `isBuiltin`, and the list of builtins implemented by oden3. CommonJS also exposes `require.resolve.paths` and searches `NODE_PATH` after local `node_modules`.
  - `process`: `argv`, `argv0`, `pid`, Linux `ppid`, `env`, `exit`, `exitCode`, `cwd`, `platform`, `arch`, `execPath`, `nextTick`, `hrtime`, `uptime`, `ref` / `unref`, and `stdout.write` / `stderr.write`. `getActiveResourcesInfo()` tracks referenced timers, immediates, and pending `fs.promises` requests. Supports `beforeExit`, `exit`, and asynchronous warnings. Changes to `env` are inherited by children launched through `child_process`, not applied to the host environment.
  - `child_process`: `spawn`, `spawnSync`, `exec`, `execSync`, `execFile`, `execFileSync`, and `fork` for oden3 scripts. Supports pipe, inherit, and ignore for standard I/O. Piped output uses `Readable` with backpressure; piped input uses `Writable`, but its native queue acknowledges writes before the child reads them. `fork` does not provide IPC or support Node CLI flags. Explicit child termination only supports `SIGKILL` (the default for this subset); timeout and output-limit cancellation terminate only the direct child. `exec` and `execSync` run through a shell.
  - `path`: platform-selected paths, with explicit `path/posix` and `path/win32` variants. Both support `matchesGlob` with wildcards, character classes, and brace alternatives; full minimatch syntax is not supported. Win32 supports namespaced drive and UNC paths.
  - `fs`: synchronous, callback and promise-based file and directory I/O, including descriptor and FileHandle operations, access and metadata, recursive mkdir/rm/cp, symlinks, temporary directories, and file streams based on `Readable` and `Writable`. Async filesystem work runs on Tokio's blocking pool; the V8 event loop settles promises and stays alive while work is pending. File URLs are supported for POSIX and Windows paths. Watchers, BigInt stats, and some file stream options are not implemented.
  - `stream` and `stream/promises`: `Readable`, `Writable`, `Duplex`, `Transform`, `PassThrough`, `Readable.from`, callback and promise forms of `pipeline` and `finished`, object mode, and high-water-mark backpressure. Node/Web stream conversion is not implemented.
  - `string_decoder`: incremental string decoding, including split UTF-8 and UTF-16LE characters and Base64/Base64url groups.
  - `crypto`: Rust-backed MD5, SHA-1, SHA-256 and SHA-512 hashes and HMACs, constant-time equality checks, `randomBytes`, `randomUUID`, `randomInt`, and synchronous and callback-based PBKDF2 and scrypt. `webcrypto` exposes the global random-value APIs but not `subtle`. Ciphers, signature APIs, and key objects are not implemented.
  - `zlib`: Rust-backed zlib, gzip, raw DEFLATE, and Brotli compression and decompression in sync, callback, and transform-stream forms. Brotli supports `util.promisify` and, as an oden3 extension, returns a promise when called without a callback. Brotli encoder parameters include quality, window size, mode, size hint, block size, and the literal context modeling flag. Streams support `flush()` and output limits; custom dictionaries, large-window Brotli, decoder tuning, and advanced flush modes are not implemented.
  - `querystring`: parse and stringify query strings, including repeated keys and custom delimiters.
  - `url`: global and builtin `URL` support parsing and serialization, with live `URLSearchParams` and setters for `href`, `pathname`, `search` and `hash`. Includes IDNA domain conversion, `urlToHttpOptions`, and `url.format` for WHATWG URLs. `pathToFileURL` and `fileURLToPath` use the host platform's path format. Legacy URL parsing and formatting are not fully supported.
  - `timers`: `setTimeout`, `setInterval`, `setImmediate`, and their clear functions. Handles support `ref()`, `unref()`, `hasRef()`, and disposal; timeout handles also support `refresh()` and numeric coercion. `timers/promises` adds abortable promise timers, interval iteration, and `scheduler.wait`/`scheduler.yield`. Ordering across timers, immediates, and I/O does not reproduce all Node.js event-loop phases.
  - `events`: `EventEmitter` lifecycle events, listener limits and warnings, `errorMonitor`, promise-based `events.once` and async iteration via `events.on`. Static listener inspection and limit helpers also accept Web `EventTarget`. `events.on` does not support watermarks/backpressure yet.
  - `node:test`: serial execution of synchronous, promise-based, and callback-based tests, suites, and subtests. Includes skip/todo and test timeouts; does not provide the Node CLI test runner, hooks, mocks, concurrency, or TAP reporting.
  - `util`: basic `format`, `inspect`, and `promisify`, plus the global `TextEncoder` and `TextDecoder` classes. Inspection handles objects, sparse arrays, Maps, Sets, and circular references, and truncates very large object graphs.
  - `os`: `platform`, `arch`, `hostname`, `homedir`, `tmpdir`, `type`, `availableParallelism`, `endianness`, and read-only `EOL`.
  - `buffer`: callable `Buffer` over `Uint8Array` with UTF-8, UTF-16LE (also `ucs2`), hex, Base64, Base64url, Latin-1 (also `binary`), and ASCII. Includes encoding-aware `write`, `toString`, and searches, ranged comparisons, in-place byte swaps, shared array-buffer views, and endian-aware integer, floating-point, and 64-bit BigInt reads and writes. Also provides `isAscii`, `isUtf8`, size constants, and the global `Blob`, `File`, `atob`, and `btoa`. `allocUnsafe`, `allocUnsafeSlow`, and `SlowBuffer` still return zero-initialized memory.
  - `assert` / `assert/strict`: callable assertions, equality checks, `throws`, `rejects`, `doesNotReject`, `ifError`, `match`, `doesNotMatch`, `fail`, `AssertionError`, and `CallTracker`.
- Timers, `queueMicrotask`, `process.nextTick`, and Promise reactions run until idle. Uncaught exceptions in CommonJS entry code and scheduled callbacks can be handled with `uncaughtException` or a capture callback, and observed with `uncaughtExceptionMonitor`. Unhandled exceptions, ESM entry evaluation failures, and unhandled Promise rejections report errors and exit with status 1.

### WinterTC Web APIs

- Global `fetch`, `Request`, `Response`, and `Headers` follow the [WinterTC Minimum Common API](https://min-common-api.proposal.wintertc.org/) and [WHATWG Fetch](https://fetch.spec.whatwg.org/) model. HTTP and HTTPS run on Tokio via reqwest with Rustls; responses stream as bytes. Supports redirects, `data:` URLs, abort signals, string/binary/Blob/form uploads, and response body readers including JSON and common form encodings.
- Other globals include `Event`, `EventTarget`, `DOMException`, `AbortController`, `AbortSignal`, `TextEncoder`, `TextDecoder`, `atob`/`btoa`, `Blob`/`File`/`FormData`, Web Streams, `structuredClone` for ordinary V8-serializable values with optional `ArrayBuffer` transfers, and `crypto.getRandomValues`/`crypto.randomUUID`.
- This is a server-side subset, not a full browser implementation. There is no cookie jar, browser CORS enforcement, HTTP cache, proxy configuration, subresource integrity, stream uploads, or `crypto.subtle`. Multipart parsing and DOM event dispatch cover common cases; other WinterTC APIs remain outside this work.

Not a drop-in replacement for Node.js. JSON imports, import attributes, synchronous `require()` of ES modules, package `imports` aliases, and custom export conditions are not supported. Native addons, Node's `http`/`net` modules, the full Node standard library, and native Windows filesystem semantics are also outside the current scope. **Not a sandbox:** scripts can access files and environment variables, make network requests, and launch commands with the permissions of the launching process. Run only trusted scripts.
