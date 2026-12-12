"""Run the pinned Node.js script suites using oden3, not Node.js."""

import argparse
from collections import Counter, defaultdict
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
import os
import re
import signal
import subprocess
import sys
import tempfile
import time


ROOT = Path(__file__).resolve().parent
TREE = ROOT / 'node-main'
SUITES = {
    'abort', 'async-hooks', 'client-proxy', 'es-module', 'internet',
    'known_issues', 'message', 'module-hooks', 'parallel', 'pseudo-tty',
    'pummel', 'report', 'sea', 'sequential', 'sqlite', 'system-ca',
    'test-runner', 'test426', 'tick-processor', 'trace_events', 'wasi',
    'wasm-allocation', 'wpt',
}
SERIAL = {'internet', 'known_issues', 'pummel', 'sequential', 'tick-processor',
          'wasm-allocation'}
RESOURCE_LIMIT = {
    'parallel/test-buffer-tostring-4gb.js',
    'parallel/test-zlib-brotli-16GB.js',
    'pummel/test-blob-large-file-backed.js',
    'pummel/test-fs-largefile.js',
    'pummel/test-zlib-zip-slow.js',
}
UPSTREAM_SKIP = {'known_issues/test-vm-timeout-escape-queuemicrotask.js'}
SUPPORTED_FLAGS = {'--no-deprecation', '--no-warnings', '--expose-gc', '--expose_gc'}
ISOLATION = ['unshare', '--user', '--map-root-user', '--mount', '--pid',
             '--fork', '--kill-child', '--mount-proc']
ISOLATED_RUN = '''
set -eu
base=$1
scratch=$2
network=$3
shift 3
mount -t overlay overlay -o "lowerdir=$base,upperdir=$scratch/upper,workdir=$scratch/work" "$scratch/root"
if [ "$network" = offline ]; then ip link set lo up; fi
cd "$scratch/root"
exec prlimit --core=0 --fsize=67108864 -- "$@"
'''


def discover():
    for suite in sorted(SUITES):
        directory = TREE / 'test' / suite
        if suite == 'sqlite':
            for file in sorted(directory.glob('*/*.js')):
                yield suite, file
            continue
        for file in sorted(directory.iterdir()):
            if not file.is_file() or file.suffix not in {'.js', '.mjs'}:
                continue
            if suite == 'pseudo-tty' and file.suffix != '.js':
                continue
            if file.name.startswith('test-') or suite in {'message', 'pseudo-tty'}:
                yield suite, file


def compare_output(template, stdout, stderr, file, tty=False):
    patterns = [
        re.escape(line.rstrip().replace('%(basename)s', file.name).replace('%%', '%'))
        .replace(r'\*', '.*')
        for line in template.splitlines() if line.strip()
    ]
    lines = [
        line.rstrip() if tty else line
        for line in (stdout + stderr).splitlines()
        if line.strip() and not line.startswith(('==', '**'))
    ]
    return len(patterns) == len(lines) and all(
        re.fullmatch(pattern, line) is not None for pattern, line in zip(patterns, lines)
    )


def failure_reason(output, status):
    if re.search(r"(?:Cannot find (?:module|package)|Cannot import module) ['\"](?:node:)?(?:\.\.?/|/)", output):
        return 'missing-support-file-or-resolution'
    if re.search(r'Cannot find (?:module|package)|No such built-in module|ERR_UNKNOWN_BUILTIN_MODULE', output):
        return 'missing-builtin-or-dependency'
    if 'SyntaxError' in output:
        return 'syntax-or-module-format'
    if 'AssertionError' in output or 'ERR_ASSERTION' in output:
        return 'assertion-mismatch'
    if status < 0 or status in (134, 137, 139):
        return 'process-aborted'
    if 'TypeError' in output or 'ReferenceError' in output:
        return 'missing-api-or-behavior'
    return 'nonzero-exit'


def isolated(scratch, argv, env, stdin, timeout, internet=False):
    command = ISOLATION + ([] if internet else ['--net']) + [
        'sh', '-c', ISOLATED_RUN, 'node-main', TREE, scratch,
        'online' if internet else 'offline', *argv,
    ]
    with (scratch / 'stdout').open('w+b') as stdout, (scratch / 'stderr').open('w+b') as stderr:
        with subprocess.Popen(command, env=env, stdin=stdin, stdout=stdout, stderr=stderr,
                              start_new_session=True) as child:
            try:
                status = child.wait(timeout)
            except subprocess.TimeoutExpired:
                try:
                    os.killpg(child.pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass
                child.wait()
                return None, '', ''
        stdout.seek(0)
        stderr.seek(0)
        return status, stdout.read().decode(errors='replace'), stderr.read().decode(errors='replace')


def scratch_dirs(scratch):
    scratch = Path(scratch)
    for subdir in ('upper', 'work', 'root', 'tmp'):
        (scratch / subdir).mkdir()
    return scratch


def classify(case, args):
    suite, file = case
    relative = file.relative_to(TREE / 'test').as_posix()
    if suite == 'internet' and not args.internet:
        return 'SKIP', 'internet-disabled'
    if relative in RESOURCE_LIMIT:
        return 'SKIP', 'resource-limit'
    if relative in UPSTREAM_SKIP:
        return 'SKIP', 'upstream-disabled'
    if suite == 'sqlite':
        return 'BLOCKED', 'requires-native-extension'
    source = file.read_text(encoding='utf-8', errors='replace')
    flags = [flag for line in re.findall(r'^//\s*Flags:[ \t]*(\S[^\r\n]*)', source, re.M)
             for flag in line.split()]
    if any(flag not in SUPPORTED_FLAGS for flag in flags):
        return 'BLOCKED', 'unsupported-cli-flags'
    extra = re.search(r'^//\s*Env:[ \t]*([^\r\n]+)', source, re.M)
    with tempfile.TemporaryDirectory(prefix='oden3-node-main-') as directory:
        scratch = scratch_dirs(directory)
        checkout = scratch / 'root'
        env = {
            'PATH': '/usr/sbin:/usr/bin:/sbin:/bin',
            'HOME': str(scratch / 'tmp'), 'TMPDIR': str(scratch / 'tmp'),
            'PWD': str(checkout), 'LANG': 'C.UTF-8', 'TZ': 'UTC',
            'NODE_TEST_DIR': str(checkout / 'test'), 'NODE_SKIP_FLAG_CHECK': '1',
            'ODEN3_PRELOAD': str(ROOT / 'node-main-preload.cjs'),
        }
        if extra:
            env.update(pair.split('=', 1) for pair in extra[1].split() if '=' in pair)
        argv = [args.binary, *flags, str(checkout / 'test' / relative)]
        if suite == 'pseudo-tty':
            argv[:0] = [sys.executable, checkout / 'tools/pseudo-tty.py']
        input_path = file.with_suffix('.in')
        if suite == 'pseudo-tty' and input_path.is_file():
            with input_path.open('rb') as stdin:
                status, stdout, stderr = isolated(scratch, argv, env, stdin, args.timeout)
        else:
            status, stdout, stderr = isolated(
                scratch, argv, env, subprocess.DEVNULL, args.timeout, suite == 'internet')
    if status is None:
        return 'FAIL', 'timeout'
    if status != 0 and (stderr.startswith(('unshare:', 'mount:', 'prlimit:')) or
                        'RTNETLINK answers:' in stderr):
        raise RuntimeError(f'{relative}: isolation setup failed: {stderr.strip()}')
    if re.search(r'^1\.\.0 # Skipped:', stdout, re.M) and status == 0:
        return 'SKIP', 'upstream-runtime-skip'
    if suite in {'message', 'pseudo-tty'}:
        expected = file.with_suffix('.out').read_text(encoding='utf-8', errors='replace')
        if compare_output(expected, stdout, stderr, file, suite == 'pseudo-tty'):
            return 'PASS', ''
        return 'FAIL', 'output-mismatch'
    if suite == 'known_issues':
        return ('XFAIL', 'upstream-known-issue') if status else ('XPASS', 'upstream-known-issue')
    return ('FAIL', failure_reason(stderr + stdout, status)) if status else ('PASS', '')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('binary', type=lambda path: Path(path).resolve(strict=True))
    parser.add_argument('--jobs', type=int, default=min(8, os.cpu_count() or 1))
    parser.add_argument('--timeout', type=float, default=5)
    parser.add_argument('--internet', action='store_true', help='allow the internet suite to use host networking')
    parser.add_argument('--record', action='store_true', help='print the observed TSV rather than check the baseline')
    args = parser.parse_args()
    if args.jobs < 1 or args.timeout <= 0:
        parser.error('--jobs and --timeout must be positive')
    start = time.monotonic()
    with tempfile.TemporaryDirectory(prefix='oden3-node-probe-') as directory:
        status, _, stderr = isolated(scratch_dirs(directory), ['true'], {
            'PATH': '/usr/sbin:/usr/bin:/sbin:/bin',
        }, subprocess.DEVNULL, 5)
        if status != 0:
            raise SystemExit(f'Node main suite needs Linux user/PID/network namespaces and OverlayFS: {stderr.strip()}')
    cases = list(discover())
    parallel = [case for case in cases if case[0] not in SERIAL]
    serial = [case for case in cases if case[0] in SERIAL]
    with ThreadPoolExecutor(max_workers=args.jobs) as pool:
        observed = dict(zip(parallel, pool.map(lambda case: classify(case, args), parallel)))
    observed.update((case, classify(case, args)) for case in serial)
    baseline = {}
    if not args.record:
        for row in (ROOT / 'node-main-known-failures.tsv').read_text().splitlines():
            if row and not row.startswith('#'):
                path, outcome, reason = row.split('\t')
                if path in baseline:
                    raise SystemExit(f'duplicate Node main expectation: {path}')
                baseline[path] = outcome, reason
    elif args.internet:
        parser.error('--record is for the offline baseline; omit --internet')
    if args.record:
        print('# path relative to test/\toutcome\treason')
    counts = defaultdict(Counter)
    changes = []
    for suite, file in cases:
        path = file.relative_to(TREE / 'test').as_posix()
        outcome, reason = observed[suite, file]
        counts[suite][outcome] += 1
        if args.record and outcome != 'PASS':
            print(f'{path}\t{outcome}\t{reason}')
        if not args.record:
            expected = baseline.pop(path, ('PASS', ''))
            if (outcome, reason) != expected and not (args.internet and suite == 'internet'):
                changes.append(f'{path}: expected {expected}, observed {(outcome, reason)}')
    changes.extend(f'unknown Node main expectation: {path}' for path in baseline)
    total = Counter()
    for suite, values in sorted(counts.items()):
        total.update(values)
        print(f'{suite}: {sum(values.values())} scripts, {dict(sorted(values.items()))}', file=sys.stderr)
    print(f'Node main: {sum(total.values())} scripts, {dict(sorted(total.items()))}; '
          f'{time.monotonic() - start:.2f}s', file=sys.stderr)
    if changes:
        raise SystemExit('\n'.join(changes))


if __name__ == '__main__':
    main()
