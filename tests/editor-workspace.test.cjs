// Local, device-free browser test. Set VALKYRIE_TEST_BROWSER to Edge or Chrome.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const http = require('node:http');
const path = require('node:path');
const { once } = require('node:events');
const { spawn } = require('node:child_process');
const test = require('node:test');

const root = path.resolve(__dirname, '..');
const executable = process.env.VALKYRIE_TEST_BROWSER;
const screenshot = process.env.VALKYRIE_TEST_SCREENSHOT;
const read = relative => fs.readFileSync(path.join(root, relative), 'utf8');
const sleep = ms => new Promise(resolve => setTimeout(resolve, ms));

async function until(check, label) {
  for (let i = 0; i < 100; i++) {
    const value = await check();
    if (value) return value;
    await sleep(50);
  }
  assert.fail(label);
}

async function connect(url) {
  const ws = new WebSocket(url);
  await once(ws, 'open');
  let id = 0;
  const pending = new Map();
  ws.addEventListener('message', ({ data }) => {
    const reply = JSON.parse(data);
    const request = pending.get(reply.id);
    if (!request) return;
    pending.delete(reply.id);
    if (reply.error) request.reject(new Error(reply.error.message));
    else request.resolve(reply.result);
  });
  return {
    call(method, params = {}) {
      return new Promise((resolve, reject) => {
        id += 1;
        pending.set(id, { resolve, reject });
        ws.send(JSON.stringify({ id, method, params }));
      });
    },
    close: () => ws.close(),
  };
}

test('workspace layout and workflow in a real Chromium page with simulated Tauri', {
  skip: !executable && 'set VALKYRIE_TEST_BROWSER to a local Chromium executable',
  timeout: 45_000,
}, async () => {
  const html = read('editor-ui/index.html').replace('<script src="app.js" defer>', '<script src="fixture.js" defer></script><script src="app.js" defer>');
  const files = new Map([
    ['/', [html, 'text/html']],
    ['/studio.js', [read('editor-ui/studio.js'), 'text/javascript']],
    ['/app.js', [read('editor-ui/app.js'), 'text/javascript']],
    ['/app.css', [read('editor-ui/app.css'), 'text/css']],
    ['/fixture.js', [read('tests/fixtures/editor-workspace.mock.js'), 'text/javascript']],
  ]);
  const server = http.createServer((request, response) => {
    const entry = files.get(request.url);
    if (!entry) return response.writeHead(404).end();
    response.writeHead(200, { 'Content-Type': entry[1] + '; charset=utf-8' }).end(entry[0]);
  });
  fs.mkdirSync(path.join(root, 'target'), { recursive:true });
  const profile = fs.mkdtempSync(path.join(root, 'target', 'editor-browser-'));
  let browser, ipc;
  try {
    await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
    browser = spawn(executable, [
      '--headless=new', '--disable-background-networking', '--disable-extensions', '--no-first-run',
      '--no-default-browser-check', '--remote-debugging-port=0', '--user-data-dir=' + profile, 'about:blank',
    ], { windowsHide:true, stdio:'ignore' });
    const failure = once(browser, 'error').then(([error]) => { throw error; });
    const portFile = path.join(profile, 'DevToolsActivePort');
    const port = await Promise.race([until(() => {
      if (!fs.existsSync(portFile)) return null;
      return Number(fs.readFileSync(portFile, 'utf8').split('\n')[0]);
    }, 'browser isolated debugging endpoint'), failure]);
    const tabs = await (await fetch('http://127.0.0.1:' + port + '/json/list')).json();
    ipc = await connect(tabs.find(tab => tab.type === 'page').webSocketDebuggerUrl);
    const evaluate = async expression => {
      const reply = await ipc.call('Runtime.evaluate', { expression, awaitPromise:true, returnByValue:true });
      assert.equal(reply.exceptionDetails, undefined, JSON.stringify(reply.exceptionDetails));
      return reply.result.value;
    };
    const viewport = (width,height) => ipc.call('Emulation.setDeviceMetricsOverride', { width,height,deviceScaleFactor:1,mobile:false });
    const press = async (key, code, windowsVirtualKeyCode, modifiers = 0) => {
      const args = { key, code, windowsVirtualKeyCode, modifiers };
      await ipc.call('Input.dispatchKeyEvent', { ...args, type:'keyDown' });
      await ipc.call('Input.dispatchKeyEvent', { ...args, type:'keyUp' });
    };
    const ctrl = key => press(key, 'Key'+key.toUpperCase(), key.toUpperCase().charCodeAt(0), 2);
    const typeText = async (key, text) => {
      await evaluate('(() => {const field = document.querySelector('+JSON.stringify('[data-graph-key='+key+']')+'); field.focus();})()');
      await ctrl('a');
      if (text === '') await press('Backspace', 'Backspace', 8);
      else await ipc.call('Input.insertText', { text });
    };
    await viewport(1600, 930);
    await ipc.call('Emulation.setFocusEmulationEnabled', { enabled:true });
    await ipc.call('Page.navigate', { url:'http://127.0.0.1:' + server.address().port + '/' });
    await until(() => evaluate('document.querySelectorAll("#graph-nodes button[data-node-path]").length === 7 && document.getElementById("diagnostics-summary").textContent === "未发现问题"'), 'restored layout and preview');
    assert.equal(await evaluate('document.title'), 'V360 HUD', 'short window title');
    assert.equal(await evaluate('document.querySelector(".brand h1").textContent'), 'V360 HUD Studio');
    assert.equal(await evaluate('document.querySelector(".brand-caption").textContent'), '适配已验证的瓦尔基里 V360 水冷屏 · 非官方工具');
    assert.ok((await evaluate('document.querySelector(".brand-about").textContent')).includes('同芯片的其他屏幕未实测'));
    assert.ok(await evaluate('document.querySelector(".brand-mark").getAttribute("src").startsWith("data:image/png;base64,")'));
    await until(() => evaluate('document.querySelector(".brand-mark").naturalWidth === 64'), 'local studio mark decodes with the existing CSP');
    for (const width of [432, 800]) {
      await viewport(width, 700);
      assert.ok(await evaluate('document.documentElement.scrollWidth <= window.innerWidth && document.querySelector(".brand-bar").scrollWidth <= document.querySelector(".brand-bar").clientWidth'), 'brand header does not create horizontal overflow');
      assert.equal(await evaluate('getComputedStyle(document.querySelector(".brand-caption")).display === "none"'), width < 780);
      assert.ok(await evaluate('document.querySelector(".brand h1").getBoundingClientRect().right < document.querySelector(".device-caption").getBoundingClientRect().left'), 'product name stays clear of the device badge');
    }
    await viewport(1600, 930);
    assert.equal(await evaluate('workspace.dataset.dock'),'bottom');
    await evaluate('document.getElementById("dock-position").click()');
    const sizes = await evaluate('(() => { const box = s => document.querySelector(s).getBoundingClientRect().toJSON(); return [box(".layer-pane"),box(".preview-pane"),box(".inspector-pane"),box("#preview"),document.documentElement.scrollWidth]; })()');
    assert.ok(sizes[0].right <= sizes[1].left && sizes[1].right <= sizes[2].left, 'left rail, center canvas, inspector');
    assert.ok(sizes[3].width >= 450 && sizes[3].width <= 480, 'round preview keeps 480px max');
    assert.equal(sizes[4], 1600, 'no horizontal overflow');
    assert.equal(await evaluate('document.querySelector("#graph-nodes button[data-node-path]").getAttribute("aria-pressed")'), 'true', 'initial layer is selected visually and semantically');
    assert.equal(await evaluate('document.getElementById("diagnostics-dock").open'), false);
    assert.equal(await evaluate('window.hudFixture.calls.some(r => r.command === "editor_stream_start" || r.command === "editor_start_if_enabled")'), false);



    // 0.5 controls must never implicitly save, apply or start the device.
    const baseline = await evaluate('source.value');

    await evaluate('document.querySelector("#insert-rail button").click()');
    assert.equal(await evaluate('document.querySelectorAll("#gauge-cards button").length'),6);
    await evaluate('document.querySelectorAll("#gauge-cards button")[2].click();document.getElementById("add-gauge").click()');
    await until(()=>evaluate('!graphPending && document.querySelector("[data-graph-key=gauge]")?.value==="double"'),'gauge gallery inserts selected style');
    await evaluate('document.getElementById("undo-edit").click()');
    await until(()=>evaluate('frame?.revision===revision && document.querySelectorAll("#graph-nodes [data-node-path]").length===7'),'gauge insert undo');
    assert.equal(await evaluate('source.value'),baseline);
    assert.equal(await evaluate('studio.snapPoint({mode:"move",from:{x:0,y:0},startBounds:{x:10,y:5,width:20,height:11},nodePath:"$.nodes[3]"},{x:38,y:12}).x'),40,'neighbor edge snap');
    assert.equal(await evaluate('studio.snapPoint({mode:"move",from:{x:0,y:0},startBounds:{x:10,y:5,width:20,height:11},nodePath:"$.nodes[3]",noSnap:true},{x:38,y:12}).x'),38,'Alt bypass');
    await evaluate('document.getElementById("theme").click(); document.getElementById("dock-position").click()');
    assert.equal(await evaluate('document.documentElement.dataset.theme'), 'light');
    assert.ok(await evaluate('document.querySelector(".layer-pane").getBoundingClientRect().top >= document.querySelector(".preview-pane").getBoundingClientRect().bottom'));
    await evaluate('document.getElementById("layer-query").value="GPU";document.getElementById("layer-query").dispatchEvent(new Event("input"))');
    assert.equal(await evaluate('document.querySelectorAll("#graph-nodes li:not([hidden])").length'),2);
    await evaluate('document.getElementById("locate-layer").click();document.getElementById("theme").click();document.getElementById("dock-position").click()');
    await evaluate('document.querySelectorAll("#graph-nodes button[data-node-path]")[1].dispatchEvent(new MouseEvent("click",{ctrlKey:true}))');
    await until(()=>evaluate('!document.getElementById("selection-tools").hidden'), 'multi-selection available');
    assert.equal(await evaluate('document.querySelectorAll("#graph-nodes [data-node-path][aria-pressed=true]").length'),2);

    await evaluate('document.querySelector("[data-bulk=lock]").click()');
    await until(()=>evaluate('!graphPending && JSON.parse(source.value).nodes.slice(0,2).every(n=>n.locked)'),'batch lock');
    await evaluate('document.getElementById("undo-edit").click()');
    await until(()=>evaluate('frame?.revision===revision && !document.querySelector("#graph-nodes [title^=解锁]")'),'undo batch lock');
    await evaluate('document.querySelectorAll("#graph-nodes button[data-node-path]")[1].dispatchEvent(new MouseEvent("click",{ctrlKey:true}))');
    await evaluate('document.getElementById("make-group").click()');
    await until(()=>evaluate('JSON.parse(source.value).nodes[0].type==="group" && !graphPending'), 'group committed to draft');
    await evaluate('document.getElementById("undo-edit").click()');
    assert.equal(await evaluate('source.value'),baseline);
    await evaluate('document.getElementById("redo-edit").click()');
    assert.equal(await evaluate('JSON.parse(source.value).nodes[0].children.length'),2);
    await evaluate('document.getElementById("undo-edit").click()');
    await until(()=>evaluate('frame?.revision===revision && document.querySelectorAll("#graph-nodes button[data-node-path]").length===7'), 'restore preview');
    assert.equal(await evaluate('hudFixture.calls.some(r=>["editor_save","editor_apply_scene","editor_stream_start"].includes(r.command))'),false);

    assert.equal(await evaluate('document.getElementById("sensor-controls").hidden'), true, 'Core-style response hides sensor controls');
    assert.equal(await evaluate('hudFixture.calls.some(r => r.command.startsWith("editor_sensor_") || r.command.includes("pawnio") || r.command==="editor_sampling_privilege")'), false);
    await evaluate('hudFixture.sensor(true)');
    await until(() => evaluate('!document.getElementById("sensor-controls").hidden && !document.getElementById("sensor-start").disabled'), 'local sensor profile offers explicit Start');
    await evaluate('document.getElementById("sensor-start").click()');
    await until(() => evaluate('!document.getElementById("sensor-stop").disabled && document.getElementById("sensor-status").textContent.includes("模拟采样正常")'), 'local capture is active only after click');

    // At this height the canvas is constrained by the footer, so changing
    // the footer's intrinsic height used to repeatedly shrink/grow it.
    await viewport(1120, 700);
    const previewBox = () => evaluate('(() => {const r=document.getElementById("preview").getBoundingClientRect();return [r.x,r.y,r.width,r.height];})()');
    const selected = i => evaluate('document.querySelectorAll("#graph-nodes button[data-node-path]")['+i+'].getAttribute("aria-pressed")');
    const fullCount = () => evaluate('hudFixture.calls.filter(r=>r.command==="editor_preview").length');
    const liveCount = () => evaluate('hudFixture.calls.filter(r=>r.command==="editor_preview_live").length');
    const footer = () => evaluate('document.getElementById("preview-status").textContent');
    const baseBox = await previewBox();
    const beforeLive = await liveCount();
    const beforeFull = await fullCount();
    await evaluate('(() => {window.previewPaints=[];window.previewShifts=[];new MutationObserver(()=>previewPaints.push(document.getElementById("preview-status").textContent)).observe(document.getElementById("preview-status"),{childList:true});const preview=document.getElementById("preview");new ResizeObserver(()=>{const r=preview.getBoundingClientRect();previewShifts.push([r.width,r.height])}).observe(preview);})()');
    for (const index of [1, 3, 2]) {
      await evaluate('document.querySelectorAll("#graph-nodes button[data-node-path]")['+index+'].click()');
      await until(async () => (await selected(index)) === 'true', 'changed the selected layer to '+index);
      assert.deepEqual(await previewBox(), baseBox);
    }
    await until(async () => (await liveCount()) >= beforeLive+2, 'two real background telemetry refreshes');
    assert.equal(await fullCount(), beforeFull, 'live readings never recompile the draft');
    assert.equal(await selected(2), 'true', 'active layer survives changing readouts');
    assert.deepEqual(await previewBox(), baseBox, 'height-constrained canvas remains in the same place and size');
    assert.ok((await evaluate('previewShifts')).every(s => Math.abs(s[0]-baseBox[2])<.1 && Math.abs(s[1]-baseBox[3])<.1));
    assert.ok(!(await evaluate('previewPaints')).some(s => s.includes('正在渲染') || s.includes('等待刷新')), 'background updates never flash foreground wait status');
    await evaluate('hudFixture.setLiveFailure(true)');
    await until(async () => (await footer()).includes('实时读数更新失败'), 'genuine live failures still surface');
    assert.deepEqual(await previewBox(), baseBox, 'long failure messages do not resize the canvas');
    await evaluate('hudFixture.setLiveFailure(false)');
    await until(async () => (await footer()).includes('预览已更新'), 'a successful live refresh clears its own stale error');

    const draft = await evaluate('document.getElementById("source").value');
    const setDraft = text => evaluate('(() => {const s=document.getElementById("source"); s.value='+JSON.stringify(text)+';s.dispatchEvent(new Event("input"));})()');
    await evaluate('hudFixture.holdPreview()');
    await setDraft(draft+'\n ');
    await until(() => evaluate('hudFixture.previewWaiting()'), 'full preview began for the changed draft');
    await until(async () => (await footer())==='正在渲染…', 'a genuinely slow full render shows its progress');
    assert.deepEqual(await previewBox(), baseBox);
    await setDraft(draft);
    await evaluate('hudFixture.releasePreview("晚到的上一份草稿异常")');
    await until(async () => (await footer()).includes('预览已更新'), 'the latest draft renders after the earlier response');
    assert.ok(!(await evaluate('previewPaints')).some(s => s.includes('预览失败')), 'obsolete full responses never update the visible status');
    await evaluate('hudFixture.holdPreview()');
    await setDraft(draft+'\n  ');
    await until(() => evaluate('hudFixture.previewWaiting()'), 'render request to fail without being obsolete');
    await evaluate('hudFixture.releasePreview("当前配置测试错误")');
    await until(async () => (await footer()).includes('预览失败'), 'current render error is visible');
    assert.ok((await evaluate('document.getElementById("diagnostics-list").textContent')).includes('当前配置测试错误'));
    assert.deepEqual(await previewBox(), baseBox);
    await setDraft(draft);
    await until(async () => (await footer()).includes('预览已更新'), 'valid draft restores normal status');
    await viewport(1600, 930);
    await evaluate('document.getElementById("stream-settings").open=true');
    await until(() => evaluate('document.getElementById("sampling-privilege-message").textContent.includes("普通权限")'), 'editor stays standard');
    const states = await evaluate(`(() => {
      const snapshot = (running, elevated) => {
        renderSamplingPrivilege({available:true,running,bridge_elevated:elevated,message:'读数正常'});
        return [byId('sampling-privilege').textContent,byId('elevate-bridge').hidden,byId('bridge-result').textContent];
      };
      const result = [snapshot(true,false), snapshot(true,true), snapshot(false,false)];
      renderSamplingPrivilege(sensorLastReport);
      return result;
    })()`);
    assert.deepEqual(states, [['（采样桥 · 普通权限）',false,''],['（采样桥 · 管理员权限）',true,'读数正常'],['（采样桥 · 未运行）',false,'']]);
    assert.ok((await evaluate('document.getElementById("sampling-privilege-message").textContent')).includes('部分'));
    assert.equal(await evaluate('hudFixture.calls.some(r=>r.command.includes("elevate") || r.command.includes("run_as"))'), false);
    const driver = () => evaluate('document.getElementById("pawnio-status").textContent');
    await until(async () => (await driver()).includes('未检测到安装'), 'only an absent service shows install guidance');
    assert.ok((await evaluate('document.getElementById("pawnio-hint").textContent')).includes('Official edition'));
    for (const [state,label] of [['not_running','已安装 · 未运行'],['unknown','无法确认'],['running','已安装 · 正在运行']]) {
      await evaluate('hudFixture.pawnio('+JSON.stringify(state)+'); document.getElementById("pawnio-refresh").click()');
      await until(async () => (await driver()).includes(label), 'PawnIO correctly renders '+state);
    }
    await evaluate('document.getElementById("pawnio-site").click(); document.getElementById("sensor-catalog").open=true');
    await evaluate('window.testDiagnosticFocus=true; Object.defineProperty(document,"hasFocus",{configurable:true,value:()=>window.testDiagnosticFocus}); syncDiagnostic();');
    const diagnosticOpen = () => evaluate('hudFixture.calls.findLast(r=>r.command==="editor_sensor_diagnostic")?.args.open');
    await until(async () => (await diagnosticOpen()) === true, 'foreground opened catalog requests LHM diagnostic demand');
    await evaluate('testDiagnosticFocus=false; syncDiagnostic();');
    await until(async () => (await diagnosticOpen()) === false, 'background diagnostic demand expires on blur');
    await evaluate('delete document.hasFocus; syncDiagnostic();');
    await until(() => evaluate('Array.from(document.querySelectorAll("#sensor-catalog-rows tr")).length===3'), 'expanded sensor list shows enumerated values only');
    assert.equal(await evaluate('document.querySelector("#sensor-catalog-rows span")'), null, 'hardware names render as plain text');
    assert.ok((await evaluate('document.getElementById("sensor-catalog-rows").textContent')).includes('1.125 V'));
    assert.ok((await evaluate('document.getElementById("sensor-catalog-rows").textContent')).includes('0 RPM'));
    assert.ok((await evaluate('document.getElementById("sensor-catalog-rows").textContent')).includes('N/A仅查看'));
    assert.equal(await evaluate('hudFixture.calls.filter(r=>r.command==="editor_open_pawnio_site").length'), 1);
    await evaluate('(() => {const s=document.getElementById("sensor-catalog-search");s.value="vcore";s.dispatchEvent(new Event("input"));})()');
    assert.equal(await evaluate('document.querySelectorAll("#sensor-catalog-rows tr").length'), 1);
    const beforeSensorEdit = await evaluate('document.getElementById("source").value');
    const priorWrites = await evaluate('hudFixture.calls.filter(r=>r.command==="editor_save"||r.command==="editor_apply_scene"||r.command==="editor_stream_start").length');
    await evaluate('document.querySelector("#sensor-catalog-rows button").click()');
    await until(() => evaluate('document.getElementById("notice").textContent.includes("未保存、未应用")'), 'sensor add edits current unsaved draft');
    assert.ok((await evaluate('document.getElementById("source").value')).includes('lhm.'+'a'.repeat(64)));
    assert.equal(await evaluate('hudFixture.calls.filter(r=>r.command==="editor_save"||r.command==="editor_apply_scene"||r.command==="editor_stream_start").length'), priorWrites);
    await evaluate('(() => { const s=document.getElementById("source");s.value='+JSON.stringify(beforeSensorEdit)+';s.dispatchEvent(new Event("input"));})()');
    await evaluate('document.getElementById("sensor-coverage").open=true');
    const sensorRow = (key) => evaluate('Array.from(document.querySelector(' + JSON.stringify('[data-sensor-key="' + key + '"]') + ')?.cells ?? [], c => c.textContent).slice(1)');
    await until(async () => (await sensorRow('cpu_temp'))[1] === '已绑定', 'layout report matches current editor draft');
    assert.deepEqual(await sensorRow('cpu_temp'), ['未采到','已绑定','无快照']);
    assert.deepEqual(await sensorRow('gpu_power'), ['已采到','未绑定','无快照']);
    await evaluate('hudFixture.sensorPhase("stale")');
    await until(async () => (await sensorRow('gpu_power'))[0] === '过期/无新数据', 'stale sample cannot be presented as captured');
    assert.deepEqual(await sensorRow('gpu_power'), ['过期/无新数据','未绑定','无快照']);
    assert.equal(await evaluate('document.querySelectorAll("#sensor-catalog-rows tr").length'), 0, 'stale clears dynamic readings and binding actions');
    await evaluate('document.getElementById("sensor-catalog").open=false');
    await evaluate('document.getElementById("sensor-coverage").open=false');

    await evaluate('document.getElementById("sensor-stop").click()');
    await until(() => evaluate('document.getElementById("sensor-stop").disabled && !document.getElementById("sensor-start").disabled'), 'stop acts on sensor controls only');
    assert.equal(await evaluate('hudFixture.calls.filter(r => r.command === "editor_sensor_start").length'), 1);
    assert.equal(await evaluate('hudFixture.calls.filter(r => r.command === "editor_sensor_stop").length'), 1);
    assert.equal(await evaluate('hudFixture.calls.some(r => ["editor_stream_start","editor_stream_stop"].includes(r.command))'), false);
    await evaluate('document.getElementById("sensor-automatic").click();');
    await until(() => evaluate('hudFixture.calls.some(r=>r.command==="editor_sensor_automatic") && document.querySelector("#sensor-automatic").disabled'), 'resume-auto does not invoke manual start');
    assert.equal(await evaluate('hudFixture.calls.filter(r => r.command === "editor_sensor_start").length'), 1);
    await evaluate('hudFixture.sensor(false)');
    await until(() => evaluate('document.getElementById("sensor-controls").hidden'), 'Core has no usable sensor entry');
    await evaluate('document.getElementById("stream-settings").open=false');

    const probeCount = () => evaluate('hudFixture.calls.filter(r => r.command === "editor_device_preflight").length');
    const signalCount = () => evaluate('hudFixture.calls.filter(r => r.command === "editor_device_watch_state").length');
    const deviceText = () => evaluate('document.getElementById("device-check-result").textContent');
    await until(async () => (await deviceText()).includes('未识别到 V360'), 'foreground open triggers one automatic read-only probe');
    assert.equal(await probeCount(), 1);
    assert.ok(await evaluate('document.querySelector("#ffmpeg-status").textContent.includes("Windows 解码优先") && document.getElementById("ffmpeg-test").disabled'));
    assert.equal(await evaluate('hudFixture.calls.some(r=>r.command==="editor_open_ffmpeg_site")'), false);
    await evaluate('document.getElementById("ffmpeg-help").click()');
    await until(() => evaluate('hudFixture.calls.some(r=>r.command==="editor_open_ffmpeg_site")'), 'guide opens only on explicit click');
    await evaluate('document.getElementById("ffmpeg-pick").click()');
    await until(() => evaluate('!document.getElementById("ffmpeg-test").disabled'), 'manually configured fallback enables test');
    await evaluate('document.getElementById("ffmpeg-test").click()');
    await until(() => evaluate('hudFixture.calls.some(r=>r.command==="editor_test_ffmpeg")'), 'external executable test requires deliberate click');
    assert.equal(await evaluate('hudFixture.calls.some(r=>r.command==="editor_open_libusb_site")'), false);
    await evaluate('document.querySelector("#device-driver-site").click()');
    await until(() => evaluate('hudFixture.calls.some(r=>r.command==="editor_open_libusb_site")'), 'official V360 runtime help only after explicit click');
    await evaluate('hudFixture.device("present","模拟设备正在启动"); hudFixture.device("present","模拟 V360 已连接")');
    await until(async () => (await deviceText()).includes('模拟 V360 已连接'), 'native generation burst schedules one fresh probe');
    const afterAttach = await probeCount();
    assert.equal(afterAttach, 2);
    await sleep(1650);
    assert.equal(await probeCount(), afterAttach, 'no repeated enumeration while native generation is unchanged');

    await evaluate('window.probePaints=[]; const label=document.getElementById("device-check-result"); new MutationObserver(() => probePaints.push(label.textContent)).observe(label,{childList:true}); hudFixture.device("present","模拟迟到旧结果"); hudFixture.holdDeviceProbe(); document.getElementById("device-check").click()');
    await until(() => evaluate('hudFixture.deviceProbeWaiting()'), 'manual button remains functional and starts one probe');
    await evaluate('window.dispatchEvent(new Event("blur")); hudFixture.device("absent","Windows 未识别到 V360（模拟拔出）")');
    const backgroundSignals = await signalCount();
    await sleep(1650);
    assert.equal(await signalCount(), backgroundSignals, 'background does not poll for notification generations');
    assert.equal(await probeCount(), afterAttach + 1, 'background does not start a probe');
    await evaluate('window.dispatchEvent(new Event("focus"))');
    await until(async () => (await signalCount()) > backgroundSignals, 'focus resumes the automatic watcher');
    assert.equal(await probeCount(), afterAttach + 1, 'focus does not start a second probe while the previous one is in flight');
    await evaluate('hudFixture.releaseDeviceProbe()');
    await until(async () => (await deviceText()).includes('模拟拔出'), 'return to foreground checks the new device state');
    assert.equal(await probeCount(), afterAttach + 2);
    assert.equal(await evaluate('probePaints.includes("模拟迟到旧结果")'), false, 'discard a delayed old status instead of repainting it');
    assert.equal(await evaluate('hudFixture.calls.some(r => ["editor_stream_start","editor_stream_stop","editor_start_if_enabled","editor_apply_scene"].includes(r.command))'), false, 'no automatic stream or Apply calls');

    await evaluate('document.querySelectorAll("#graph-nodes button[data-node-path]")[1].focus(); document.querySelectorAll("#graph-nodes button[data-node-path]")[1].click();');
    await until(() => evaluate('document.querySelector(".graph-property-name")?.textContent === "CPU 温度" && document.getElementById("hit-status").textContent.includes("CPU 温度")'), 'layer selects the inspector and canvas');
    assert.equal(await evaluate('document.activeElement.dataset.nodePath'), '$.nodes[1]', 'layer retains keyboard focus when rebuilt');
    if (screenshot) {
      const png = await ipc.call('Page.captureScreenshot', { format:'png', captureBeyondViewport:false });
      fs.writeFileSync(screenshot, Buffer.from(png.data, 'base64'));
    }

    await evaluate('(() => { hudFixture.hold(); const input = document.querySelector("[data-graph-key=x]"); input.value = 120; input.dispatchEvent(new Event("change", {bubbles:true})); })()');
    await until(() => evaluate('hudFixture.calls.some(r => r.command === "editor_graph_update")'), 'graph write waiting for fixture');
    assert.equal(await evaluate('document.getElementById("view-jsonc").disabled'), true, 'JSONC cannot race pending graph change');
    await evaluate('hudFixture.release()');
    await until(() => evaluate('!document.getElementById("view-jsonc").disabled'), 'JSONC unlocks');
    await evaluate('document.getElementById("view-jsonc").click()');
    assert.equal(await evaluate('document.activeElement.id'), 'source', 'editor takes focus');
    assert.ok(await evaluate('!document.getElementById("scene-list").disabled && !document.getElementById("scene-list").closest("[hidden]")'), 'scene switching stays available in JSONC');
    assert.equal(await evaluate('JSON.parse(document.getElementById("source").value).nodes[1].x'), 120, 'same draft after view switch');
    await evaluate('(() => { const editor = document.getElementById("source"); const data = JSON.parse(editor.value); data.nodes[1].y = 224; editor.value = JSON.stringify(data); editor.dispatchEvent(new Event("input", {bubbles:true})); })()');
    assert.equal(await evaluate('document.getElementById("apply-scene").disabled'), true);
    await evaluate('window.dispatchEvent(new KeyboardEvent("keydown", { key:"s",ctrlKey:true }))');
    await until(() => evaluate('!document.getElementById("apply-scene").disabled'), 'Ctrl+S saves before Apply');
    assert.deepEqual(await evaluate('(() => {const n = JSON.parse(hudFixture.calls.find(r=>r.command==="editor_save").args.text).nodes[1]; return [n.x,n.y];})()'), [120,224]);
    assert.equal(await evaluate('hudFixture.calls.some(r=>r.command==="editor_apply_scene")'), false, 'Save never calls Apply');
    assert.match(await evaluate('document.getElementById("scene-receipt").textContent'), /手动推屏只显示内置默认。保存布局不会改变屏幕/);
    await evaluate('document.getElementById("apply-scene").click()');
    await until(() => evaluate('document.getElementById("applied-scene").textContent.includes("待写入 日常监控.jsonc")'), 'applied status distinct from saved draft');
    assert.equal(await evaluate('document.getElementById("stream-badge").textContent'), '推屏未启动', 'applying does not start the device');


    await evaluate('hudFixture.sensor(true)');
    await until(() => evaluate('!document.getElementById("sensor-controls").hidden'), 'private profile can compare applied bindings');
    await evaluate('document.getElementById("sensor-coverage").open=true');
    await until(async () => (await sensorRow('gpu_temp'))[2] === '已绑定', 'applied column uses that revision separately');
    assert.deepEqual(await sensorRow('cpu_temp'), ['未启动','已绑定','未绑定']);
    assert.deepEqual(await sensorRow('gpu_temp'), ['未启动','已绑定','已绑定']);
    await evaluate('document.getElementById("sensor-coverage").open=false; hudFixture.sensor(false)');
    await evaluate('document.querySelectorAll("#rate-picker button")[1].click()');

    await evaluate('document.getElementById("stream-start").click()');
    await until(() => evaluate('document.getElementById("notice").textContent.includes("结果见推屏状态与日志")'), 'launch acknowledgement does not promise that it is still waiting');
    await until(()=>evaluate('document.getElementById("rate-stats").textContent.includes("目标 6 fps")'), 'selected rate reaches the managed stream');
    assert.equal(await evaluate('document.getElementById("live-rate").textContent'),'5.99 fps');
    assert.equal(await evaluate('document.querySelectorAll("#rate-picker button")[2].disabled'),true);
    await evaluate('hudFixture.streamFailed()');
    await until(() => evaluate('document.getElementById("stream-badge").textContent === "推屏失败"'), 'poll renders a failed background launch instead of remaining pending');
    assert.match(await evaluate('document.getElementById("stream-log").textContent'), /usb_find_devices returned -2/);
    assert.doesNotMatch(await evaluate('document.getElementById("notice").textContent'), /等待首帧/);
    await evaluate('document.getElementById("stream-start").click()');
    await until(() => evaluate('document.getElementById("stream-badge").dataset.kind === "ok"'), 'simulated start confirms a frame');
    await evaluate('hudFixture.receipt("default","abcdef0123456789")');
    await until(() => evaluate('document.getElementById("applied-scene").textContent.includes("快照加载失败 · 最后已写 默认布局")'), 'a rejected switch retains the prior receipt');
    await evaluate('hudFixture.receipt("abcdef0123456789")');
    await until(() => evaluate('document.getElementById("applied-scene").textContent.startsWith("已写入 日常监控")'), 'only the matching written receipt confirms the target');
    await evaluate('document.getElementById("device-check").click()');
    await until(() => evaluate('document.getElementById("device-check-result").textContent.includes("未识别到 V360")'), 'mocked read-only inventory check');
    await evaluate('document.getElementById("stream-stop").click()');
    await until(() => evaluate('document.getElementById("stream-badge").textContent === "停止超时"'), 'simulated stop timeout remains visible');
    assert.equal(await evaluate('document.getElementById("stream-stop").disabled'), false, 'stop remains available when timeout still has a PID');
    await evaluate('document.querySelector("#diagnostics-dock > summary").click()');
    assert.match(await evaluate('document.getElementById("stream-log").textContent'), /模拟停止超时/);
    await evaluate('document.getElementById("stream-settings-toggle").click(); window.dispatchEvent(new KeyboardEvent("keydown", { key:"Escape" }));');
    assert.equal(await evaluate('document.activeElement.id'), 'stream-settings-toggle', 'Escape closes settings and restores keyboard focus');
    assert.equal(await evaluate('document.getElementById("stream-settings").open'), false);

    await evaluate('window.dispatchEvent(new KeyboardEvent("keydown", { key:"o",ctrlKey:true }))');
    await until(() => evaluate('document.getElementById("path").textContent === "备选布局.jsonc"'), 'Ctrl+O still opens a layout');
    await viewport(800, 600);
    assert.ok(await evaluate('document.documentElement.scrollWidth === document.documentElement.clientWidth'), 'no horizontal overflow at minimum Tauri width');
    await evaluate('document.getElementById("view-graph").click()');
    await until(() => evaluate('document.querySelectorAll("#graph-nodes button[data-node-path]").length === 7'), 'graph editor works at reduced width');
    assert.ok(await evaluate('document.querySelector(".inspector-pane").getBoundingClientRect().top >= document.querySelector(".preview-pane").getBoundingClientRect().bottom'), 'inspector reflows below the preview and remains accessible');
    await viewport(420, 765);
    assert.ok(await evaluate('document.documentElement.scrollWidth === document.documentElement.clientWidth'), 'no horizontal overflow with narrow viewport');

    await viewport(1600, 930);


    await evaluate('hudFixture.bridge("not-bundled")');
    await until(() => evaluate('!document.getElementById("sensor-profile").hidden'), 'Core missing-bridge label is visible');
    assert.equal(await evaluate('document.getElementById("sensor-profile").textContent'), '未随包提供传感器桥');
    assert.notEqual(await evaluate('document.getElementById("stream-badge").dataset.kind'), 'error', 'Core missing-bridge state is not a stream failure');
    // Save the field that still has focus; the Apply button must remain locked.
    await typeText('text', '属性框中直接保存');
    await until(() => evaluate('hudFixture.calls.some(r=>r.command==="editor_preview" && r.args.text.includes("属性框中直接保存"))'), 'focused text is rendered by the native preview command');
    assert.equal(await evaluate('document.getElementById("source").value.includes("属性框中直接保存")'), false, 'transient preview does not commit the text buffer or apply it');

    assert.equal(await evaluate('document.getElementById("dirty").textContent'), '未保存修改');
    assert.equal(await evaluate('document.getElementById("apply-scene").disabled'), true);
    await ctrl('s');
    await until(() => evaluate('hudFixture.calls.filter(r=>r.command==="editor_save").length === 2 && document.getElementById("dirty").textContent === "已保存"'), 'Ctrl+S waits for the active property and saves it');
    assert.equal(await evaluate('JSON.parse(hudFixture.calls.findLast(r=>r.command==="editor_save").args.text).nodes[0].text'), '属性框中直接保存');

    await typeText('text', '这一项写入会失败');
    await evaluate('hudFixture.failNextGraphUpdate()');
    await ctrl('s');
    await until(() => evaluate('document.getElementById("notice").textContent.includes("模拟属性写入失败") && !document.getElementById("graph-properties").inert'), 'backend rejection is shown');
    assert.equal(await evaluate('hudFixture.calls.filter(r=>r.command==="editor_save").length'), 2, 'failed graph update did not write the file');
    assert.equal(await evaluate('document.getElementById("dirty").textContent'), '未保存修改');
    await evaluate('document.querySelector("[data-graph-key=text]").focus()');
    await press('Escape','Escape',27);
    await until(() => evaluate('document.querySelector("[data-graph-key=text]").value === "属性框中直接保存"'), 'Esc can withdraw a rejected input');

    // A path can be reused by a different node after changing documents.
    await evaluate('window.auditOldField = document.querySelector("[data-graph-key=text]"); hudFixture.holdModel("标题")');
    await evaluate('(() => {const s=document.getElementById("scene-list");s.value="日常监控.jsonc";s.dispatchEvent(new Event("change"));})()');
    await until(() => evaluate('hudFixture.modelWaiting() && document.getElementById("path").textContent === "日常监控.jsonc"'), 'new layout visible with graph model still delayed');
    assert.equal(await evaluate('document.querySelector("[data-graph-key=text]")'), null, 'old inspector is removed immediately');
    const edits = await evaluate('hudFixture.calls.filter(r=>r.command==="editor_graph_update").length');
    await evaluate('auditOldField.value="旧控件延迟事件";auditOldField.dispatchEvent(new Event("change"));hudFixture.releaseModel()');
    await until(() => evaluate('document.querySelector(".graph-property-name")?.textContent === "标题"'), 'new inspector rendered');
    assert.equal(await evaluate('hudFixture.calls.filter(r=>r.command==="editor_graph_update").length'), edits, 'a detached field cannot write to the new document');
    assert.equal(await evaluate('JSON.parse(document.getElementById("source").value).nodes[0].text'), 'Valkyrie HUD');

    await typeText('precision', '7');
    await ctrl('s');
    await until(() => evaluate('document.getElementById("notice").textContent.includes("0–6") && !document.getElementById("graph-properties").inert'), 'out-of-range precision gets a specific error');
    assert.equal(await evaluate('hudFixture.calls.filter(r=>r.command==="editor_save").length'), 2, 'invalid precision did not save');
    await typeText('precision', '2');
    await ctrl('s');
    await until(() => evaluate('JSON.parse(hudFixture.calls.findLast(r=>r.command==="editor_save").args.text).nodes[0].precision === 2'), 'precision sent as number');
    await typeText('precision', '');
    await ctrl('s');
    await until(() => evaluate('hudFixture.calls.filter(r=>r.command==="editor_save").length === 4 && !Object.hasOwn(JSON.parse(hudFixture.calls.findLast(r=>r.command==="editor_save").args.text).nodes[0],"precision")'), 'empty precision removes the override');

    await typeText('text', '应触发确认的修改');
    await ctrl('o');
    await until(() => evaluate('document.getElementById("discard-dialog").open'), 'Ctrl+O protects an active property edit');
    await evaluate('document.getElementById("discard-dialog").close("cancel")');
    await until(() => evaluate('!document.getElementById("open-menu-button").disabled'), 'cancel leaves editor ready');
    await evaluate('void hudFixture.emit("tray-quit-request")');
    await until(() => evaluate('document.getElementById("discard-dialog").open'), 'tray quit asks about pending edits');
    await evaluate('document.getElementById("discard-dialog").close("cancel")');
    assert.equal(await evaluate('hudFixture.calls.some(r=>r.command==="editor_quit_after_confirmation")'), false);

    await evaluate('hudFixture.failStatus(true)');
    await until(() => evaluate('document.getElementById("stream-badge").textContent === "推屏状态未知"'), 'main toolbar reports query failure');
    assert.equal(await evaluate('document.getElementById("stream-start").disabled'), true, 'unknown status never enables Start');
    assert.equal(await evaluate('document.getElementById("stream-badge").dataset.kind'), 'warning');
    await evaluate('hudFixture.failStatus(false)');
    await until(() => evaluate('document.getElementById("stream-badge").textContent === "停止超时"'), 'toolbar recovers from the next valid poll');

    // Real pointer clicks blur the field before dispatching the Save click.
    await typeText('text', '通过保存按钮写入');
    await evaluate('hudFixture.hold()');
    const point = await evaluate('(() => { const r=document.getElementById("save").getBoundingClientRect(); return {x:r.x+r.width/2,y:r.y+r.height/2}; })()');
    await ipc.call('Input.dispatchMouseEvent',{...point,button:'left',type:'mousePressed',clickCount:1});
    await ipc.call('Input.dispatchMouseEvent',{...point,button:'left',type:'mouseReleased',clickCount:1});
    await until(() => evaluate('hudFixture.calls.findLast(c=>c.command==="editor_graph_update").args.value === "通过保存按钮写入"'), 'pointer Save commits the property');
    assert.equal(await evaluate('hudFixture.calls.filter(r=>r.command==="editor_save").length'), 4, 'no disk write while property IPC is pending');
    await evaluate('hudFixture.release()');
    await until(() => evaluate('hudFixture.calls.filter(r=>r.command==="editor_save").length === 5 && JSON.parse(hudFixture.calls.findLast(r=>r.command==="editor_save").args.text).nodes[0].text === "通过保存按钮写入"'), 'save button writes the updated draft after pending IPC');

    const beforeFallback = await probeCount();
    await evaluate('hudFixture.deviceWatchUnavailable()');
    await sleep(1700);
    assert.equal(await probeCount(), beforeFallback, 'unavailable watcher does not cause fast periodic enumeration');
    await evaluate('hudFixture.device("present","低频后备查询成功"); const now = performance.now.bind(performance); Object.defineProperty(performance,"now",{value:()=>now()+31000,configurable:true})');
    await until(async () => (await deviceText()).includes('低频后备查询成功'), 'foreground fallback rechecks after the configured quiet interval');
    assert.equal(await probeCount(), beforeFallback + 1);

    // Exercise preview through a draft input, then hide and restore the WebView.
    const videoCalls = () => evaluate('hudFixture.calls.filter(r=>r.command==="editor_preview_frame").length');
    await evaluate('hudFixture.enableVideo(); const txt=document.getElementById("source"); txt.value+=" "; txt.dispatchEvent(new Event("input",{bubbles:true}));');
    await until(async () => (await videoCalls()) >= 3,'visible video preview keeps ticking');
    await evaluate('hudFixture.holdVideoFrame()');
    await until(() => evaluate('hudFixture.videoFrameWaiting()'),'an in-flight video frame can outlast visibility');
    await evaluate('window.mockHidden=true; Object.defineProperty(document,"visibilityState",{configurable:true,get:()=>mockHidden?"hidden":"visible"}); document.dispatchEvent(new Event("visibilitychange"));');
    const hiddenCount=await videoCalls();
    await sleep(400);
    assert.equal(await videoCalls(),hiddenCount,'hidden preview sends no frame IPC');
    await evaluate('mockHidden=false; document.dispatchEvent(new Event("visibilitychange"));');
    await sleep(250);
    assert.equal(await videoCalls(),hiddenCount,'restored preview does not overlap the old frame request');
    await evaluate('hudFixture.releaseVideoFrame()');
    await until(async () => (await videoCalls()) >= hiddenCount+3,'resumed visible video ticks again');
    assert.equal(await evaluate('hudFixture.videoFrameConcurrency()'),1);

    // Path-specific regression: cancellation, immediate imported-path
    // preview, withdraw a field, then real pointer deletion while blur rejects.
    const prevMedia = await evaluate('document.getElementById("source").value');
    const fileWrites = await evaluate('hudFixture.calls.filter(c=>c.command==="editor_save"||c.command==="editor_apply_scene").length');
    await evaluate('(() => { const input=document.getElementById("source"); const d=JSON.parse(input.value); d.nodes.push({id:"sample-png",type:"image",path:"seed.png",width:60,height:60},{id:"sample-mp4",type:"video",path:"seed.mp4",width:60,height:60}); input.value=JSON.stringify(d); input.dispatchEvent(new Event("input")); window.confirm=()=>true; })()');
    const selectMedia = async name => {
      await until(() => evaluate('Array.from(document.querySelectorAll("#graph-nodes button[data-node-path]")).some(b=>b.textContent.includes('+JSON.stringify(name)+'))'), 'media graph refreshed');
      await evaluate('Array.from(document.querySelectorAll("#graph-nodes button[data-node-path]")).find(b=>b.textContent.includes('+JSON.stringify(name)+')).click()');
      await until(() => evaluate('document.querySelector(".graph-property-name")?.textContent=== '+JSON.stringify(name)), 'selected media inspector');
    };
    await selectMedia('sample-png');
    await evaluate('hudFixture.pickMediaAs(null); document.querySelector("[data-graph-media-browse]").click()');
    await until(() => evaluate('hudFixture.calls.some(c=>c.command==="editor_choose_graph_media") && !document.getElementById("graph-properties").inert'), 'cancelled browse returns to draft');
    assert.equal(await evaluate('document.querySelector("[data-graph-key=path]").value'), 'seed.png');
    await typeText('path', 'manual/local.png');
    await press('Enter','Enter',13);
    await until(() => evaluate('hudFixture.calls.some(c=>c.command==="editor_preview"&&c.args.text.includes("manual/local.png"))'), 'hand-typed relative path commits when Enter is pressed');
    await typeText('path', 'C:/outside/asset.png');
    await press('Enter','Enter',13);
    await until(() => evaluate('document.getElementById("notice").textContent.includes("expected a relative asset file path")'), 'an absolute hand-typed path gets an actionable error');
    assert.equal(await evaluate('JSON.parse(document.getElementById("source").value).nodes.find(n=>n.id==="sample-png").path'),'manual/local.png','invalid raw input does not overwrite the last good draft');
    const pickAndPreview = async filename => {
      const target = 'hud-imports/' + filename;
      await evaluate('hudFixture.pickMediaAs('+JSON.stringify(target)+'); document.querySelector("[data-graph-media-browse]").click()');
      await until(() => evaluate('document.querySelector("[data-graph-key=path]")?.value === '+JSON.stringify(target)+' && hudFixture.calls.some(c=>c.command==="editor_preview"&&c.args.text.includes('+JSON.stringify(target)+'))'), 'selected path automatically commits to preview');
    };
    await pickAndPreview('picked.png');
    await typeText('path', '');
    await evaluate('document.querySelector("[data-graph-path-undo]").click()');
    await until(() => evaluate('document.querySelector("[data-graph-key=path]").value==="hud-imports/picked.png"'), 'undo restores only old path');
    await selectMedia('sample-mp4');
    await pickAndPreview('picked.mp4');
    await typeText('path', '');
    const removePoint = await evaluate('(() => { const el=document.querySelector(".graph-remove");el.scrollIntoView();const r=el.getBoundingClientRect();return {x:r.x+r.width/2,y:r.y+r.height/2}; })()');
    await ipc.call('Input.dispatchMouseEvent',{...removePoint,button:'left',type:'mousePressed',clickCount:1});
    await ipc.call('Input.dispatchMouseEvent',{...removePoint,button:'left',type:'mouseReleased',clickCount:1});
    await until(() => evaluate('!JSON.parse(document.getElementById("source").value).nodes.some(n=>n.id==="sample-mp4")'), 'a rejected empty path does not block deleting its element');
    assert.equal(await evaluate('JSON.parse(document.getElementById("source").value).nodes.find(n=>n.id==="sample-png").path'), 'hud-imports/picked.png');
    assert.equal(await evaluate('hudFixture.calls.filter(c=>c.command==="editor_save"||c.command==="editor_apply_scene").length'),fileWrites,'picking, withdrawal and deleting never save or apply');
    await evaluate('(() => {const input=document.getElementById("source");input.value='+JSON.stringify(prevMedia)+';input.dispatchEvent(new Event("input"));})()');

    const beforeBackground = await evaluate('document.getElementById("source").value');
    await evaluate('(() => { const input=document.getElementById("source"); const data=JSON.parse(input.value);data.nodes.push({id:"bg-candidate",type:"image",path:"photo.png",width:20,height:20});input.value=JSON.stringify(data);input.dispatchEvent(new Event("input")); })()');
    const initialBackgroundSource=await evaluate('document.getElementById("source").value');
    await selectMedia('bg-candidate');
    await evaluate('document.querySelector(".graph-background-promote").click()');
    await until(() => evaluate('!document.getElementById("graph-background-undo").disabled && JSON.parse(document.getElementById("source").value).backgroundMedia?.path === "photo.png"'), 'promote is a draft-only background move');
    assert.equal(await evaluate('JSON.parse(document.getElementById("source").value).nodes.some(n=>n.id==="bg-candidate")'),false);
    await evaluate('document.getElementById("graph-background-undo").click()');
    await until(() => evaluate('document.getElementById("source").value === '+JSON.stringify(initialBackgroundSource)), 'undo promotion restores its normal layer and source bytes');
    await selectMedia('bg-candidate');
    await evaluate('document.querySelector(".graph-background-promote").click()');
    await until(() => evaluate('!document.getElementById("graph-background-browse").disabled && JSON.parse(document.getElementById("source").value).backgroundMedia?.path === "photo.png"'), 'original background ready for replacement');
    const previousBackdrop=await evaluate('document.getElementById("source").value');
    await evaluate('hudFixture.pickMediaAs(null); document.getElementById("graph-background-browse").click()');
    await until(() => evaluate('hudFixture.calls.some(c=>c.command==="editor_choose_background_media") && !document.getElementById("graph-background-browse").disabled'), 'cancelled browse remains interactive');
    assert.equal(await evaluate('document.getElementById("source").value'),previousBackdrop);
    await evaluate('hudFixture.pickMediaAs("hud-imports/bg-motion.mp4"); document.getElementById("graph-background-browse").click()');
    await until(() => evaluate('hudFixture.calls.some(c=>c.command==="editor_preview" && c.args.text.includes("hud-imports/bg-motion.mp4"))'), 'replacement video schedules preview');
    await until(() => evaluate('!document.getElementById("graph-background-clear").disabled'), 'replacement background becomes selectable');
    await evaluate('document.getElementById("graph-background-clear").click()');
    await until(() => evaluate('!document.getElementById("graph-background-undo").disabled && !JSON.parse(document.getElementById("source").value).backgroundMedia'), 'background clear is reversible');
    await evaluate('document.getElementById("graph-background-undo").click()');
    await until(() => evaluate('JSON.parse(document.getElementById("source").value).backgroundMedia?.path==="hud-imports/bg-motion.mp4"'), 'undo clear restores the video background');
    assert.equal(await evaluate('hudFixture.calls.filter(c=>c.command==="editor_save"||c.command==="editor_apply_scene").length'),fileWrites,'no background operation saves or applies');
    const crop = (id) => '#background-frame-' + id;
    const clickCrop = id => evaluate('document.querySelector('+JSON.stringify(crop(id))+').click()');
    const cropSavedText = await evaluate('document.querySelector("#source").value');
    const cropOpened = await evaluate('hudFixture.calls.filter(c=>c.command==="editor_background_thumbnail").length');
    const openCrop = async () => {
      await until(() => evaluate('!document.getElementById("graph-background-adjust").disabled'), 'adjust background entry is available');
      await evaluate('document.getElementById("graph-background-adjust").click()');
      await until(() => evaluate('document.getElementById("background-frame-dialog").open && !document.getElementById("background-frame-zoom").disabled'), 'framing preview decoded');
    };
    await openCrop();
    const thumb = await evaluate('hudFixture.calls.filter(c=>c.command==="editor_background_thumbnail").length');
    assert.equal(thumb,cropOpened+1);
    assert.ok(await evaluate('document.getElementById("background-frame-status").textContent.includes("视频已定格一帧")'));
    // Drag the true canvas pointer beyond the window several times. All
    // motion is local, there is no decoder IPC and no dirty draft mutation.
    const rect = await evaluate('document.getElementById("background-frame-canvas").getBoundingClientRect().toJSON()');
    const middle={x:Math.round(rect.x+rect.width/2),y:Math.round(rect.y+rect.height/2)};
    await ipc.call('Input.dispatchMouseEvent',{type:'mousePressed',...middle,button:'left',buttons:1,clickCount:1});
    for (const x of [middle.x+30,middle.x+70,middle.x+300]) {
      await ipc.call('Input.dispatchMouseEvent',{type:'mouseMoved',x,y:middle.y,button:'left',buttons:1});
    }
    await ipc.call('Input.dispatchMouseEvent',{type:'mouseReleased',x:middle.x+300,y:middle.y,button:'left',clickCount:1});
    assert.deepEqual(await evaluate('Array.from(document.getElementById("background-frame-canvas").getContext("2d").getImageData(5,240,1,1).data)'),[250,3,9,255]);
    assert.equal(await evaluate('hudFixture.calls.filter(c=>c.command==="editor_background_thumbnail").length'),thumb,'drag does not reopen the decoder');
    assert.equal(await evaluate('hudFixture.calls.filter(c=>c.command==="editor_graph_background_view").length'),0,'no draft IPC before confirming');
    assert.equal(await evaluate('document.getElementById("source").value'),cropSavedText);
    await evaluate('(() => {const slider=document.getElementById("background-frame-zoom"); slider.value=160; slider.dispatchEvent(new Event("input"));})()');
    await clickCrop('commit');
    await until(() => evaluate('JSON.parse(document.getElementById("source").value).backgroundMedia?.view?.zoom===160'), 'one committed framing draft');
    assert.deepEqual(await evaluate('JSON.parse(document.getElementById("source").value).backgroundMedia.view'),{zoom:160,panX:-1000,panY:0});
    assert.deepEqual(await evaluate('JSON.parse(document.getElementById("source").value).nodes'),JSON.parse(cropSavedText).nodes,'foreground layers unchanged');
    assert.equal(await evaluate('hudFixture.calls.filter(c=>c.command==="editor_graph_background_view").length'),1);
    assert.ok(await evaluate('document.getElementById("apply-scene").disabled'));
    await openCrop();
    await clickCrop('reset');
    await press('Escape','Escape',27);
    await until(() => evaluate('!document.getElementById("background-frame-dialog").open'), 'Escape cancelled framing');
    assert.equal(await evaluate('JSON.parse(document.getElementById("source").value).backgroundMedia.view.zoom'),160,'cancel reset did not edit draft');
    await openCrop();
    await clickCrop('reset');
    await clickCrop('commit');
    await until(() => evaluate('JSON.parse(document.getElementById("source").value).backgroundMedia?.view?.zoom===100'), 'reset wrote default camera');
    await until(() => evaluate('!document.getElementById("graph-background-undo").disabled'),'reset undo became available');
    await evaluate('document.getElementById("graph-background-undo").click()');
    await until(() => evaluate('JSON.parse(document.getElementById("source").value).backgroundMedia?.view?.zoom===160'), 'one undo restores whole prior framing');
    assert.equal(await evaluate('hudFixture.calls.filter(c=>c.command==="editor_save"||c.command==="editor_apply_scene").length'),fileWrites);
    await evaluate('(() => {const input=document.getElementById("source"); input.value='+JSON.stringify(beforeBackground)+';input.dispatchEvent(new Event("input"));})()');

    // A window teardown must not silently discard IME or unfinished inspector input.
    await until(() => evaluate('!document.querySelector("#park-editor").disabled'), 'background mode became available');
    await evaluate('document.dispatchEvent(new Event("compositionstart",{bubbles:true})); void hudFixture.emit("editor-park-request");');
    await until(() => evaluate('hudFixture.calls.some(r=>r.command==="editor_hide_pending_input")'), 'native close with active IME safely hides the intact UI');
    assert.equal(await evaluate('hudFixture.calls.filter(r=>r.command==="editor_park_interface").length'), 0);
    await evaluate('document.dispatchEvent(new Event("compositionend",{bubbles:true}));');
    await evaluate('document.querySelector("#view-jsonc").click(); hudFixture.simulatedBackground();');
    const pendingDraft = await evaluate(String.raw`(() => {
      const txt = document.querySelector("#source");
      txt.value = txt.value + "\n// 保留注释 🔥\n{";
      txt.dispatchEvent(new Event('input',{bubbles:true}));
      txt.setSelectionRange(7, 16);
      return { text: txt.value, layer: graphSelection };
    })()`);
    const before = await evaluate('hudFixture.calls.filter(r=>r.command==="editor_save"||r.command==="editor_apply_scene"||r.command==="editor_stream_start"||r.command==="editor_stream_stop").length');
    await evaluate('hudFixture.failPark(true); document.querySelector("#park-editor").click();');
    await until(() => evaluate('!document.body.inert && document.querySelector("#notice").textContent.includes("fixture cannot destroy")'), 'failed teardown keeps the page interactive');
    assert.equal(await evaluate('document.querySelector("#source").value'), pendingDraft.text);
    await evaluate('hudFixture.failPark(false); document.querySelector("#source").setSelectionRange(7,16); void hudFixture.emit("editor-park-request");');
    await until(() => evaluate('!!hudFixture.parked()'), 'parked snapshot received by isolated host');
    assert.equal(await evaluate('hudFixture.parked().held.draft.text'), pendingDraft.text);
    assert.equal(await evaluate('hudFixture.calls.filter(r=>r.command==="editor_save"||r.command==="editor_apply_scene"||r.command==="editor_stream_start"||r.command==="editor_stream_stop").length'), before, 'parking never saves, applies, starts, or stops');
    assert.equal(await evaluate('hudFixture.parked().document.path'), '日常监控.jsonc');
    await ipc.call('Page.reload');
    await sleep(200);
    await until(async () => (await evaluate('typeof hudFixture !== "undefined" && !document.querySelector("#park-editor").disabled')) === true, 'new browser frontend acknowledged snapshot');
    assert.equal(await evaluate('document.querySelector("#source").value'), pendingDraft.text);
    assert.equal(await evaluate('document.querySelector("#dirty").textContent'), '未保存修改');
    assert.equal(await evaluate('document.querySelector("#workspace").dataset.view'), 'jsonc');
    assert.equal(await evaluate('graphSelection'), pendingDraft.layer);
    assert.deepEqual(await evaluate('[document.querySelector("#source").selectionStart,document.querySelector("#source").selectionEnd]'), [7, 16]);
    assert.equal(await evaluate('document.querySelector("#scene-list").options.length'), 2);
    assert.equal(await evaluate('hudFixture.calls.some(r=>r.command==="editor_restore_session"||r.command==="editor_start_if_enabled"||r.command==="editor_stream_start"||r.command==="editor_sensor_start"||r.command==="editor_apply_scene")'), false, 'reopening does not replay disk restore or a child start');
    await until(() => evaluate('document.querySelector("#stream-badge").dataset.kind === "ok" || document.querySelector("#stream-badge").textContent.includes("推屏运行中")'), 'restored page reports existing stream rather than a new run');
    await evaluate('void hudFixture.emit("tray-quit-request");');
    await until(() => evaluate('document.querySelector("#discard-dialog").open'), 'dirty resumed page protects the closing draft');
    await evaluate('document.querySelector("#discard-dialog").close("cancel");');
    assert.equal(await evaluate('hudFixture.calls.some(r=>r.command==="editor_quit_after_confirmation")'), false);
  } finally {
    if (browser && browser.exitCode === null && browser.signalCode === null) {
      const closed = once(browser, 'exit').catch(() => {});
      // A graceful shutdown releases Windows profile locks held by Chromium
      // child processes. Force only this isolated browser if it fails to exit.
      if (ipc) await Promise.race([ipc.call('Browser.close').catch(() => {}), sleep(1000)]);
      await Promise.race([closed, sleep(1300)]);
      if (browser.exitCode === null && browser.signalCode === null) {
        browser.kill();
        await closed;
      }
    }
    if (ipc) ipc.close();
    server.closeAllConnections();
    await new Promise(resolve => server.close(resolve));
    const resolved = fs.realpathSync(profile);
    assert.equal(path.dirname(resolved), fs.realpathSync(path.join(root, 'target')));
    assert.match(path.basename(resolved), /^editor-browser-[A-Za-z0-9]+$/);
    fs.rmSync(resolved, { recursive:true, force:true, maxRetries:15, retryDelay:150 });
  }
});
