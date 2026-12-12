use std::{path::Path, process::Command};

#[test]
fn upstream_compatibility() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/node_compat");
    let mut passed = 0;
    let mut expected_failures = 0;
    let mut regressions = Vec::new();

    for (manifest, expected_failure) in [
        (include_str!("node_compat/enabled.tsv"), false),
        (include_str!("node_compat/known-failures.tsv"), true),
    ] {
        for line in manifest
            .lines()
            .filter(|line| !line.starts_with('#') && !line.is_empty())
        {
            let mut fields = line.split('\t');
            let runner = fields.next().unwrap();
            let fixture = fields.next().unwrap();
            let diagnostic = fields.next();
            assert_eq!(
                diagnostic.is_some(),
                expected_failure,
                "invalid test row: {line}"
            );
            assert!(fields.next().is_none(), "invalid test row: {line}");
            assert!(root.join(fixture).is_file(), "missing fixture: {fixture}");

            let mut command = Command::new(env!("CARGO_BIN_EXE_oden3"));
            command.current_dir(&root);
            match runner {
                "node" => {
                    command.arg("run-node.cjs");
                }
                "bun" => {
                    command.arg("run-bun.cjs");
                }
                "direct" => {}
                _ => panic!("unknown runner: {runner}"),
            }
            let output = command.arg(fixture).output().expect("run oden3");
            let stderr = String::from_utf8_lossy(&output.stderr);
            match diagnostic {
                None if output.status.success() => {
                    println!("PASS  {fixture}");
                    passed += 1;
                }
                Some(known) if output.status.code() == Some(1) && stderr.contains(known) => {
                    println!("XFAIL {fixture}: {known}");
                    expected_failures += 1;
                }
                Some(_) if output.status.success() => {
                    regressions.push(format!(
                        "{fixture}: unexpectedly passed; move to enabled.tsv"
                    ));
                }
                _ => regressions.push(format!("{fixture}: {}:\n{stderr}", output.status)),
            }
        }
    }
    println!("{passed} passed, {expected_failures} expected failures");
    assert!(regressions.is_empty(), "{}", regressions.join("\n"));
}
