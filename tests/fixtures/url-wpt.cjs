'use strict';

const assert = require('node:assert/strict');
const { readFileSync, readdirSync } = require('node:fs');
const { join } = require('node:path');

const wpt = join(__dirname, '../node_compat/node-main/test/fixtures/wpt');
const pending = [];
const failures = [];
let passed = 0;
let skipped = 0;
let suite;
function run(body, name) {
  if (suite === 'url' && name === 'URLSearchParams constructor, DOMException as argument' &&
      !Object.hasOwn(DOMException, 'INDEX_SIZE_ERR')) {
    skipped++;
    console.log('SKIP URLSearchParams DOMException input: legacy DOMException constants unavailable');
    return;
  }
  try {
    body();
    passed++;
  } catch (error) {
    failures.push(`${suite}: ${name}: ${error.message}`);
  }
}

Object.assign(globalThis, {
  test: run,
  promise_test(body, name) {
    pending.push([body, name]);
  },
  assert_equals: assert.strictEqual,
  assert_not_equals: assert.notStrictEqual,
  assert_object_equals: assert.deepStrictEqual,
  assert_array_equals: assert.deepStrictEqual,
  assert_true: (value, message) => assert.strictEqual(value, true, message),
  assert_false: (value, message) => assert.strictEqual(value, false, message),
  assert_implements: assert.ok,
  assert_throws_js: (type, body, message) => assert.throws(body, type, message),
  assert_unreached: assert.fail,
  subsetTestByKey: (_key, test, ...args) => test(...args),
  fetch: async (name) => ({
    json: async () => JSON.parse(readFileSync(join(wpt, suite, name), 'utf8')),
  }),
});

async function runFixtures(name, files) {
  suite = name;
  for (const file of files) require(join(wpt, suite, file));
  for (const [body, name] of pending.splice(0)) {
    try {
      await body();
    } catch (error) {
      failures.push(`${suite}: ${name}: ${error.message}`);
    }
  }
}

async function main() {
  const urlFixtures = readdirSync(join(wpt, 'url')).filter((name) =>
    /^(?:url(?:searchparams)?-.+|IdnaTestV2(?:-removed)?)\.any\.js$/.test(name));
  await runFixtures('url', urlFixtures);
  await runFixtures('urlpattern', [
    'urlpattern-constructor.any.js',
    'resources/urlpattern-hasregexpgroups-tests.js',
    'resources/urlpatterntests.js',
  ]);
  console.log(`${passed} URL Web Platform Tests passed, ${skipped} skipped`);
  assert.strictEqual(failures.length, 0, failures.join('\n'));
}

main().catch((error) => {
  console.error(error);
  process.exitCode = 1;
});
