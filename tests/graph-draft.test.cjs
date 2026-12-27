// Run with: node --test tests/graph-draft.test.cjs
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const test = require('node:test');
const vm = require('node:vm');

const app = fs.readFileSync(path.join(__dirname, '../editor-ui/app.js'), 'utf8');
const layout = JSON.stringify({ version: 1, nodes: [
  { id: 'box', type: 'rect', x: 0, y: 0, width: 20, height: 20, color: '#FFFFFF' },
] });
const layoutPath = 'example.jsonc';
const flush = () => new Promise(setImmediate);

class Element {
  constructor() {
    this.listeners = new Map();
    this.children = [];
    this.dataset = {};
    this.style = {};
  }
  addEventListener(name, callback) {
    if (!this.listeners.has(name)) this.listeners.set(name, []);
    this.listeners.get(name).push(callback);
  }
  dispatch(name, args = {}) {
    return Promise.all((this.listeners.get(name) ?? []).map(callback => callback({
      preventDefault() {}, stopPropagation() {}, ...args,
    })));
  }
  click() {
    if (!this.disabled) return this.dispatch('click');
  }
  append(...children) { this.children.push(...children); }
  replaceChildren(...children) { this.children = children; }
  querySelector() { return null; } // These fixture nodes are rectangles without media controls.
  setAttribute() {}
  setSelectionRange() {}
  focus() {}
  close(result) { this.open = false; this.returnValue = result; return this.dispatch('close'); }
  showModal() { this.open = true; }
  getContext() { return new Proxy({}, { get: () => () => {} }); }
  getBoundingClientRect() { return { left: 0, top: 0, width: 480, height: 480 }; }
}

async function boot() {
  const elements = new Map();
  const element = id => {
    if (!elements.has(id)) elements.set(id, new Element());
    return elements.get(id);
  };
  const calls = [];
  const edits = [];
  const drags = [];
  const events = new Map();
  const window = new Element();
  window.__TAURI__ = {
    core: { async invoke(command, args) {
      calls.push({ command, args });
      switch (command) {
        case 'editor_restore_session':
          return { path: layoutPath, text: layout, saved: true };
        case 'editor_graph_model': {
          const [box] = JSON.parse(args.text).nodes;
          return { nodes: [
            { ...box, kind: 'rect', depth: 0, index: 0, siblings: 1, path: '$.nodes[0]', route: [],
              fields: box },
          ], diagnostics: [] };
        }
        case 'editor_graph_update':
          return new Promise((resolve, reject) => {
            edits.push({ args, accept() {
              const next = JSON.parse(args.text);
              next.nodes[0][args.key] = args.value;
              resolve(JSON.stringify(next));
            }, reject });
          });
        case 'editor_drag_begin':
          return new Promise(resolve => {
            drags.push({ args, accept: () => resolve({ movable: true, token: 1, nodePath: '$.nodes[0]' }) });
          });
        case 'editor_drag_commit': {
          const next = JSON.parse(drags[0].args.text);
          next.nodes[0].x += args.dx;
          next.nodes[0].y += args.dy;
          return JSON.stringify(next);
        }
        case 'editor_preview':
          return { diagnostics: [], pngBase64: 'mock' };
        case 'editor_save':
          return { path: args.path, text: args.text, saved: true };
        default:
          return null;
      }
    } },
    event: { async listen(name, callback) { events.set(name, callback); } },
  };
  const context = vm.createContext({
    window,
    document: {
      addEventListener() {},
      hasFocus: () => false,
      visibilityState: "hidden",
      getElementById: element,
      querySelectorAll: selector => selector === '#rate-picker button'
        ? [4,6,8].map(rate => element('rate-'+rate)) : [],
      querySelector: selector => element(selector.slice(1)),
      createElement: () => new Element(),
    },
    Image: class {
      naturalWidth = 480;
      naturalHeight = 480;
      async decode() {}
    },
    setTimeout,
    clearTimeout,
    setInterval: () => 0,
    clearInterval() {},
  });
  vm.runInContext(app, context, { filename: 'editor-ui/app.js' });
  await flush();
  await element('view-graph').click();
  await flush();
  const source = element('source');
  return {
    calls, edits, drags, events, element, source,
    value: () => JSON.parse(source.value).nodes[0],
    field(property, value) {
      const descendants = node => node.children.flatMap(child => [child, ...descendants(child)]);
      const numericFields = descendants(element('graph-properties')).filter(input => input.type === 'number');
      const index = ['x', 'y', 'width', 'height'].indexOf(property);
      assert.notEqual(index, -1);
      assert.ok(numericFields[index], 'expected rendered graph property input');
      numericFields[index].value = String(value);
      return numericFields[index].dispatch('change');
    },
    cancelField(property) {
      const descendants = node => node.children.flatMap(child => [child, ...descendants(child)]);
      return descendants(element('graph-properties')).find(input => input.dataset.graphKey === property).dispatch('keydown', { key:'Escape' });
    },
    key: key => window.dispatch('keydown', { key, ctrlKey: true }),
  };
}

test('a delayed graph reply cannot overwrite a JSONC edit', async () => {
  const ui = await boot();
  void ui.field('x', 1);
  await flush();
  assert.equal(ui.edits.length, 1);
  const jsonc = ui.element('view-jsonc');
  assert.equal(jsonc.disabled, true, 'the JSONC switch must wait for graph edits');
  await jsonc.click();
  assert.equal(ui.source.hidden, true);
  ui.edits[0].accept();
  await flush();
  assert.equal(jsonc.disabled, false);
  await jsonc.click();
  assert.equal(ui.source.hidden, false);
  const next = JSON.parse(ui.source.value);
  next.nodes[0].y = 2;
  ui.source.value = JSON.stringify(next);
  await ui.source.dispatch('input');
  assert.deepEqual([ui.value().x, ui.value().y], [1, 2]);
});


test('queued edits settle in order before a save can write a file', async () => {
  const ui = await boot();
  void ui.field('x', 3);
  void ui.field('y', 4);
  await flush();
  assert.equal(ui.edits.length, 1, 'second edit waits for the first reply');
  assert.equal(ui.element('apply-scene').disabled, true);
  assert.equal(ui.element('view-jsonc').disabled, true);
  await ui.key('s');
  await ui.key('o');
  await ui.element('preview').dispatch('pointerdown', {
    button: 0, pointerId: 1, clientX: 20, clientY: 20,
  });
  await ui.events.get('tray-quit-request')();
  const called = new Set(ui.calls.map(call => call.command));
  assert.equal(called.has('editor_ack_tray_quit'), true);
  for (const command of ['editor_open', 'editor_save', 'editor_drag_begin',
    'editor_apply_scene', 'editor_quit_after_confirmation']) {
    assert.equal(called.has(command), false, command);
  }
  ui.edits[0].accept();
  await flush();
  assert.equal(ui.element('view-jsonc').disabled, true);
  assert.equal(JSON.parse(ui.edits[1].args.text).nodes[0].x, 3);
  assert.equal(ui.calls.some(call => call.command === 'editor_save'), false);
  ui.edits[1].accept();
  await flush();
  assert.deepEqual([ui.value().x, ui.value().y], [3, 4]);
  assert.equal(ui.element('view-jsonc').disabled, false);
  assert.equal(ui.calls.findLast(call => call.command === 'editor_save').args.text, ui.source.value);
});

test('a rejected graph edit keeps the draft dirty until the input is corrected or withdrawn', async () => {
  const ui = await boot();
  void ui.field('x', 5);
  await flush();
  ui.edits[0].reject(new Error('mock rejection'));
  await flush();
  assert.equal(ui.source.value, layout);
  assert.match(ui.element('notice').textContent, /mock rejection/);
  assert.equal(ui.element('dirty').textContent, '未保存修改');
  assert.equal(ui.element('view-jsonc').disabled, true);
  await ui.cancelField('x');
  assert.equal(ui.element('view-jsonc').disabled, false);
  await ui.element('view-jsonc').click();
  assert.equal(ui.source.hidden, false);
});

test('a reply for a superseded draft is rejected rather than overwriting it', async () => {
  const ui = await boot();
  void ui.field('x', 1);
  await flush();
  // Simulate an unexpected writer that bypasses the disabled navigation.
  const edited = JSON.parse(ui.source.value);
  edited.nodes[0].y = 2;
  ui.source.value = JSON.stringify(edited);
  ui.edits[0].accept();
  await flush();
  assert.deepEqual([ui.value().x, ui.value().y], [0, 2]);
  assert.match(ui.element('notice').textContent, /草稿已变化/);
  await ui.cancelField('x');
  assert.equal(ui.element('view-jsonc').disabled, false);
});

test('a quick canvas release settles before another graph writer can start', async () => {
  const ui = await boot();
  const preview = ui.element('preview');
  const pointer = { pointerId: 1, button: 0, clientX: 10, clientY: 10 };
  await preview.dispatch('pointerdown', pointer);
  assert.equal(ui.drags.length, 1);
  await preview.dispatch('pointerup', { ...pointer, clientX: 20 });
  void ui.field('y', 9);
  await flush();
  assert.equal(ui.edits.length, 0, 'drag reply can still commit after pointerup');
  ui.drags[0].accept();
  await flush();
  assert.equal(ui.value().x, 10);
  void ui.field('y', 9);
  await flush();
  ui.edits[0].accept();
  await flush();
  assert.deepEqual([ui.value().x, ui.value().y], [10, 9]);
});
