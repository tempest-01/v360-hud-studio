// Studio controls share the native editor's single JSONC draft. No layout data is persisted here.
(() => {
  const rail = document.createElement('nav');
  rail.id = 'insert-rail';
  rail.setAttribute('aria-label','添加元素');
  const symbols = {text:'T',rect:'▭',progress:'▰',line:'╱',arrow:'➜',icon:'✧',image:'▧',video:'▷',polygon:'⬡'};
  for (const option of graphAddType.options) {
    const button = document.createElement('button');
    const icon = document.createElement('b');
    icon.textContent = symbols[option.value] || '+';
    icon.setAttribute('aria-hidden','true');
    button.append(icon,option.textContent);
    button.title = '添加' + option.textContent;
    button.onclick = () => {
      if (graphAddButton.disabled || blocked()) return;
      graphAddType.value = option.value;
      graphAddButton.click();
    };
    rail.append(button);
  }
  const mirrorAdd = () => { rail.inert = graphAddButton.disabled; };
  new MutationObserver(mirrorAdd).observe(graphAddButton,{attributes:true,attributeFilter:['disabled']});
  mirrorAdd();
  workspace.prepend(rail);
  const undo = byId('undo-edit'), redo = byId('redo-edit');
  const query = byId('layer-query'), dock = byId('dock-position'), grip = byId('resize-layers');
  const theme = byId('theme'), pane = workspace.querySelector('.layer-pane');
  const collapsed = new Set();
  let entries = [], index = -1, generation = -1, rows = [], typing = 0, resize = null;
  let prefs = {};
  try { prefs = JSON.parse(localStorage.getItem('studio.workspace.v1')) || {}; } catch {}
  if (typeof prefs !== 'object') prefs = {};
  function view() {
    const bottom = prefs.bottom === true;
    document.documentElement.dataset.theme = prefs.light ? 'light' : 'dark';
    theme.textContent = prefs.light ? '深色' : '浅色';
    workspace.dataset.dock = bottom ? 'bottom' : 'left';
    dock.textContent = bottom ? '移到左侧' : '移到底部';
    grip.setAttribute('aria-orientation', bottom ? 'horizontal' : 'vertical');
    workspace.style.setProperty('--rail', (Number(prefs.width) || 248) + 'px');
    workspace.style.setProperty('--shelf', (Number(prefs.height) || 192) + 'px');
  }
  function persist() {
    try { localStorage.setItem('studio.workspace.v1', JSON.stringify(prefs)); } catch {}
  }
  theme.onclick = () => { prefs.light = !prefs.light; view(); persist(); };
  dock.onclick = () => { prefs.bottom = !prefs.bottom; view(); persist(); locate(); };
  function resizeTo(size) {
    const bottom = prefs.bottom;
    const max = bottom ? workspace.clientHeight - 260 : workspace.clientWidth * 0.35;
    const value = Math.max(bottom ? 165 : 205, Math.min(size, max));
    prefs[bottom ? 'height' : 'width'] = Math.round(value);
    view();
  }
  grip.onpointerdown = e => {
    if (e.button !== 0) return;
    grip.setPointerCapture(e.pointerId);
    resize = { x: e.clientX, y: e.clientY, w: pane.offsetWidth, h: pane.offsetHeight };
  };
  grip.onpointermove = e => {
    if (resize) resizeTo(prefs.bottom ? resize.h + resize.y - e.clientY : resize.w + e.clientX - resize.x);
  };
  grip.onlostpointercapture = () => { resize = null; persist(); };
  grip.ondblclick = () => { delete prefs[prefs.bottom ? 'height' : 'width']; view(); persist(); };
  grip.onkeydown = e => {
    if (!e.key.startsWith('Arrow')) return;
    e.preventDefault();
    resizeTo((prefs.bottom ? pane.offsetHeight : pane.offsetWidth) +
      (['ArrowUp','ArrowRight'].includes(e.key) ? 10 : -10));
    persist();
  };
  function filter() {
    const term = query.value.trim().toLowerCase();
    let count = 0;
    for (const row of rows) {
      const { node, item, parents, toggle } = row;
      item.hidden = term ? !row.label.includes(term) : parents.some(p => collapsed.has(p));
      if (!item.hidden) count++;
      if (toggle) {
        toggle.textContent = collapsed.has(node.path) ? '▸' : '▾';
        toggle.setAttribute('aria-expanded', String(!collapsed.has(node.path)));
      }
    }
    if (rows.length && !graphSummary.dataset.invalid)
      graphSummary.textContent = term ? '匹配 ' + count + ' / ' + rows.length : rows.length + ' 个元素';
  }
  function locate() {
    const row = rows.find(r => r.node.path === graphSelection);
    if (!row) return;
    query.value = '';
    row.parents.forEach(p => collapsed.delete(p));
    filter();
    row.item.scrollIntoView({block:'nearest', inline:'nearest'});
  }
  query.oninput = filter;
  byId('locate-layer').onclick = locate;
  graphNodes.addEventListener('wheel', e => {
    if (!prefs.bottom || !e.deltaY || e.shiftKey || e.ctrlKey || graphNodes.scrollWidth <= graphNodes.clientWidth) return;
    graphNodes.scrollLeft += e.deltaY;
    e.preventDefault();
  }, { passive:false });
  function layers(nodes, text) {
    const ancestors = [];
    rows = nodes.map((node,i) => {
      const item = graphNodes.children[i];
      ancestors.length = node.depth;
      const parents = ancestors.slice();
      ancestors.push(node.path);
      let toggle;
      if (nodes[i+1]?.depth > node.depth) {
        toggle = document.createElement('button');
        toggle.className = 'fold';
        toggle.type = 'button';
        toggle.title = '折叠或展开 ' + node.id;
        toggle.onclick = () => {
          query.value = '';
          if (!collapsed.delete(node.path)) collapsed.add(node.path);
          filter();
        };
        item.prepend(toggle);
      }
      return {node,item,parents,toggle,label:[node.id,node.kind,kindLabel(node.kind)].join(' ').toLowerCase()};
    });
    bindSelection(nodes, text);
    filter();
  }

  // Keep text, not rendered images, file handles or applied snapshots.
  function reset() {
    clearSelection();
    generation = -1; entries = []; index = -1; rows = []; typing = 0;
    query.value = ''; collapsed.clear(); undo.disabled = redo.disabled = true;
  }
  function begin() { generation = documentGeneration; sync(true); }
  function blocked() {
    return !openedPath || generation !== documentGeneration || fileBusy || documentAction ||
      mediaPickerBusy || graphPending || graphDraftFields.size || backgroundEdit || dragBusy() ||
      document.querySelector('dialog[open]');
  }
  function sync(busy) {
    if (generation !== documentGeneration) return;
    if (editorView !== 'graph' || modelText !== source.value) clearSelection();
    const text = source.value;
    if (entries[index]?.text !== text) {
      const now = performance.now();
      const input = document.activeElement === source && editorView === 'jsonc';
      const coalesce = input && typing && now - typing < 550 && index > 0 &&
        index === entries.length-1 && entries[index].text !== savedText;
      if (!coalesce) index++;
      entries.splice(index, entries.length, {text, selection:graphSelection});
      typing = input ? now : 0;
      let bytes = entries.reduce((sum,item) => sum + item.text.length * 2, 0);
      while (index > 0 && (entries.length > 51 || bytes > 8388608)) {
        bytes -= entries.shift().text.length * 2;
        index--;
      }
    }
    undo.disabled = busy || !!graphDraftFields.size || index < 1;
    redo.disabled = busy || !!graphDraftFields.size || index >= entries.length-1;
  }
  function step(delta) {
    if (blocked() || !entries[index+delta]) return;
    const item = entries[index += delta];
    typing = 0;
    source.value = item.text;
    graphSelection = item.selection;
    backgroundUndo = null;
    updateDocumentState();
    void schedulePreview(true);
    if (editorView === 'graph') void refreshGraphModel();
    setNotice(delta < 0 ? '已撤销草稿修改' : '已重做草稿修改');
  }
  undo.onclick = () => step(-1);
  redo.onclick = () => step(1);
  window.addEventListener('keydown', e => {
    if (e.isComposing || !e.ctrlKey || e.altKey || e.defaultPrevented) return;
    if (e.target !== source && e.target.closest?.('input,textarea,select,[contenteditable]')) return;
    const key = e.key.toLowerCase();
    if (key !== 'z' && key !== 'y') return;
    e.preventDefault();
    step(key === 'y' || e.shiftKey ? 1 : -1);
  });
  // Selection is scoped to one verified model. Only commit a whole batch after every edit succeeds.
  let modelText = null, selected = [], boxes = [], gesture = null, epoch = 0, anchor = '';
  const tools = byId('selection-tools'), arrange = byId('arrange');
  function clearSelection() {
    epoch++;
    selected = []; boxes = []; gesture = null;
    tools.hidden = true;
    graphProperties.hidden = false;
    if (rows.length) graphLayerActions.hidden = false;
    for (const row of rows) row.item.querySelector('[data-node-path]')?.setAttribute('aria-pressed', String(row.node.path === graphSelection));
  }
  function bindSelection(nodes, text) {
    modelText = text;
    clearSelection();
    const current = nodes.find(n => n.path === graphSelection);
    anchor = current?.path;
    if (current?.kind === 'group') select([current]);
  }
  function pick(node, event) {
    if (blocked() || modelText !== source.value) return true;
    if (!event.ctrlKey && !event.shiftKey) {
      clearSelection();
      anchor = node.path;
      return false;
    }
    if (!node.path.startsWith('$.nodes[')) { setNotice('共享片段请在 JSONC 中编辑', true); return true; }
    const siblings = rows.map(r => r.node).filter(n => n.path.slice(0,n.path.lastIndexOf('[')) === node.path.slice(0,node.path.lastIndexOf('[')));
    const first = siblings.find(n => n.path === anchor);
    if (!first) { setNotice('请先单击同一父组下的图层，再按 Ctrl 或 Shift 加选', true); return true; }
    let next;
    if (event.shiftKey) {
      next = siblings.filter(n => n.index >= Math.min(first.index,node.index) && n.index <= Math.max(first.index,node.index));
    } else {
      const paths = new Set(selected.length ? selected.map(n => n.path) : [first.path]);
      if (!paths.delete(node.path)) paths.add(node.path);
      next = siblings.filter(n => paths.has(n.path));
    }
    if (next.length > 64) { setNotice('一次最多选择 64 层', true); return true; }
    if (next.length < 2) { clearSelection(); void selectGraphNode(next[0] || node); }
    else select(next);
    return true;
  }
  function select(nodes) {
    selected = nodes;
    const many = selected.length > 1;
    tools.hidden = false;
    graphProperties.hidden = many;
    graphLayerActions.hidden = many;
    arrange.hidden = !many;
    byId('selection-count').textContent = many ? '已选 ' + nodes.length + ' 个图层' : '图层组';
    byId('make-group').hidden = byId('clear-selection').hidden = !many;
    byId('break-group').hidden = many;
    for (const row of rows) row.item.querySelector('[data-node-path]').setAttribute('aria-pressed',String(nodes.includes(row.node)));
    if (many) {
      marker = null; selectionPinned = false; hitRequest++;
      void measure();
    }
  }
  async function measure() {
    if (selected.length < 2 || frame?.revision !== revision || modelText !== source.value) return;
    const ticket = ++epoch, text = source.value, rev = revision;
    boxes = [];
    try {
      const next = [];
      for (const n of selected) {
        const result = await invoke(COMMAND.hit, { text, x:240, y:240, layer:0, nodePath:n.path, route:n.route });
        if (ticket !== epoch || rev !== revision || source.value !== text) return;
        if (!result || result.nodePath !== n.path || !validBounds(result.bounds)) {
          setNotice('部分图层无可用边界，仍可编组。请检查素材或选择可见图层。');
          return;
        }
        next.push({...result.bounds, node:n});
      }
      boxes = next;
      draw();
    } catch (error) { if (epoch === ticket) setNotice(errorMessage(error),true); }
  }
  function batch(operation, offsets) {
    if (blocked() || !selected.length || source.value !== modelText) return;
    const chosen = selected.slice(), text = source.value, gen = documentGeneration;
    const ids = new Set(rows.map(r => r.node.id));
    let count = 1;
    while (ids.has('group-' + count)) count++;
    const name = 'group-' + count;
    void queueGraphEdit(async () => {
      try {
        let draft = text;
        const paths = chosen.map(n => n.path);
        const requests = offsets || [{paths,dx:0,dy:0}];
        for (const request of requests) {
          if (gen !== documentGeneration || source.value !== text) throw new Error('草稿已变化，已取消操作');
          draft = await invoke('editor_graph_selection', {path:openedPath,text:draft,operation,name,...request});
        }
        if (gen !== documentGeneration || source.value !== text) throw new Error('草稿已变化，已取消操作');
        graphSelection = paths[0];
        source.value = draft;
        collapsed.clear();
        clearSelection();
        updateDocumentState();
        const preview = schedulePreview(true);
        await refreshGraphModel();
        await preview;
        if (operation === 'move' && modelText === draft && gen === documentGeneration) {
          const next = rows.map(r => r.node).filter(n => paths.includes(n.path));
          if (next.length === paths.length) select(next);
        }
        setNotice('图层操作已完成 · 仅修改草稿');
      } catch (e) { setNotice(errorMessage(e), true); }
    });
  }
  byId('make-group').onclick = () => batch('group');
  byId('break-group').onclick = () => batch('ungroup');
  byId('clear-selection').onclick = () => { clearSelection(); void refreshGraphModel(); draw(); };
  function extent() {
    const x = Math.min(...boxes.map(b=>b.x)), y = Math.min(...boxes.map(b=>b.y));
    return {x,y,width:Math.max(...boxes.map(b=>b.x+b.width))-x,height:Math.max(...boxes.map(b=>b.y+b.height))-y};
  }
  function arrangeBoxes(action) {
    if (boxes.length < 2) return setNotice('请等待预览，或选择有可见边界的图层');
    const x = ['left','center','right','spaceX'].includes(action);
    const k = x ? 'x':'y', dim = x ? 'width':'height', space = action.startsWith('space');
    const order = boxes.slice().sort((a,b)=>a[k]-b[k]);
    if (space && order.length<3) return setNotice('等距分布至少需要三个图层');
    const area = extent();
    const gap = (area[dim]-order.reduce((s,b)=>s+b[dim],0))/(order.length-1);
    if (space && gap < 0) return setNotice('空间不足，请先拉开图层',true);
    const ratio = ['center','middle'].includes(action) ? .5 : ['right','bottom'].includes(action) ? 1 : 0;
    let cursor = area[k];
    const offsets = order.map(b => {
      const target = space ? cursor : area[k]+ratio*(area[dim]-b[dim]);
      cursor += b[dim]+gap;
      const d = Math.round(target-b[k]);
      return {paths:[b.node.path],dx:x?d:0,dy:x?0:d};
    }).filter(o=>o.dx||o.dy);
    if (offsets.length) batch('move',offsets);
  }
  for (const button of arrange.querySelectorAll('[data-arrange]')) button.onclick = () => arrangeBoxes(button.dataset.arrange);
  function outline() {
    if (!boxes.length || editorView !== 'graph') return;
    const {dx=0,dy=0,snapX,snapY} = gesture || {};
    ctx.save();
    ctx.strokeStyle = '#5ce5bb'; ctx.lineWidth = 1;
    ctx.setLineDash([4,3]);
    for (const b of boxes) ctx.strokeRect(b.x+dx,b.y+dy,b.width,b.height);
    ctx.setLineDash([]);
    const b = extent();
    ctx.strokeRect(b.x+dx,b.y+dy,b.width,b.height);
    ctx.strokeStyle='#ff82cc';
    if (snapX) ctx.strokeRect(240,0,0,480);
    if (snapY) ctx.strokeRect(0,240,480,0);
    ctx.restore();
  }
  canvas.addEventListener('pointerdown', e => {
    if (selected.length<2 || e.button!==0) return;
    e.stopImmediatePropagation();
    if (blocked() || !boxes.length) return;
    const p = canvasPointFrom(e), b = extent();
    if (!p || p.x<b.x || p.y<b.y || p.x>b.x+b.width || p.y>b.y+b.height) {
      clearSelection(); void refreshGraphModel(); draw(); return;
    }
    gesture={p,b,pointer:e.pointerId,dx:0,dy:0};
    canvas.setPointerCapture(e.pointerId);
    e.preventDefault();
  },true);
  canvas.addEventListener('pointermove', e => {
    if (gesture?.pointer !== e.pointerId) return;
    const p=canvasPointFrom(e);
    if (!p) return;
    const g=gesture, b=g.b;
    g.dx=p.x-g.p.x; g.dy=p.y-g.p.y;
    const snap = byId('snap-selection').checked && !e.altKey;
    const x=Math.round(240-b.x-b.width/2), y=Math.round(240-b.y-b.height/2);
    g.snapX=snap && Math.abs(g.dx-x)<=4; g.snapY=snap && Math.abs(g.dy-y)<=4;
    if (g.snapX) g.dx=x;
    if (g.snapY) g.dy=y;
    draw();
  },true);
  canvas.addEventListener('pointerup', e => {
    if (gesture?.pointer!==e.pointerId) return;
    const {dx,dy}=gesture;
    gesture=null;
    draw();
    if (dx||dy) batch('move',[{paths:selected.map(n=>n.path),dx,dy}]);
  },true);
  canvas.addEventListener('click', e=>{ if (selected.length>1) e.stopImmediatePropagation(); },true);
  function cancel() { if (gesture) {gesture=null; draw();} }
  canvas.addEventListener('lostpointercapture',cancel);
  canvas.addEventListener('pointercancel',cancel);
  window.addEventListener('keydown', e=>{
    if (e.key==='Escape') { if (gesture) cancel(); else if (selected.length>1) byId('clear-selection').click(); }
    if (editorView!=='graph' || blocked() || !e.ctrlKey || e.key.toLowerCase()!=='g') return;
    e.preventDefault();
    if (selected.length>1 && !e.shiftKey) batch('group');
    else if (selected.length===1 && e.shiftKey) batch('ungroup');
  });

  view();
  window.studio = { reset, begin, sync, layers, filter, pick, outline, measure, moving: () => !!gesture };
  if (openedPath) { begin(); updateDocumentState(); if (editorView === 'graph') void refreshGraphModel(); }
})();
