use std::{env, process::Command};

fn main() {
    let _ = std::mem::size_of::<deno_core::RuntimeOptions>();
    match env::var("CARGO_CFG_TARGET_OS").as_deref() {
        Ok("linux" | "freebsd") => {
            println!("cargo:rustc-link-arg-bin=oden3=-Wl,--export-dynamic")
        }
        Ok("macos") => println!("cargo:rustc-link-arg-bin=oden3=-Wl,-export_dynamic"),
        _ => {}
    }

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
