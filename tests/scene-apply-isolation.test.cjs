// Windows Core, no device. Set VALKYRIE_TEST_CORE_CLI to the packaged CLI.
// "frames" uses the production scene selection/render loop with a PNG writer.
'use strict';
const assert = require('node:assert/strict');
const { spawn, spawnSync } = require('node:child_process');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const readline = require('node:readline');
const test = require('node:test');
const { setTimeout: sleep } = require('node:timers/promises');

const executable = process.env.VALKYRIE_TEST_CORE_CLI;
const skip = !(process.platform === 'win32' && executable);
const RED = 'FF0000', GREEN = '00FF00', BLUE = '0000FF';
const layout = color => JSON.stringify({
  version: 1,
  nodes: [{ id: 'background', type: 'rect', x: 12, y: 12, width: 120, height: 120, color: '#' + color }],
});

function workspace(t) {
  const parent = fs.realpathSync(os.tmpdir());
  const root = fs.mkdtempSync(path.join(parent, 'valkyrie-apply-gate-'));
  t.after(() => {
    assert.equal(path.dirname(fs.realpathSync(root)), parent);
    fs.rmSync(root, { recursive: true, force: true });
  });
  const cli = path.join(root, 'valkyrie-hud.exe');
  fs.copyFileSync(executable, cli);
  const template = path.join(root, 'assets', 'templates', 'default.jsonc');
  fs.mkdirSync(path.dirname(template), { recursive: true });
  fs.writeFileSync(template, layout(RED));
  assert.equal(spawnSync(cli, ['--check-core-no-bridge'], { windowsHide: true }).status, 0);
  const config = path.join(root, 'config');
  const personal = path.join(config, 'hud.jsonc');
  const alternate = path.join(config, 'alternate.jsonc');
  const snapshot = path.join(config, 'applied-scene.json');
  const writeDraft = (p, color) => {
    fs.mkdirSync(config, { recursive: true });
    fs.writeFileSync(p, layout(color));
  };
  const publishFixture = async jsonc => {
    // The editor tests separately exercise the actual atomic Apply command.
    fs.mkdirSync(config, { recursive: true });
    const staged = path.join(config, 'fixture-next.tmp');
    fs.writeFileSync(staged, JSON.stringify({ version: 1, jsonc, images: {}, videos: {} }));
    // A concurrent Windows read can briefly deny rename; retain atomic publication.
    for (let attempt = 0; ; attempt++) {
      try {
        fs.renameSync(staged, snapshot);
        break;
      } catch (error) {
        if (attempt >= 15 || !['EPERM', 'EACCES', 'EBUSY'].includes(error.code)) throw error;
        await sleep(30);
      }
    }
  };
  const start = (...args) => {
    const child = spawn(cli, ['frames', '9', ...args], {
      cwd: root, windowsHide: true, timeout: 16000, stdio: ['ignore', 'pipe', 'pipe'],
      env: { ...process.env, VALKYRIE_FRAME_DIR: path.join(root, 'frames') },
    });
    const trace = [];
    let stderr = '';
    child.stderr.setEncoding('utf8');
    child.stderr.on('data', s => { stderr += s; });
    readline.createInterface({ input: child.stdout }).on('line', line => {
      const match = /^TRACE frame=\d+ online=false frame_hash=(\w+) scene_hash=(\w+) /.exec(line);
      if (match) trace.push({ pixels: match[1], scene: match[2] });
    });
    const exit = new Promise((resolve, reject) => {
      child.once('error', reject);
      child.once('close', resolve);
    });
    return { child, trace, stderr: () => stderr, exit };
  };
  return { personal, alternate, writeDraft, publishFixture, start };
}

async function findFrame(run, predicate) {
  const deadline = Date.now() + 4500;
  while (Date.now() < deadline && run.child.exitCode === null) {
    const found = run.trace.find(predicate);
    if (found) return found;
    await sleep(35);
  }
  assert.fail('Expected frame not seen: ' + run.stderr());
}

async function remains(run, start, expected, ms) {
  await sleep(ms);
  assert.equal(run.child.exitCode, null, 'stream must still be active');
  const frames = run.trace.slice(start);
  assert.ok(frames.length > 3, 'frames continued on the same renderer');
  assert.ok(frames.every(frame => frame.pixels === expected.pixels && frame.scene === expected.scene),
    'unexpected frame after saving a draft or receiving a rejected snapshot');
}

test('no snapshot: saving personal layout never replaces the bundled default; Apply does', {skip}, async t => {
  const app = workspace(t), run = app.start();
  try {
    const original = await findFrame(run, frame => frame.scene === 'none');
    const cursor = run.trace.length;
    app.writeDraft(app.personal, GREEN);
    await remains(run, cursor, original, 2850);
    await app.publishFixture(layout(GREEN));
    const applied = await findFrame(run, frame => frame.scene !== 'none');
    assert.notEqual(applied.pixels, original.pixels);
    assert.equal(await run.exit, 0);
  } finally {
    await run.exit;
  }
});

test('with applied A: draft A, draft B, and a rejected B do not switch output', {skip}, async t => {
  const app = workspace(t);
  const a = layout(GREEN);
  await app.publishFixture(a);
  // A pre-existing personal draft must not be picked up on startup either.
  app.writeDraft(app.personal, RED);
  const run = app.start();
  try {
    const original = await findFrame(run, frame => frame.scene !== 'none');
    const cursor = run.trace.length;
    app.writeDraft(app.personal, BLUE);
    app.writeDraft(app.alternate, BLUE);
    await remains(run, cursor, original, 2250);
    await app.publishFixture(JSON.stringify({ version: 1, nodes: [] }));
    await remains(run, run.trace.length, original, 1650);
    assert.match(run.stderr(), /WARN HUD applied scene/);
    await app.publishFixture(layout(BLUE));
    const applied = await findFrame(run, frame => frame.scene !== original.scene);
    assert.notEqual(applied.pixels, original.pixels);
    assert.equal(await run.exit, 0);
  } finally {
    await run.exit;
  }
});

test('explicit --config still hot reloads for CLI development', {skip}, async t => {
  const app = workspace(t);
  app.writeDraft(app.personal, RED);
  const run = app.start('--config', app.personal);
  try {
    const original = await findFrame(run, frame => frame.scene === 'none');
    app.writeDraft(app.personal, BLUE);
    const changed = await findFrame(run, frame => frame.pixels !== original.pixels);
    assert.equal(changed.scene, 'none');
    assert.equal(await run.exit, 0);
  } finally {
    await run.exit;
  }
});
