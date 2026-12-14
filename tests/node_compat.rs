use std::{
    collections::BTreeSet,
    fs::{self, File},
    io,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

struct Workspace {
    outer: PathBuf,
    root: PathBuf,
}

const MODULE_FIXTURES: &[&str] = &[
    "fixtures/dotenv",
    "fixtures/GH-7131",
    "fixtures/cjs-module-wrap.js",
    "fixtures/cjs-module-wrapper.js",
    "fixtures/es-module-specifiers",
    "fixtures/es-modules/noext",
    "fixtures/es-modules/test-esm-ok.mjs",
    "fixtures/invalid.json",
    "fixtures/json-with-directory-name-module",
    "fixtures/module-loading-error.node",
    "fixtures/monkey-patch-run-main.js",
    "fixtures/nested-index",
    "fixtures/node_modules/bar.js",
    "fixtures/node_modules/no_index",
    "fixtures/not-main-module.js",
    "fixtures/package-main-enoent",
    "fixtures/packages/is-dir",
    "fixtures/printA.js",
    "fixtures/require-bin",
    "fixtures/resolve-paths",
    "fixtures/semicolon.js",
    "fixtures/test-module-loading-globalpaths",
    "fixtures/throws_error.js",
];

const BUN_NPM_DEPENDENCIES: &[&str] = &["ansi-regex", "detect-libc", "strip-ansi"];

fn is_module_fixture(fixture: &str) -> bool {
    fixture.starts_with("node/parallel/test-module-")
        || fixture.starts_with("node/parallel/test-require-")
        || matches!(
            fixture,
            "node/parallel/test-process-dlopen-error-message-crash.js"
                | "node/parallel/test-process-load-env-file.js"
        )
}

fn uses_test_dir(fixture: &str) -> bool {
    is_module_fixture(fixture) || fixture == "node/parallel/test-path-dirname.js"
}

fn uses_node_dir_for_bun(fixture: &str) -> bool {
    fixture == "bun/path/dirname.test.js"
}

impl Workspace {
    fn new(source: &Path, fixture: &str) -> Self {
        let module_fixture = is_module_fixture(fixture);
        let test_dir = uses_test_dir(fixture);
        let bun_as_node = uses_node_dir_for_bun(fixture);
        let outer = std::env::temp_dir().join(format!(
            "oden3-compat-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let root = outer.join("work");
        fs::create_dir_all(&root).unwrap();
        let workspace = Self { outer, root };
        for entry in fs::read_dir(source).unwrap() {
            let entry = entry.unwrap();
            if entry.file_name() == "node-main" || (bun_as_node && entry.file_name() == "node") {
                continue;
            }
            let target = if entry.file_name() == "node" && test_dir {
                workspace.root.join("test")
            } else {
                workspace.root.join(entry.file_name())
            };
            if entry.file_type().unwrap().is_dir() {
                fs::create_dir(&target).unwrap();
                copy_tree(&entry.path(), &target).unwrap();
            } else {
                fs::copy(entry.path(), target).unwrap();
            }
        }
        if bun_as_node {
            let node_dir = workspace.root.join("node");
            fs::create_dir(&node_dir).unwrap();
            copy_tree(&source.join("bun"), &node_dir).unwrap();
        }
        if fixture.starts_with("bun/process/") || fixture == "bun/util/bun-inspect.test.ts" {
            let installed = source.join("../../build/node_modules");
            let dependencies = workspace.root.join("node_modules");
            fs::create_dir(&dependencies).unwrap();
            for name in BUN_NPM_DEPENDENCIES {
                let target = dependencies.join(name);
                fs::create_dir(&target).unwrap();
                copy_tree(&installed.join(name), &target).unwrap();
            }
        }
        if module_fixture {
            let upstream = source.join("node-main/test");
            for relative in MODULE_FIXTURES {
                let from = upstream.join(relative);
                let to = workspace.root.join("test").join(relative);
                if from.is_dir() {
                    fs::create_dir_all(&to).unwrap();
                    copy_tree(&from, &to).unwrap();
                } else {
                    fs::create_dir_all(to.parent().unwrap()).unwrap();
                    fs::copy(from, to).unwrap();
                }
            }
        }
        if fixture == "node/parallel/test-assert-first-line.js" {
            for name in ["assert-first-line.js", "assert-long-line.js"] {
                fs::copy(
                    source.join("node-main/test/fixtures").join(name),
                    workspace.root.join("node/fixtures").join(name),
                )
                .unwrap();
            }
        }
        workspace
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.outer);
    }
}

fn copy_tree(source: &Path, destination: &Path) -> io::Result<()> {
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        let target = destination.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            fs::create_dir(&target)?;
            copy_tree(&entry.path(), &target)?;
        } else {
            fs::copy(entry.path(), target)?;
        }
    }
    Ok(())
}

fn run(root: &Path, runner: &str, fixture: &str) -> Option<String> {
    let mut command = Command::new(env!("CARGO_BIN_EXE_oden3"));
    let stderr = root.join("stderr.log");
    command
        .current_dir(root)
        .env_clear()
        .env("HOME", root)
        .env("TMPDIR", root)
        .env("PWD", root)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(File::create(&stderr).unwrap());
    if runner == "node-win32" {
        for name in [
            "COMPUTERNAME",
            "ComSpec",
            "PATH",
            "SystemRoot",
            "USERNAME",
            "windir",
        ] {
            if let Some(value) = std::env::var_os(name) {
                command.env(name, value);
            }
        }
    }
    let entry = if uses_test_dir(fixture) {
        fixture.replacen("node/", "test/", 1)
    } else if uses_node_dir_for_bun(fixture) {
        fixture.replacen("bun/", "node/", 1)
    } else {
        fixture.to_owned()
    };
    if runner == "node" && fixture.starts_with("node/parallel/test-process-") {
        let source = fs::read_to_string(root.join(&entry)).unwrap();
        for flag in source
            .lines()
            .filter_map(|line| line.trim_start().strip_prefix("// Flags:"))
            .flat_map(str::split_whitespace)
        {
            if matches!(
                flag,
                "--abort-on-uncaught-exception"
                    | "--expose-internals"
                    | "--no-warnings"
                    | "--pending-deprecation"
            ) || flag.starts_with("--title=")
            {
                command.arg(flag);
            }
        }
    }
    if matches!(
        fixture,
        "node/parallel/test-module-symlinked-peer-modules.js"
            | "node/parallel/test-require-symlink.js"
    ) {
        command.arg("--preserve-symlinks");
    }
    if matches!(
        fixture,
        "bun/buffer.test.js" | "bun/util/parse_args/parse-args.test.mjs"
    ) {
        command.arg("--expose-gc");
    }
    match runner {
        "node" | "node-win32" => command.arg("run-node.cjs"),
        "node-internals" => command.arg("--expose-internals").arg("run-node.cjs"),
        "node-natives" => command.args([
            "--expose-internals",
            "--allow-natives-syntax",
            "run-node.cjs",
        ]),
        "wpt" => command.arg("run-wpt.cjs"),
        "bun" => command.arg("run-bun.cjs"),
        "bun-esm" => command.arg("run-bun.mjs"),
        "direct" => &mut command,
        _ => panic!("unknown runner: {runner}"),
    };
    if runner == "bun" || runner == "bun-esm" {
        for name in ["USER", "SHELL", "USERNAME"] {
            if let Some(value) = std::env::var_os(name) {
                command.env(name, value);
            }
        }
    }
    if fixture == "bun/process/stdin/stdin-fixtures.test.ts"
        && let Some(path) = std::env::var_os("PATH")
    {
        command.env("PATH", path);
    }
    let mut child = command.arg(entry).spawn().expect("run oden3");
    let start = Instant::now();
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            return (!status.success()).then(|| {
                let stderr = fs::read(&stderr).unwrap();
                format!("{status}:\n{}", String::from_utf8_lossy(&stderr))
            });
        }
        if start.elapsed() >= Duration::from_secs(5) {
            let _ = child.kill();
            child.wait().unwrap();
            return Some("fixture timed out".into());
        }
        thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn upstream_compatibility() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/node_compat");
    let mut passed = 0;
    let mut original_accepted = 0;
    let mut platform_skipped = 0;
    let mut expected_failures = 0;
    let mut regressions = Vec::new();
    let mut fixtures = BTreeSet::new();
    let post_original: BTreeSet<_> = include_str!("node_compat/post-original.txt")
        .lines()
        .filter(|line| !line.starts_with('#') && !line.is_empty())
        .collect();

    for (manifest, expected_failure) in [
        (include_str!("node_compat/enabled.tsv"), false),
        (include_str!("node_compat/known-failures.tsv"), true),
    ] {
        for line in manifest
            .lines()
            .filter(|line| !line.starts_with('#') && !line.is_empty())
        {
            let fields: Vec<_> = line.split('\t').collect();
            assert_eq!(fields.len(), if expected_failure { 4 } else { 2 }, "{line}");
            let (runner, fixture) = (fields[0], fields[1]);
            assert!(fixtures.insert(fixture), "duplicate fixture: {fixture}");
            assert!(root.join(fixture).is_file(), "missing fixture: {fixture}");

            if runner == "node-win32" && !cfg!(windows) {
                assert!(
                    !expected_failure,
                    "Windows-only fixture must be enabled: {fixture}"
                );
                println!("SKIP  {fixture}: Windows only");
                platform_skipped += 1;
                original_accepted += usize::from(!post_original.contains(fixture));
                continue;
            }

            let workspace = Workspace::new(&root, fixture);
            match run(&workspace.root, runner, fixture) {
                None if !expected_failure => {
                    println!("PASS  {fixture}");
                    passed += 1;
                    original_accepted += usize::from(!post_original.contains(fixture));
                }
                Some(failure) if expected_failure && failure.contains(fields[3]) => {
                    println!("XFAIL {fixture}: {}", fields[2]);
                    expected_failures += 1;
                }
                None => regressions.push(format!(
                    "{fixture}: unexpectedly passed; move to enabled.tsv"
                )),
                Some(failure) => regressions.push(format!("{fixture}: {failure}")),
            }
        }
    }
    println!(
        "{}/{} passed or platform-skipped ({passed} passed, {platform_skipped} skipped), {expected_failures} expected failures",
        passed + platform_skipped,
        fixtures.len(),
    );
    assert!(post_original.is_subset(&fixtures));
    let original = fixtures.len() - post_original.len();
    assert_eq!(original, 488);
    println!("Original fixtures: {original_accepted}/{original} passed or platform-skipped");
    assert!(regressions.is_empty(), "{}", regressions.join("\n"));
}

#[test]
fn event_web_platform_tests() {
    run_web_platform_tests("dom/events");
}

#[test]
fn timer_web_platform_tests() {
    run_web_platform_tests("html/webappapis/timers");
}

fn run_web_platform_tests(group: &str) {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/node_compat");
    let wpt = root.join("node-main/test/fixtures/wpt");
    let workspace = Workspace::new(&root, "");
    fs::copy(
        wpt.join("resources/testharness.js"),
        workspace.root.join("testharness.cjs"),
    )
    .unwrap();
    fs::write(
        workspace.root.join("wpt-suite.cjs"),
        r#"
const assert = require('node:assert/strict');
require('./testharness.cjs');
let completed = false;
process.on('exit', () => {
  assert(completed, 'WPT did not complete');
});
add_completion_callback((tests, harness) => {
  completed = true;
  assert.strictEqual(harness.status, 0, harness.message);
  assert(tests.length > 0, 'No WPT subtests ran');
  const failures = tests.filter(test => test.status !== test.PASS);
  assert.strictEqual(failures.length, 0, failures.map(test => test.name + ': ' + test.message).join('\n'));
  process.exit(0);
});
require('./wpt-fixture.cjs');
"#,
    )
    .unwrap();
    let mut files: Vec<_> = fs::read_dir(wpt.join(group))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.to_str().unwrap().ends_with(".any.js"))
        .collect();
    files.sort();
    assert!(!files.is_empty());
    let mut failures = Vec::new();
    for file in files {
        fs::copy(&file, workspace.root.join("wpt-fixture.cjs")).unwrap();
        let name = file.file_name().unwrap().to_str().unwrap();
        if let Some(failure) = run(&workspace.root, "direct", "wpt-suite.cjs") {
            failures.push(format!("{name}: {failure}"));
        } else {
            println!("PASS  {name}");
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
#[ignore = "full Node main corpus requires Linux isolation; see README"]
#[cfg(target_os = "linux")]
fn node_main_compatibility() {
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/node_compat/run-node-main.py");
    let status = Command::new("python3")
        .arg(source)
        .arg(env!("CARGO_BIN_EXE_oden3"))
        .status()
        .expect("run Node main harness with Python 3");
    assert!(status.success(), "Node main compatibility: {status}");
}
