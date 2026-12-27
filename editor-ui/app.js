'use strict';

// Tauri v2. Offsets refer to exactly the LF-normalized textarea snapshot sent
// to the backend: zero-based, half-open UTF-16 code unit ranges.
const SIZE = 480;
const PREVIEW_DELAY = 250;
const DEFAULT_SAFE_AREA = { x: 20, y: 20, width: 440, height: 440, shape: 'circle' };
const COMMAND = Object.freeze({
  open: 'editor_open',
  openPersonal: 'editor_open_personal',
  restoreSession: 'editor_restore_session',
  parkedSession: 'editor_parked_session',
  frontendReady: 'editor_frontend_ready',
  park: 'editor_park_interface',
  defaultLayout: 'editor_default_layout',
  save: 'editor_save',
  selectScene: 'editor_select_scene',
  applyScene: 'editor_apply_scene',
  appliedSceneStatus: 'editor_applied_scene_status',
  preview: 'editor_preview',
  previewFrame: 'editor_preview_frame',
  previewLive: 'editor_preview_live',
  hit: 'editor_hit_test',
  streamStart: 'editor_stream_start',
  streamStop: 'editor_stream_stop',
  streamStatus: 'editor_stream_status',
  quitAfterConfirmation: 'editor_quit_after_confirmation',
  graphModel: 'editor_graph_model',
  graphUpdate: 'editor_graph_update',
  graphAdd: 'editor_graph_add',
  graphDelete: 'editor_graph_delete',
  graphChooseMedia: 'editor_choose_graph_media',
  graphBackground: 'editor_graph_background',
  graphBackgroundView: 'editor_graph_background_view',
  backgroundThumbnail: 'editor_background_thumbnail',
  graphChooseBackground: 'editor_choose_background_media',
  graphReorder: 'editor_graph_reorder',
  dragBegin: 'editor_drag_begin',
  dragTo: 'editor_drag_to',
  dragFrame: 'editor_drag_frame',
  dragCommit: 'editor_drag_commit',
  dragEnd: 'editor_drag_end',
});
const byId = (id) => document.getElementById(id);
const source = byId('source');
const workspace = byId('workspace');
const sourcePanel = byId('source-panel');
const viewGraphButton = byId('view-graph');
const viewJsoncButton = byId('view-jsonc');
const graphEditor = byId('graph-editor');
const graphInspector = byId('graph-inspector');
const graphLayerActions = byId('graph-layer-actions');
const graphNodes = byId('graph-nodes');
const graphProperties = byId('graph-properties');
const backgroundStatus = byId('graph-background-status');
const backgroundBrowse = byId('graph-background-browse');
const backgroundClear = byId('graph-background-clear');
const backgroundAdjust = byId('graph-background-adjust');
const backgroundFrameDialog = byId('background-frame-dialog');
const backgroundFrameCanvas = byId('background-frame-canvas');
const backgroundFrameZoom = byId('background-frame-zoom');
const backgroundFrameStatus = byId('background-frame-status');
const backgroundFrameCommit = byId('background-frame-commit');
const backgroundFrameReset = byId('background-frame-reset');
const DEFAULT_BACKGROUND_VIEW = Object.freeze({zoom:100,panX:0,panY:0});
const backgroundUndoButton = byId('graph-background-undo');
const graphSummary = byId('graph-summary');
const graphAddType = byId('graph-add-type');
const graphAddButton = byId('graph-add');
const canvas = byId('preview');
const ctx = canvas.getContext('2d');
const openButton = byId('open');
const openDefaultButton = byId('open-default');
const openMenuButton = byId('open-menu-button');
const openMenu = byId('open-menu');
const saveButton = byId('save');
const sceneList = byId('scene-list');
const applyButton = byId('apply-scene');
const appliedLabel = byId('applied-scene');
const streamSettings = byId('stream-settings');
const streamBadge = byId('stream-badge');
const scenes = new Map();
const safeToggle = byId('show-safe-area');
const pathLabel = byId('path');
const dirtyLabel = byId('dirty');
const notice = byId('notice');
const previewStatus = byId('preview-status');
const hitStatus = byId('hit-status');
const diagnosticList = byId('diagnostics-list');
const diagnosticSummary = byId('diagnostics-summary');
const discardDialog = byId('discard-dialog');
const parkButton = byId('park-editor');
let parking = false;
let lifecycleReady = false;
let composing = false;
document.addEventListener('compositionstart', () => { composing = true; });
document.addEventListener('compositionend', () => { composing = false; });

const bridge = window.__TAURI__?.core ?? window.__TAURI_INTERNALS__;
const invoke = typeof bridge?.invoke === 'function' ? bridge.invoke.bind(bridge) : null;
const eventApi = window.__TAURI__?.event;

let openedPath = null;
let savedText = '';
let savedOnDisk = false;
let appliedRevision = 0;
let targetRevision = null;
let appliedReadFailed = false;
let sceneStream = null;
let sceneSession = 0;
const sceneLabels = new Map();
try {
  const entries = JSON.parse(localStorage.getItem('hud.scene-titles.1') || '[]');
  if (Array.isArray(entries)) for (const row of entries.slice(-12)) {
    if (Array.isArray(row) && /^[0-9a-f]{16}$/.test(row[0]) && typeof row[1] === 'string') sceneLabels.set(row[0],row[1].slice(0,100));
  }
} catch { /* Storage is optional. Revision IDs work offline without titles. */ }
function rememberScene(id, path) {
  if (!/^[0-9a-f]{16}$/.test(id)) return;
  sceneLabels.delete(id);
  sceneLabels.set(id,(path.split(/[\\/]/).pop() || '').slice(0,100));
  if (sceneLabels.size > 12) sceneLabels.delete(sceneLabels.keys().next().value);
  try { localStorage.setItem('hud.scene-titles.1',JSON.stringify([...sceneLabels])); } catch {}
}
function sceneName(id) {
  return ({personal:'个人布局',default:'默认布局',explicit:'指定布局',unknown:'未知来源'})[id] ||
    (sceneLabels.get(id) || '快照') + ' #' + id.slice(0,8);
}
function showSceneEvidence() {
  const status = sceneStream;
  const label = targetRevision ? sceneName(targetRevision) : '未应用';
  const pending = targetRevision ? '已应用，待写入 ' + label : '未应用快照';
  let message = pending;
  if (appliedReadFailed) message = '快照读取失败' + (status?.written ? ' · 最后已写 ' + sceneName(status.written) : ' · 暂无写帧确认');
  else if (!status) message = label + ' · 写帧状态未知';
  else if (status.state === 'running' || status.state === 'starting') {
    const previous = status.written ? '最后已写 ' + sceneName(status.written) : '暂无写帧确认';
    if (status.rejected && (status.rejected === 'unknown' || status.rejected === targetRevision)) message = '快照加载失败 · ' + previous;
    else if (status.written && (!targetRevision || targetRevision === status.written)) message = '已写入 ' + sceneName(status.written);
    else message = pending + ' · ' + previous;
  } else if (status.state === 'idle' || status.state === 'stopped') {
    message = targetRevision ? pending + ' · 未推屏' : '未应用';
  } else message = label + ' · 当前写帧未确认' + (status.written ? '；最后已写 ' + sceneName(status.written) : '');
  appliedLabel.textContent = message;
  appliedLabel.title = message + (status?.session ? ' · 会话 ' + status.session : '');
  const detail = byId('scene-receipt');
  if (detail) detail.textContent = appliedLabel.title + '（写帧记录不等于已目视确认）' + (!targetRevision && !appliedReadFailed ? '。没有已应用的布局时，手动推屏只显示内置默认。保存布局不会改变屏幕。' : '');
}
let fileBusy = false;
let revision = 0;
let previewTimer;
let previewDelayCancel = null;
let previewTail = Promise.resolve();
let previewWork = 0;
let videoTimer;
let frame = null;
let hitRequest = 0;
let marker = null;
let selectionPinned = false;
let cursor = { x: SIZE / 2, y: SIZE / 2 };
let keyboardCursor = false;
let editorView = 'graph';
let graphSelection = null;
let graphRevision = 0;
let graphPending = 0;
let graphChain = Promise.resolve();
let propertyPending = 0;
let documentAction = false;
let mediaPickerBusy = false;
let backgroundMedia = null;
let backgroundUndo = null;
let backgroundEdit = null;
let backgroundThumbnailPending = false;
let graphModelNodes = new Set();
let propertyRenderId = 0;
const graphDraftFields = new Map();

function isDirty() {
  return source.value !== savedText || graphDraftFields.size > 0;
}

function updateDocumentState() {
  pathLabel.textContent = openedPath?.split(/[\\/]/).at(-1) || '未命名.jsonc';
  pathLabel.title = openedPath || '';
  const dirty = isDirty();
  dirtyLabel.dataset.kind = dirty ? 'dirty' : openedPath ? 'clean' : 'idle';
  dirtyLabel.textContent = dirty ? '未保存修改' : !openedPath ? '未打开文件' :
    savedOnDisk ? '已保存' : '模板未保存';
  // A graph command returns a complete draft; do not expose competing draft
  // writers or document transitions until all queued edits have settled.
  const fileControlsBusy = !invoke || fileBusy || documentAction || mediaPickerBusy || graphPending > propertyPending;
  const controlsBusy = fileControlsBusy || graphPending > 0;
  openMenuButton.disabled = fileControlsBusy;
  openButton.disabled = fileControlsBusy;
  openDefaultButton.disabled = fileControlsBusy;
  saveButton.disabled = fileControlsBusy || !openedPath || (!dirty && savedOnDisk);
  sceneList.disabled = fileControlsBusy || !scenes.size;
  sceneList.value = openedPath || '';
  if (parkButton) parkButton.disabled = !lifecycleReady || parking || !openedPath || controlsBusy;
  applyButton.disabled = controlsBusy || !openedPath || dirty || !savedOnDisk;
  window.studio?.sync(controlsBusy);
  viewGraphButton.disabled = controlsBusy;
  viewJsoncButton.disabled = controlsBusy || graphDraftFields.size > 0;
  graphProperties.inert = fileBusy || documentAction || mediaPickerBusy || graphPending > propertyPending;
  const undoMediaPath = graphProperties.querySelector('[data-graph-path-undo]');
  if (undoMediaPath) {
    const edit = graphDraftFields.get(undoMediaPath.dataset.graphPathUndo);
    undoMediaPath.disabled = !edit || edit.pending || mediaPickerBusy;
  }
  updateBackgroundControls(controlsBusy);
  graphAddButton.disabled = controlsBusy || graphDraftFields.size > 0 || editorView !== 'graph';
  workspace.dataset.view = editorView;
  source.hidden = sourcePanel.hidden = editorView === 'graph';
  graphEditor.hidden = graphInspector.hidden = editorView !== 'graph';
  viewGraphButton.setAttribute('aria-pressed', String(editorView === 'graph'));
  viewJsoncButton.setAttribute('aria-pressed', String(editorView === 'jsonc'));
}

const GAUGE_STYLES = {ticks:'精密刻度',arc:'流光圆弧',double:'双环轨道',dots:'霓虹点阵',needle:'机械指针',bars:'能量条'};
const GRAPH_FIELDS = {
  gauge:['gauge','startAngle','endAngle','thickness','ticks','scaleLabels','palette','caution','warning','midColor','alertColor','pointerColor','x','y','width','height','data','value','min','max','fallback','color','background'],
  text: ['text','x','y','size','width','color','font','align','anchor','precision','data','unit','fallback'],
  rect: ['x','y','width','height','color'],
  polygon: ['x','y','points','color'],
  image: ['x','y','path','width','height','fit'],
  video: ['x','y','path','width','height','fit'],
  progress: ['x','y','width','height','color','background','value','data','min','max','radius','direction','fallback'],
  line: ['x','y','x2','y2','width','color'],
  arrow: ['x','y','direction','width','height','color'],
  icon: ['x','y','name','size','color'],
  group: ['x','y'],
  fragment: ['x','y'],
};
const GRAPH_SELECT = {
  palette:['solid','zones','gradient'],gauge:Object.keys(GAUGE_STYLES),
  align:['left','center','right'], anchor:['top','bottom'], fit:['cover','contain','center','fill'],
  direction:['up','down','left','right'],
};
const GRAPH_KIND_LABELS = {
  text:'文字', rect:'矩形', polygon:'多边形', image:'图片', video:'视频', progress:'进度条',
  line:'直线', arrow:'箭头', icon:'图标', group:'分组', fragment:'共享片段实例',
};
const GRAPH_FIELD_LABELS = {
  palette:'配色模式',midColor:'预警色',pointerColor:'指针颜色',caution:'预警值',scaleLabels:'刻度分区',gauge:'仪表样式',ticks:'刻度 / 分段数',startAngle:'起始角度',endAngle:'结束角度',thickness:'粗细 (px)',warning:'变色阈值',alertColor:'阈值颜色',
  text:'文本内容', x:'横向位置 X', y:'纵向位置 Y', size:'字号 / 尺寸', width:'宽度', height:'高度',
  color:'颜色', background:'背景色', font:'字体', align:'水平对齐', anchor:'垂直锚点',
  data:'数据绑定', unit:'单位', fallback:'缺省文本', fit:'适配方式', direction:'方向',
  value:'固定值', min:'最小值', max:'最大值', radius:'圆角半径', points:'顶点坐标（每行 x,y）', precision:'小数位数',
  path:'素材路径', name:'图标名称', x2:'终点 X', y2:'终点 Y',
};
const GRAPH_SELECT_LABELS = {
  palette:{solid:'整圈变色',zones:'三段色带',gradient:'连续渐变'},gauge:GAUGE_STYLES,
  align:{left:'左对齐',center:'居中',right:'右对齐'},
  anchor:{top:'顶部对齐（文字在锚点下方）',bottom:'底部对齐（文字底边贴近锚点）'},
  fit:{cover:'裁剪填满',contain:'等比完整显示',center:'居中原始尺寸',fill:'拉伸填满'},
  direction:{up:'向上',down:'向下',left:'向左',right:'向右'},
};
const GRAPH_DATA_OPTIONS = [
  ['', '不绑定'],
  ['cpu.temp', 'CPU 温度'],
  ['cpu.load', 'CPU 占用率'],
  ['cpu.power', 'CPU 功耗'],
  ['gpu.temp', 'GPU 温度'],
  ['gpu.load', 'GPU 占用率'],
  ['gpu.power', 'GPU 功耗'],
  ['gpu.fan.rpm', 'GPU 风扇转速'],
  ['cpu.fan.rpm', 'CPU 风扇转速'],
  ['sys.fan.rpm', '系统风扇转速'],
  ['pump.rpm', '水泵转速'],
  ['mb.temp', '主板温度'],
  ['gpu.mem.used_mb', 'GPU 显存已用'],
  ['gpu.mem.total_mb', 'GPU 显存总量'],
  ['mem.percent', '内存占用率'],
  ['mem.used_mb', '内存已用'],
  ['mem.total_mb', '内存总量'],
  ['sys.online', '系统遥测在线'],
];
const GRAPH_FONT_OPTIONS = ['title','label_cn','big_cn','latin','latin_small','value','value_small','metric','metric_small'];
const GRAPH_COLOR_KEYS = new Set(['color', 'background','alertColor','midColor','pointerColor']);
const GRAPH_COLOR_PATTERN = /^#[0-9a-fA-F]{6}([0-9a-fA-F]{2})?$/;
const fieldLabel = (key) => GRAPH_FIELD_LABELS[key] || key;
const kindLabel = (kind) => GRAPH_KIND_LABELS[kind] || kind;

function queueGraphEdit(task, property = false) {
  if (property) propertyPending += 1;
  graphPending += 1;
  updateDocumentState();
  graphChain = graphChain.then(task, task).catch(() => {}).finally(() => {
    graphPending -= 1;
    if (property) propertyPending -= 1;
    updateDocumentState();
  });
  return graphChain;
}

function updateBackgroundControls(controlsBusy) {
  if (!backgroundStatus) return;
  const path = backgroundMedia?.path;
  backgroundStatus.textContent = path ? (backgroundMedia.type === 'video' ? '视频：' : '图片：') + path : '未设置';
  backgroundStatus.title = path || '未设置全屏背景';
  const busy = controlsBusy || !openedPath || graphDraftFields.size > 0 || editorView !== 'graph';
  backgroundBrowse.disabled = busy;
  backgroundClear.disabled = busy || !path;
  backgroundAdjust.disabled = busy || !path || backgroundThumbnailPending || backgroundEdit !== null;
  byId('graph-background-adjust-row').hidden = !path;
  backgroundUndoButton.disabled = busy || !backgroundUndo ||
    backgroundUndo.generation !== documentGeneration || backgroundUndo.after !== source.value;
  backgroundUndoButton.title = '只撤销最近的背景操作；如果随后还有其他修改，不会覆盖它们';
}

async function changeBackground(action, node) {
  if (!invoke || fileBusy || documentAction || mediaPickerBusy || graphPending || dragBusy() || !openedPath) return;
  if (graphDraftFields.size) {
    setNotice('请先修正或撤销当前未提交的属性输入，再修改背景。', true);
    return;
  }
  const generation = documentGeneration;
  if (node && (!currentGraphNode(node,generation) || graphSelection !== node.path)) return;
  const previous = source.value;
  const previousSelection = graphSelection;
  const command = action === 'browse' ? COMMAND.graphChooseBackground : COMMAND.graphBackground;
  await queueGraphEdit(async () => {
    try {
      const after = await invoke(command, {path:openedPath,text:previous,nodePath:node?.path ?? null});
      if (after === null || after === previous) return;
      if (generation !== documentGeneration || source.value !== previous || typeof after !== 'string') {
        throw new Error('草稿已变化，未写入背景操作');
      }
      source.value = after;
      if (action === 'promote') {
        graphSelection = null;
      }
      backgroundUndo = {generation, before:previous, after, selection:previousSelection};
      updateDocumentState();
      schedulePreview();
      await refreshGraphModel();
      setNotice(action === 'clear' ? '已取消草稿的全屏背景，可撤销；未应用到屏幕。' :
        '草稿已设置全屏背景，正在更新预览；未应用到屏幕。');
    } catch (error) {
      setNotice('背景未更改：' + errorMessage(error), true);
    }
  });
}

async function undoBackgroundChange() {
  const undo = backgroundUndo;
  if (!undo || backgroundUndoButton.disabled || undo.after !== source.value || undo.generation !== documentGeneration || dragBusy()) return;
  await queueGraphEdit(async () => {
    // Recheck after the queue boundary so no later edit is ever overwritten.
    if (undo.after !== source.value || undo.generation !== documentGeneration || graphDraftFields.size) return;
    source.value = undo.before;
    graphSelection = undo.selection;
    backgroundUndo = null;
    updateDocumentState();
    schedulePreview();
    await refreshGraphModel();
    setNotice('已撤销最近一次背景操作，未应用到屏幕。');
  });
}

function viewMatches(a, b) {
  return a.zoom === b.zoom && a.panX === b.panX && a.panY === b.panY;
}

function backgroundFrameOverflow(edit) {
  const { naturalWidth:w, naturalHeight:h } = edit.image;
  const scale = SIZE / Math.min(w, h) * edit.view.zoom / 100;
  return [Math.max(0, w * scale - SIZE), Math.max(0, h * scale - SIZE)];
}

function redrawBackgroundFrame() {
  const edit = backgroundEdit;
  const ctx = backgroundFrameCanvas.getContext('2d');
  ctx.clearRect(0, 0, SIZE, SIZE);
  if (edit?.image) {
    const [extraX, extraY] = backgroundFrameOverflow(edit);
    const left = -extraX * (1000 + edit.view.panX) / 2000;
    const top = -extraY * (1000 + edit.view.panY) / 2000;
    ctx.save();
    ctx.beginPath();
    ctx.arc(SIZE/2, SIZE/2, SIZE/2, 0, Math.PI * 2);
    ctx.clip();
    ctx.fillStyle = '#000';
    ctx.fillRect(0,0,SIZE,SIZE);
    const [r,g,b,a] = edit.color;
    ctx.fillStyle = 'rgba(' + r + ',' + g + ',' + b + ',' + a/255 + ')';
    ctx.fillRect(0,0,SIZE,SIZE);
    ctx.drawImage(edit.image, left, top, SIZE + extraX, SIZE + extraY);
    ctx.restore();
  }
  backgroundFrameZoom.value = edit?.view.zoom ?? 100;
  byId('background-frame-percent').textContent = backgroundFrameZoom.value + '%';
  backgroundFrameCommit.disabled = !edit?.image || viewMatches(edit.view,edit.original);
  backgroundFrameReset.disabled = !edit?.image || viewMatches(edit.view,DEFAULT_BACKGROUND_VIEW);
  backgroundFrameZoom.disabled = !edit?.image;
}

async function adjustBackgroundFrame() {
  if (!invoke || !openedPath || backgroundAdjust.disabled || backgroundEdit || dragBusy()) return;
  const original = backgroundMedia.view ?? DEFAULT_BACKGROUND_VIEW;
  const edit = {
    openedPath, generation:documentGeneration, text:source.value, selection:graphSelection,
    original, view:{...original}, image:null, color:[0,0,0,255], pointer:null,
  };
  backgroundEdit = edit;
  backgroundThumbnailPending = true;
  backgroundFrameDialog.showModal();
  backgroundFrameStatus.textContent = '正在读取素材…';
  pauseVideoFrames();
  redrawBackgroundFrame();
  updateDocumentState();
  try {
    const result = await invoke(COMMAND.backgroundThumbnail, {path:edit.openedPath,text:edit.text});
    if (backgroundEdit !== edit || !backgroundFrameDialog.open) return;
    const image = new Image();
    image.src = 'data:image/png;base64,' + result.pngBase64;
    await image.decode();
    if (backgroundEdit !== edit || !backgroundFrameDialog.open) return;
    if (image.naturalWidth < 1 || image.naturalWidth > SIZE ||
        image.naturalHeight < 1 || image.naturalHeight > SIZE) throw new Error('取景预览尺寸无效');
    edit.image = image;
    edit.color = Array.isArray(result.color) && result.color.length === 4 ? result.color : edit.color;
    backgroundFrameStatus.textContent = backgroundMedia?.type === 'video'
      ? '视频已定格一帧，退出后恢复播放。' : '画面不会拖出空边。';
    redrawBackgroundFrame();
    backgroundFrameCanvas.focus();
  } catch (error) {
    if (backgroundEdit === edit && backgroundFrameDialog.open) {
      backgroundFrameStatus.textContent = '无法加载取景预览：' + errorMessage(error);
    }
  } finally {
    backgroundThumbnailPending = false;
    updateDocumentState();
  }
}

function endBackgroundPointer(restore = false) {
  const edit = backgroundEdit;
  const drag = edit?.pointer;
  if (!drag) return;
  edit.pointer = null;
  if (restore) edit.view = drag.previous;
  if (backgroundFrameCanvas.hasPointerCapture(drag.id)) backgroundFrameCanvas.releasePointerCapture(drag.id);
  delete backgroundFrameCanvas.dataset.dragging;
  redrawBackgroundFrame();
}

function panBackgroundFrame(edit, previous, dx, dy) {
  const [overflowX, overflowY] = backgroundFrameOverflow(edit);
  const pan = (value, delta, overflow) => overflow > 0
    ? Math.max(-1000, Math.min(1000, Math.round(value - delta * 2000 / overflow))) : 0;
  edit.view = {
    zoom:edit.view.zoom,
    panX:pan(previous.panX,dx,overflowX),
    panY:pan(previous.panY,dy,overflowY),
  };
  redrawBackgroundFrame();
}

function closeBackgroundFraming() {
  endBackgroundPointer();
  backgroundEdit = null;
  backgroundFrameDialog.close();
  updateDocumentState();
  resumeVideoFrames();
}

backgroundAdjust.addEventListener('click', () => { void adjustBackgroundFrame(); });
byId('background-frame-cancel').addEventListener('click', closeBackgroundFraming);
backgroundFrameDialog.addEventListener('cancel', (event) => {
  event.preventDefault();
  closeBackgroundFraming();
});
backgroundFrameCommit.addEventListener('click', () => {
  const edit = backgroundEdit;
  if (!edit?.image || backgroundFrameCommit.disabled) return;
  closeBackgroundFraming();
  if (edit.openedPath !== openedPath || edit.generation !== documentGeneration || edit.text !== source.value) {
    setNotice('草稿已变化，未写入背景取景。',true);
    return;
  }
  void queueGraphEdit(async () => {
    try {
      const after = await invoke(COMMAND.graphBackgroundView,{path:edit.openedPath,text:edit.text,view:edit.view});
      if (edit.openedPath !== openedPath || edit.generation !== documentGeneration || edit.text !== source.value ||
          typeof after !== 'string') throw new Error('草稿已变化，未写入背景取景');
      if (after === edit.text) return;
      source.value = after;
      backgroundUndo = {generation:edit.generation,before:edit.text,after,selection:edit.selection};
      updateDocumentState();
      schedulePreview();
      await refreshGraphModel();
      setNotice('取景已写入草稿；保存布局后再应用到屏幕。');
    } catch (error) {
      setNotice('取景未更改：' + errorMessage(error),true);
    }
  });
});
backgroundFrameReset.addEventListener('click', () => {
  if (!backgroundEdit?.image) return;
  endBackgroundPointer();
  backgroundEdit.view = {...DEFAULT_BACKGROUND_VIEW};
  redrawBackgroundFrame();
});
backgroundFrameZoom.addEventListener('input', () => {
  if (!backgroundEdit?.image) return;
  const zoom = Number(backgroundFrameZoom.value);
  endBackgroundPointer();
  backgroundEdit.view.zoom = zoom;
  panBackgroundFrame(backgroundEdit, backgroundEdit.view, 0, 0);
});
backgroundFrameCanvas.addEventListener('pointerdown', (event) => {
  const edit = backgroundEdit;
  if (!edit?.image || edit.pointer || event.button !== 0) return;
  const rect = backgroundFrameCanvas.getBoundingClientRect();
  const x = (event.clientX - rect.left) / rect.width - .5;
  const y = (event.clientY - rect.top) / rect.height - .5;
  if (x*x + y*y > .25) return;
  edit.pointer = {id:event.pointerId,x:event.clientX,y:event.clientY,previous:{...edit.view}};
  backgroundFrameCanvas.setPointerCapture(event.pointerId);
  backgroundFrameCanvas.focus();
  backgroundFrameCanvas.dataset.dragging = 'true';
  event.preventDefault();
});
backgroundFrameCanvas.addEventListener('pointermove', (event) => {
  const edit = backgroundEdit;
  const drag = edit?.pointer;
  if (!drag || drag.id !== event.pointerId) return;
  const rect = backgroundFrameCanvas.getBoundingClientRect();
  if (rect.width && rect.height) panBackgroundFrame(edit, drag.previous,
    (event.clientX-drag.x)*SIZE/rect.width, (event.clientY-drag.y)*SIZE/rect.height);
});
backgroundFrameCanvas.addEventListener('pointerup', (event) => {
  if (backgroundEdit?.pointer?.id === event.pointerId) endBackgroundPointer();
});
for (const name of ['pointercancel','lostpointercapture']) {
  backgroundFrameCanvas.addEventListener(name, (event) => {
    if (backgroundEdit?.pointer?.id === event.pointerId) endBackgroundPointer(true);
  });
}
backgroundFrameCanvas.addEventListener('keydown', (event) => {
  if (!backgroundEdit?.image || backgroundEdit.pointer) return;
  const offset = {ArrowLeft:[-1,0],ArrowRight:[1,0],ArrowUp:[0,-1],ArrowDown:[0,1]}[event.key];
  if (!Array.isArray(offset)) return;
  event.preventDefault();
  const step = event.shiftKey ? 10 : 2;
  panBackgroundFrame(backgroundEdit,backgroundEdit.view,offset[0]*step,offset[1]*step);
});

backgroundBrowse?.addEventListener('click' , () => { void changeBackground('browse'); });
backgroundClear?.addEventListener('click', () => { void changeBackground('clear'); });
backgroundUndoButton?.addEventListener('click', () => { void undoBackgroundChange(); });

function graphFieldValue(node, key) {
  if (key === 'x' || key === 'y') return node[key];
  return node.fields?.[key] ?? null;
}

function graphFieldGroups(kind) {
  const fields = GRAPH_FIELDS[kind] ?? [];
  const groups = [
    ['传感器',['data','min','max','value','fallback','unit','precision']],
    ['仪表参数',['gauge','startAngle','endAngle','thickness','ticks','scaleLabels','pointerColor']],
    ['阈值与配色',['palette','caution','warning','midColor','alertColor']],
    ['内容', ['text','name','path','labels']],
    ['位置与尺寸', ['x','y','width','height','size','x2','y2','points','radius']],
    ['外观', ['color','background','font','align','anchor','fit','direction']],
  ];
  const used = new Set();
  const result = groups.map(([label, keys]) => {
    const present = fields.filter(key => keys.includes(key));
    present.forEach(key => used.add(key));
    return [label, present];
  }).filter(([, keys]) => keys.length);
  const rest = fields.filter(key => !used.has(key));
  if (rest.length) result.push(['其他', rest]);
  return result;
}

function graphNodeIdentity(node) {
  return JSON.stringify([node.path, node.id, node.kind, node.route ?? []]);
}

function currentGraphNode(node, generation) {
  return generation === documentGeneration && editorView === 'graph' &&
    graphModelNodes.has(graphNodeIdentity(node));
}

// A focused text input may have an uncommitted value. Preview that value through
// the same native renderer without replacing the draft, moving the caret, writing
// a file, or changing the scene sent to the device.
let typedTextPreview = null;
function previewFocusedText(input, field, node, generation) {
  let timer, sequence = 0;
  const forget = () => {
    ++sequence;
    clearTimeout(timer);
    if (typedTextPreview?.input === input) { typedTextPreview = null; draw(); }
  };
  const queue = event => {
    forget();
    const edit = graphDraftFields.get(field);
    if (!invoke || !edit || event.isComposing || composing || edit.pending) return;
    const stamp = sequence, text = source.value, path = openedPath;
    const valid = () => stamp === sequence && !parking && !edit.pending &&
      input.isConnected && document.activeElement === input && !composing &&
      path === openedPath && text === source.value && graphSelection === node.path &&
      graphDraftFields.get(field) === edit && currentGraphNode(node, generation);
    timer = setTimeout(() => {
      void enqueuePreview(async () => {
        if (!valid()) return;
        const next = await invoke(COMMAND.graphUpdate, { path, text, nodePath:node.path, key:'text', value:edit.raw });
        if (!valid() || typeof next !== 'string') return;
        const result = await invoke(COMMAND.preview, { path, text:next, simulation:previewLoad });
        if (!valid() || !result?.pngBase64) return;
        const image = await decodeFrame(result.pngBase64);
        if (valid()) { typedTextPreview = { input, valid, image }; draw(); }
      }).catch(() => { /* Keep the last confirmed frame; regular validation handles errors. */ });
    }, 160);
  };
  input.addEventListener('input', queue);
  input.addEventListener('compositionstart', forget);
  input.addEventListener('compositionend', () => queue({}));
  input.addEventListener('blur', forget);
  input.addEventListener('keydown', event => { if (event.key === 'Escape') forget(); });
}

function bindGraphField(node, key, input) {
  const generation = documentGeneration;
  const renderId = propertyRenderId;
  const field = JSON.stringify([graphNodeIdentity(node), key]);
  const initial = input.value;
  if (graphDraftFields.has(field)) input.value = graphDraftFields.get(field).raw;
  function stage() {
    if (fileBusy || documentAction || dragBusy() || graphPending > propertyPending ||
        renderId !== propertyRenderId || !currentGraphNode(node, generation)) return null;
    const raw = input.value;
    const invalid = input.validity?.badInput === true;
    const previous = graphDraftFields.get(field);
    if (previous?.raw === raw && previous.invalid === invalid) return previous;
    if (!previous?.pending && !invalid && raw === initial) {
      graphDraftFields.delete(field);
      updateDocumentState();
      return null;
    }
    const edit = { field, node, key, raw, invalid, generation };
    graphDraftFields.set(field, edit);
    updateDocumentState();
    return edit;
  }
  input.addEventListener('input', stage);
  if (key === 'text') previewFocusedText(input, field, node, generation);
  function undo() {
    const edit = graphDraftFields.get(field);
    if (!edit || edit.pending || documentAction || mediaPickerBusy || renderId !== propertyRenderId) return false;
    graphDraftFields.delete(field);
    input.value = initial;
    updateDocumentState();
    void refreshGraphModel();
    setNotice('已撤回这项未提交的属性输入');
    return true;
  }
  input.addEventListener('keydown', event => {
    if (event.isComposing || event.keyCode === 229) return;
    if (event.key === 'Escape' && undo()) {
      event.stopPropagation();
      event.preventDefault();
    } else if (key === 'path' && event.key === 'Enter') {
      event.preventDefault();
      const edit = stage();
      if (edit && !edit.error) void commitGraphField(edit);
    }
  });
  input.addEventListener('change', () => {
    const edit = stage();
    if (edit && !edit.error) void commitGraphField(edit);
  });
  stage.undo = undo;
  stage.field = field;
  return stage;
}

async function chooseGraphMedia(node, generation) {
  if (!invoke || fileBusy || documentAction || mediaPickerBusy || graphPending > propertyPending ||
      dragBusy() || !currentGraphNode(node, generation) || graphSelection !== node.path) return;
  mediaPickerBusy = true;
  updateDocumentState();
  let relative;
  let text;
  try {
    // Clicking Browse blurs the text field. Wait for that property edit to
    // settle before opening the picker, even if the invalid value is rejected.
    await graphChain;
    if (!currentGraphNode(node, generation) || graphSelection !== node.path) return;
    text = source.value;
    relative = await invoke(COMMAND.graphChooseMedia, {path: openedPath, text, nodePath: node.path});
  } catch (error) {
    setNotice('素材未导入：' + errorMessage(error), true);
  } finally {
    mediaPickerBusy = false;
    updateDocumentState();
  }
  if (!relative) return; // Cancelling never changes the path or draft.
  if (!currentGraphNode(node, generation) || graphSelection !== node.path || source.value !== text) {
    setNotice('编辑位置已变化，素材未填入当前草稿。请回到目标元素重新选择。', true);
    return;
  }
  const current = graphProperties.querySelector('[data-graph-key="path"]');
  if (!current || !current.mediaField) return;
  current.value = relative;
  const edit = current.mediaField();
  if (edit && await commitGraphField(edit)) {
    setNotice('已导入 ' + relative + '，正在更新草稿预览，未应用到屏幕。');
  }
}

// Ctrl+S and tray actions can arrive without blurring the inspector input.
async function withDocumentAction(task, { allowDiscard = false } = {}) {
  if (!invoke || fileBusy || documentAction || mediaPickerBusy || dragBusy() || graphPending > propertyPending ||
      discardDialog.open) return;
  const generation = documentGeneration;
  const focusedKey = document.activeElement?.dataset.graphKey;
  documentAction = true;
  updateDocumentState();
  try {
    for (const edit of graphDraftFields.values()) {
      if (!allowDiscard || !edit.error) void commitGraphField(edit);
    }
    await graphChain;
    if (graphDraftFields.size && !allowDiscard) {
      const problem = [...graphDraftFields.values()].find(edit => edit.error)?.error ?? '有属性未写入草稿';
      setNotice('未保存。' + problem + '（修正后重试，或按 Esc 撤回属性输入。）', true);
      return;
    }
    return await task();
  } finally {
    documentAction = false;
    updateDocumentState();
    if (focusedKey && documentGeneration === generation && document.activeElement === document.body) {
      [...graphProperties.querySelectorAll('[data-graph-key]')]
        .find(input => input.dataset.graphKey === focusedKey)?.focus({ preventScroll: true });
    }
  }
}

function renderGraphProperties(node) {
  propertyRenderId += 1;
  const focused = document.activeElement;
  const focusedKey = focused?.dataset.graphKey;
  const focusedColor = focused?.dataset.graphColor;
  const restoreFocus = graphProperties.dataset.nodePath === node?.path;
  graphProperties.replaceChildren();
  graphLayerActions.replaceChildren();
  const generation = documentGeneration;
  graphLayerActions.hidden = !node;
  graphProperties.dataset.nodePath = node?.path ?? '';
  if (!node) {
    const p = document.createElement('p'); p.className = 'secondary'; p.textContent = '选择一个元素以编辑属性'; graphProperties.append(p); return;
  }
  const title = document.createElement('div'); title.className = 'graph-property-title';
  const name = document.createElement('strong'); name.className = 'graph-property-name'; name.textContent = node.id;
  const kind = document.createElement('span'); kind.className = 'state'; kind.textContent = node.fields?.gauge ? '仪表' : kindLabel(node.kind);
  title.append(name, kind); graphProperties.append(title);
  const layerCaption = document.createElement('p'); layerCaption.className = 'eyebrow'; layerCaption.textContent = '同级排序';
  const layers = document.createElement('div'); layers.className = 'graph-layer-actions';
  const canReorder = !node.path.startsWith('$.fragments');
  for (const [direction, label] of [['top','置顶'],['up','上移'],['down','下移'],['bottom','置底']]) {
    const button = document.createElement('button'); button.type = 'button'; button.textContent = label;
    button.disabled = !canReorder || graphReorderTarget(node, direction) === node.index;
    button.title = canReorder ? '调整该元素在同一个父级内的绘制顺序' : '共享片段定义请在 JSONC 中调整顺序';
    button.addEventListener('click', () => { if (currentGraphNode(node, generation)) void reorderGraphNode(node, direction); });
    layers.append(button);
  }
  graphLayerActions.append(layerCaption, layers);
  for (const [groupLabel, keys] of graphFieldGroups(node.fields?.gauge ? 'gauge' : node.kind)) {
  const group = document.createElement('section'); group.className = 'graph-property-group';
  const heading = document.createElement('h3'); heading.className = 'graph-field-group'; heading.textContent = groupLabel;
  group.append(heading);
  for (const key of keys) {
    if (node.fields?.gauge==='bars' && ['startAngle','endAngle','scaleLabels'].includes(key)) continue;
    const row = document.createElement('label');
    if(key==='pointerColor' && node.fields?.gauge!=='needle')continue;
    if (['text', 'path', 'data', 'font', 'color', 'background', 'points','midColor','pointerColor','alertColor','palette'].includes(key)) {
      row.className = 'graph-property-wide';
    }
    const caption = document.createElement('span'); caption.textContent = key==='fallback' && node.kind==='progress' ? '缺省值' : fieldLabel(key); row.append(caption);
    const value = graphFieldValue(node,key);
    if (GRAPH_COLOR_KEYS.has(key)) {
      const wrap = document.createElement('div'); wrap.className = 'color-field';
      const picker = document.createElement('input'); picker.type='color'; picker.className='color-swatch'; picker.setAttribute('aria-label', `选择${fieldLabel(key)}`); picker.dataset.graphColor = key;
      const text = document.createElement('input'); text.type='text'; text.placeholder='#RRGGBB 或 #RRGGBBAA'; text.spellcheck=false;
      text.dataset.graphKey = key;
      const current = typeof value === 'string' ? value : '';
      text.value = current;
      const stage = bindGraphField(node, key, text);
      picker.value = GRAPH_COLOR_PATTERN.test(text.value) ? text.value.slice(0,7) : '#000000';
      picker.addEventListener('input', () => { text.value = picker.value.toUpperCase(); stage(); });
      picker.addEventListener('change', () => {
        text.value = picker.value.toUpperCase();
        const edit = stage();
        if (edit && !edit.error) void commitGraphField(edit);
      });
      text.addEventListener('input', () => { if (/^#[0-9a-fA-F]{6}$/.test(text.value)) picker.value = text.value; });
      wrap.append(picker, text); row.append(wrap); group.append(row);
      continue;
    }
    let input;
    if (key === 'data') {
      input = document.createElement('select');
      const options = GRAPH_DATA_OPTIONS.filter(([key])=>node.kind==='text'||key!=='sys.online');
      for(const sensor of catalogReport?.sensors||[]){
        options.push(['lhm.'+sensor.id,sensor.hardware+' · '+sensor.name+' ('+sensor.kind+')']);
      }
      const hints={'cpu.power':'0–250 W','gpu.power':'0–450 W','pump.rpm':'0–4000 RPM'};
      const hint=document.createElement('small');hint.className='binding-hint';
      const updateHint=()=>{
        const data=input.value;
        hint.textContent=!data?'未绑定 · 使用固定内容':data.startsWith('lhm.')?'硬件目录 · 不参与模拟':
          data+'  ·  '+(hints[data]||(data.endsWith('rpm')?'0–3000 RPM':data.endsWith('temp')?'0–100 °C':
          data.endsWith('_mb')?'MB':data==='sys.online'?'在线状态':'0–100 %'));
      };
      const signal=document.createElement('small');
      signal.className='binding-signal';
      signal.dataset.binding=String(value??'');
      input.addEventListener('change',()=>{
        signal.dataset.binding=input.value;
        showBindingSignal(signal);
      });
      queueMicrotask(()=>showBindingSignal(signal));
      row.append(signal);
      row.append(hint);input.addEventListener('change',updateHint);
      queueMicrotask(updateHint);
      const current = value == null ? '' : String(value);
      if (current && !options.some(([optionValue]) => optionValue === current)) {
        options.push([current, `当前值：${current}`]);
      }
      for (const [optionValue, optionLabel] of options) {
        const option = document.createElement('option'); option.value = optionValue; option.textContent = optionLabel; input.append(option);
      }
      input.value = current;
    } else if (key === 'font') {
      input = document.createElement('select');
      const current = value == null ? '' : String(value);
      const options = GRAPH_FONT_OPTIONS.slice();
      if (current && !options.includes(current)) options.push(current);
      for (const font of options) { const option = document.createElement('option'); option.value = font; option.textContent = font; input.append(option); }
      if (!current) { const option = document.createElement('option'); option.value = ''; option.textContent = '默认字体'; input.append(option); }
      input.value = current;
    } else if (GRAPH_SELECT[key]) {
      input = document.createElement('select');
      for (const choice of GRAPH_SELECT[key]) { const option = document.createElement('option'); option.value=choice; option.textContent = GRAPH_SELECT_LABELS[key]?.[choice] || choice; input.append(option); }
    } else if (key === 'text' || key === 'path' || key === 'data' || key === 'unit' || key === 'fallback' || key === 'name') {
      input = document.createElement('input'); input.type='text';
    } else if (key === 'points') {
      input = document.createElement('textarea');
    } else {
      input = document.createElement('input'); input.type='number';
      input.step = key === 'precision' ? '1' : 'any';
      if (key === 'precision') { input.min = '0'; input.max = '6'; }
    }
    input.dataset.graphKey = key;
    if (key === 'points') input.value = Array.isArray(value) ? value.map(p=>p.join(',')).join('\n') : '';
    else input.value = value == null ? '' : String(value);
    const stage = bindGraphField(node, key, input);
    if(key==='caution')input.placeholder='自动';
    if(key==='scaleLabels')input.title='0 关闭数字刻度，1–10 设置分区数';
    const ranges={scaleLabels:[0,10],startAngle:[-180,165],endAngle:[-165,180],ticks:[8,120],thickness:[1,48]};
    if (node.fields?.gauge && ranges[key]) {
      const slider=document.createElement('input');
      slider.type='range'; [slider.min,slider.max]=ranges[key]; slider.value=input.value;
      slider.setAttribute('aria-label',fieldLabel(key)+'滑块');
      slider.oninput=()=>{input.value=slider.value;stage();};
      slider.onchange=()=>input.dispatchEvent(new Event('change'));
      input.addEventListener('input',()=>{slider.value=input.value;});
      row.append(slider);
    }
    row.append(input); group.append(row);
    if (key === 'path' && ['image', 'video'].includes(node.kind)) {
      input.mediaField = stage;
      input.spellcheck = false;
      input.title = '手填请使用相对于当前布局文件的路径。按 Enter 更新预览。';
      const actions = document.createElement('div');
      actions.className = 'graph-media-actions';
      const pick = document.createElement('button');
      pick.type = 'button';
      pick.dataset.graphMediaBrowse = '';
      pick.textContent = '浏览素材…';
      pick.title = '打开 Windows 文件选择器并把选中素材复制到此布局旁';
      pick.addEventListener('click', () => { void chooseGraphMedia(node, generation); });
      const undo = document.createElement('button');
      undo.type = 'button';
      undo.textContent = '撤销输入';
      undo.dataset.graphPathUndo = stage.field;
      undo.title = '只恢复这一个路径框的上一个有效值，不回退别的草稿';
      const pending = graphDraftFields.get(stage.field);
      undo.disabled = !pending || pending.pending;
      // A pointer undo need not blur the text and start a conflicting commit.
      undo.addEventListener('mousedown', event => event.preventDefault());
      undo.addEventListener('click', () => { stage.undo(); });
      actions.append(pick, undo);
      row.after(actions);
    }
  }
    graphProperties.append(group);
  }
  if (node.fields?.gauge) {
    const help=document.createElement('p');
    help.className='secondary';
    help.textContent='有采样时使用绑定值，否则使用固定值或缺省值。阈值按原始读数判断。';
    graphProperties.prepend(help);
  }
  if (['image','video'].includes(node.kind) && !node.path.startsWith('$.fragments')) {
    const promote = document.createElement('button');
    promote.type = 'button'; promote.className = 'graph-background-promote';
    promote.textContent = '设为背景';
    promote.title = '从普通图层移入唯一的全屏背景，取代原背景；可撤销';
    promote.addEventListener('click', () => { if (currentGraphNode(node,generation)) void changeBackground('promote',node); });
    graphProperties.append(promote);
  }
  const remove = document.createElement('button'); remove.type='button'; remove.className='graph-remove'; remove.textContent='删除元素';
  remove.disabled = node.path.startsWith('$.fragments');
  remove.title = remove.disabled ? '共享片段定义被多个实例引用，请在 JSONC 中编辑' : '';
  remove.addEventListener('click', () => { if (currentGraphNode(node, generation)) void deleteGraphNode(node); }); graphProperties.append(remove);
  if (restoreFocus && (focusedKey || focusedColor)) {
    const controls = graphProperties.querySelectorAll('[data-graph-key], [data-graph-color]');
    const replacement = [...controls].find(input =>
      focusedKey ? input.dataset.graphKey === focusedKey : input.dataset.graphColor === focusedColor);
    replacement?.focus({ preventScroll: true });
  }
}

const LAYER_GLYPHS = { text: 'T', rect: '▭', polygon: '◇', image: '▧', video: '▷', progress: '▰', line: '╱', arrow: '↗', icon: '✦', group: '▱', fragment: '◫' };

async function refreshGraphModel() {
  const ticket = ++graphRevision;
  const generation = documentGeneration;
  const text = source.value;
  const isCurrent = () => ticket === graphRevision && generation === documentGeneration &&
    text === source.value && editorView === 'graph';
  try {
    const model = await invoke(COMMAND.graphModel, { text });
    if (!isCurrent()) return;
    graphModelNodes = new Set(model.nodes.map(graphNodeIdentity));
    backgroundMedia = model.backgroundMedia ?? null;
    updateBackgroundControls(fileBusy || documentAction || mediaPickerBusy || graphPending > 0);
    const focusPath = document.activeElement?.dataset.nodePath;
    const selected = model.nodes.find(node => node.path === graphSelection) ?? model.nodes[0] ?? null;
    graphSelection = selected?.path ?? null;
    graphNodes.replaceChildren();
    let selectedButton = null;
    for (const node of model.nodes) {
      const li = document.createElement('li');
      const button = document.createElement('button'); button.type='button';
      button.style.paddingInlineStart = `${8 + Math.min(node.depth, 6) * 11}px`;
      button.dataset.nodePath = node.path;
      button.setAttribute('aria-pressed', String(graphSelection === node.path));
      button.title = `${kindLabel(node.kind)} · ${node.id}`;
      button.setAttribute('aria-label', button.title);
      const glyph = document.createElement('span');
      glyph.className = 'layer-glyph';
      glyph.setAttribute('aria-hidden', 'true');
      glyph.textContent = LAYER_GLYPHS[node.kind] || '○';
      const name = document.createElement('span');
      name.className = 'layer-name';
      name.textContent = node.id;
      button.append(glyph, name);
      if (focusPath === node.path) selectedButton = button;
      button.addEventListener('click', event => {
        if (!currentGraphNode(node, generation)) return;
        if (!window.studio?.pick(node, event)) void selectGraphNode(node);
      });
      li.append(button); graphNodes.append(li);
    }
    renderGraphProperties(selected);
    graphSummary.dataset.invalid = model.diagnostics.length ? 'yes' : '';
    window.studio?.layers(model.nodes, text);
    selectedButton?.focus({ preventScroll: true });
    graphSummary.textContent = model.diagnostics.length ? `有 ${model.diagnostics.length} 项校验问题；修正 JSONC 后可继续图形编辑` : `${model.nodes.length} 个元素 · 拖动仅修改草稿`;
    if (!model.diagnostics.length) window.studio?.filter();
    graphAddButton.disabled = model.diagnostics.length > 0 || fileBusy || documentAction || graphDraftFields.size > 0 || graphPending > 0;
  } catch (error) {
    if (!isCurrent()) return;
    graphModelNodes.clear();
    backgroundMedia = null;
    updateBackgroundControls(true);
    graphNodes.replaceChildren(); window.studio?.layers([]); renderGraphProperties(null);
    graphSummary.textContent = `图形模型不可用 · ${errorMessage(error)}`;
    graphAddButton.disabled = true;
  }
}

async function selectGraphNode(node) {
  const generation = documentGeneration;
  graphSelection = node.path;
  await refreshGraphModel();
  if(node.kind==='group' && graphSelection===node.path){
    hitStatus.textContent='已选中分组 · '+node.id;
    return;
  }
  if (invoke && currentGraphNode(node, generation) && graphSelection === node.path) await hitTest(cursor, false, node.path, Array.isArray(node.route) ? node.route : []);
}

async function applyGraphEdit(command, args, selection, refresh = true) {
  const path = openedPath;
  const generation = documentGeneration;
  const text = source.value;
  const next = await invoke(command, { ...args, text, path });
  if (generation !== documentGeneration || source.value !== text) {
    throw new Error('草稿已变化，本次图形修改未写入，请重试');
  }
  source.value = next;
  if (selection !== undefined) graphSelection = selection;
  updateDocumentState();
  schedulePreview();
  if (refresh) await refreshGraphModel();
}

function parseGraphField(key, raw, invalid) {
  if (invalid) throw new Error(key === 'precision' ? '小数位数必须是 0–6 的整数' : fieldLabel(key) + '必须是有限数字');
  if (raw === '') return ['text','path','name'].includes(key) ? raw : null;
  if (key === 'precision') {
    if (!/^[0-6]$/.test(raw)) throw new Error('小数位数必须是 0–6 的整数；留空恢复默认');
    return Number(raw);
  }
  if (['x','y','width','height','size','x2','y2','value','min','max','radius','ticks','thickness','startAngle','endAngle','warning','caution','scaleLabels'].includes(key)) {
    const value = Number(raw);
    if (!Number.isFinite(value)) throw new Error(fieldLabel(key) + '必须是有限数字');
    return value;
  }
  if (key === 'points') {
    const points = raw.split(/\r?\n/).map(s=>s.trim()).filter(Boolean).map(s=>s.split(',').map(Number));
    if (points.some(p=>p.length!==2 || p.some(v=>!Number.isFinite(v)))) throw new Error('顶点坐标每行输入 x,y 两个数字');
    return points;
  }
  if (GRAPH_COLOR_KEYS.has(key) && !GRAPH_COLOR_PATTERN.test(raw)) {
    throw new Error(fieldLabel(key) + '需要 #RRGGBB 或 #RRGGBBAA 格式的颜色');
  }
  return raw;
}

function commitGraphField(edit) {
  if (edit.pending || graphDraftFields.get(edit.field) !== edit) return;
  const { node, key, generation } = edit;
  if (!currentGraphNode(node, generation)) return;
  let value;
  try {
    value = parseGraphField(key, edit.raw, edit.invalid);
    if(key==='fallback' && node.kind==='progress' && value!==null){
      value=Number(value);
      if(!Number.isFinite(value))throw new Error('进度条缺省值必须是数字');
    }
  } catch (error) {
    edit.error = errorMessage(error);
    setNotice(edit.error, true);
    return;
  }
  edit.error = null;
  edit.pending = true;
  return queueGraphEdit(async () => {
    try {
      if (!currentGraphNode(node, generation)) throw new Error('文档或元素已切换，请重新选择再试');
      await applyGraphEdit(COMMAND.graphUpdate, { nodePath: node.path, key, value }, undefined, false);
      if (graphDraftFields.get(edit.field) === edit) graphDraftFields.delete(edit.field);
      updateDocumentState();
      setNotice(node.id + ' / ' + fieldLabel(key) + (value == null ? ' 已清除' : ' 已更新为未保存草稿'));
      await refreshGraphModel();
      return true;
    } catch (error) {
      const help = key === 'path' ? '。请选择本地素材，或填写相对于当前布局文件的路径；可撤销本次输入。' : '';
      edit.error = '图形属性更新失败：' + errorMessage(error) + help;
      setNotice(edit.error, true);
      return false;
    } finally {
      edit.pending = false;
    }
  }, true);
}

async function deleteGraphNode(node) {
  if (fileBusy || documentAction || mediaPickerBusy || graphPending > propertyPending || dragBusy()) return;
  const generation = documentGeneration;
  const identity = graphNodeIdentity(node);
  const isTargetPath = (edit) => edit.key === 'path' && graphNodeIdentity(edit.node) === identity;
  const hasOtherUnsafeDraft = () => [...graphDraftFields.values()].some(edit => !isTargetPath(edit) && !edit.pending);
  if (hasOtherUnsafeDraft()) {
    setNotice('仍有其他未提交的属性输入。请先修正或撤销，再删除元素。', true);
    return;
  }
  const ownDraft = [...graphDraftFields.values()].some(isTargetPath);
  if (!confirm('删除元素 ' + node.id + '？' + (ownDraft ? '此元素未提交的路径输入也会撤回。' : ''))) return;
  await queueGraphEdit(async () => {
    try {
      if (!currentGraphNode(node, generation) || graphSelection !== node.path) {
        throw new Error('文档或选中元素已变化，请重新选择');
      }
      // The click may have caused blur and queued a path update first. It is
      // safe to discard only the input belonging to the explicitly deleted
      // element, and only after Rust has accepted the deletion in this draft.
      if (hasOtherUnsafeDraft()) throw new Error('仍有其他未提交的属性输入，请先修正或撤销');
      await applyGraphEdit(COMMAND.graphDelete, {nodePath: node.path}, null, false);
      for (const [key, edit] of graphDraftFields) if (isTargetPath(edit)) graphDraftFields.delete(key);
      updateDocumentState();
      setNotice(node.id + ' 已从草稿删除，未应用到屏幕。');
      await refreshGraphModel();
    } catch (error) {
      setNotice('无法删除：' + errorMessage(error), true);
      await refreshGraphModel();
    }
  });
}

// Later siblings paint over earlier ones, so visual "up" increases the index.
function graphReorderTarget(node, direction) {
  if (direction === 'top') return node.siblings - 1;
  if (direction === 'bottom') return 0;
  if (direction === 'up') return Math.min(node.siblings - 1, node.index + 1);
  return Math.max(0, node.index - 1);
}

async function reorderGraphNode(node, direction) {
  if (fileBusy || documentAction || graphDraftFields.size || graphPending > 0 || dragBusy()) return;
  const nodePath = node.path;
  const nodeId = node.id;
  await queueGraphEdit(async () => {
    try {
      const targetIndex = graphReorderTarget(node, direction);
      const newPath = nodePath.replace(/\[\d+\]$/, `[${targetIndex}]`);
      await applyGraphEdit(COMMAND.graphReorder, { nodePath, direction }, newPath);
      setNotice(`${nodeId} · 图层顺序已调整，尚未保存`);
    } catch (error) {
      setNotice(`调整图层顺序失败 · ${errorMessage(error)}`, true);
      await refreshGraphModel();
    }
  });
}

async function addGraphNode() {
  if (fileBusy || documentAction || graphDraftFields.size || graphPending > 0 || dragBusy()) return;
  const kind = graphAddType.value;
  if (kind==='gauge') return window.studio?.gallery();
  await queueGraphEdit(async () => {
    try {
      await applyGraphEdit(COMMAND.graphAdd, { kind });
      setNotice('元素已添加到未保存草稿');
    } catch(error){setNotice(`添加元素失败 · ${errorMessage(error)}`,true);}
  });
}

function setEditorView(view) {
  if (view === editorView || graphPending > 0 || documentAction || mediaPickerBusy || (view === 'jsonc' && graphDraftFields.size)) return;
  editorView = view;
  updateDocumentState();
  if (view === 'graph') void refreshGraphModel();
  else { graphRevision++; source.focus(); }
}

function setNotice(text, error = false) {
  notice.textContent = text;
  notice.dataset.kind = error ? 'error' : 'info';
}

function errorMessage(error) {
  if (typeof error === 'string') return error;
  return typeof error?.message === 'string' ? error.message : '后端返回未知错误';
}

function validRange(range, text) {
  return Number.isInteger(range?.start) && Number.isInteger(range?.end) &&
    range.start >= 0 && range.end >= range.start && range.end <= text.length;
}

function locationAt(text, offset) {
  const before = text.slice(0, offset);
  const lineStart = before.lastIndexOf('\n') + 1;
  return { line: before.split('\n').length, column: offset - lineStart + 1, lineStart };
}

function selectSource(range, text) {
  if (text !== source.value || !validRange(range, text)) return;
  const { line, lineStart } = locationAt(text, range.start);
  const style = getComputedStyle(source);
  const lineHeight = parseFloat(style.lineHeight);
  const y = parseFloat(style.paddingTop) + (line - 1) * lineHeight;
  const prefix = text.slice(lineStart, range.start);
  source.focus({ preventScroll: true });
  source.setSelectionRange(range.start, range.end);
  if (y < source.scrollTop || y + lineHeight > source.scrollTop + source.clientHeight) {
    source.scrollTop = Math.max(0, y - source.clientHeight / 3);
  }
  ctx.save();
  ctx.font = `${style.fontSize} ${style.fontFamily}`;
  const tabWidth = ctx.measureText(' ').width * parseFloat(style.tabSize);
  let x = 0;
  prefix.split('\t').forEach((part, i) => {
    if (i && tabWidth > 0) x = (Math.floor(x / tabWidth) + 1) * tabWidth;
    x += ctx.measureText(part).width;
  });
  ctx.restore();
  x += parseFloat(style.paddingLeft);
  if (x < source.scrollLeft || x + 12 > source.scrollLeft + source.clientWidth) {
    source.scrollLeft = Math.max(0, x - source.clientWidth / 3);
  }
}

function clearDiagnostics(summary) {
  diagnosticList.replaceChildren();
  diagnosticSummary.textContent = summary;
  diagnosticSummary.dataset.kind = 'idle';
}

function showDiagnostics(diagnostics, text) {
  const labels = { error: '错误', warning: '警告', info: '提示' };
  clearDiagnostics(diagnostics.length ? `${diagnostics.length} 条` : '未发现问题');
  diagnosticSummary.dataset.kind = diagnostics.some(d => d.severity === 'error') ? 'error' :
    (diagnostics.length ? 'warning' : 'ok');
  for (const diagnostic of diagnostics) {
    const severity = Object.hasOwn(labels, diagnostic?.severity) ? diagnostic.severity : 'info';
    const range = diagnostic?.range;
    const hasRange = validRange(range, text);
    const item = document.createElement('li');
    const label = document.createElement(hasRange ? 'button' : 'span');
    let position = '';
    if (hasRange) {
      const { line, column } = locationAt(text, range.start);
      position = ` · ${line}:${column}`;
      label.type = 'button';
      label.addEventListener('click', () => {
        if (editorView !== 'jsonc') setEditorView('jsonc');
        if (editorView === 'jsonc') selectSource(range, text);
      });
    }
    label.dataset.severity = severity;
    label.textContent = `${labels[severity]}${position} · ${diagnostic?.message ?? '未知诊断'}`;
    item.append(label);
    diagnosticList.append(item);
  }
}

function validBounds(bounds) {
  return bounds && [bounds.x, bounds.y, bounds.width, bounds.height].every(Number.isFinite) &&
    bounds.width > 0 && bounds.height > 0;
}

function draw() {
  ctx.fillStyle = '#080a0c';
  ctx.fillRect(0, 0, SIZE, SIZE);
  if (frame) ctx.drawImage(typedTextPreview?.valid() ? typedTextPreview.image : frame.image, 0, 0, SIZE, SIZE);

  if (safeToggle.checked) {
    const area = frame?.safeArea ?? DEFAULT_SAFE_AREA;
    ctx.save();
    ctx.beginPath();
    if (area.shape === 'roundedRect') {
      const radius = Number.isFinite(area.radius) ? area.radius : 0;
      const clampedRadius = Math.max(0, Math.min(radius, area.width / 2, area.height / 2));
      ctx.roundRect(area.x, area.y, area.width, area.height, clampedRadius);
    } else {
      ctx.ellipse(area.x + area.width / 2, area.y + area.height / 2,
        area.width / 2, area.height / 2, 0, 0, Math.PI * 2);
    }
    ctx.setLineDash([6, 5]);
    ctx.strokeStyle = '#10242f';
    ctx.lineWidth = 4;
    ctx.stroke();
    ctx.strokeStyle = '#9bdfdb';
    ctx.lineWidth = 1.5;
    ctx.stroke();
    ctx.restore();
  }

  if (marker) {
    const { point, runs } = marker;
    const live = validBounds(dragState?.liveBounds) ? dragState.liveBounds : dragBounds(dragState);
    const bounds = live ?? marker.bounds;
    ctx.save();
    ctx.strokeStyle = '#ffd778';
    ctx.fillStyle = '#ffd77830';
    ctx.shadowColor = '#000';
    ctx.shadowBlur = 3;
    ctx.lineWidth = 2;
    if (Array.isArray(runs) && !live) {
      ctx.fillStyle = '#ffd77888';
      for (const run of runs) {
        if (Number.isInteger(run.y) && Number.isInteger(run.xStart) && Number.isInteger(run.xEnd) && run.y >= 0 && run.y < SIZE && run.xStart >= 0 && run.xEnd <= SIZE && run.xEnd > run.xStart) {
          ctx.fillRect(run.xStart, run.y, run.xEnd - run.xStart, 1);
        }
      }
    }
    if (validBounds(bounds)) {
      ctx.strokeStyle = selectionPinned && marker.resizable ? '#ffb900' : '#ffd778';
      ctx.fillStyle = selectionPinned && marker.resizable ? '#ffc74248' : '#ffd77830';
      ctx.fillRect(bounds.x, bounds.y, bounds.width, bounds.height);
      ctx.strokeRect(bounds.x, bounds.y, bounds.width, bounds.height);
      if (marker.resizable) {
        const handle = resizeHandleRect(bounds);
        ctx.fillStyle = selectionPinned ? '#ffb900' : '#ffd778';
        ctx.beginPath();
        ctx.moveTo(handle.cx, handle.y);
        ctx.lineTo(handle.x + handle.width, handle.cy);
        ctx.lineTo(handle.cx, handle.y + handle.height);
        ctx.lineTo(handle.x, handle.cy);
        ctx.closePath();
        ctx.fill();
        ctx.strokeStyle = '#241a00';
        ctx.lineWidth = 2;
        ctx.stroke();
      }
    } else {
      ctx.beginPath();
      ctx.arc(point.x + 0.5, point.y + 0.5, 6, 0, Math.PI * 2);
      ctx.stroke();
    }
    ctx.restore();
  }

  window.studio?.outline();
  if (keyboardCursor) {
    ctx.save();
    ctx.strokeStyle = '#ffffff';
    ctx.shadowColor = '#000';
    ctx.shadowBlur = 4;
    ctx.beginPath();
    ctx.moveTo(cursor.x - 7, cursor.y + 0.5);
    ctx.lineTo(cursor.x + 8, cursor.y + 0.5);
    ctx.moveTo(cursor.x + 0.5, cursor.y - 7);
    ctx.lineTo(cursor.x + 0.5, cursor.y + 8);
    ctx.stroke();
    ctx.restore();
  }
}

async function decodeFrame(base64) {
  if (typeof base64 !== 'string' || !base64) throw new Error('预览未返回 PNG');
  const image = new Image();
  image.src = `data:image/png;base64,${base64}`;
  await image.decode();
  if (image.naturalWidth !== SIZE || image.naturalHeight !== SIZE) {
    throw new Error('预览尺寸应为 480 × 480');
  }
  return image;
}

function setPreviewStatus(text, kind = '') {
  if (previewStatus.textContent !== text) previewStatus.textContent = text;
  previewStatus.dataset.kind = kind;
  previewStatus.title = text;
}

let videoPlayback = null;
let videoFrameInFlight = false;

function pauseVideoFrames() {
  clearInterval(videoTimer);
  videoTimer = undefined;
}

function stopVideoFrames() {
  pauseVideoFrames();
  videoPlayback = null;
}

function startVideoFrames(text, ticket, path) {
  stopVideoFrames();
  videoPlayback = { text, ticket, path };
  resumeVideoFrames();
}

function resumeVideoFrames() {
  if (!invoke || !videoPlayback || backgroundEdit || document.visibilityState === 'hidden' || videoTimer !== undefined) return;
  const { text, ticket, path } = videoPlayback;
  const timer = setInterval(async () => {
    if (videoFrameInFlight || timer !== videoTimer || document.visibilityState === 'hidden') return;
    if (ticket !== revision || !frame) { stopVideoFrames(); return; }
    if (dragBusy()) return;
    videoFrameInFlight = true;
    try {
      const base64 = await invoke(COMMAND.previewFrame, { path, text });
      if (ticket !== revision || timer !== videoTimer || dragBusy()) return;
      const image = await decodeFrame(base64);
      if (ticket !== revision || timer !== videoTimer || dragBusy()) return;
      frame = { ...frame, image };
      draw();
    } catch (error) {
      if (ticket !== revision || timer !== videoTimer) return;
      stopVideoFrames();
      setPreviewStatus('视频预览失败，保留上次画面', 'error');
      showDiagnostics([{ severity: 'error', message: errorMessage(error) }], text);
    } finally { videoFrameInFlight = false; }
  }, 100);
  videoTimer = timer;
}

document.addEventListener('visibilitychange', () => {
  if (document.visibilityState === 'hidden') {
    // An already-started read may complete; its old timer token cannot paint.
    pauseVideoFrames();
  } else {
    resumeVideoFrames();
    void refreshLivePreview();
  }
});

function enqueuePreview(task) {
  previewWork += 1;
  const run = previewTail.then(task);
  previewTail = run.catch(() => {});
  return run.finally(() => { previewWork -= 1; });
}

async function renderPreview(text, ticket, path) {
  if (ticket !== revision || parking) return;
  const waiting = setTimeout(() => {
    if (ticket === revision) setPreviewStatus('正在渲染…');
  }, 260);
  try {
    const result = await invoke(COMMAND.preview, { path, text, simulation:previewLoad });
    if (ticket !== revision) return;
    if (!Array.isArray(result?.diagnostics)) throw new Error('预览响应缺少诊断列表');
    if (result.pngBase64 == null) {
      stopVideoFrames();
      if (!result.diagnostics.length) throw new Error('预览响应中没有画面');
      const missing = result.diagnostics.some(d => d.severity === 'warning');
      setPreviewStatus(missing ? (frame ? '素材暂不可用，显示上次有效预览' : '素材暂不可用 · 可保存草稿，不能应用') :
        (frame ? '当前配置没有可用画面，显示上次有效预览' : '当前配置没有可用画面'), missing ? 'warning' : 'error');
      showDiagnostics(result.diagnostics, text);
      return;
    }
    const image = await decodeFrame(result.pngBase64);
    if (ticket !== revision) return;
    frame = { image, revision: ticket, safeArea: validBounds(result.safeArea) ? result.safeArea : DEFAULT_SAFE_AREA };
    setPreviewStatus(isDirty() ? '草稿预览 · 尚未写入文件' : '预览已更新');
    showDiagnostics(result.diagnostics, text);
    livePreviewHadError = false;
    draw();
    window.studio?.loadTargets(text,ticket);
    window.studio?.measure();
    if (result.hasVideo) startVideoFrames(text, ticket, path);
  } catch (error) {
    if (ticket !== revision) return;
    stopVideoFrames();
    setPreviewStatus(frame ? '预览失败，显示上次有效预览' : '预览失败', 'error');
    showDiagnostics([{ severity: 'error', message: errorMessage(error) }], text);
  } finally { clearTimeout(waiting); }
}

async function retainPreviewSelection(old, path, ticket, text, quietly = false) {
  if (!old || !path || frame?.revision !== ticket) return;
  // Do not let an async answer re-select an object after the user clicked another one.
  const request = hitRequest;
  const current = () => ticket === revision && request === hitRequest && marker === old && !dragBusy();
  if (!current()) return;
  try {
    const result = await invoke(COMMAND.hit, {
      text, ...old.point, layer: old.layer ?? 0, nodePath: path, route: old.route ?? [],
    });
    if (!current() || !result || result.nodePath !== path) return;
    marker = {
      bounds: result.bounds, runs: result.runs,
      point: Array.isArray(result.point) ? { x: result.point[0], y: result.point[1] } : old.point,
      path, route: result.route ?? old.route, layer: old.layer, kind: result.kind,
      anchor: typeof result.anchor === 'string' ? result.anchor : old.anchor,
      resizable: result.resizable === true,
    };
    selectionPinned = marker.resizable;
    if (!quietly) hitStatus.textContent = old.point.x + ',' + old.point.y + ' · ' + (result.label || '已命中元素') + ' · 已保留选中';
    draw();
  } catch (_) { /* The old outline remains until another explicit hit or refresh. */ }
}

async function schedulePreview(immediate = false, retainSelectionPath = null) {
  const ticket = ++revision;
  const oldMarker = marker;
  const retainedPath = retainSelectionPath ?? (selectionPinned ? oldMarker?.path : null);
  stopVideoFrames();
  const text = source.value;
  const path = openedPath || '';
  if (previewDelayCancel) previewDelayCancel(); // resolve the canceled caller, do not leave a hanging promise
  if (!retainedPath) {
    marker = null;
    hitStatus.textContent = '点击预览元素可定位源文本';
  }
  hitRequest += 1;
  draw();
  if (!invoke) return;
  await new Promise((resolve) => {
    const start = () => {
      previewTimer = undefined;
      previewDelayCancel = null;
      void enqueuePreview(() => renderPreview(text, ticket, path)).then(resolve, resolve);
    };
    if (immediate) start();
    else {
      previewTimer = setTimeout(start, PREVIEW_DELAY);
      previewDelayCancel = () => {
        clearTimeout(previewTimer);
        previewTimer = undefined;
        previewDelayCancel = null;
        resolve();
      };
    }
  });
  if (ticket === revision && frame?.revision === ticket) {
    await retainPreviewSelection(oldMarker, retainedPath, ticket, text);
  }
}

let previewLoad=null;
let livePreviewNeeded = false;
let livePreviewHadError = false;
let livePreviewInFlight = false;
async function refreshLivePreview() {
  if (parking || !invoke || !livePreviewNeeded || !openedPath || livePreviewInFlight || previewWork || previewDelayCancel ||
      frame?.revision !== revision || dragBusy() || fileBusy || documentAction || graphPending ||
      document.visibilityState === 'hidden' || window.studio?.moving()) return;
  const ticket = revision;
  const text = source.value;
  const path = openedPath;
  const oldMarker = marker;
  livePreviewNeeded = false;
  livePreviewInFlight = true;
  try {
    const base64 = await enqueuePreview(() => invoke(COMMAND.previewLive, { path, text, simulation:previewLoad }));
    if (ticket !== revision || text !== source.value) return;
    if (base64 != null) {
      const image = await decodeFrame(base64);
      if (ticket !== revision || text !== source.value) return;
      if (dragBusy()) {
        livePreviewNeeded = true;
        return;
      }
      frame = { ...frame, image };
      draw();
    }
    if (livePreviewHadError) {
      livePreviewHadError = false;
      setPreviewStatus(isDirty() ? '草稿预览 · 尚未写入文件' : '预览已更新');
    }
    if(base64!=null && !window.studio?.moving())void window.studio?.loadTargets(text,ticket);
    if (base64 != null && oldMarker) await retainPreviewSelection(oldMarker, oldMarker.path, ticket, text, true);
  } catch (error) {
    if (ticket !== revision) return;
    livePreviewHadError = true;
    setPreviewStatus('实时读数更新失败，保留上次画面', 'error');
    previewStatus.title += ' · ' + errorMessage(error);
  } finally { livePreviewInFlight = false; }
}

function confirmDiscard() {
  return new Promise((resolve) => {
    discardDialog.returnValue = 'cancel';
    discardDialog.addEventListener('close', () => resolve(discardDialog.returnValue === 'discard'), { once: true });
    discardDialog.showModal();
  });
}

function showDocument(result, parked = null) {
  if (typeof result.path !== 'string' || !result.path || typeof result.text !== 'string' ||
      typeof result.saved !== 'boolean') {
    throw new Error('后端响应缺少文件路径、文本或保存状态');
  }
  openedPath = result.path;
  documentGeneration += 1;
  window.studio?.reset();
  graphRevision += 1;
  graphModelNodes.clear();
  graphDraftFields.clear();
  graphNodes.replaceChildren();
  renderGraphProperties(null);
  graphSummary.textContent = '正在读取图层…';
  graphSelection = parked?.selected ?? null;
  if (parked) {
    editorView = parked.view;
    safeToggle.checked = parked.safeArea;
  }
  const hit = parked?.hit;
  marker = hit ? { path: hit.path, point: { x: hit.point[0], y: hit.point[1] }, route: hit.route, layer: hit.layer } : null;
  selectionPinned = Boolean(hit);
  source.value = result.text;
  savedText = source.value;
  if (parked) source.value = parked.text;
  window.studio?.begin();
  savedOnDisk = result.saved;
  rememberOpenScene(openedPath);
  source.setSelectionRange(...(parked?.caret ?? [0, 0]));
  source.scrollTop = 0;
  source.scrollLeft = 0;
  frame = null;
  updateDocumentState();
  if (editorView === 'graph') void refreshGraphModel();
  schedulePreview(true, hit?.path ?? null);
}

function rememberOpenScene(path) {
  if (scenes.has(path)) return;
  if (!scenes.size) sceneList.replaceChildren();
  const option = document.createElement('option');
  option.value = path;
  option.textContent = path.split(/[\\/]/).at(-1);
  option.title = path;
  sceneList.append(option);
  scenes.set(path, option);
}

async function parkInterface(fromWindowClose = false) {
  if (parking) return; // Repeated native close requests must not hide a fresh window.
  const fallback = async () => {
    if (!fromWindowClose) return;
    await invoke('editor_hide_pending_input').catch((error) =>
      setNotice('暂时无法隐藏编辑器 · ' + errorMessage(error), true));
  };
  if (!invoke || !lifecycleReady || parking || !openedPath || composing || fileBusy ||
      documentAction || graphPending || graphDraftFields.size || dragBusy() || discardDialog.open || backgroundFrameDialog.open ||
      streamAction || sensorBusy || ffmpegPick.disabled || autoStreamToggle.disabled) {
    setNotice('有尚未完成的操作或输入，暂时保留界面和草稿。', true);
    await fallback();
    return;
  }
  parking = true;
  document.body.inert = true;
  updateDocumentState();
  setNotice('正在关闭界面；不会保存或应用当前草稿…');
  if (previewDelayCancel) previewDelayCancel();
  pauseVideoFrames();
  try {
    await previewTail; // finish issued work; parking blocks new preview IPC
    const hit = marker?.path && marker?.point ? {
      path: marker.path, route: marker.route ?? [], point: [marker.point.x, marker.point.y], layer: marker.layer ?? 0,
    } : null;
    await invoke(COMMAND.park, { draft: {
      path: openedPath, text: source.value, view: editorView, selected: graphSelection,
      safeArea: safeToggle.checked, caret: [source.selectionStart, source.selectionEnd], hit,
    } });
    // On success this endpoint destroys the only WebView; the Rust host owns
    // the snapshot. A fresh UI will rebuild these controls, not reactivate them here.
  } catch (error) {
    parking = false;
    document.body.inert = false;
    updateDocumentState();
    resumeVideoFrames();
    schedulePreview(true);
    setNotice('未关闭编辑器界面 · ' + errorMessage(error), true);
    await fallback();
  }
}

parkButton?.addEventListener('click', () => { void parkInterface(); });

async function selectScene(path) {
  if (dragBusy()) {
    setNotice('请先结束拖动，再切换场景', true);
    return;
  }
  if (!invoke || fileBusy || graphPending > 0 || path === openedPath || !scenes.has(path)) return;
  fileBusy = true;
  updateDocumentState();
  try {
    if (isDirty() && !(await confirmDiscard())) return;
    source.readOnly = true;
    const result = await invoke(COMMAND.selectScene, { path });
    showDocument(result);
    setNotice(result.notice || '已选择预览场景', Boolean(result.notice));
  } catch (error) {
    setNotice(`选择场景失败 · ${errorMessage(error)}`, true);
  } finally {
    source.readOnly = false;
    fileBusy = false;
    updateDocumentState();
  }
}

async function refreshAppliedStatus() {
  const ticket = ++appliedRevision;
  try {
    const saved = await invoke(COMMAND.appliedSceneStatus, {});
    if (ticket === appliedRevision) {
      targetRevision = typeof saved === 'string' ? saved : null;
      appliedReadFailed = false;
      showSceneEvidence();
    }
  } catch (error) {
    if (ticket === appliedRevision) {
      appliedReadFailed = true;
      showSceneEvidence();
    }
  }
}

async function applyScene() {
  if (dragBusy()) {
    setNotice('请先结束拖动，再应用到屏幕', true);
    return;
  }
  if (!invoke || fileBusy || graphPending > 0 || !openedPath || !savedOnDisk || isDirty()) return;
  fileBusy = true;
  source.readOnly = true;
  updateDocumentState();
  try {
    const revisionId = await invoke(COMMAND.applyScene, { path: openedPath, text: source.value });
    ++appliedRevision;
    targetRevision = revisionId;
    appliedReadFailed = false;
    rememberScene(revisionId, openedPath);
    showSceneEvidence();
    setNotice('应用场景已保存；启动推屏与应用场景是独立操作。');
  } catch (error) {
    setNotice(`应用失败 · ${errorMessage(error)}`, true);
    void refreshAppliedStatus();
  } finally {
    source.readOnly = false;
    fileBusy = false;
    updateDocumentState();
  }
}

async function openFile(personal = false) {
  if (dragBusy()) {
    setNotice('请先结束拖动，再打开其它配置', true);
    return;
  }
  if (!invoke || fileBusy || graphPending > 0) return;
  fileBusy = true;
  updateDocumentState();
  try {
    if (isDirty() && !(await confirmDiscard())) return;
    source.readOnly = true;
    const result = await invoke(personal ? COMMAND.openPersonal : COMMAND.open, {});
    if (result == null) return;
    showDocument(result);
    setNotice(result.notice || '已打开配置', Boolean(result.notice));
  } catch (error) {
    setNotice(`打开失败 · ${errorMessage(error)}`, true);
  } finally {
    source.readOnly = false;
    fileBusy = false;
    updateDocumentState();
  }
}

function dragBusy() {
  return !!window.studio?.moving() || dragState !== null || pendingDrag !== null || releasedDragPending;
}

async function saveFile() {
  if (!invoke || fileBusy || graphPending > 0 || !openedPath || (!isDirty() && savedOnDisk)) return;
  if (dragBusy()) {
    setNotice('请先结束拖动，再保存', true);
    return;
  }
  const text = source.value;
  const originalPath = openedPath;
  fileBusy = true;
  updateDocumentState();
  try {
    const result = await invoke(COMMAND.save, { path: originalPath, text });
    if (result == null) return;
    if (typeof result.path !== 'string' || !result.path) throw new Error('保存响应缺少文件路径');
    const committed = typeof result.text === 'string' ? result.text : text;
    if (source.value === text && committed !== text) source.value = committed;
    openedPath = result.path;
    savedText = committed.replace(/\r\n?/g, '\n');
    savedOnDisk = result.saved === true;
    setNotice(isDirty() ? '已保存提交的版本 · 仍有未保存修改' : '已保存配置');
    if (openedPath !== originalPath) {
      const draft = source.value;
      showDocument(result);
      if (draft !== committed) {
        source.value = draft;
        schedulePreview(true);
      }
    } else if (!isDirty() && frame?.revision === revision) {
      previewStatus.textContent = result.notice ? '草稿已保存 · 请查看诊断' : '预览已更新';
    }
    if (result.notice) setNotice(`已保存配置 · ${result.notice}`, true);
  } catch (error) {
    setNotice(`保存失败 · ${errorMessage(error)}`, true);
  } finally {
    fileBusy = false;
    updateDocumentState();
  }
}

function clamp(value) {
  return Math.max(0, Math.min(SIZE - 1, value));
}

async function hitTest(point, nextLayer = false, targetPath = null, targetRoute = []) {
  if (!invoke) return;
  const ticket = revision;
  const request = ++hitRequest;
  const coordinates = `(${point.x}, ${point.y})`;
  const text = source.value;
  let layer = nextLayer && marker?.point.x === point.x && marker?.point.y === point.y ? marker.layer + 1 : (nextLayer ? 1 : 0);
  const oldMarker = marker;
  if (!targetPath) {
    marker = null;
    selectionPinned = false;
  }
  draw();
  if (frame?.revision !== ticket) {
    hitStatus.textContent = `${coordinates} · 当前文本没有可定位的预览`;
    return;
  }
  hitStatus.textContent = `${coordinates} · 正在定位…`;
  try {
    const resultArgs = targetPath
      ? { text, ...point, layer: oldMarker?.layer ?? 0, nodePath: targetPath, route: targetRoute }
      : { text, ...point, layer };
    let result = await invoke(COMMAND.hit, resultArgs);
    if (!result && layer && !targetPath) {
      layer = 0;
      result = await invoke(COMMAND.hit, { text, ...point, layer });
    }
    if (request !== hitRequest || ticket !== revision) return;
    if (result == null) {
      hitStatus.textContent = `${coordinates} · 未命中元素`;
      return;
    }
    const hitPoint = Array.isArray(result.point)
      ? { x: result.point[0], y: result.point[1] }
      : point;
    marker = {
      bounds: result.bounds,
      runs: result.runs,
      point: hitPoint,
      path: result.nodePath,
      route: result.route ?? targetRoute,
      layer,
      kind: result.kind,
      anchor: typeof result.anchor === 'string' ? result.anchor : '',
      resizable: result.resizable === true,
    };
    selectionPinned = result.resizable === true;
    if (editorView === 'graph' && typeof result.nodePath === 'string' && graphSelection !== result.nodePath) {
      graphSelection = result.nodePath;
      void refreshGraphModel();
    }
    draw();
    const label = typeof result.label === 'string' && result.label ? result.label : '已命中元素';
    if (validRange(result.range, text)) {
      const { line, column } = locationAt(text, result.range.start);
      hitStatus.textContent = `${coordinates} · ${label} · ${line}:${column}`;
      selectSource(result.range, text);
    } else {
      hitStatus.textContent = `${coordinates} · ${label} · 后端未提供有效源区间`;
    }
  } catch (error) {
    if (request !== hitRequest || ticket !== revision) return;
    hitStatus.textContent = `${coordinates} · 定位失败 · ${errorMessage(error)}`;
  }
}

function showOpenMenu() {
  if (!openMenuButton.disabled && !openMenu.open && !discardDialog.open) openMenu.showModal();
}

openMenuButton.addEventListener('click', showOpenMenu);
openButton.addEventListener('click', () => { openMenu.close(); void withDocumentAction(openFile, { allowDiscard: true }); });
openDefaultButton.addEventListener('click', () => { openMenu.close(); void withDocumentAction(useDefaultLayout, { allowDiscard: true }); });

/** Reset the draft to the bundled generic layout. Nothing is written or applied. */
async function useDefaultLayout() {
  if (!invoke || fileBusy || graphPending > 0 || dragBusy()) return;
  fileBusy = true;
  updateDocumentState();
  try {
    if (isDirty() && !(await confirmDiscard())) return;
    source.readOnly = true;
    showDocument(await invoke(COMMAND.defaultLayout, {}));
    setNotice('已切换到默认布局 · 保存时请选择新文件');
  } catch (error) {
    setNotice(`默认布局不可用 · ${errorMessage(error)}`, true);
  } finally {
    fileBusy = false;
    source.readOnly = false;
    updateDocumentState();
  }
}
saveButton.addEventListener('click', () => void withDocumentAction(saveFile));
viewGraphButton.addEventListener('click', () => setEditorView('graph'));
viewJsoncButton.addEventListener('click', () => setEditorView('jsonc'));
graphAddButton.addEventListener('click', () => void addGraphNode());
sceneList.addEventListener('change', () => {
  const path = sceneList.value;
  void withDocumentAction(() => selectScene(path), { allowDiscard: true });
});
applyButton.addEventListener('click', () => void withDocumentAction(applyScene));
source.addEventListener('input', () => {
  updateDocumentState();
  if (invoke) setNotice('');
  schedulePreview();
  if (editorView === 'graph') void refreshGraphModel();
});
safeToggle.addEventListener('change', draw);
canvas.addEventListener('click', (event) => {
  if (suppressClick) return;
  const rect = canvas.getBoundingClientRect();
  if (!rect.width || !rect.height) return;
  keyboardCursor = false;
  cursor = {
    x: clamp(Math.floor((event.clientX - rect.left) * SIZE / rect.width)),
    y: clamp(Math.floor((event.clientY - rect.top) * SIZE / rect.height)),
  };
  void hitTest(cursor, event.altKey);
});
canvas.addEventListener('keydown', (event) => {
  const step = event.shiftKey ? 10 : 1;
  const { x, y } = cursor;
  switch (event.key) {
    case 'ArrowLeft': cursor = { x: clamp(x - step), y }; break;
    case 'ArrowRight': cursor = { x: clamp(x + step), y }; break;
    case 'ArrowUp': cursor = { x, y: clamp(y - step) }; break;
    case 'ArrowDown': cursor = { x, y: clamp(y + step) }; break;
    case 'Enter':
      event.preventDefault();
      void hitTest(cursor);
      return;
    default: return;
  }
  event.preventDefault();
  keyboardCursor = true;
  hitStatus.textContent = `(${cursor.x}, ${cursor.y}) · 按回车定位`;
  draw();
});
canvas.addEventListener('blur', () => {
  keyboardCursor = false;
  draw();
});
window.addEventListener('keydown', (event) => {
  if (backgroundFrameDialog.open) return;
  if (event.key === 'Escape' && streamSettings.open) {
    streamSettings.open = false;
    byId('stream-settings-toggle').focus();
    event.preventDefault();
    return;
  }
  if (!(event.ctrlKey || event.metaKey) || event.altKey || event.shiftKey) return;
  const key = event.key.toLowerCase();
  if (key !== 'o' && key !== 's') return;
  event.preventDefault();
  if (event.repeat || discardDialog.open || parking) return;
  if (key === 'o') void withDocumentAction(openFile, { allowDiscard: true });
  else void withDocumentAction(saveFile);
});

updateDocumentState();
draw();
let uiRestored;
if (!invoke) {
  setNotice('当前页面未连接 Tauri 后端。请在 V360 HUD 窗口中打开。', true);
  previewStatus.textContent = '预览需要 Tauri 后端';
  clearDiagnostics('后端未连接');
  appliedLabel.textContent = '后端未连接';
  streamBadge.textContent = '未连接后端';
} else {
  void refreshAppliedStatus();
  uiRestored = restoreLastLayout();
}

/** Show the layout this app last loaded. Never applies or starts streaming. */
async function restoreLastLayout() {
  fileBusy = true;
  source.readOnly = true;
  updateDocumentState();
  let originalStartup = false;
  try {
    const parked = await invoke(COMMAND.parkedSession, {});
    originalStartup = !parked;
    if (parked) {
      const { held, document: result, openPaths } = parked;
      for (const path of openPaths) rememberOpenScene(path);
      showDocument(result, held.draft);
      setNotice(held.dirty ? '已恢复未保存草稿 · 未应用到屏幕' : '已恢复之前打开的布局');
      return { serial: held.serial };
    }
    const result = await invoke(COMMAND.restoreSession, {});
    showDocument(result);
    setNotice(result.notice || '已打开布局');
    return { serial: null };
  } catch (error) {
    clearDiagnostics('无法打开配置');
    setNotice(`无法打开布局 · ${errorMessage(error)}`, true);
    if (originalStartup) return { serial: null };
  } finally {
    fileBusy = false;
    source.readOnly = false;
    updateDocumentState();
  }
}


// ---- Screen streaming ------------------------------------------------------
const checkButton = byId('device-check');
if (checkButton) {
  checkButton.disabled = !invoke;
  if (invoke) {
    const result = byId('device-check-result');
    const driverSite = byId('device-driver-site');
    if (driverSite) {
      driverSite.disabled = false;
      driverSite.addEventListener('click', () => {
        void invoke('editor_open_libusb_site').catch(error => setNotice(errorMessage(error), true));
      });
    }
    const settleMs = 600;
    const minProbeMs = 1500;
    const fallbackMs = 30000;
    let foreground = false, focusEpoch = 0;
    let serial, watchBusy = false, watchTimer;
    let probeBusy = false, wantProbe = false, probeTimer, revision = 0;
    let lastProbeStarted = -Infinity;

    function scheduleProbe(delay) {
      if (!foreground || !wantProbe || probeBusy) return;
      clearTimeout(probeTimer);
      probeTimer = setTimeout(probe, Math.max(delay, lastProbeStarted + minProbeMs - performance.now()));
    }

    function requestProbe(delay = settleMs) {
      wantProbe = true;
      ++revision;
      scheduleProbe(delay);
    }

    async function probe() {
      if (!foreground || probeBusy) return;
      const requestedRevision = revision;
      wantProbe = false;
      probeBusy = checkButton.disabled = true;
      lastProbeStarted = performance.now();
      if (!result.dataset.seen) result.textContent = '正在读取 Windows 设备列表…';
      try {
        const report = await invoke('editor_device_preflight');
        if (!foreground || requestedRevision !== revision) return;
        if (!report) {
          // Windows changed topology during enumeration; never paint a stale answer.
          wantProbe = true;
          return;
        }
        result.textContent = report.message + (report.runtime === 'missing' && report.code !== 'runtime-missing'
          ? ' 另未找到 x64 libusb0.dll；这不影响打开编辑器。' : '');
        result.dataset.seen = 'true';
      } catch {
        if (foreground && requestedRevision === revision) {
          result.textContent = '连接状态未知，设备列表查询失败。';
        }
      } finally {
        probeBusy = checkButton.disabled = false;
        scheduleProbe(settleMs);
      }
    }

    async function inspectSignal() {
      if (!foreground || watchBusy) return;
      watchBusy = true;
      const epoch = focusEpoch;
      try {
        let current;
        try { current = await invoke('editor_device_watch_state'); } catch { current = null; }
        if (!foreground || epoch !== focusEpoch) return;
        if (Number.isInteger(current)) {
          if (serial !== undefined && current !== serial) requestProbe();
          serial = current;
        } else if (performance.now() - lastProbeStarted >= fallbackMs && !wantProbe) {
          // An unavailable native registration degrades to low-frequency foreground checks.
          requestProbe();
        }
      } finally {
        watchBusy = false;
      }
    }

    function syncForeground(focused = document.hasFocus()) {
      const active = focused && document.visibilityState === 'visible';
      if (active === foreground) return;
      foreground = active;
      ++focusEpoch;
      ++revision;
      clearTimeout(probeTimer);
      clearInterval(watchTimer);
      if (!foreground) return;
      requestProbe(0);
      void inspectSignal();
      // The heartbeat is just an integer read from Rust. It never enumerates devices.
      watchTimer = setInterval(inspectSignal, 1500);
    }

    checkButton.addEventListener('click', () => requestProbe(0));
    window.addEventListener('focus', () => syncForeground(true));
    window.addEventListener('blur', () => syncForeground(false));
    document.addEventListener('visibilitychange', () => syncForeground());
    syncForeground();
  }
}
const streamStart = document.querySelector('#stream-start');
const streamStop = document.querySelector('#stream-stop');
const streamStatus = document.querySelector('#stream-status');
const streamEmpty = byId('stream-empty');
const streamLog = document.querySelector('#stream-log');
const ffmpegStatus = document.querySelector('#ffmpeg-status');
const ffmpegPick = document.querySelector('#ffmpeg-pick');
const ffmpegTest = document.querySelector('#ffmpeg-test');
const ffmpegHelp = document.querySelector('#ffmpeg-help');
let streamPolling = null;
let streamAction = false;
let streamStatusGeneration = 0;
let streamQueryInFlight = false;
let lastStreamWasActive = false;

const STREAM_LABEL = {
  idle: '推屏未在运行',
  starting: '正在启动推屏…',
  running: '推屏运行中',
  stopping: '正在停止推屏…',
  stopped: '推屏已停止',
  failed: '推屏失败',
};
const BRIDGE_LABEL = {
  managed: '传感器桥由本窗口管理',
  missing: '未找到传感器桥',
  failed: '传感器桥启动失败',
  exited: '传感器桥已退出',
  off: '传感器桥未运行',
};
const TELEMETRY_LABEL = {
  ok: '读数完整',
  partial: '读数不完整',
  stale: '读数过期',
  'invalid-time': '时间戳无效',
  unstamped: '缺少时间戳，新鲜度未知',
  'no-data': '无读数',
  bad: '遥测损坏',
  fresh: '读数正常',
  unknown: '读数状态未知',
};
const BRIDGE_LABEL_EXTRA = {
  'not-bundled': '未随包提供传感器桥',
  unconfirmed: '传感器桥状态待确认',
  off: '传感器桥未运行',
  missing: '未找到传感器桥',
  failed: '传感器桥启动失败',
  managed: '传感器桥由推屏进程托管',
};
const STATE_LABEL = {
  idle: '推屏未在运行',
  starting: '已请求启动，等待首帧确认',
  running: '推屏运行中（已确认写帧）',
  stopping: '正在停止推屏…',
  stopped: '推屏已停止并确认释放',
  'stopped-error': '推屏已退出但未确认释放',
  'stopped-unconfirmed': '推屏已退出但输出未读完，结果未确认',
  'stop-timeout': '停止超时，推屏可能仍在运行',
  'exiting-output-pending': '已退出，等待输出读完',
  failed: '推屏失败',
};

const BADGE_LABEL = {
  idle: '推屏未启动', starting: '等待首帧', running: 'V360 · 推屏中', stopping: '正在停止',
  stopped: '推屏已停止', 'stopped-error': '未确认释放', 'stopped-unconfirmed': '退出未确认',
  'stop-timeout': '停止超时', 'exiting-output-pending': '等待日志', failed: '推屏失败',
};


const sensorPanel = byId('sensor-controls');
const sensorStart = byId('sensor-start');
const sensorStop = byId('sensor-stop');
const sensorAutomatic = byId('sensor-automatic');
const sensorStatus = byId('sensor-status');
let sensorBusy = false;
let sensorPreviousPhase = null;
let lastSensorPreview = 0;


const sensorCoverage = byId('sensor-coverage');
const sensorFieldRows = byId('sensor-field-rows');
const sensorLayoutMessage = byId('sensor-layout-message');
const sensorLayoutRefresh = byId('sensor-layout-refresh');
const SENSOR_FIELDS = [
  ['cpu_temp','CPU 温度'], ['cpu_load','CPU 占用'], ['cpu_power','CPU 功耗'],
  ['gpu_temp','GPU 温度'], ['gpu_load','GPU 占用'], ['gpu_power','GPU 功耗'],
  ['gpu_fan_rpm','GPU 风扇'], ['gpu_mem_used_mb','显存已用'], ['gpu_mem_total_mb','显存总量'],
  ['mem_percent','内存占用'], ['mem_used_mb','内存已用'], ['mem_total_mb','内存总量'],
  ['mb_temp','主板温度'], ['cpu_fan_rpm','CPU 风扇'], ['sys_fan_rpm','机箱风扇'], ['pump_rpm','水泵转速'],
];
let sensorFieldCells = null;
let sensorLastReport = null;
let sensorLayout = null;
let sensorLayoutPending = false;
let sensorLayoutError = '';

function renderSensorCoverage() {
  if (!sensorCoverage?.open || !sensorLastReport?.available) return;
  if (!sensorFieldCells) {
    sensorFieldCells = new Map();
    for (const [key,label] of SENSOR_FIELDS) {
      const row = document.createElement('tr');
      row.dataset.sensorKey = key;
      const name = document.createElement('th');
      name.scope = 'row';
      name.textContent = label;
      row.append(name);
      const cells = Array.from({length:3}, () => document.createElement('td'));
      row.append(...cells);
      sensorFieldRows.append(row);
      sensorFieldCells.set(key, cells);
    }
  }
  const samples = Array.isArray(sensorLastReport.sampled) ? new Set(sensorLastReport.sampled) : null;
  const dirtyInput = graphDraftFields.size > 0 || graphPending > 0;
  const draftCurrent = sensorLayout && sensorLayout.text === source.value && !dirtyInput;
  const appliedCurrent = sensorLayout && sensorLayout.targetRevision === targetRevision &&
    !appliedReadFailed;
  const draft = draftCurrent && Array.isArray(sensorLayout.report.draft) ?
    new Set(sensorLayout.report.draft) : null;
  const applied = appliedCurrent && Array.isArray(sensorLayout.report.applied) ?
    new Set(sensorLayout.report.applied) : null;
  const phase = ({stopped:'未启动', waiting:'等待读数', stale:'过期/无新数据', invalid:'快照无效',
    failed:'采样失败', unknown:'状态未知'})[sensorLastReport.phase] || '未采到';
  for (const [key,cells] of sensorFieldCells) {
    const labels = [
      samples ? (samples.has(key) ? '已采到' : '未采到') : phase,
      draft ? (draft.has(key) ? '已绑定' : '未绑定') : '待确认',
      applied ? (applied.has(key) ? '已绑定' : '未绑定') :
        (appliedCurrent && sensorLayout.report.applied_state === 'absent' ? '无快照' : '待确认'),
    ];
    cells.forEach((cell,i) => { if (cell.textContent !== labels[i]) cell.textContent = labels[i]; });
  }
  let message = '当前草稿和已应用快照分别对照。';
  if (sensorLayoutPending) message = '正在读取布局绑定…';
  else if (dirtyInput) message = '属性修改尚未写入草稿，待落定后重新对照。';
  else if (sensorLayoutError) message = sensorLayoutError;
  else if (!draftCurrent || !appliedCurrent) message = '布局已变化或未读取，请重新对照。';
  else if (!draft) message = '草稿存在配置错误，暂不能确认其绑定。';
  else if (sensorLayout.report.applied_state === 'invalid') message = '已应用快照无法核验，绑定状态未知。';
  else if (sensorLayout.report.applied_state === 'absent') message = '尚无已应用快照；不会把草稿或内置默认当成已应用。';
  if (sensorLayoutMessage.textContent !== message) sensorLayoutMessage.textContent = message;
  sensorLayoutRefresh.disabled = sensorLayoutPending || dirtyInput || !invoke;
}

async function compareSensorLayouts() {
  if (!invoke || !sensorCoverage?.open || !sensorLastReport?.available ||
      sensorLayoutPending || graphDraftFields.size || graphPending) return;
  const text = source.value;
  const comparedTarget = targetRevision;
  sensorLayoutPending = true;
  sensorLayoutError = '';
  renderSensorCoverage();
  try {
    const report = await invoke('editor_sensor_layout', {text});
    if (text !== source.value || comparedTarget !== targetRevision || graphDraftFields.size || graphPending ||
        (report.applied_state === 'valid' && report.revision !== comparedTarget)) {
      sensorLayout = null;
    } else {
      sensorLayout = {text, targetRevision: comparedTarget, report};
    }
  } catch (_) {
    sensorLayout = null;
    sensorLayoutError = '布局对照失败，绑定状态未知；可重试。';
  } finally {
    sensorLayoutPending = false;
    renderSensorCoverage();
  }
}

sensorCoverage?.addEventListener('toggle', () => { if (sensorCoverage.open) void compareSensorLayouts(); });
sensorLayoutRefresh?.addEventListener('click', () => void compareSensorLayouts());

const pawnioStatus = byId('pawnio-status');
const pawnioRefresh = byId('pawnio-refresh');
const pawnioSite = byId('pawnio-site');
const pawnioHint = byId('pawnio-hint');
let pawnioBusy = false;
let samplingPrivilege = null;
let samplingPrivilegePending = false;
const elevateButton = byId('elevate-bridge');
let bridgePrompt = false;
elevateButton?.addEventListener('click', async () => {
  if (!invoke || bridgePrompt || !sensorLastReport?.available || sensorLastReport.bridge_elevated) return;
  bridgePrompt = true; elevateButton.disabled = true;
  const result = byId('bridge-result');
  result.textContent = '等候 Windows 授权，仅针对采样桥…';
  try { result.textContent = await invoke('editor_elevate_bridge'); }
  catch (e) { result.textContent = errorMessage(e); }
  finally { bridgePrompt = false; elevateButton.disabled = false; await refreshStreamStatus(); }
});
async function refreshSamplingPrivilege() {
  if (!invoke || !streamSettings.open || !sensorLastReport?.available ||
      samplingPrivilegePending || samplingPrivilege) return;
  samplingPrivilegePending = true;
  try {
    const result = await invoke('editor_sampling_privilege');
    samplingPrivilege = ['standard','elevated','unknown'].includes(result) ? result : 'unknown';
  } catch (_) { samplingPrivilege = 'unknown'; }
  finally { samplingPrivilegePending = false; }
  renderSamplingPrivilege(sensorLastReport);
  showBindingSignal();
}
function renderSamplingPrivilege(sensor) {
  if (!sensor?.available) return;
  const elevated = sensor.running && sensor.bridge_elevated;
  const editor = ({standard:'普通权限', elevated:'管理员权限'})[samplingPrivilege] || '权限待确认';
  const bridge = !sensor.running ? '未运行' : elevated ? '管理员权限' : editor;
  byId('sampling-privilege').textContent = '（采样桥 · ' + bridge + '）';
  byId('sampling-privilege-message').textContent = '编辑器 · ' + editor + '。' +
    (elevated ? '本次采样桥已单独授权。' :
     samplingPrivilege === 'elevated' ? '采样桥随编辑器使用管理员权限。' :
     '部分 CPU、主板或风扇读数可能需要管理员权限。');
  if (elevateButton) elevateButton.hidden = Boolean(elevated || samplingPrivilege === 'elevated');
  const result = byId('bridge-result');
  if (!result || bridgePrompt) return;
  if (elevated) {
    result.dataset.session = 'active';
    result.textContent = sensor.message;
  } else if (result.dataset.session) {
    delete result.dataset.session;
    result.textContent = '';
  }
}
let lastPawnioCheck = 0;
const PAWNIO_LABELS = {
  not_installed: ['未检测到安装', '部分 CPU、主板或风扇读数可能为 N/A；编辑和推屏仍可用。如确需这些读数，可自行前往 PawnIO 官网核对签名的 Official edition。'],
  running: ['已安装 · 正在运行', '驱动在运行不代表所有读数均可用；取决于硬件和访问权限。'],
  not_running: ['已安装 · 未运行', '未运行不等于未安装。不会自动启动服务；请勿为了某项读数降低 Windows 安全设置。'],
  unknown: ['无法确认', 'Windows 暂未返回可确认的服务状态，也可能没有读取权限。可重新检查；不会自动提权。'],
};
async function refreshPawnio() {
  if (!invoke || !streamSettings.open || !sensorLastReport?.available || pawnioBusy) return;
  pawnioBusy = true;
  lastPawnioCheck = Date.now();
  pawnioRefresh.disabled = true;
  let state = 'unknown';
  try { state = await invoke('editor_pawnio_status'); } catch (_) {}
  finally { pawnioBusy = false; pawnioRefresh.disabled = false; }
  if (!sensorLastReport?.available) return;
  const [label,hint] = PAWNIO_LABELS[state] || PAWNIO_LABELS.unknown;
  pawnioStatus.textContent = 'PawnIO：' + label;
  pawnioStatus.dataset.kind = state === 'running' ? 'ok' : state === 'unknown' ? 'warning' : 'idle';
  pawnioHint.textContent = hint;
}
pawnioRefresh?.addEventListener('click', () => void refreshPawnio());
pawnioSite?.addEventListener('click', async () => {
  if (!invoke || !sensorLastReport?.available || pawnioSite.disabled) return;
  pawnioSite.disabled = true;
  try { await invoke('editor_open_pawnio_site'); }
  catch (error) { setNotice(errorMessage(error), true); }
  finally { pawnioSite.disabled = false; }
});

const sensorCatalog = byId('sensor-catalog');
const catalogStatus = byId('sensor-catalog-status');
const catalogRows = byId('sensor-catalog-rows');
const catalogSearch = byId('sensor-catalog-search');
const catalogMore = byId('sensor-catalog-more');
const CATALOG_KINDS = { Voltage:'电压', Current:'电流', Power:'功耗', Clock:'时钟', Temperature:'温度', Load:'占用',
  Frequency:'频率', Fan:'风扇转速', Flow:'流量', Control:'控制读数（只读）', Level:'比例', Factor:'系数',
  Data:'数据量', SmallData:'数据量', Throughput:'吞吐量', TimeSpan:'时长', Timing:'时序', Energy:'能耗',
  Noise:'噪声', Conductivity:'电导率', Humidity:'湿度', Other:'其他' };
const CATALOG_PHASES = { waiting:'等待读数…', stopped:'采样未开启。', stale:'读数已过期或未收到更新。',
  missing:'正在等待同轮传感器列表；旧版桥没有扩展列表。', invalid:'当前传感器列表无效。',
  failed:'采样未正常运行。', unknown:'传感器列表状态未知。' };
let catalogReport = null;
let catalogGeneration = 0;
let catalogInFlight = false;
let catalogLimit = 40;
let catalogSignature = '';
let lastCatalogFetch = 0;
function clearCatalog(phase) {
  ++catalogGeneration;
  catalogReport = {phase, sensors:[]};
  lastCatalogFetch = 0;
  renderSensorCatalog();
}
function validCatalogRow(row) {
  return /^[a-f0-9]{64}$/.test(row?.id) && typeof row.name === 'string' && typeof row.hardware === 'string';
}
function renderSensorCatalog() {
  if (!sensorCatalog?.open || !streamSettings.open || !sensorLastReport?.available) return;
  const report = catalogReport;
  const phase = report?.phase || 'waiting';
  if (phase !== 'fresh' || Date.now() - report.timestamp_ms > 3000) {
    const message = phase === 'fresh' ? CATALOG_PHASES.stale : CATALOG_PHASES[phase] || CATALOG_PHASES.unknown;
    if (catalogStatus.textContent !== message) catalogStatus.textContent = message;
    if (catalogRows.childElementCount) catalogRows.replaceChildren();
    catalogSignature = '';
    catalogMore.hidden = true;
    return;
  }
  const query = catalogSearch.value.trim().toLocaleLowerCase();
  const rows = report.sensors.filter(row => !query || [row.hardware,row.name,CATALOG_KINDS[row.kind],row.kind]
    .some(s => typeof s === 'string' && s.toLocaleLowerCase().includes(query)));
  const message = (rows.length ? '显示 ' + Math.min(rows.length, catalogLimit) + ' / ' + rows.length + ' 项' :
    query ? '没有符合搜索条件的读数。' : '本轮未枚举到读数。') +
    (report.partial ? ' 部分重复或超出读取上限的项目已省略。' : '');
  if (catalogStatus.textContent !== message) catalogStatus.textContent = message;
  catalogMore.hidden = rows.length <= catalogLimit;
  const visible = rows.slice(0, catalogLimit);
  const signature = JSON.stringify(visible.map(r => [r.id,r.hardware,r.name,r.kind,r.unit,r.bindable]));
  if (signature !== catalogSignature) {
    const focus = document.activeElement?.dataset.catalogId;
    const next = document.createDocumentFragment();
    for (const row of visible) {
      const tr = document.createElement('tr'); tr.dataset.catalogKey = row.id;
      const sourceCell = document.createElement('th'); sourceCell.scope = 'row'; sourceCell.textContent = row.name;
      const device = document.createElement('small'); device.textContent = row.hardware; sourceCell.append(device);
      const kind = document.createElement('td'); kind.textContent = CATALOG_KINDS[row.kind] || '其他';
      const value = document.createElement('td');
      const action = document.createElement('td');
      if (row.bindable === true) {
        const button = document.createElement('button'); button.type = 'button';
        button.textContent = '加入布局'; button.dataset.catalogId = row.id;
        button.setAttribute('aria-label', '加入布局：' + row.name + ' · ' + row.hardware);
        button.addEventListener('click', () => void addCatalogSensor(row.id));
        action.append(button);
      } else { action.textContent = '仅查看'; }
      tr.append(sourceCell,kind,value,action); next.append(tr);
    }
    catalogRows.replaceChildren(next);
    catalogSignature = signature;
    if (focus) [...catalogRows.querySelectorAll('button')].find(button => button.dataset.catalogId === focus)
      ?.focus({preventScroll:true});
  }
  visible.forEach((row,i) => {
    const precision = Math.min(6, Math.max(0, Number.isInteger(row.precision) ? row.precision : 1));
    const value = Number.isFinite(row.value) ? row.value.toFixed(precision) + (row.unit || '') : 'N/A';
    const cell = catalogRows.rows[i].cells[2];
    if (cell.textContent !== value) cell.textContent = value;
  });
}
async function refreshSensorCatalog() {
  if (!invoke || !sensorCatalog?.open || !streamSettings.open || !sensorLastReport?.available || sensorBusy) return;
  renderSensorCatalog();
  if (!sensorLastReport.running || !['live','empty','waiting'].includes(sensorLastReport.phase) || catalogInFlight ||
      Date.now() - lastCatalogFetch < 1050) return;
  lastCatalogFetch = Date.now();
  const generation = catalogGeneration;
  catalogInFlight = true;
  try {
    const report = await invoke('editor_sensor_catalog');
    if (generation !== catalogGeneration) return;
    if (report.phase === 'fresh' && Array.isArray(report.sensors) && Number.isFinite(report.timestamp_ms)) {
      report.sensors = report.sensors.slice(0,2048).filter(validCatalogRow).sort((a,b) =>
        a.hardware.localeCompare(b.hardware) || a.kind.localeCompare(b.kind) || a.name.localeCompare(b.name) ||
        a.id.localeCompare(b.id));
    } else { report.sensors = []; }
    catalogReport = report;
  } catch (_) {
    if (generation === catalogGeneration) catalogReport = {phase:'unknown', sensors:[]};
  } finally {
    catalogInFlight = false;
    renderSensorCatalog();
  }
}
async function addCatalogSensor(id) {
  if (!invoke || sensorBusy || fileBusy || documentAction || graphDraftFields.size || graphPending || dragBusy()) {
    setNotice('请先完成当前草稿操作，再加入传感器。', true); return;
  }
  if (catalogReport?.phase !== 'fresh' || Date.now() - catalogReport.timestamp_ms > 3000 ||
      !catalogReport.sensors.some(r => r.bindable && r.id === id)) {
    setNotice('传感器列表已变化，请等待读数刷新后重试。', true); return;
  }
  await queueGraphEdit(async () => {
    try {
      await applyGraphEdit('editor_sensor_add', { id });
      setNotice('传感器文字图层已加入草稿，未保存、未应用。');
    } catch (error) { setNotice('添加读数失败 · ' + errorMessage(error), true); }
  });
}
let diagnosticWanted = false;
let diagnosticQueue = Promise.resolve();
function syncDiagnostic() {
  if (!invoke) return;
  const wanted = Boolean(!parking && sensorLastReport?.available && sensorCatalog?.open &&
    streamSettings.open && document.visibilityState !== 'hidden' && document.hasFocus());
  if (wanted === diagnosticWanted) return;
  diagnosticWanted = wanted;
  diagnosticQueue = diagnosticQueue.then(() => invoke('editor_sensor_diagnostic', { open: wanted })).catch(() => {
    if (diagnosticWanted === wanted) diagnosticWanted = !wanted; // retry on the next visible poll
  });
}
document.addEventListener('visibilitychange', syncDiagnostic);
window.addEventListener('focus', syncDiagnostic);
window.addEventListener('blur', syncDiagnostic);

catalogSearch?.addEventListener('input', () => { catalogLimit = 40; renderSensorCatalog(); });
catalogMore?.addEventListener('click', () => { catalogLimit += 40; renderSensorCatalog(); });
sensorCatalog?.addEventListener('toggle', () => {
  syncDiagnostic();
  if (sensorCatalog.open) { lastCatalogFetch = 0; void refreshSensorCatalog(); }
  else clearCatalog('waiting');
});
streamSettings?.addEventListener('toggle', () => {
  syncDiagnostic();
  if (streamSettings.open) { void refreshPawnio(); void refreshSamplingPrivilege(); void refreshSensorCatalog(); }
  else clearCatalog('waiting');
});

// Only report sampled fields, never infer hardware availability from a fallback value.
function showBindingSignal(element=document.querySelector('.binding-signal')){
  if(!element)return;
  const key=element.dataset.binding.replace(/^data\./,'').replaceAll('.','_');
  element.hidden=!key;
  if(!key)return;
  const report=sensorLastReport;
  const custom=key.startsWith('lhm_');
  const simulated=previewLoad!==null;
  const sampled=report?.phase==='live' && report.sampled?.includes(key);
  let label='未采样 · 请检查缺省值';
  if(simulated)label=custom?'硬件目录不参与模拟':'模拟读数 · 仅限预览';
  else if(custom)label='硬件目录 · 请在连接与设置中核对';
  else if(['sys_online','online'].includes(key))label='采样在线状态';
  else if(sampled)label='已采到 · 实时读数';
  else if(report?.phase==='live'||report?.phase==='empty')label='未采到此项 · 请检查缺省值';
  else if(report?.phase==='waiting')label='正在等待采样';
  else if(report?.phase==='failed')label='采样失败 · 检查连接与设置';
  else if(report?.phase==='unknown')label='采样状态未知';
  if(!simulated && !custom && !sampled && report?.phase==='live' && !report?.bridge_elevated && samplingPrivilege==='standard' &&
     ['cpu_temp','cpu_power','cpu_fan_rpm','sys_fan_rpm','pump_rpm','mb_temp'].includes(key)){
    label='普通权限未采到 · 此项可能需要管理员权限';
  }
  if(element.textContent!==label)element.textContent=label;
  element.dataset.live=String(Boolean(sampled&&!simulated));
}

function showSensorStatus(sensor) {
  if (sensorBusy || !sensorPanel) return;
  sensorLastReport = sensor;
  showBindingSignal();
  sensorPanel.hidden = !sensor?.available;
  if (!sensor?.available) {
    if (catalogReport?.sensors?.length) clearCatalog('stopped');
    lastPawnioCheck = 0;
    samplingPrivilege = null;
    return;
  }
  if (!lastPawnioCheck) void refreshPawnio();
  renderSamplingPrivilege(sensor);
  if (!samplingPrivilege) void refreshSamplingPrivilege();
  if (!['live','empty','waiting'].includes(sensor.phase) && catalogReport?.phase !== sensor.phase) clearCatalog(sensor.phase);
  else if (sensor.phase === 'waiting' && sensorPreviousPhase !== 'waiting') clearCatalog('waiting');
  void refreshSensorCatalog();
  if (sensorStatus.textContent !== sensor.message) sensorStatus.textContent = sensor.message;
  sensorStatus.dataset.kind = sensor.phase === 'failed' ? 'error' :
    (sensor.phase === 'live' ? 'ok' : 'idle');
  sensorStart.disabled = (sensor.mode === 'manual' && Boolean(sensor.running)) || !invoke;
  sensorStop.disabled = (!sensor.running && sensor.mode === 'paused') || !invoke;
  if (sensorAutomatic) sensorAutomatic.disabled = !invoke || !sensor.mode || sensor.mode === 'auto';
  syncDiagnostic();
  renderSensorCoverage();
  const phaseChanged = sensorPreviousPhase !== sensor.phase;
  sensorPreviousPhase = sensor.phase;
  if (phaseChanged || (['live','empty'].includes(sensor.phase) && Date.now() - lastSensorPreview > 1400)) {
    lastSensorPreview = Date.now();
    livePreviewNeeded = true;
  }
  // Status polling only refreshes readings on the already validated preview.
  void refreshLivePreview();
}

async function changeSensor(intent) {
  const button = ({manual: sensorStart, pause: sensorStop, auto: sensorAutomatic})[intent];
  const start = intent !== 'pause';
  if (!invoke || sensorBusy || !button || button.disabled) return;
  sensorBusy = true;
  clearCatalog(start ? 'waiting' : 'stopped');
  ++streamStatusGeneration;
  sensorStart.disabled = sensorStop.disabled = true;
  sensorStatus.textContent = start ? '正在请求启动传感器采样…' : '正在停止采样…';
  try {
    const command = ({manual: 'editor_sensor_start', pause: 'editor_sensor_stop', auto: 'editor_sensor_automatic'})[intent];
    const status = await invoke(command);
    sensorBusy = false;
    showSensorStatus(status);
  } catch (error) {
    sensorBusy = false;
    sensorStatus.textContent = errorMessage(error);
    sensorStatus.dataset.kind = 'error';
    await refreshStreamStatus();
  }
}

sensorStart?.addEventListener('click', () => void changeSensor('manual'));
sensorStop?.addEventListener('click', () => void changeSensor('pause'));
sensorAutomatic?.addEventListener('click', () => void changeSensor('auto'));

let requestedRate=4;
const rateChoices=Array.from(document.querySelectorAll('#rate-picker button'));
for(const button of rateChoices){
  button.onclick=()=>{
    requestedRate=Number(button.dataset.fps);
    for(const item of rateChoices)item.setAttribute('aria-pressed',String(item===button));
  };
}

function showRate(status,active){
  const live=byId('live-rate'), output=byId('measured-rate'), stats=byId('rate-stats');
  const running=status.state==='running', recovering=status.state==='starting'&&status.message?.includes('等待设备');
  const latest=(status.lines||[]).slice().reverse().find(line=>/^HUD_(RATE|RECONNECT) /.test(line));
  const rate=latest?.match(/^HUD_RATE (4|6|8) ([0-9.]+) (\d+) (\d+)$/);
  for(const item of rateChoices){
    item.disabled=active||streamAction;
    item.setAttribute('aria-pressed',String(Number(item.dataset.fps)===(running&&rate?Number(rate[1]):requestedRate)));
  }
  live.hidden=!recovering&&!(running&&rate);
  live.textContent=recovering?'等待重连':running&&rate?rate[2]+' fps':'';
  output.textContent=live.textContent||(running?'测速中':active?'连接中':'未推屏');
  stats.textContent=running&&rate?
    '已写 '+rate[3]+' 帧 · 复用 '+Math.max(0,Number(rate[3])-Number(rate[4]))+' 帧 · 目标 '+rate[1]+' fps':
    recovering?'设备恢复后尝试重新连接，点击停止可取消。':'停止后可切换，帧率不改变传感器采样频率。';
  const count=byId('coverage-count'),sensor=status.sensor;
  count.hidden=!sensor?.available;
  count.textContent=sensor?.phase==='live'?'内置通道 · 已采到 '+(sensor.sampled?.length??0)+' / 16 项':'内置通道 · 暂无实时读数';
}
function showStreamStatus(status) {
  if (!status) return;
  if (Number.isInteger(status.session) && status.session < sceneSession) return;
  if (Number.isInteger(status.session)) sceneSession = status.session;
  showSensorStatus(status.sensor);
  sceneStream = status;
  showSceneEvidence();
  const state = status.state || 'idle';
  byId('sensor-profile').hidden = status.bridge !== 'not-bundled';
  const bridge = status.bridge === 'local-optional' ? '新版采样独立启停' : (BRIDGE_LABEL_EXTRA[status.bridge] || BRIDGE_LABEL[status.bridge] || status.bridge);
  const telemetry = TELEMETRY_LABEL[status.telemetry] || status.telemetry;
  const detail = status.telemetry_detail ? `（${status.telemetry_detail}）` : '';
  const pid = status.pid ? `PID ${status.pid}` : '';
  const headline = STATE_LABEL[state] || STREAM_LABEL[state] || state;
  // Avoid printing the same sentence twice when the message repeats the label.
  const parts = [headline, status.message === headline ? null : status.message, bridge, telemetry + detail, pid];
  const summary = parts.filter(Boolean).join(' · ');
  if (streamStatus.textContent !== summary) streamStatus.textContent = summary;
  const badge = BADGE_LABEL[state] || headline;
  if (streamBadge.textContent !== badge) streamBadge.textContent = badge;
  streamBadge.title = summary;
  streamBadge.dataset.kind = streamStatus.dataset.kind = state === 'running' ? 'ok' :
    (state === 'failed' || state === 'stopped-error' ? 'error' :
      (['starting', 'stopping', 'stop-timeout', 'stopped-unconfirmed'].includes(state) ? 'warning' : 'idle'));
  const active = state === 'starting' || state === 'running' || state === 'stopping'
    || (state === 'stop-timeout' && Boolean(status.pid));
  lastStreamWasActive = active;
  showRate(status,active);
  streamStart.disabled = active || !invoke || streamAction;
  streamStop.disabled = !active || !invoke || streamAction;
  const lines = Array.isArray(status.lines) ? status.lines : [];
  streamEmpty.hidden = lines.length > 0;
  streamLog.hidden = lines.length === 0;
  const log = lines.slice(-40).join('\n');
  if (streamLog.textContent !== log) streamLog.textContent = log;
}

async function refreshStreamStatus() {
  if (!invoke || streamAction || streamQueryInFlight) return;
  const generation = streamStatusGeneration;
  streamQueryInFlight = true;
  try {
    const status = await invoke(COMMAND.streamStatus);
    if (generation !== streamStatusGeneration) return;
    if (!status) throw new Error('未收到推屏状态');
    showStreamStatus(status);
  } catch (error) {
    if (generation !== streamStatusGeneration) return;
    streamStatus.textContent = `推屏状态查询失败：${errorMessage(error)}`;
    streamStatus.dataset.kind = 'error';
    sceneStream = null;
    showSceneEvidence();
    byId('live-rate').hidden=true;
    byId('measured-rate').textContent='状态未知';
    streamBadge.textContent = '推屏状态未知';
    if (sensorLastReport?.available) showSensorStatus({...sensorLastReport, phase:'unknown', sampled:null, message:'采样状态查询失败'});
    streamBadge.dataset.kind = 'warning';
    streamBadge.title = streamStatus.textContent;
    streamStart.disabled = true;
    // When last known active, an explicit Stop is still available.
    streamStop.disabled = !lastStreamWasActive;
  } finally {
    streamQueryInFlight = false;
  }
}

async function startStream() {
  if (streamAction || streamStart.disabled) return;
  streamAction = true;
  ++streamStatusGeneration;
  streamStart.disabled = streamStop.disabled = true;
  setNotice('正在启动推屏…');
  try {
    const started = await invoke(COMMAND.streamStart,{fps:requestedRate});
    streamAction = false;
    showStreamStatus(started);
    setNotice('已提交启动推屏请求，结果见推屏状态与日志');
  } catch (error) {
    streamAction = false;
    setNotice(`启动推屏失败：${errorMessage(error)}`, true);
    await refreshStreamStatus();
  }
}

async function stopStream() {
  if (streamAction || streamStop.disabled) return;
  streamAction = true;
  ++streamStatusGeneration;
  streamStart.disabled = streamStop.disabled = true;
  setNotice('正在停止推屏…');
  try {
    const stopped = await invoke(COMMAND.streamStop);
    streamAction = false;
    showStreamStatus(stopped);
    if (stopped.state === 'stopped') {
      setNotice('推屏已停止并确认释放接口');
    } else if (stopped.state === 'stop-timeout') {
      setNotice('推屏未在超时内退出，仍在运行；请展开日志查看', true);
    } else {
      setNotice(`推屏停止结果：${stopped.message}`, true);
    }
  } catch (error) {
    streamAction = false;
    setNotice(`停止推屏失败：${errorMessage(error)}`, true);
    await refreshStreamStatus();
  }
}

const autoStreamToggle = byId('auto-stream');
const loginStartupToggle = byId('login-startup');
let autoStreamEnabled = false;
let loginStartupEnabled = false;

async function initAutoStream() {
  const [autoResult, loginResult] = await Promise.allSettled([
    invoke('editor_auto_stream_setting'),
    invoke('editor_login_startup_setting'),
  ]);
  if (autoResult.status === 'fulfilled') {
    autoStreamEnabled = autoResult.value;
    autoStreamToggle.checked = autoResult.value;
    if (autoResult.value) {
      try {
        await invoke('editor_auto_stream_outcome');
        void refreshStreamStatus();
      } catch (error) {
        streamStatus.textContent = `自动推流未启动 · ${errorMessage(error)}`;
        setNotice(streamStatus.textContent, true);
      }
    }
  } else {
    streamStatus.textContent = `自动推流设置读取失败 · ${errorMessage(autoResult.reason)}`;
    setNotice(streamStatus.textContent, true);
  }
  if (loginResult.status === 'fulfilled') {
    loginStartupEnabled = loginResult.value;
    loginStartupToggle.checked = loginResult.value;
  } else {
    loginStartupToggle.disabled = true;
    loginStartupToggle.title = errorMessage(loginResult.reason);
  }
  autoStreamToggle.disabled = false;
  if (loginResult.status === 'fulfilled') loginStartupToggle.disabled = false;
}

if (invoke) {
  void eventApi?.listen?.('tray-action', (event) => {
    const message = typeof event?.payload === 'string' && event.payload ? event.payload : '托盘操作已执行，结果见推屏状态';
    setNotice(message);
  });
  void eventApi?.listen?.('tray-action-error', (event) => {
    const message = typeof event?.payload === 'string' && event.payload ? event.payload : '后端返回未知错误';
    setNotice(`托盘操作失败 · ${message}`, true);
  });
  const quitListener = eventApi?.listen?.('tray-quit-request', async () => {
    // Acknowledge receipt immediately: the backend watchdog only force-exits
    // when the WebView is actually gone. Keep the normal dirty-draft flow.
    void invoke('editor_ack_tray_quit', {}).catch(() => {});
    if (parking || fileBusy || documentAction || graphPending > propertyPending || dragBusy() || discardDialog.open) {
      setNotice('当前操作完成后再从托盘退出', true);
      return;
    }
    await withDocumentAction(async () => {
      if (isDirty() && !(await confirmDiscard())) {
        setNotice('已取消退出，未保存草稿仍保留');
        return;
      }
      try {
        await invoke(COMMAND.quitAfterConfirmation, {});
      } catch (error) {
        setNotice('退出失败，推流未确认停止 · ' + errorMessage(error), true);
      }
    }, { allowDiscard: true });
  });
  const parkListener = eventApi?.listen?.('editor-park-request', () => { void parkInterface(true); });
  void Promise.all([uiRestored, quitListener, parkListener]).then(async ([restored]) => {
    if (!restored) return; // restoration failed: do not acknowledge or discard the host's snapshot
    await invoke(COMMAND.frontendReady, restored);
    lifecycleReady = true;
    updateDocumentState();
  }).catch((error) => setNotice('编辑器恢复状态未确认 · ' + errorMessage(error), true));
  loginStartupToggle.addEventListener('change', async () => {
    loginStartupToggle.disabled = true;
    try {
      await invoke('editor_set_login_startup', { enabled: loginStartupToggle.checked });
      loginStartupEnabled = loginStartupToggle.checked;
      setNotice(loginStartupEnabled ? '已设置登录 Windows 时启动客户端' : '已关闭 Windows 登录自启');
    } catch (error) {
      loginStartupToggle.checked = loginStartupEnabled;
      setNotice(`登录自启设置失败 · ${errorMessage(error)}`, true);
    } finally {
      loginStartupToggle.disabled = false;
    }
  });
  autoStreamToggle.addEventListener('change', async () => {
    autoStreamToggle.disabled = true;
    try {
      await invoke('editor_set_auto_stream', { enabled: autoStreamToggle.checked });
      autoStreamEnabled = autoStreamToggle.checked;
      setNotice(autoStreamEnabled ? '下次启动将尝试使用已应用场景自动推流' : '已关闭启动时自动推流');
    } catch (error) {
      autoStreamToggle.checked = autoStreamEnabled;
      setNotice(`设置保存失败 · ${errorMessage(error)}`, true);
    } finally {
      autoStreamToggle.disabled = false;
    }
  });
  async function refreshFfmpegStatus() {
    try {
      const path = await invoke('editor_ffmpeg_path');
      ffmpegStatus.textContent = path
        ? 'Windows 解码优先。FFmpeg 后备已找到。'
        : 'Windows 解码优先。外置 FFmpeg 未配置（可选，仅系统解不开时使用）。';
      ffmpegStatus.dataset.kind = path ? 'ok' : 'neutral';
      ffmpegStatus.title = path || '若系统无法解码，请到 FFmpeg 官网选择 Windows 构建，解压并选择 bin/ffmpeg.exe';
      ffmpegTest.disabled = !path;
    } catch (error) {
      ffmpegStatus.textContent = `FFmpeg 状态查询失败：${errorMessage(error)}`;
      ffmpegStatus.dataset.kind = 'error';
    }
  }
  ffmpegPick.addEventListener('click', async () => {
    ffmpegPick.disabled = true;
    try {
      const path = await invoke('editor_choose_ffmpeg');
      if (path) {
        setNotice(`FFmpeg 已设置为 ${path}`);
        await refreshFfmpegStatus();
        schedulePreview(true);
      }
    } catch (error) {
      setNotice(`设置 FFmpeg 失败 · ${errorMessage(error)}`, true);
    } finally {
      ffmpegPick.disabled = false;
    }
  });
  ffmpegTest.addEventListener('click', async () => {
    ffmpegTest.disabled = true;
    try {
      await invoke('editor_test_ffmpeg');
      setNotice('FFmpeg 可用。仍优先尝试 Windows 系统解码。');
    } catch (error) {
      setNotice('FFmpeg 测试失败：' + errorMessage(error), true);
    } finally {
      await refreshFfmpegStatus();
    }
  });
  ffmpegHelp.addEventListener('click', async () => {
    try {
      await invoke('editor_open_ffmpeg_site');
      setNotice('在官网选择 Windows 构建，手动下载、解压，再选择 bin/ffmpeg.exe。不会自动下载或安装。');
    } catch (error) {
      setNotice(errorMessage(error), true);
    }
  });
  void refreshFfmpegStatus();
  void initAutoStream();
  streamStart.addEventListener('click', startStream);
  streamStop.addEventListener('click', stopStream);
  streamPolling = setInterval(refreshStreamStatus, 700);
  refreshStreamStatus();
}

// ---- Drag to move a selected element (transactional draft) ---------------
// While the pointer is down the draft text is never touched: only a temporary
// preview is rendered. The draft changes once, on pointerup, or not at all.
let dragState = null;
let pendingDrag = null;
// A quick release can still commit after the drag-begin reply arrives.
let releasedDragPending = false;
let suppressClick = false;
let dragGesture = 0;
// Bumped whenever a document is shown, so a response from a gesture started in
// an earlier document cannot write into the one now open.
let documentGeneration = 0;

function canvasPointFrom(event) {
  const rect = canvas.getBoundingClientRect();
  if (!rect.width || !rect.height) return null;
  return {
    x: clamp(Math.floor((event.clientX - rect.left) * SIZE / rect.width)),
    y: clamp(Math.floor((event.clientY - rect.top) * SIZE / rect.height)),
  };
}

async function renderTemp(state, dx, dy) {
  const result = await invoke(COMMAND.dragFrame, { token: state.token, dx, dy });
  if (!result?.pngBase64) return false;
  const image = await decodeFrame(result.pngBase64);
  if (dragState !== state) return false;
  const b = result.bounds;
  state.liveBounds = Array.isArray(b) && b.length === 4 && b.every(Number.isFinite)
    ? { x: b[0], y: b[1], width: b[2], height: b[3] } : null;
  frame = { image, revision, safeArea: frame?.safeArea ?? DEFAULT_SAFE_AREA };
  draw();
  return true;
}

function onHandle(point, candidate = marker) {
  if (!point || !candidate?.resizable || !validBounds(candidate.bounds)) return false;
  const h = resizeHandleRect(candidate.bounds);
  return Math.abs(point.x - h.cx) <= h.halfWidth + 4 &&
    Math.abs(point.y - h.cy) <= h.halfHeight + 4;
}

function resizeHandleRect(bounds) {
  const side = Math.max(18, Math.min(24, Math.round(Math.min(bounds.width, bounds.height) / 2.5)));
  const halfWidth = side / 2;
  const halfHeight = side / 2;
  const cx = bounds.x + bounds.width, cy = bounds.y + bounds.height;
  return {
    x: cx - halfWidth,
    y: cy - halfHeight,
    cx, cy, halfWidth, halfHeight,
    width: side,
    height: side,
  };
}

// Outline the element as the pointer drags it, before the backend commit.
function dragBounds(state) {
  if (!state || !validBounds(state.startBounds)) return null;
  const b = state.startBounds;
  const dx = state.last.x - state.from.x;
  const dy = state.last.y - state.from.y;
  if (state.mode !== 'resize') {
    return { x: b.x + dx, y: b.y + dy, width: b.width, height: b.height };
  }
  let width = b.width;
  let height = b.height;
  if (state.resizeKind === 'single') {
    const delta = (dx + dy) / 2;
    width = Math.max(1, b.width + delta);
    height = Math.max(1, b.height + delta);
  } else if (state.resizeKind === 'uniform') {
    const scale = ((b.width + dx) / b.width + (b.height + dy) / b.height) / 2;
    width = Math.max(1, b.width * scale);
    height = Math.max(1, b.height * scale);
  } else {
    width = Math.max(1, b.width + dx);
    height = Math.max(1, b.height + dy);
  }
  const bottomFixed = state.anchor === 'bottom';
  return { x: b.x, y: bottomFixed ? b.y + b.height - height : b.y, width, height };
}

canvas.addEventListener('pointermove', (event) => {
  if (pendingDrag && !dragState && event.pointerId === pendingDrag.pointerId) {
    const moving = canvasPointFrom(event);
    if (moving) {pendingDrag.end = moving;pendingDrag.noSnap=event.altKey;pendingDrag.axisLock=event.shiftKey;}
  }
  if (dragBusy()) return;
  const point = canvasPointFrom(event);
  if (!point) return;
  cursor = point;
  canvas.style.cursor = onHandle(point) ? 'nwse-resize' : 'move';
});

function beginGesture(event, mode) {
  const point = canvasPointFrom(event);
  if (!point) return null;
  const gesture = ++dragGesture;
  pendingDrag = { gesture, pointerId: event.pointerId, point, cancelled: false, mode,
    end: point, travelled: false, textAtStart: source.value, gen: documentGeneration };
  canvas.setPointerCapture?.(event.pointerId);
  return pendingDrag;
}

async function dragBegin(event) {
  if (!invoke || fileBusy || documentAction || graphDraftFields.size || graphPending > 0 || dragBusy() || event.button !== 0 || event.altKey) return;
  if (frame?.revision !== revision) {
    hitStatus.textContent = '当前文本没有可定位的预览，无法拖动';
    return;
  }
  const point = canvasPointFrom(event);
  const mode = onHandle(point) ? 'resize' : 'move';
  const pending = beginGesture(event, mode);
  if (!pending) return;
  event.preventDefault();
  let start;
  try {
    const bounds = marker?.bounds;
    const inside = validBounds(bounds) && pending.point.x >= bounds.x && pending.point.x < bounds.x + bounds.width
      && pending.point.y >= bounds.y && pending.point.y < bounds.y + bounds.height;
      const anchor = ((mode === 'resize' || (inside && marker?.layer > 0)) && marker?.path)
        ? marker : null;
      start = await invoke(COMMAND.dragBegin, {
        text: source.value, ...pending.point, mode,
        selected: anchor?.path ?? null,
        route: anchor?.route ?? [],
        sx: anchor?.point.x ?? 0,
        sy: anchor?.point.y ?? 0,
      layer: anchor?.layer ?? 0,
    });
  } catch (error) {
    if (pending.travelled) releasedDragPending = false;
    finishGesture(pending);
    hitStatus.textContent = `拖动无法开始 · ${errorMessage(error)}`;
    return;
  }
  if (pending.cancelled || pending.gesture !== dragGesture) {
    // Released before begin answered: a travelled pointer is still a drag and
    // its endpoint must be committed once, not thrown away.
    try {
      // A gesture that started in an earlier document must not commit at all.
      if (start?.movable && pending.travelled && pending.gen === documentGeneration) {
        const end = window.studio?.snapPoint({mode:pending.mode,startBounds:start.bounds,from:pending.point,nodePath:start.nodePath,noSnap:pending.noSnap,axisLock:pending.axisLock},pending.end) ?? pending.end;
        const dx = end.x - pending.point.x;
        const dy = end.y - pending.point.y;
        const text = await invoke(COMMAND.dragCommit, { token: start.token, dx, dy });
        if (pending.gen === documentGeneration && source.value === pending.textAtStart && text !== source.value) {
          source.value = text;
          updateDocumentState();
          if (editorView === 'graph') void refreshGraphModel();
          schedulePreview(true);
          setNotice(`${start.nodePath} ${pending.mode === 'resize' ? '已调整尺寸' : '已移动'}，尚未保存`);
        }
      } else if (start?.token) {
        await invoke?.(COMMAND.dragEnd, { token: start.token }).catch(() => {});
      }
    } catch { /* keep the draft untouched */ }
    finally {
      if (pending.travelled) releasedDragPending = false;
    }
    return;
  }
  pendingDrag = null;
  const accepted = start && (mode === 'resize' ? start.resizable : start.movable);
  if (!accepted) {
    canvas.releasePointerCapture?.(pending.pointerId);
    if (start) hitStatus.textContent = `${start.nodePath} · ${start.reason}`;
    return;
  }
    const previousMarker = marker;
    const sameMarker = previousMarker?.path === start.nodePath;
    const targetBounds = validBounds(start.bounds) ? { ...start.bounds } : (sameMarker ? { ...previousMarker.bounds } : null);
    // The gesture may start on a different element than the previously
    // selected one. Switch the visible marker to the drag target immediately;
    // the old selection must never follow a drag aimed at another element.
    marker = {
      bounds: targetBounds,
      runs: [],
      point: { x: pending.point.x, y: pending.point.y },
      path: start.nodePath,
      route: Array.isArray(start.route) ? start.route : [],
      layer: sameMarker ? previousMarker.layer : 0,
      kind: typeof start.kind === 'string' ? start.kind : (sameMarker ? previousMarker.kind : ''),
      anchor: typeof start.anchor === 'string' && start.anchor ? start.anchor : (sameMarker ? previousMarker.anchor : ''),
      resizable: start.resizable === true,
    };
    selectionPinned = marker.resizable;
    const priorMarker = previousMarker ? { ...previousMarker, bounds: previousMarker.bounds ? { ...previousMarker.bounds } : null, point: previousMarker.point ? { ...previousMarker.point } : null } : null;
    const draggedPath = start.nodePath;
    if (editorView === 'graph') graphSelection = draggedPath;
    dragState = {
      mode,
      resizeKind: start.resizeKind || '',
      token: start.token,
      nodePath: start.nodePath,
      originX: start.origin[0],
      originY: start.origin[1],
      boxWidth: start.bounds?.width ?? marker?.bounds?.width ?? 0,
      boxHeight: start.bounds?.height ?? marker?.bounds?.height ?? 0,
      startBounds: validBounds(targetBounds) ? { ...targetBounds } : null,
      anchor: marker?.anchor ?? '',
      route: marker?.route ?? [],
      priorMarker,
    from: pending.point,
    last: pending.point,
    noSnap:pending.noSnap,axisLock:pending.axisLock,
    pointerId: pending.pointerId,
    originalText: source.value,
    tempText: source.value,
    liveBounds: null,
    pendingHitPoint: { x: pending.point.x, y: pending.point.y },
    seq: 0,
    applied: 0,
  };
  hitStatus.textContent = mode === 'resize'
    ? `${start.nodePath} · 调整尺寸中（松手才提交）`
    : `${start.nodePath} · 拖动中（松手才提交）`;
  if (pending.end && (pending.end.x !== pending.point.x || pending.end.y !== pending.point.y)) {
    dragMoveTo(pending.end);
  }
  draw();
}

function dragMoveTo(point) {
  if (!dragState) return;
  const state = dragState;
  point = window.studio?.snapPoint(state,point) ?? point;
  state.last = point;
  draw();
  if (state.pendingFrame) { state.queuedPoint = point; return; }
  const run = (at) => {
    if (dragState !== state) return;
    state.pendingFrame = true;
    const seq = ++state.seq;
    const dx = at.x - state.from.x;
    const dy = at.y - state.from.y;
    renderTemp(state, dx, dy).then((shown) => {
      if (seq < state.applied || dragState !== state) return;
      state.applied = seq;
      if (shown && source.value === state.originalText) {
        hitStatus.textContent = state.mode === 'resize'
          ? `${state.nodePath} · 调整尺寸中`
          : `${state.nodePath} · 拖动中`;
      }
    }).catch((error) => {
      if (dragState === state) hitStatus.textContent = `拖动失败 · ${errorMessage(error)}`;
    }).finally(() => {
      state.pendingFrame = false;
      const next = state.queuedPoint;
      state.queuedPoint = null;
      if (next && dragState === state) run(next);
    });
  };
  run(point);
}

function dragMove(event) {
  if (!dragState || event.pointerId !== dragState.pointerId) return;
  const point = canvasPointFrom(event);
  if (point) { dragState.noSnap=event.altKey; dragState.axisLock=event.shiftKey; dragMoveTo(point); }
}

function travelledFrom(pending) {
  return Math.abs(pending.end.x - pending.point.x) > 2 || Math.abs(pending.end.y - pending.point.y) > 2;
}

function finishGesture(pending) {
  pending.cancelled = true;
  if (pendingDrag === pending) pendingDrag = null;
  canvas.releasePointerCapture?.(pending.pointerId);
  dragGesture += 1;
}

async function commitDrag(point) {
  const state = dragState;
  const dx = point.x - state.from.x;
  const dy = point.y - state.from.y;
  const text = await invoke(COMMAND.dragCommit, { token: state.token, dx, dy });
  if (dragState !== state || source.value !== state.originalText) return;
  if (text !== state.originalText) {
    source.value = text;
    state.moved = true;
    updateDocumentState();
    if (editorView === 'graph') void refreshGraphModel();
  }
}

function isTextSelection() {
  return marker?.kind === 'text' && marker.resizable && validBounds(marker.bounds);
}

async function dragEnd(event) {
  const pending = pendingDrag;
  if (pending) {
    const point = event ? canvasPointFrom(event) : null;
    if (point) {pending.end = point;pending.noSnap=event?.altKey;pending.axisLock=event?.shiftKey;}
    pending.travelled = travelledFrom(pending);
    const travelled = pending.travelled;
    releasedDragPending = travelled;
    finishGesture(pending);
    if (travelled) {
      suppressClick = true;
      setTimeout(() => { suppressClick = false; }, 0);
    }
    return;
  }
  if (!dragState || dragState.settling) return;
  if (event?.pointerId != null && event.pointerId !== dragState.pointerId) return;
  const state = dragState;
  state.settling = true;
  const point = (event ? canvasPointFrom(event) : null) ?? state.last;
  const clickDistance = Math.max(Math.abs(point.x - state.from.x), Math.abs(point.y - state.from.y));
  if (state.mode === 'move' && clickDistance <= 2) {
    // A press/release with no real movement is a click. End the provisional
    // backend gesture and select explicitly here, so selection no longer
    // depends on whether the native click event races the async drag start.
    await invoke?.(COMMAND.dragEnd, { token: state.token }).catch(() => {});
    dragState = null;
    canvas.releasePointerCapture?.(state.pointerId);
    dragGesture += 1;
    suppressClick = true;
    setTimeout(() => { suppressClick = false; }, 80);
    await hitTest(point);
    return;
  }
  if (state.mode === 'resize') suppressClick = true;
  // A travelled pointer release also emits a native click; swallow it before
  // the awaits so it cannot run a stale hit test while the preview refreshes.
  suppressClick = true;
  setTimeout(() => { suppressClick = false; }, 0);
  let resized = false;
  let rejected = null;
  if (editorView === 'graph') graphSelection = state.nodePath;
  try {
    state.noSnap=event?.altKey;state.axisLock=event?.shiftKey;
    await commitDrag(window.studio?.snapPoint(state,point) ?? point);
    resized = state.moved && state.mode === 'resize';
  } catch (error) {
    // The draft keeps its original text; tell the user why the gesture vanished.
    rejected = errorMessage(error);
  }
  await invoke?.(COMMAND.dragEnd, { token: state.token }).catch(() => {});
  dragState = null;
  canvas.releasePointerCapture?.(state.pointerId);
  dragGesture += 1;
  // Keep the dragged element selected after the drop, for both move and resize.
  await schedulePreview(true, state.nodePath);
  if (!state.moved && rejected) {
    setNotice(`未提交调整 · ${rejected}`, true);
  }
  if (state.moved) {
    suppressClick = true;
    setTimeout(() => { suppressClick = false; }, 0);
    const done = state.mode === 'resize' ? '已调整尺寸' : '已移动';
    setNotice(`${state.nodePath} ${done}，尚未保存`);
    if (marker?.path === state.nodePath && marker.resizable) {
      selectionPinned = true;
      hitStatus.textContent = `${state.nodePath} · ${done}，选框已保留，可继续拖动或拖黄色角框`;
      setTimeout(() => { suppressClick = false; }, 0);
      return;
    }
    hitStatus.textContent = marker?.path === state.nodePath ? `${state.nodePath} · ${done}，选框已保留` : `${state.nodePath} · ${done}，点「保存」写回文件`;
  }
  if (state.mode === 'resize') setTimeout(() => { suppressClick = false; }, 0);
}

async function dragCancel(event) {
  const pending = pendingDrag;
  if (pending) {
    finishGesture(pending);
    setNotice('已取消拖动');
    return;
  }
  if (!dragState || dragState.settling) return;
  if (event?.pointerId != null && event.pointerId !== dragState.pointerId) return;
  const state = dragState;
  state.settling = true;
  dragState = null;
  canvas.releasePointerCapture?.(state.pointerId);
  dragGesture += 1;
  await invoke?.(COMMAND.dragEnd, { token: state.token }).catch(() => {});
  // The draft was never touched, so only the temporary preview is discarded.
  marker = state.priorMarker ? { ...state.priorMarker } : null;
  selectionPinned = marker?.resizable === true;
  setNotice(`已取消对 ${state.nodePath} 的${state.mode === 'resize' ? '调整' : '移动'}`);
  await schedulePreview(true, marker?.path ?? null);
}

canvas.addEventListener('pointerdown', (event) => void dragBegin(event));
canvas.addEventListener('pointermove', dragMove);
canvas.addEventListener('pointerup', (event) => void dragEnd(event));
canvas.addEventListener('pointercancel', (event) => void dragCancel(event));
canvas.addEventListener('lostpointercapture', () => void dragEnd());
window.addEventListener('pointerup', (event) => void dragEnd(event));
window.addEventListener('keydown', (event) => {
  // The gesture starts before editor_drag_begin answers, so a cancel must also
  // reach the pending state; otherwise a later release would still commit.
  if (event.key === 'Escape' && (dragState || pendingDrag)) {
    event.preventDefault();
    dragCancel();
  }
});
