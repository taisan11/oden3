use std::{
    fs,
    path::PathBuf,
    process::{Command, Output},
    sync::atomic::{AtomicUsize, Ordering},
};

static NEXT: AtomicUsize = AtomicUsize::new(0);

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        let prefix = std::env::temp_dir();
        loop {
            let path = prefix.join(format!(
                "noderust-test-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            match fs::create_dir(&path) {
                Ok(()) => return Self(path),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => panic!("{error}"),
            }
        }
    }

    fn write(&self, name: &str, contents: &str) {
        let path = self.0.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, contents).unwrap();
    }

    fn run(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_noderust"))
            .current_dir(&self.0)
            .env("NODERUST_TEST", "found")
            .args(args)
            .output()
            .unwrap()
    }

    fn check(&self, body: &str) -> Output {
        self.write(
            "main.js",
            &format!(
                "function check(value, label) {{ if (!value) throw new Error(label); }}\n{body}"
            ),
        );
        let output = self.run(&["main.js", "argument"]);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        output
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn stdout(output: &Output) -> &str {
    std::str::from_utf8(&output.stdout).unwrap()
}

fn stderr(output: &Output) -> &str {
    std::str::from_utf8(&output.stderr).unwrap()
}

#[test]
fn commonjs_resolution_and_cache() {
    let f = Fixture::new();
    f.write(
        "x.js",
        "exports.value = 42; exports.fromPeer = require('./peer').value;",
    );
    f.write("peer.js", "exports.value = require('./x').value + 1;");
    f.write("dir/index.js", "module.exports = __dirname;");
    f.write("data.json", "\u{feff}{\"ok\":true}");
    f.write("node_modules/@some/pkg/package.json", r#"{"main":"./lib"}"#);
    f.write(
        "node_modules/@some/pkg/lib/index.js",
        "module.exports = 'main';",
    );
    f.write(
        "node_modules/@some/pkg/extra.js",
        "module.exports = 'subpath';",
    );
    f.write(
        "node_modules/fallback/package.json",
        r#"{"main":"missing.js"}"#,
    );
    f.write("node_modules/fallback/index.json", r#"{"found":true}"#);
    f.write(
        "child/wrapper",
        "#!/usr/bin/env noderust\nmodule.exports = require('@some/pkg');",
    );
    f.write(
        "invalid.js",
        "global.attempts = (global.attempts || 0) + 1; throw Error('retry');",
    );
    #[cfg(unix)]
    std::os::unix::fs::symlink("x.js", f.0.join("alias.js")).unwrap();

    let output = f.check(r#"
        const path = require('node:path');
        const x = require('./x');
        check(x.value === 42 && x.fromPeer === 43, 'circular require');
        check(x === require('./x.js'), 'cache equality');
        if (require('fs').existsSync('./alias.js')) check(x === require('./alias'), 'realpath cache');
        check(require.resolve('./x') === path.join(__dirname, 'x.js'), 'require.resolve');
        check(require.cache[require.resolve('./x')].loaded, 'cache entry');
        check(require('./dir') === path.join(__dirname, 'dir'), 'directory index');
        check(require('./data').ok, 'JSON BOM');
        check(require('./child/wrapper') === 'main', 'ancestor package main and shebang');
        check(require('@some/pkg/extra') === 'subpath', 'package subpath');
        check(require('fallback').found, 'package index fallback');
        check(require(__filename) === exports && module === require.main, 'main module');
        check(this === exports && module.filename === __filename, 'wrapper bindings');
        check(path === require('path') && path === require('node:path/posix'), 'builtin alias');
        for (let n = 0; n < 2; n++) {
            try { require('./invalid'); throw Error('bad'); }
            catch (error) { check(error.message === 'retry', 'failed require'); }
        }
        check(global.attempts === 2, 'failed modules not cached');
        for (const [request, code] of [['missing', 'MODULE_NOT_FOUND'], ['node:not-real', 'ERR_UNKNOWN_BUILTIN_MODULE']]) {
            try { require(request); throw Error('bad'); }
            catch (error) { check(error.code === code, request); }
        }
        console.log('commonjs ok');
    "#);
    assert_eq!(stdout(&output), "commonjs ok\n");
}

#[test]
fn filesystem_path_and_buffers() {
    let f = Fixture::new();
    let output = f.check(r#"
        const fs = require('fs');
        const path = require('path');
        const { Buffer: B } = require('node:buffer');
        check(B === Buffer, 'Buffer global');
        check(path.join('a', 'b', '..', 'c/') === 'a/c/', 'join');
        check(path.resolve('.', 'data') === __dirname + '/data', 'resolve');
        check(path.relative('/a/b/c', '/a/d') === '../../d', 'relative');
        check(path.normalize('a/../') === './' && path.isAbsolute('/a'), 'normalize');
        check(path.dirname('foo//bar//') === 'foo/' && path.basename('/a/b.txt', '.txt') === 'b', 'dirname and basename');
        check(path.extname('.env') === '' && path.parse('/a/b.txt').name === 'b', 'extname and parse');
        check(path.format({ dir: '/a', name: 'b', ext: 'txt' }) === '/a/b.txt', 'format');
        check(fs.mkdirSync('data/nested', {recursive: true}) === 'data', 'mkdir');
        check(fs.existsSync('data/nested') && fs.statSync('data').isDirectory(), 'dir stat');
        const file = 'data/a';
        fs.writeFileSync(file, 'こんにちは');
        const text = fs.readFileSync(file);
        check(Buffer.isBuffer(text) && text.toString() === 'こんにちは', 'read buffer');
        check(fs.readFileSync(file, {encoding: 'utf8'}) === 'こんにちは', 'read encoding');
        const stat = fs.statSync(file);
        check(stat.isFile() && stat.size === 15 && stat.mtime instanceof Date, 'file stat');
        check(fs.readdirSync('data').join(',') === 'a,nested', 'readdir');
        check(!fs.existsSync('missing'), 'exists missing');
        const b = Buffer.concat([Buffer.from('00ff', 'hex'), Buffer.alloc(2, 'A')]);
        check(b.slice(1).toString('hex') === 'ff4141', 'binary buffer operations');
        fs.writeFileSync(file, b.subarray(1, 3));
        check(fs.readFileSync(file, 'hex') === 'ff41', 'binary subarray offset');
        fs.writeFileSync('empty', '');
        check(fs.readFileSync('empty').length === 0, 'empty file');
        check(fs.promises === require('node:fs/promises'), 'promises alias');
        (async () => {
            await fs.promises.writeFile('data/b', b);
            check((await fs.promises.readFile('data/b', 'hex')) === '00ff4141', 'async binary I/O');
            try { await fs.promises.readFile('missing'); throw Error('bad'); }
            catch (error) { check(error.code === 'ENOENT' && error.path === 'missing', 'I/O rejection'); }
            console.log('fs ok');
        })();
    "#);
    assert_eq!(stdout(&output), "fs ok\n");
}

#[test]
fn process_builtins_and_event_loop() {
    let f = Fixture::new();
    let output = f.check(r#"
        const util = require('node:util');
        const os = require('os');
        const timers = require('node:timers');
        const { EventEmitter } = require('events');
        check(process === require('node:process') && console === require('console'), 'globals');
        check(process.argv[1] === __filename && process.argv[2] === 'argument', 'argv');
        check(process.cwd() === __dirname && process.env.NODERUST_TEST === 'found', 'cwd and env');
        process.env.TEST_SET = 123;
        check(process.env.TEST_SET === '123', 'env string coercion');
        check(process.platform === os.platform() && process.arch === os.arch(), 'os identity');
        check(os.homedir() && os.hostname() && os.tmpdir() && os.availableParallelism() >= 1, 'os basics');
        check(util.format('%s %d %j %%', 'a', 2, { b: 3 }) === 'a 2 {"b":3} %', 'format');
        const circular = { name: 'a' };
        circular.self = circular;
        check(util.inspect(circular).includes('[Circular]'), 'inspect');
        const e = new EventEmitter();
        const fired = [];
        const listener = (value) => fired.push('on' + value);
        e.on('x', listener).prependOnceListener('x', (value) => fired.push('once' + value));
        check(e.listenerCount('x') === 2 && e.emit('x', 1), 'event listeners');
        e.emit('x', 2);
        e.off('x', listener);
        check(!e.emit('x', 3) && fired.join(',') === 'once1,on1,on2', 'events order and removal');
        process.stdout.write(Buffer.from('stdout\n'));
        process.stderr.write('stderr\n');
        console.log('log %d', 1);
        console.info('info');
        console.error('error');
        console.warn('warn');

        const order = [];
        Promise.resolve().then(() => {
            order.push('promise');
            process.nextTick(() => order.push('nested tick'));
        });
        process.nextTick(() => order.push('tick'));
        queueMicrotask(() => order.push('microtask'));
        const resolved = util.promisify((x, cb) => process.nextTick(cb, null, x + 1));
        resolved(3).then((result) => check(result === 4, 'promisify'));
        timers.clearTimeout(setTimeout(() => { throw Error('cleared timeout fired'); }, 1));
        timers.clearImmediate(setImmediate(() => { throw Error('cleared immediate fired'); }));
        let count = 0;
        const id = setInterval(() => { if (++count === 2) clearInterval(id); }, 1);
        const immediate = new Promise((done) => setImmediate(done, 'immediate'));
        const timer = new Promise((done) => setTimeout(done, 10, 'timer'));
        Promise.all([immediate, timer]).then((values) => {
            check(values.join(',') === 'immediate,timer', 'timer callback args');
            check(order.join(',') === 'tick,promise,microtask,nested tick', 'checkpoint order');
            console.log('loop ok');
        });
        process.onNeverUsed = new Promise(() => {});
    "#);
    assert_eq!(stdout(&output), "stdout\nlog 1\ninfo\nloop ok\n");
    assert_eq!(stderr(&output), "stderr\nerror\nwarn\n");
}

#[test]
fn error_stacks_and_exit_status() {
    let f = Fixture::new();
    let errors = [
        ("throw Error('boom');", "Error: boom"),
        (
            "setTimeout(() => { throw Error('boom'); }, 1);",
            "Error: boom",
        ),
        (
            "queueMicrotask(() => { throw Error('boom'); });",
            "Error: boom",
        ),
        (
            "process.nextTick(() => { throw Error('boom'); });",
            "Error: boom",
        ),
        (
            "Promise.reject(Error('boom'));",
            "Unhandled promise rejection: Error: boom",
        ),
        ("\n#broken", "SyntaxError:"),
    ];
    for (script, expected) in errors {
        f.write("main.js", script);
        let output = f.run(&["main.js"]);
        assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
        assert!(stderr(&output).contains(expected), "{}", stderr(&output));
        assert!(stderr(&output).contains("main.js:"), "{}", stderr(&output));
    }

    f.write("main.js", "const p = Promise.reject('handled'); queueMicrotask(() => p.catch(() => console.log('handled'))); process.exitCode = 7;");
    let output = f.run(&["main.js"]);
    assert_eq!(output.status.code(), Some(7), "{}", stderr(&output));
    assert_eq!(stdout(&output), "handled\n");

    f.write(
        "main.js",
        "setTimeout(() => console.log('unexpected'), 1); process.exit(9);",
    );
    let output = f.run(&["main.js"]);
    assert_eq!(output.status.code(), Some(9));
    assert!(stdout(&output).is_empty());

    f.write("not-supported.mjs", "export default 1;");
    let output = f.run(&["not-supported.mjs"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(stderr(&output).contains("Unsupported module type"));

    let output = f.run(&[]);
    assert_eq!(output.status.code(), Some(1));
    assert!(stderr(&output).contains("Usage: noderust"));
}
