use std::{env, process::Command};

fn main() {
    let _ = std::mem::size_of::<deno_core::RuntimeOptions>();
    deno_napi::print_linker_flags("oden3");

    for path in [
        "build.rs",
        "build/runtime-js.mjs",
        "build/package.json",
        "build/package-lock.json",
    ] {
        println!("cargo:rerun-if-changed={path}");
    }

    let status = Command::new("node")
        .arg("build/runtime-js.mjs")
        .arg(env::var_os("OUT_DIR").expect("Cargo did not set OUT_DIR"))
        .status()
        .expect(
            "failed to launch Node.js; install Node.js >= 22.12.0 and run `npm --prefix build ci`",
        );
    assert!(
        status.success(),
        "Rolldown runtime JS build failed; make sure `npm --prefix build ci` has been run"
    );
}
