#!/usr/bin/env python3
"""Run the vendored WPT WebCryptoAPI cases in Oden's JavaScript shell."""

import argparse
from collections import Counter, defaultdict
from concurrent.futures import ThreadPoolExecutor
import json
from pathlib import Path
import re
import subprocess
import tempfile


WPT = Path(__file__).resolve().parent / "node_compat/node-main/test/fixtures/wpt"
GROUPS = (
    "generateKey", "import_export", "sign_verify", "encrypt_decrypt", "derive_bits_keys",
    "wrapKey_unwrapKey", "digest", "getRandomValues", "randomUUID", "idlharness",
    "normalize-algorithm-name", "crypto_key_cached_slots", "export-key-error-order",
    "sharedarraybuffer",
    "secure-curves",
)
SCRIPTS = re.compile(r"^// META: script=(.+)$", re.MULTILINE)


def source(path):
    text = path.read_text(encoding="utf-8")
    dependencies = []
    for script in SCRIPTS.findall(text):
        if script == "/resources/WebIDLParser.js":
            script = "/resources/webidl2/lib/webidl2.js"
        dependencies.append(WPT / script[1:] if script.startswith("/") else path.parent / script)
    sources = [p.read_text(encoding="utf-8") for p in dependencies]
    if path.name.startswith("idlharness"):
        sources[0] = "(function (module, exports) {\n" + sources[0] + "\n})(undefined, undefined);"
        sources.append("globalThis.fetch_spec = fetch_spec;")
    return "\n;\n".join([*sources, text])


def run(binary, path, output):
    script = output / path.relative_to(WPT).as_posix().replace("/", "__")
    setup = """
globalThis.self = globalThis;
globalThis.isSecureContext = true;
globalThis.location = { search: '', pathname: '' };
globalThis.addEventListener ??= () => {};
"""
    if path.name.startswith("idlharness"):
        idls = {f"/interfaces/{name}.idl": (WPT / "interfaces" / f"{name}.idl").read_text(encoding="utf-8")
                for name in ("webcrypto", "webcrypto-secure-curves", "html", "dom")}
        setup += f"globalThis.fetch = async path => new Response(({json.dumps(idls)})[path]);\n"
    setup += (WPT / "resources/testharness.js").read_text(encoding="utf-8")
    setup += """
add_completion_callback((tests, harness) => {
  console.log('WPT_RESULT ' + JSON.stringify({
    status: harness.status, message: harness.message,
    tests: tests.map(test => [test.status, test.name, test.message]),
  }));
});
"""
    if path.name.startswith("idlharness"):
        setup += "globalThis.DedicatedWorkerGlobalScope = { [Symbol.hasInstance]: value => value === self };\n"
    try:
        script.write_text(setup + "\n;\n" + source(path), encoding="utf-8")
        command = [str(binary), str(script)]
        process = subprocess.run(command, capture_output=True, text=True, timeout=120)
        rows = [line.removeprefix("WPT_RESULT ") for line in process.stdout.splitlines()
                if line.startswith("WPT_RESULT ")]
        if process.returncode or len(rows) != 1:
            return [], f"exit {process.returncode}: {process.stderr.strip() or process.stdout.strip()[-500:]}"
        result = json.loads(rows[0])
        return result["tests"], result["message"] if result["status"] else None
    except (OSError, subprocess.TimeoutExpired) as error:
        return [], str(error)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("groups", nargs="*", default=GROUPS)
    parser.add_argument("--jobs", type=int, default=4)
    parser.add_argument("--failures", type=Path)
    args = parser.parse_args()
    root = WPT / "WebCryptoAPI"
    cases = [(group, path) for group in args.groups for path in sorted(
        (root / group).rglob("*.any.js") if (root / group).is_dir() else root.glob(f"{group}*.any.js"))]
    cases = [(f"{group}/{path.parent.name}" if group == "secure-curves" and path.parent.name != group else group, path)
             for group, path in cases]
    if not cases:
        parser.error("no matching WPT files")
    counts = defaultdict(Counter)
    failures = []
    with tempfile.TemporaryDirectory(prefix="oden-webcrypto-wpt-") as directory, ThreadPoolExecutor(args.jobs) as pool:
        futures = [pool.submit(run, args.binary.resolve(), path, Path(directory)) for _, path in cases]
        for (group, path), future in zip(cases, futures):
            tests, error = future.result()
            counts[group]["files"] += 1
            if error is not None:
                counts[group]["harness"] += 1
                failures.append(f"{path.relative_to(root)}\tHARNESS\t{error}")
            for status, name, message in tests:
                counts[group]["pass" if status == 0 else "fail"] += 1
                if status != 0:
                    failures.append(f"{path.relative_to(root)}\t{name}\t{message}")
    for group, count in counts.items():
        print(f"{group}: {count['pass']}/{count['pass'] + count['fail']} passed; "
              f"{count['fail']} failed; {count['harness']}/{count['files']} harness errors")
    if args.failures is not None:
        args.failures.write_text("\n".join(failures) + "\n", encoding="utf-8")
    return int(bool(failures))


if __name__ == "__main__":
    raise SystemExit(main())
