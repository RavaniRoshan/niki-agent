"use strict";

// CI workflow: the Rust gate, the supply-chain policy, an advisory platform
// matrix, and one aggregate gate.
//
// The workflow used to run a second package job. After the independent Rust
// product became the only build target, these tests pin the small shape that is
// left instead of the machinery that left with it.

const assert = require('node:assert/strict');
const path = require('node:path');
const test = require('node:test');

const {
  readWorkflow,
  jobIds,
  jobBlock,
  valueAt,
  listAt,
  literalAt,
} = require('./workflow-text.js');

const ROOT = path.resolve(__dirname, '../../../..');
const CI_WORKFLOW = readWorkflow(ROOT, 'ci.yml');

test('ci runs the rust, deny and platform jobs plus an aggregate', () => {
  // A missing job means `CI Success` can never be satisfied.
  assert.deepEqual(
    new Set(jobIds(CI_WORKFLOW)),
    new Set(['rust', 'deny', 'platforms', 'ci_success']),
  );
});

test('deny checks the policy file and blocks on everything but advisories', () => {
  const job = jobBlock(CI_WORKFLOW, 'deny');
  assert.ok(job.includes('- bans licenses sources'));
  assert.ok(job.includes('- advisories'));
  assert.equal(
    valueAt(job, 'continue-on-error', 4),
    "${{ matrix.checks == 'advisories' }}",
  );
  assert.ok(job.includes('arguments: --config rust/deny.toml'));
});

test('the platform matrix covers what the release ships and is advisory', () => {
  const job = jobBlock(CI_WORKFLOW, 'platforms');
  assert.ok(job.includes('os: [macos-latest, windows-latest]'));
  assert.equal(valueAt(job, 'continue-on-error', 4), true);
  assert.ok(job.includes('cargo test -j 4 --workspace --locked --no-fail-fast'));
});

test('every third-party action is pinned to a commit', () => {
  const uses = CI_WORKFLOW.split('\n').filter((line) => line.trim().startsWith('uses:'));
  assert.ok(uses.length > 0);
  for (const line of uses) {
    assert.match(line, /@[0-9a-f]{40}\b/, `${line.trim()} is not pinned to a SHA`);
  }
});

test('rust job runs the workspace gate', () => {
  // The authoritative gate is the Rust workspace as a contributor runs it.
  assert.ok(CI_WORKFLOW.includes('cargo test -j 4 --workspace --locked'));
  assert.ok(CI_WORKFLOW.includes('cargo fmt --all -- --check'));
  assert.ok(
    CI_WORKFLOW.includes(
      'cargo clippy -j 4 --workspace --all-targets --locked -- -D warnings',
    ),
  );
});

test('success gate fails on any result but success', () => {
  // The aggregate must not pass on `cancelled`, `skipped`, or `failure`.
  const job = jobBlock(CI_WORKFLOW, 'ci_success');
  assert.deepEqual(listAt(job, 'needs', 4), ['rust', 'deny']);
  assert.equal(valueAt(job, 'if', 4), 'always()');
  const run = literalAt(job, 'run', 8);
  assert.ok(run.includes('"$RUST_RESULT" != "success"'));
  assert.ok(run.includes('"$DENY_RESULT" != "success"'));
});

test('no job targets a removed package', () => {
  // The workflow names one product; a window into a removed tree would fail.
  const removed = [
    'libs/evals',
    'libs/acp',
    'libs/talon',
    'libs/partners',
  ];
  for (const directory of removed) {
    assert.ok(!CI_WORKFLOW.includes(directory), `${directory} is archived, not built`);
  }
});
