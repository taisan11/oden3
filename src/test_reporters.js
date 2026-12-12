(function (process) {
  'use strict';

  function stats() {
    return { tests: 0, suites: 0, pass: 0, fail: 0, cancelled: 0, skipped: 0, todo: 0 };
  }

  async function collect(source) {
    const roots = [];
    const byId = new Map();
    const output = [];
    const counts = stats();
    let duration = 0;
    for await (const { type, data } of source) {
      if (type === 'test:summary') {
        duration = data.duration_ms ?? duration;
      } else if (type === 'test:stdout' || type === 'test:stderr' || type === 'test:diagnostic') {
        output.push(data.message);
      } else if (type === 'test:pass' || type === 'test:fail') {
        const id = data.testId;
        const entry = byId.get(id) ?? { children: [] };
        Object.assign(entry, { data, failed: type === 'test:fail' });
        if (id !== undefined) byId.set(id, entry);
        if (data.parentId === undefined) roots.push(entry);
        else {
          let parent = byId.get(data.parentId);
          if (!parent) byId.set(data.parentId, parent = { children: [] });
          parent.children.push(entry);
        }
        if (data.details?.type === 'suite') counts.suites++;
        else {
          counts.tests++;
          if (data.skip) counts.skipped++;
          else if (data.todo) counts.todo++;
          else if (entry.failed && data.details?.error?.failureType === 'cancelledByParent') counts.cancelled++;
          else counts[entry.failed ? 'fail' : 'pass']++;
        }
      }
    }
    return { roots, output, counts, duration };
  }

  function directive(data) {
    if (data.skip) return typeof data.skip === 'string' ? 'SKIP ' + data.skip : 'SKIP';
    if (data.todo) return typeof data.todo === 'string' ? 'TODO ' + data.todo : 'TODO';
    if (data.expectFailure) {
      return typeof data.expectFailure === 'string' ? 'EXPECTED FAILURE ' + data.expectFailure : 'EXPECTED FAILURE';
    }
    return '';
  }

  function tapText(value) {
    return String(value).replaceAll('\\', '\\\\').replaceAll('#', '\\#').replaceAll('\n', '\\n').replaceAll('\r', '\\r');
  }

  function* tapEntries(entries, indent = '') {
    let number = 0;
    for (const { data, failed, children } of entries) {
      const name = tapText(data.name);
      const label = directive(data);
      yield indent + '# Subtest: ' + name + '\n';
      if (children.length) yield* tapEntries(children, indent + '    ');
      yield indent + (failed ? 'not ok ' : 'ok ') + ++number + ' - ' + name +
        (label ? ' # ' + tapText(label) : '') + '\n';
      yield indent + '  ---\n' + indent + '  duration_ms: ' + (data.details?.duration_ms ?? 0) + '\n';
      if (data.details?.type) yield indent + "  type: '" + data.details.type + "'\n";
      if (failed && data.details?.error) {
        const error = data.details.error;
        if (data.file) yield indent + '  location: ' + JSON.stringify(data.file + ':' + (data.line ?? 1) + ':' + (data.column ?? 1)) + '\n';
        if (error.failureType) yield indent + '  failureType: ' + JSON.stringify(error.failureType) + '\n';
        if (error.code) yield indent + '  code: ' + JSON.stringify(error.code) + '\n';
        yield indent + '  error: ' + JSON.stringify(error.message) + '\n';
      }
      yield indent + '  ...\n';
    }
    yield indent + '1..' + number + '\n';
  }

  async function* tap(source) {
    yield 'TAP version 13\n';
    const { roots, output, counts, duration } = await collect(source);
    for (const message of output) {
      for (const line of message.replace(/\r?\n$/, '').split(/\r?\n/)) yield '# ' + line + '\n';
    }
    yield* tapEntries(roots);
    for (const [name, count] of Object.entries(counts)) yield '# ' + name + ' ' + count + '\n';
    yield '# duration_ms ' + duration + '\n';
  }

  function color(text, code) {
    const force = process.env.FORCE_COLOR;
    return force !== undefined && force !== '0' ? '\x1b[' + code + 'm' + text + '\x1b[39m' : text;
  }

  function specLine(data, failed) {
    const status = data.skip ? '﹣' : failed ? '✖' : '✔';
    const duration = color('(' + (data.details?.duration_ms ?? 0) + 'ms)', 90);
    const label = directive(data);
    return color(status + ' ' + data.name + ' ' + duration + (label ? ' # ' + label : ''),
      data.skip || data.todo ? 90 : failed ? 31 : 32) + '\n';
  }

  function* specEntries(entries, indent, failures) {
    for (const { data, failed, children } of entries) {
      if (children.length) {
        yield indent + '▶ ' + data.name + '\n';
        yield* specEntries(children, indent + '  ', failures);
      }
      yield indent + specLine(data, failed);
      if (failed && !data.todo && data.details?.error?.failureType !== 'subtestsFailed') failures.push(data);
    }
  }

  function* failuresSection(failures, heading) {
    if (!failures.length) return;
    yield '\n' + color(heading, 31) + '\n';
    for (const data of failures) {
      const file = data.file ? data.file + ':' + (data.line ?? 1) + ':' + (data.column ?? 1) : data.name;
      yield '\ntest at ' + file + '\n';
      yield specLine(data, true);
      if (data.details?.error) {
        yield (data.details.error.stack ?? data.details.error.message).replace(/^/gm, '  ') + '\n';
      }
    }
  }

  async function* spec(source) {
    const { roots, output, counts, duration } = await collect(source);
    const failures = [];
    yield* output;
    yield* specEntries(roots, '', failures);
    for (const [name, count] of Object.entries(counts)) yield color('ℹ ' + name + ' ' + count, 34) + '\n';
    yield color('ℹ duration_ms ' + duration, 34) + '\n';
    yield* failuresSection(failures, '✖ failing tests:');
  }

  async function* dot(source) {
    const { roots } = await collect(source);
    const failures = [];
    let column = 0;
    function* write(entries) {
      for (const { data, failed, children } of entries) {
        yield* write(children);
        if (data.details?.type === 'suite') continue;
        if (failed && !data.todo && data.details?.error?.failureType !== 'subtestsFailed') failures.push(data);
        yield failed && !data.todo ? 'X' : '.';
        if (++column === 20) { yield '\n'; column = 0; }
      }
    }
    yield* write(roots);
    if (column) yield '\n';
    yield* failuresSection(failures, 'Failed tests:');
  }

  function xml(value) {
    return String(value).replace(/[\u0000-\u0008\u000B\u000C\u000E-\u001F\uFFFE\uFFFF]/g, '\uFFFD')
      .replace(/[&<>"']/g, c => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&apos;' })[c]);
  }

  async function* junit(source) {
    const { roots, output, counts, duration } = await collect(source);
    yield '<?xml version="1.0" encoding="utf-8"?><testsuites>\n';
    yield '<testsuite name="test" tests="' + counts.tests + '" failures="' + counts.fail + '" skipped="' +
      (counts.skipped + counts.todo) + '" time="' + duration / 1000 + '">\n';
    function* cases(entries, parent = '') {
      for (const { data, failed, children } of entries) {
        const qualified = parent ? parent + ' > ' + data.name : data.name;
        if (data.details?.type !== 'suite') {
          yield '  <testcase name="' + xml(data.name) + '" classname="' + xml(parent || data.file || 'test') +
            '" time="' + (data.details?.duration_ms ?? 0) / 1000 + '">\n';
          if (data.skip || data.todo) yield '    <skipped message="' + xml(directive(data)) + '"/>\n';
          else if (failed) {
            const error = data.details?.error;
            yield '    <failure message="' + xml(error?.message ?? 'Test failed') + '">' +
              xml(error?.stack ?? '') + '</failure>\n';
          }
          yield '  </testcase>\n';
        }
        yield* cases(children, qualified);
      }
    }
    yield* cases(roots);
    if (output.length) yield '  <system-out>' + xml(output.join('')) + '</system-out>\n';
    yield '</testsuite>\n</testsuites>\n';
  }

  return { tap, spec, dot, junit };
})
