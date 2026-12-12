(function (process, builtins) {
  'use strict';

  const { os, path, util } = builtins;

  function stats() {
    return { tests: 0, suites: 0, pass: 0, fail: 0, cancelled: 0, skipped: 0, todo: 0 };
  }

  async function collect(source) {
    const roots = [];
    const byId = new Map();
    const counts = stats();
    let duration = 0;
    for await (const { type, data } of source) {
      if (type === 'test:summary') {
        duration = data.duration_ms ?? duration;
      } else if (type === 'test:stdout' || type === 'test:stderr' || type === 'test:diagnostic') {
        const parent = type === 'test:diagnostic' && byId.get(data.testId);
        (parent ? parent.diagnostics : roots).push({ message: data.message, type });
      } else if (type === 'test:pass' || type === 'test:fail') {
        const id = data.testId;
        const entry = byId.get(id) ?? { children: [], diagnostics: [] };
        Object.assign(entry, { data, failed: type === 'test:fail' });
        if (id !== undefined) byId.set(id, entry);
        if (data.parentId === undefined) roots.push(entry);
        else {
          let parent = byId.get(data.parentId);
          if (!parent) byId.set(data.parentId, parent = { children: [], diagnostics: [] });
          parent.children.push(entry);
        }
        if (data.details?.type === 'suite') counts.suites++;
        else {
          counts.tests++;
          if (data.skip) counts.skipped++;
          else if (data.todo) counts.todo++;
          else if (entry.failed && ['cancelledByParent', 'testAborted'].includes(data.details?.error?.failureType)) counts.cancelled++;
          else counts[entry.failed ? 'fail' : 'pass']++;
        }
      }
    }
    return { roots, counts, duration };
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
    return String(value).replace(/[\b\f\t\n\r\v]/g, c => ({ '\b': '\\b', '\f': '\\f',
      '\t': '\\t', '\n': '\\n', '\r': '\\r', '\v': '\\v' })[c])
      .replaceAll('\\', '\\\\').replaceAll('#', '\\#');
  }

  function tapDiagnostic({ type, message }, indent) {
    if (type === 'test:diagnostic') return indent + '# ' + tapText(message) + '\n';
    return message.split(/\r?\n/).filter(Boolean).map(line => '# ' + tapText(line) + '\n').join('');
  }

  function tapField(indent, name, value, inspected = false) {
    if (value === undefined) return '';
    if (value.includes('\n')) {
      return indent + '  ' + name + ': |-\n' + value.split('\n').map(line => indent + '    ' + line + '\n').join('');
    }
    return indent + '  ' + name + ': ' + (inspected ? value : util.inspect(value)) + '\n';
  }

  function durationText(value) {
    return (value ?? 0).toFixed(6).replace(/\.?0+$/, '') || '0';
  }

  function* tapEntries(entries, indent = '', plan = true) {
    let number = 0;
    for (const { data, failed, children, diagnostics, message, type } of entries) {
      if (!data) { yield tapDiagnostic({ type, message }, indent); continue; }
      const name = tapText(data.name);
      const label = directive(data);
      yield indent + '# Subtest: ' + name + '\n';
      if (children.length) yield* tapEntries(children, indent + '    ',
        !failed || data.details?.error?.failureType === 'subtestsFailed');
      yield indent + (failed ? 'not ok ' : 'ok ') + ++number + ' - ' + name +
        (label ? ' # ' + tapText(label) : '') + '\n';
      yield indent + '  ---\n' + indent + '  duration_ms: ' + durationText(data.details?.duration_ms) + '\n';
      if (data.details?.type) yield indent + "  type: '" + data.details.type + "'\n";
      if (failed && data.details?.error) {
        const error = data.details.error;
        if (data.file) yield tapField(indent, 'location', fileLocation(data));
        yield tapField(indent, 'failureType', error.failureType);
        yield tapField(indent, 'error', error.message);
        yield tapField(indent, 'code', error.code ?? 'ERR_TEST_FAILURE');
        yield tapField(indent, 'expected', error.expected, true);
        yield tapField(indent, 'actual', error.actual, true);
        yield tapField(indent, 'operator', error.operator);
        const stack = stackFrames(error);
        if (stack) yield indent + '  stack: |-\n' +
          stack.split('\n').map(line => indent + '    ' + line.trimStart().replace(/^at /, '') + '\n').join('');
      }
      yield indent + '  ...\n';
      for (const diagnostic of diagnostics) yield tapDiagnostic(diagnostic, indent);
    }
    if (plan) yield indent + '1..' + number + '\n';
  }

  async function* tap(source) {
    yield 'TAP version 13\n';
    const { roots, counts, duration } = await collect(source);
    yield* tapEntries(roots);
    for (const [name, count] of Object.entries(counts)) yield '# ' + name + ' ' + count + '\n';
    yield '# duration_ms ' + durationText(duration) + '\n';
  }

  function useColor() {
    const force = process.env.FORCE_COLOR;
    if (force !== undefined) return force !== '0' && force !== 'false';
    return Boolean(process.stdout.isTTY && !process.env.NO_COLOR &&
      !process.env.NODE_DISABLE_COLORS && process.env.TERM !== 'dumb');
  }

  function color(text, code, enabled, reset = 39) {
    return enabled ? '\x1b[' + code + 'm' + text + '\x1b[' + reset + 'm' : text;
  }

  function fileLocation(data, relative = false) {
    if (!data.file) return data.name;
    const file = relative ? path.relative(process.cwd(), data.file) : data.file;
    return file + ':' + (data.line ?? 1) + ':' + (data.column ?? 1);
  }

  function stackFrames(error) {
    return error.stack?.split('\n').filter(line => /^\s+at /.test(line)).join('\n') ?? '';
  }

  function specLine(data, failed, enabled) {
    const status = data.skip ? '﹣' : data.todo && failed ? '⚠' : failed ? '✖' : '✔';
    const duration = color('(' + durationText(data.details?.duration_ms) + 'ms)', 90, enabled);
    const label = (typeof data.skip === 'string' && data.skip) ||
      (typeof data.todo === 'string' && data.todo) || directive(data);
    return color(status + ' ' + data.name + ' ' + duration + (label ? ' # ' + label : ''),
      data.skip ? 90 : failed ? (data.todo ? 33 : 31) : 32, enabled) + '\n';
  }

  function specDiagnostic({ type, message }, enabled) {
    return type === 'test:diagnostic' ? color('ℹ ' + message, 34, enabled) + '\n' : message;
  }

  function* specEntries(entries, indent, failures, enabled) {
    for (const { data, failed, children, diagnostics, message, type } of entries) {
      if (!data) {
        if (type === 'test:diagnostic') yield indent + specDiagnostic({ type, message }, enabled);
        continue;
      }
      if (children.length) {
        yield indent + '▶ ' + data.name + '\n';
        yield* specEntries(children, indent + '  ', failures, enabled);
      }
      yield indent + specLine(data, failed, enabled);
      for (const diagnostic of diagnostics) yield indent + specDiagnostic(diagnostic, enabled);
      if (failed && data.details?.error?.failureType !== 'subtestsFailed') failures.push(data);
    }
  }

  function* failuresSection(failures, heading, enabled, locations = true) {
    if (!failures.length) return;
    yield '\n' + color(heading, 31, enabled) + '\n';
    if (!locations) yield '\n';
    for (const data of failures) {
      if (locations) yield '\ntest at ' + fileLocation(data, true) + '\n';
      yield specLine(data, true, enabled);
      const error = data.details?.error;
      if (!error) continue;
      const headline = (error.name ? error.name + ': ' : '') + error.message;
      const frames = stackFrames(error);
      yield (frames ? headline + '\n' + frames : headline).replace(/^/gm, '  ') + '\n';
    }
  }

  async function* spec(source) {
    const { roots, counts, duration } = await collect(source);
    const failures = [];
    const enabled = useColor() || roots.some(entry => entry.data?.presentation?.color);
    for (const entry of roots) {
      if (entry.type === 'test:stdout' || entry.type === 'test:stderr') yield entry.message;
    }
    yield* specEntries(roots, '', failures, enabled);
    for (const [name, count] of Object.entries(counts)) yield color('ℹ ' + name + ' ' + count, 34, enabled) + '\n';
    yield color('ℹ duration_ms ' + durationText(duration), 34, enabled) + '\n';
    yield* failuresSection(failures, '✖ failing tests:', enabled);
  }

  async function* dot(source) {
    const { roots } = await collect(source);
    const failures = [];
    let column = 0;
    let width;
    const enabled = useColor() || roots.some(entry => entry.data?.presentation?.color);
    function* write(entries) {
      for (const { data, failed, children } of entries) {
        if (!data) continue;
        yield* write(children);
        if (failed) failures.push(data);
        yield color(failed ? 'X' : '.', failed ? 31 : 32, enabled, 0);
        width ??= Math.max(data.presentation?.columns ?? process.stdout.columns ?? 20, 20);
        if (++column === width) {
          yield '\n';
          column = 0;
          width = Math.max(data.presentation?.columns ?? process.stdout.columns ?? 20, 20);
        }
      }
    }
    yield* write(roots);
    yield '\n';
    yield* failuresSection(failures, 'Failed tests:', enabled, false);
  }

  function xml(value, attribute = false) {
    return String(value).replace(/[\u0000-\u0008\u000B\u000C\u000E-\u001F\uFFFE\uFFFF]/g, '\uFFFD')
      .replace(attribute ? /[&<"\t\n\r]/g : /[&<]|]]>/g,
        c => ({ '&': '&amp;', '<': '&lt;', '"': '&quot;', '\t': '&#9;', '\n': '&#10;', '\r': '&#13;', ']]>': ']]&gt;' })[c]);
  }

  async function* junit(source) {
    yield '<?xml version="1.0" encoding="utf-8"?>\n<testsuites>\n';
    const { roots, counts, duration } = await collect(source);
    const attr = value => xml(value, true);
    const comment = (message, indent) => indent + '<!-- ' +
      xml(message).replace(/--/g, '&#45;&#45;').replace(/-$/, '&#45;') + ' -->\n';
    function* cases(entries, indent, parent = '') {
      for (const { data, failed, children, diagnostics, message } of entries) {
        if (!data) { yield comment(message, indent); continue; }
        const time = data.details?.duration_ms ?? 0;
        const common = ' name="' + attr(data.name) + '" time="' + (time / 1000).toFixed(6) + '"';
        if (children.length) {
          yield indent + '<testsuite' + common + ' disabled="0" errors="0" tests="' + children.length +
            '" failures="' + children.filter(child => child.failed).length +
            '" skipped="' + children.filter(child => child.data.skip || child.data.todo).length +
            '" timestamp="' + new Date(Date.now() - time).toISOString() + '" hostname="' + attr(os.hostname()) + '">\n';
          yield* cases(children, indent + '\t', parent ? parent + '.' + data.name : data.name);
          yield indent + '</testsuite>\n';
        } else {
          const testcase = indent + '<testcase' + common + ' classname="' + attr(parent || 'test') + '"' +
            (data.file ? ' file="' + attr(data.file) + '"' : '');
          if (!data.skip && !data.todo && !failed) yield testcase + '/>\n';
          else {
            yield testcase + '>\n';
            if (data.skip || data.todo) {
              yield indent + '\t<skipped type="' + (data.skip ? 'skipped' : 'todo') +
                '" message="' + attr(data.skip || data.todo) + '"/>\n';
            }
            if (failed) {
              const error = data.details?.error;
              const failureType = error?.failureType ?? error?.code ?? 'testCodeFailure';
              const message = error?.message ?? '';
              const cause = (error?.name ? error.name + ': ' : '') + message;
              const frames = error ? stackFrames(error).replace(/^/gm, '  ').trimEnd() : '';
              const detail = '[Error [ERR_TEST_FAILURE]: ' + message + '] {\n  code: \'ERR_TEST_FAILURE\',\n' +
                '  failureType: ' + util.inspect(failureType) + ',\n  cause: ' + cause + (frames ? '\n' + frames : '') + '\n}';
              yield indent + '\t<failure type="' + attr(failureType) + '" message="' + attr(message.trim()) +
                '">\n' + xml(detail) + '\n' + indent + '\t</failure>\n';
            }
            yield indent + '</testcase>\n';
          }
        }
        for (const diagnostic of diagnostics) yield comment(diagnostic.message, indent);
      }
    }
    yield* cases(roots, '\t');
    for (const [key, count] of Object.entries(counts)) yield comment(key + ' ' + count, '\t');
    yield comment('duration_ms ' + durationText(duration), '\t');
    yield '</testsuites>\n';
  }

  return { reporters: { tap, spec, dot, junit }, useColor };
})
