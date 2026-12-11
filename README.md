# noderust

`rusty_v8` (Rust の `v8` クレート) を使った、小さな Node.js 互換ランタイムの試作です。
A small experimental Node.js-compatible runtime in Rust, using V8 directly. Node.js is not required to build or run it.

## ビルドと実行 / Build and run

Use a current stable Rust toolchain with Cargo and a system linker (verified on Linux x86-64).
The first build downloads the prebuilt rusty_v8 static library from GitHub Releases.

```sh
cargo build --release --locked
./target/release/noderust examples/hello.js Rust
cargo test --locked
```

```text
Hello, Rust!
hello.js: …
```

General usage: `noderust script.js [args...]` or `noderust script.mjs [args...]`. The script path and arguments are available as `process.argv[1]` and `process.argv.slice(2)`.

## 対応範囲 / Supported subset

- CommonJS: `require`, `module.exports`, `exports`, `__filename`, `__dirname`, `require.resolve`, `require.main`, and module caching (including circular imports). Resolves relative and absolute paths, `.js`/`.json`, directory indexes, and ancestor `node_modules` with `package.json` `main` and index fallback.
- ES modules: `.mjs` entry points and dependencies support static `import`/`export`, re-exports, and top-level `await`. Import file paths with their extensions (for example, `./lib.mjs`). Builtins accept bare and `node:` names with default and named exports. CommonJS files expose `module.exports` as their default export. Dynamic `import()` also works from CommonJS. An entry point stuck in top-level `await` with no work left exits with code 13.
- Builtins accept bare and `node:` names:
  - `console`: `log`, `info`, `warn`, `error`.
  - `process`: `argv`, `env`, `exit`, `exitCode`, `cwd`, `platform`, `arch`, `execPath`, `nextTick`, and `stdout.write` / `stderr.write`. Changing `env` affects the JavaScript object only.
  - `path` (`path/posix`): POSIX path operations.
  - `fs`: `readFileSync`, `writeFileSync`, `existsSync`, `readdirSync`, `mkdirSync`, and `statSync`. `fs.promises` / `fs/promises` provide `readFile` and `writeFile` using a background worker. Use string paths and UTF-8 or hex encodings; options are limited.
  - `timers`: `setTimeout`, `setInterval`, `setImmediate`, and their clear functions. Handles are numeric, and ordering across timer, immediate, and I/O callbacks does not reproduce all Node.js event-loop phases.
  - `events`: basic `EventEmitter` subscription and emission.
  - `util`: basic `format`, `inspect`, and `promisify`.
  - `os`: `platform`, `arch`, `hostname`, `homedir`, `tmpdir`, `type`, `availableParallelism`, and `EOL`.
  - `buffer`: minimal `Buffer` over `Uint8Array` with UTF-8 and hex support.
- Timers, `queueMicrotask`, `process.nextTick`, and Promise reactions run until idle. Uncaught exceptions and unhandled Promise rejections report errors and exit with status 1.

Not a drop-in replacement for Node.js. ESM does not support package lookup, `package.json` `type`, JSON imports, import attributes, or `require()` of `.mjs` files. Package `exports`/`imports` mapping, native addons, network APIs, the full Node standard library, and Windows path semantics are also outside the current scope. **Not a sandbox:** scripts can access files and environment variables with the permissions of the launching process. Run only trusted scripts.
