// Browser fixture only. The production editor never imports this file.
'use strict';
(() => {
  const mainPath = '日常监控.jsonc';
  const otherPath = '备选布局.jsonc';
  const nodes = [
    { id:'标题', type:'text', text:'Valkyrie HUD', x:121, y:82, size:33, color:'#EDF0FB' },
    { id:'CPU 温度', type:'text', data:'cpu.temp', x:108, y:219, width:126, size:30, unit:'°C', fallback:'N/A', color:'#73DAFF' },
    { id:'GPU 温度', type:'text', data:'gpu.temp', x:272, y:219, width:126, size:30, unit:'°C', fallback:'N/A', color:'#8FE2BF' },
    { id:'CPU 占用', type:'progress', x:110, y:261, width:109, height:5, color:'#73DAFF' },
    { id:'GPU 占用', type:'progress', x:274, y:261, width:109, height:5, color:'#8FE2BF' },
    { id:'内存占用', type:'progress', x:109, y:317, width:268, height:6, color:'#AAAFFB' },
    { id:'遥测状态', type:'text', text:'样例数据 · 无设备连接', x:170, y:370, size:12, color:'#AEB9CF' },
  ];
  const defaultText = JSON.stringify({ version:1, nodes }, null, 2);
  const otherNodes = nodes.map((node, i) => i === 0 ? {...node, id:'备选标题', text:'备选布局原文'} : node);
  const docs = new Map([[mainPath, defaultText], [otherPath, JSON.stringify({version:1,nodes:otherNodes}, null, 2)]]);
  const calls = [];
  const active = () => calls.at(-1);
  let state = 'idle';
  let parkError = false;
  let mounted = JSON.parse(sessionStorage.getItem('hud-test-background') || 'null');
  let graphReply;
  let holdGraph = false;
  let log = [];
  let applied = null, written = null, rejected = null;
  let bridge = 'off';
  let sensor = {available:false, phase:'unavailable', running:false, message:''};
  let pawnio = 'not_installed';
  let previewHold = false, previewPending;
  let liveFailure = false;
  let hasVideo = false, holdVideo = false, pendingVideo;
  let videoConcurrent = 0, videoMax = 0;
  if (mounted) {
    applied = mounted.applied;
    written = mounted.written;
    state = mounted.state;
    sensor = mounted.sensor;
    docs.set(mounted.document.path, mounted.document.text);
  }
  const mockSensorId = 'a'.repeat(64);
  const listeners = new Map();
  let failStatus = false;
  let failGraphUpdate = false;
  let pickedMedia = null;
  let pauseModelFor = null;
  let modelReply = null;
  let deviceGeneration = 0, holdDevice = false, deviceReply, watchUnavailable = false;
  let deviceReport = {code:'absent',message:'Windows 未识别到 V360（模拟）'};

  function samplePng() {
    const image = document.createElement('canvas');
    image.width = image.height = 480;
    const ctx = image.getContext('2d');
    const fill = (text, x, y, size, color, weight = 400) => {
      ctx.fillStyle = color;
      ctx.font = weight + ' ' + size + 'px "Segoe UI","Microsoft YaHei UI",sans-serif';
      ctx.fillText(text, x, y);
    };
    const bg = ctx.createRadialGradient(245, 220, 2, 240, 240, 254);
    bg.addColorStop(0, '#18253a');
    bg.addColorStop(1, '#0b1424');
    ctx.fillStyle = bg; ctx.fillRect(0, 0, 480, 480);
    fill('Valkyrie HUD', 110, 111, 38, '#EDF0FB', 700);
    fill('系统监控', 209, 144, 14, '#AEB9CF');
    ctx.fillStyle = '#2d3c58'; ctx.fillRect(104, 166, 272, 1);
    fill('CPU 温度', 102, 203, 13, '#AEB9CF');
    fill('GPU 温度', 269, 203, 13, '#AEB9CF');
    fill('N/A', 102, 241, 29, '#80D7EF', 700);
    fill('N/A', 269, 241, 29, '#8FE2BF', 700);
    ctx.fillStyle = '#2d3c58'; ctx.fillRect(102, 264, 114, 5); ctx.fillRect(269, 264, 114, 5);
    fill('内存占用', 102, 304, 13, '#AEB9CF');
    fill('N/A', 350, 304, 13, '#AEB9CF');
    ctx.fillStyle = '#2d3c58'; ctx.fillRect(102, 317, 281, 5);
    fill('样例预览 · 未连接设备', 174, 376, 12, '#AEB9CF');
    return image.toDataURL().split(',')[1];
  }
  let png;
  const status = () => ({ state, written, rejected, session:1, message: '', bridge, sensor, telemetry:'no-data', pid:['running','stop-timeout'].includes(state) ? 123 : null, lines:log });
  window.hudFixture = {
    calls, active,
    failPark(value) { parkError = value; },
    simulatedBackground() { state = 'running'; sensor = {available:true, phase:'live', running:true}; },
    parked() { return JSON.parse(sessionStorage.getItem('hud-test-background') || 'null'); },
    receipt(id, rejection=null) { written = id; rejected = rejection; },
    hold() { holdGraph = true; },
    release() { holdGraph = false; graphReply?.(); },
    holdModel(id) { pauseModelFor = id; },
    modelWaiting() { return !!modelReply; },
    releaseModel() { pauseModelFor = null; modelReply?.(); modelReply = null; },
    failStatus(value) { failStatus = value; },
    streamFailed() { state = 'failed'; log = ['FAIL enumerate: usb_find_devices returned -2（模拟）']; },
    bridge(value) { bridge = value; },
    sensor(enabled) { sensor = {available:enabled, phase:'stopped', running:false, message:'模拟采样未开启', sampled:null}; },
    sensorPhase(phase) { sensor = {...sensor, phase, sampled:null}; },
    pawnio(state) { pawnio = state; },
    holdPreview() { previewHold = true; },
    previewWaiting() { return Boolean(previewPending); },
    releasePreview(error) { previewPending(error); previewPending = null; },
    setLiveFailure(on) { liveFailure = on; },
    enableVideo() { hasVideo = true; },
    holdVideoFrame() { holdVideo = true; },
    videoFrameWaiting() { return Boolean(pendingVideo); },
    releaseVideoFrame() { holdVideo = false; pendingVideo?.(); pendingVideo = null; },
    videoFrameConcurrency() { return videoMax; },
    failNextGraphUpdate() { failGraphUpdate = true; },
    pickMediaAs(value) { pickedMedia = value; },
    emit(name) { return listeners.get(name)?.({}); },
    device(code, message) { deviceReport = {code, message}; deviceGeneration++; },
    holdDeviceProbe() { holdDevice = true; },
    deviceProbeWaiting() { return !!deviceReply; },
    releaseDeviceProbe() { holdDevice = false; deviceReply?.(); deviceReply = null; },
    deviceWatchUnavailable() { watchUnavailable = true; },
  };
  window.__TAURI__ = {
    core: { async invoke(command, args = {}) {
      calls.push({ command, args });
      switch (command) {
        case 'editor_parked_session': return mounted;
        case 'editor_frontend_ready':
          if ((mounted?.held.serial ?? null) !== args.serial) throw new Error('fixture serial mismatch');
          if (mounted) { mounted = null; sessionStorage.removeItem('hud-test-background'); }
          return null;
        case 'editor_park_interface': {
          if (parkError) throw new Error('fixture cannot destroy window');
          const {draft} = args;
          if (!docs.has(draft.path)) throw new Error('fixture mismatched document');
          const text = docs.get(draft.path);
          sessionStorage.setItem('hud-test-background', JSON.stringify({
            held:{serial:42, dirty:text !== draft.text, draft},
            document:{path:draft.path, text, saved:true}, openPaths:[...docs.keys()],
            applied, written, state, sensor,
          }));
          return null;
        }
        case 'editor_hide_pending_input': return null;
        case 'editor_sensor_diagnostic': return null;
        case 'editor_sensor_automatic': return sensor={...sensor, mode:"auto"};
        case 'editor_ack_tray_quit': return null;
        case 'editor_quit_after_confirmation': return null;
        case 'editor_restore_session': return { path:mainPath, text:docs.get(mainPath), saved:true, notice:'界面预览夹具 · 未连接设备' };
        case 'editor_open': return { path:otherPath, text:docs.get(otherPath), saved:true };
        case 'editor_default_layout': return { path:'默认布局.jsonc', text:defaultText, saved:false };
        case 'editor_select_scene': return { path:args.path, text:docs.get(args.path), saved:true };
        case 'editor_save': docs.set(args.path, args.text); return { path:args.path, text:args.text, saved:true };
        case 'editor_apply_scene': return applied = 'abcdef0123456789';
        case 'editor_open_libusb_site': return null;
        case 'editor_device_watch_state': return watchUnavailable ? null : deviceGeneration;
        case 'editor_device_preflight': {
          const observed = deviceReport;
          if (holdDevice) await new Promise(resolve => { deviceReply = resolve; });
          return observed;
        }
        case 'editor_applied_scene_status': return applied;
        case 'editor_snap_boxes': return {'$.nodes[0]':{x:70,y:50,width:35,height:80}};
        case 'editor_graph_add': {
          const doc=JSON.parse(args.text);
          if(!args.kind.startsWith('gauge-'))throw new Error('unknown kind');
          doc.nodes.push({id:'gauge',type:'progress',gauge:args.kind.slice(6),x:50,y:50,width:380,height:380,ticks:64,startAngle:-132,endAngle:132,thickness:12,warning:80,alertColor:'#FF775B',color:'#5CE5BB',value:56});
          return JSON.stringify(doc);
        }
        case 'editor_graph_selection': {
          const layout = JSON.parse(args.text);
          if(['show','hide','lock','unlock'].includes(args.operation)){
            for(const path of args.paths){
              const item=layout.nodes[Number(path.match(/\d+/)[0])];
              item[args.operation.includes('lock')?'locked':'hidden']=['lock','hide'].includes(args.operation);
            }
            return JSON.stringify(layout);
          }
          if (args.operation !== 'group') throw new Error('unexpected selection operation');
          const first = Number(args.paths[0].match(/\d+/)[0]);
          const children = layout.nodes.splice(first,args.paths.length);
          layout.nodes.splice(first,0,{type:'group',id:args.name,x:0,y:0,children});
          return JSON.stringify(layout);
        }
        case 'editor_graph_model': {
          const items = JSON.parse(args.text).nodes;
          if (items[0].id === pauseModelFor) await new Promise(resolve => { modelReply = resolve; });
          return { backgroundMedia:JSON.parse(args.text).backgroundMedia ?? null, nodes:items.map((node,index) => ({ ...node, kind:node.type, depth:0, index, siblings:items.length, path:'$.nodes['+index+']', route:[], fields:node })), diagnostics:[] };
        }
        case 'editor_background_thumbnail': {
          const canvas=document.createElement('canvas');
          canvas.width=480; canvas.height=240;
          const ctx=canvas.getContext('2d');
          for (const [x,fill] of [[0,'#fa0309'],[160,'#13c230'],[320,'#0e15fa']]) {
            ctx.fillStyle=fill; ctx.fillRect(x,0,160,240);
          }
          return {pngBase64:canvas.toDataURL().split(',')[1],color:[0,0,0,255]};
        }
        case 'editor_graph_background_view': {
          const data=JSON.parse(args.text);
          data.backgroundMedia.view=args.view;
          return JSON.stringify(data,null,2);
        }
        case 'editor_graph_background': {
          const data = JSON.parse(args.text);
          if (args.nodePath) {
            const index = Number(args.nodePath.match(/\[(\d+)\]/)[1]);
            const [node] = data.nodes.splice(index, 1);
            data.backgroundMedia = {type:node.type,path:node.path};
          } else delete data.backgroundMedia;
          return JSON.stringify(data, null, 2);
        }
        case 'editor_choose_background_media': {
          if (!pickedMedia) return null;
          const data = JSON.parse(args.text);
          data.backgroundMedia = {type:pickedMedia.endsWith('.mp4')?'video':'image',path:pickedMedia};
          return JSON.stringify(data, null, 2);
        }
        case 'editor_choose_graph_media': return pickedMedia;
        case 'editor_graph_delete': {
          const data = JSON.parse(args.text);
          const index = Number(args.nodePath.match(/\[(\d+)\]/)[1]);
          data.nodes.splice(index, 1);
          return JSON.stringify(data, null, 2);
        }
        case 'editor_graph_update': {
          if (failGraphUpdate) { failGraphUpdate = false; throw new Error('模拟属性写入失败'); }
          const data = JSON.parse(args.text);
          const index = Number(args.nodePath.match(/\[(\d+)\]/)[1]);
          if (args.key === 'precision' && args.value !== null && (!Number.isInteger(args.value) || args.value < 0 || args.value > 6)) {
            throw new Error('小数位数必须是 0–6 的整数');
          }
          if (args.key === 'path' && (!args.value || /^(?:[A-Za-z]:|[\\/])/.test(args.value))) {
            throw new Error('expected a relative asset file path');
          }
          if (args.value === null) delete data.nodes[index][args.key];
          else data.nodes[index][args.key] = args.value;
          const next = JSON.stringify(data, null, 2);
          return holdGraph ? new Promise(resolve => { graphReply = () => resolve(next); }) : next;
        }
        case 'editor_graph_reorder': {
          const data = JSON.parse(args.text);
          const from = Number(args.nodePath.match(/\[(\d+)\]/)[1]);
          const last = data.nodes.length - 1;
          const to = { top:last, up:Math.min(last, from+1), down:Math.max(0, from-1), bottom:0 }[args.direction];
          const [node] = data.nodes.splice(from, 1); data.nodes.splice(to, 0, node);
          return JSON.stringify(data, null, 2);
        }
        case 'editor_preview': {
          if (previewHold) {
            previewHold = false;
            const error = await new Promise(resolve => { previewPending = resolve; });
            if (error) throw new Error(error);
          }
          return { pngBase64:png ||= samplePng(), diagnostics:[], hasVideo };
        }
        case 'editor_preview_frame': {
          videoMax = Math.max(videoMax, ++videoConcurrent);
          try {
            if (holdVideo) await new Promise(resolve => { pendingVideo = resolve; });
            return png ||= samplePng();
          } finally { --videoConcurrent; }
        }
        case 'editor_preview_live':
          if (liveFailure) throw new Error('模拟实时读数读取失败');
          return png ||= samplePng();
        case 'editor_hit_test': {
          const start = args.text.indexOf('"CPU 温度"');
          return { bounds:{ x:99, y:213, width:61, height:34 }, runs:[], point:[115,231], nodePath:args.nodePath || '$.nodes[1]',
            kind:'text', label:'CPU 温度', resizable:true, range:{ start, end:start + 8 } };
        }
        case 'editor_stream_status':
          if (failStatus) throw new Error('模拟状态查询失败');
          return status();
        case 'editor_ack_tray_quit': return null;
        case 'editor_pawnio_status': return pawnio;
        case 'editor_sampling_privilege': return 'standard';
    case 'editor_open_pawnio_site': return null;
    case 'editor_sensor_catalog': return {phase:'fresh',timestamp_ms:Date.now(),partial:false,sensors:[
      {id:mockSensorId,hardware:'主板 <span>文字</span>',name:'Vcore',kind:'Voltage',unit:' V',precision:3,value:1.125,bindable:true},
      {id:'b'.repeat(64),hardware:'主板',name:'FANIN2',kind:'Fan',unit:' RPM',precision:0,value:0,bindable:true},
      {id:'c'.repeat(64),hardware:'主板',name:'转速未知',kind:'Other',unit:null,precision:1,value:null,bindable:false}
    ]};
    case 'editor_sensor_add': {
      const data = JSON.parse(args.text);
      data.nodes.push({id:'sensor-fixture',type:'text',text:'',data:'lhm.'+args.id});
      return JSON.stringify(data, null, 2);
    }
    case 'editor_sensor_start': sensor={...sensor,phase:'live',running:true,mode:'manual',message:'模拟采样正常',sampled:['gpu_temp','gpu_power','mem_total_mb']}; return sensor;
        case 'editor_sensor_layout': return {draft:['cpu_temp','gpu_temp'],applied:applied?['gpu_temp']:null,applied_state:applied?'valid':'absent',revision:applied};
        case 'editor_sensor_stop': sensor={...sensor,phase:'stopped',running:false,mode:'paused',message:'模拟采样已停止'}; return sensor;
        case 'editor_stream_start': state='running'; log=['测试日志：已收到模拟写帧确认','HUD_RATE '+args.fps+' 5.99 60 12']; return status();
        case 'editor_stream_stop': state='stop-timeout'; log.push('测试日志：模拟停止超时'); throw new Error('模拟停止超时');
        case 'editor_ffmpeg_path': return window.hudFixture.ffmpeg || null;
        case 'editor_choose_ffmpeg': return window.hudFixture.ffmpeg = 'C:/TestExternal/bin/ffmpeg.exe';
        case 'editor_test_ffmpeg': return null;
        case 'editor_open_ffmpeg_site': return null;
        case 'editor_auto_stream_setting':
        case 'editor_login_startup_setting': return false;
        default: throw new Error('未模拟 Tauri 命令: ' + command);
      }
    } },
    event: { async listen(name, callback) { listeners.set(name, callback); } },
  };
})();
