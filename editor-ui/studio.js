// Studio controls share the native editor's single JSONC draft. No layout data is persisted here.
(() => {
  const rail = document.createElement('nav');
  rail.id = 'insert-rail';
  rail.setAttribute('aria-label','添加元素');
  const railPaths = {
    gauge:'M3 16a9 9 0 1 1 18 0M12 14l5-6M6 17h12',
    text:'M4 5h16M12 5v15M8 20h8',rect:'M3 5h18v14H3z',
    progress:'M3 7h18v10H3zM6 10h6v4H6z',line:'M5 19L19 5',
    arrow:'M3 12h17m-7-7 7 7-7 7',icon:'M12 3l2.6 6.4L21 12l-6.4 2.6L12 21l-2.6-6.4L3 12l6.4-2.6z',
    image:'M3 4h18v16H3zM4 17l5-6 4 4 3-3 5 5M15 8h.01',
    video:'M3 5h18v14H3zM10 9l5 3-5 3z',polygon:'M7 4h10l5 8-5 8H7l-5-8z'
  };
  for (const option of graphAddType.options) {
    const button = document.createElement('button');
    const icon = document.createElement('b');
    const svg = document.createElementNS('http://www.w3.org/2000/svg','svg');
    svg.setAttribute('viewBox','0 0 24 24');
    const path = document.createElementNS(svg.namespaceURI,'path');
    path.setAttribute('d',railPaths[option.value]||'M4 12h16M12 4v16');
    svg.append(path); icon.append(svg);
    icon.setAttribute('aria-hidden','true');
    button.append(icon,option.textContent);
    button.title = option.value==='gauge'?'打开仪表库':'添加' + option.textContent;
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
  let pendingFold=null;
  let entries = [], index = -1, generation = -1, rows = [], typing = 0, resize = null;
  let prefs = {};
  try { prefs = JSON.parse(localStorage.getItem('studio.workspace.v1')) || {}; } catch {}
  if (typeof prefs !== 'object') prefs = {};
  if (typeof prefs.bottom !== 'boolean') prefs.bottom = true;
  const tabs = workspace.querySelector('.view-switch');
  const inspectorHead = graphInspector.querySelector('.pane-bar');
  const sourceHead = sourcePanel.querySelector('.pane-bar');
  const canvasHead = workspace.querySelector('.canvas-toolbar');
  const compact = matchMedia('(max-width:880px)');
  function placeTabs() {
    const parent = compact.matches ? canvasHead : editorView==='graph' ? inspectorHead : sourceHead;
    if(tabs.parentElement!==parent)parent.append(tabs);
  }
  compact.addEventListener('change',placeTabs);
  placeTabs();
  function view() {
    const bottom = prefs.bottom === true;
    document.documentElement.dataset.theme = prefs.light ? 'light' : 'dark';
    theme.textContent = prefs.light ? '深色' : '浅色';
    workspace.dataset.dock = bottom ? 'bottom' : 'left';
    dock.textContent = bottom ? '移到左侧' : '移到底部';
    grip.setAttribute('aria-orientation', bottom ? 'horizontal' : 'vertical');
    workspace.style.setProperty('--rail', (Number(prefs.width) || 248) + 'px');
    workspace.style.setProperty('--shelf', (Number(prefs.height) || 164) + 'px');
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
          if(graphSelection===node.path)byId('fold-group').textContent=collapsed.has(node.path)?'展开':'折叠';
        };
        item.prepend(toggle);
      }
      decorateLayer(item,node);
      return {node,item,parents,toggle,label:[node.id,node.kind,kindLabel(node.kind),node.fields?.gauge?'仪表 '+GAUGE_STYLES[node.fields.gauge]:''].join(' ').toLowerCase()};
    });
    if(pendingFold){
      for(const node of nodes)if(pendingFold.has(node.id))collapsed.add(node.path);
      pendingFold=null;
    }
    bindSelection(nodes, text);
    filter();
  }

  // Keep text, not rendered images, file handles or applied snapshots.
  function reset() {
    if(previewLoad!==null)simulate(false);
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
    placeTabs();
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
    if(boxes.length)hitStatus.textContent='点击预览元素可定位源文本';
    epoch++;
    selected = []; boxes = []; gesture = null;
    tools.hidden = true;
    graphProperties.hidden = false;
    if (rows.length) graphLayerActions.hidden = false;
    for (const row of rows) row.item.querySelector('[data-node-path]')?.setAttribute('aria-pressed', String(row.node.path === graphSelection));
  }
  function renderTrail(nodes,focus,label){
    const trail=byId('group-path');
    trail.replaceChildren();
    const active=rows.find(r=>r.node.path===focus);
    trail.hidden=!active?.parents.length;
    for(const path of active?.parents||[]){
      const parent=nodes.find(n=>n.path===path);
      if(!parent)continue;
      const link=document.createElement('button');
      link.textContent=parent.id;
      link.onclick=async()=>{if(!blocked()){await selectGraphNode(parent);locate();}};
      trail.append(link,' › ');
    }
    if(active) trail.append(label||active.node.id);
  }
  function bindSelection(nodes, text) {
    modelText = text;
    renderTrail(nodes,graphSelection);
    clearSelection();
    const current = nodes.find(n => n.path === graphSelection);
    anchor = current?.path;
    if(current && current.path.startsWith('$.nodes[')){
      select([current]);
      const locked=current.fields.locked||current.route?.some(p=>nodes.find(n=>n.path===p)?.fields.locked);
      for(const field of graphProperties.querySelectorAll('input,textarea,select,button'))if(locked)field.disabled=true;
      if(locked)for(const button of graphLayerActions.querySelectorAll('button'))button.disabled=true;
      const copy=document.createElement('button');
      copy.type='button'; copy.textContent='复制图层';
      copy.onclick=()=>operate('copy',[current]);
      graphProperties.append(copy);
      if(current.fields.gauge&&!locked){
        const swap=document.createElement('button');
        swap.type='button';swap.textContent='仪表库 · 更换样式';swap.onclick=gallery;
        graphProperties.prepend(swap);
      }
    }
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
    epoch++;
    selected = nodes;
    anchor=nodes.some(n=>n.path===anchor)?anchor:nodes[0].path;
    const many = selected.length > 1;
    if(many){
      graphSelection=nodes[0].path;
      renderTrail(rows.map(r=>r.node),graphSelection,nodes.length+' 个子层');
    }
    const singleGroup=!many&&nodes[0].kind==='group';
    tools.hidden = !many&&!singleGroup;
    tools.querySelector('.bulk').hidden=!many;
    graphProperties.hidden = many;
    graphLayerActions.hidden = many;
    arrange.hidden = !many;
    byId('selection-count').textContent = many ? '已选 ' + nodes.length + ' 个图层' : '图层组';
    byId('make-group').hidden = byId('clear-selection').hidden = !many;
    byId('break-group').hidden = byId('enter-group').hidden = byId('fold-group').hidden = !singleGroup;
    byId('fold-group').textContent=collapsed.has(nodes[0].path)?'展开':'折叠';
    byId('make-group').disabled=nodes.some((n,i)=>i && n.index!==nodes[i-1].index+1);
    byId('make-group').title='请选择同级连续图层，以保持绘制顺序';
    if(singleGroup)byId('selection-count').textContent=nodes[0].id+' · '+childrenOf(nodes[0]).length+' 个子层';
    for (const row of rows) row.item.querySelector('[data-node-path]').setAttribute('aria-pressed',String(nodes.includes(row.node)));
    if (many || singleGroup) {
      graphLayerActions.hidden=many;
      marker = null; selectionPinned = false; hitRequest++;
      boxes = []; draw();
      void measure();
    }
  }
  function childrenOf(group){
    return rows.filter(r=>r.parents.at(-1)===group.path).map(r=>r.node);
  }
  byId('fold-group').onclick=()=>{
    const row=rows.find(r=>r.node===selected[0]);
    row?.toggle?.click();
    if(row)byId('fold-group').textContent=collapsed.has(row.node.path)?'展开':'折叠';
  };
  byId('enter-group').onclick=()=>{
    if(blocked())return;
    const children=childrenOf(selected[0]);
    if(!children.length||children.length>64)return setNotice('请展开组后选择 1–64 个子层');
    collapsed.delete(selected[0].path);query.value='';filter();
    anchor=children[0].path;
    if(children.length===1)void selectGraphNode(children[0]);
    else select(children);
  };
  function groupSelected(){return selected.length===1&&selected[0].kind==='group';}
  function updateArrange(note){
    for(const button of arrange.querySelectorAll('[data-arrange]')){
      button.disabled=boxes.length<(button.dataset.arrange.startsWith('space')?3:2);
    }
    const area=boxes.length?extent():null;
    byId('bounds-info').textContent=area?
      'X '+area.x+'   Y '+area.y+'   ·   '+area.width+' × '+area.height+' px':note;
  }
  async function measure() {
    if(selected.length<2&&!groupSelected())return;
    boxes=[];updateArrange('正在计算选区…');
    if(selected.some(n=>rows.some(r=>r.parents.includes(n.path)&&r.node.fields.locked))){
      updateArrange('组内有锁定图层，请先解锁');draw();return;
    }
    if (selected.some(n=>n.fields.hidden||n.fields.locked||n.route?.some(p=>rows.some(r=>r.node.path===p&&(r.node.fields.locked||r.node.fields.hidden))))) {updateArrange("请先显示并解锁所选图层");draw();return;}
    if (frame?.revision !== revision || modelText !== source.value) return;
    const ticket = ++epoch, text = source.value, rev = revision;
    boxes = [];
    try {
      const next = [];
      for (const n of selected) {
        if(targetRevisionId===rev && targets[n.path] && validBounds(targets[n.path])){
          next.push({...targets[n.path],node:n});continue;
        }
        const result = await invoke(COMMAND.hit, { text, x:240, y:240, layer:0, nodePath:n.path, route:n.route });
        if (ticket !== epoch || rev !== revision || source.value !== text) return;
        if (!result || result.nodePath !== n.path || !validBounds(result.bounds)) {
          updateArrange('所选图层缺少可见边界');
          setNotice('部分图层无可用边界，仍可编组。请检查素材或选择可见图层。');
          return;
        }
        next.push({...result.bounds, node:n});
      }
      boxes = next;updateArrange();
      hitStatus.textContent=groupSelected()?'已选中分组 · '+selected[0].id:'已选 '+boxes.length+' 项 · 拖动选区可整体移动';
      draw();
    } catch (error) { if (epoch === ticket) setNotice(errorMessage(error),true); }
  }
  function batch(operation, offsets, selection=selected, argument) {
    if (blocked() || !selection.length || source.value !== modelText) return;
    if(operation==='delete' && selection.some(n=>n.fields.locked))return setNotice('选区含锁定图层，请先解锁',true);
    const released=operation==='ungroup'?childrenOf(selection[0]).map(n=>n.id):[];
    const chosen = selection.slice(), text = source.value, gen = documentGeneration;
    const ids = new Set(rows.map(r => r.node.id));
    let count = 1;
    while (ids.has('group-' + count)) count++;
    const name = argument ?? ('group-' + count);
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
        if(['group','ungroup','copy','delete','before','after','inside','paste'].includes(operation)){
          const foldedIds=new Set(rows.filter(r=>collapsed.has(r.node.path)).map(r=>r.node.id));
          collapsed.clear();
          pendingFold=foldedIds;
        }
        clearSelection();
        updateDocumentState();
        const preview = schedulePreview(true);
        await refreshGraphModel();
        await preview;
        if(modelText!==draft||gen!==documentGeneration)return;
        if(['before','after','inside','paste','copy'].includes(operation)){
          const result=rows.filter(r=>['copy','paste'].includes(operation)?
            !ids.has(r.node.id)&&!r.parents.some(p=>rows.some(a=>a.node.path===p&&!ids.has(a.node.id))):
            r.node.id===chosen[0].id);
          if(result.length){
            graphSelection=result[0].node.path;
            await refreshGraphModel();
            locate();
            if(result.length>1)select(rows.filter(r=>result.some(t=>t.node.path===r.node.path)).map(r=>r.node));
          }
        }
        if (['move','lock','unlock','show','hide'].includes(operation) && modelText === draft && gen === documentGeneration) {
          const next = rows.map(r => r.node).filter(n => paths.includes(n.path));
          if (next.length === paths.length) select(next);
        }
        if(released.length>1 && released.length<=64 && modelText===draft && gen===documentGeneration){
          const children=rows.map(r=>r.node).filter(n=>released.includes(n.id)&&
            n.path.slice(0,n.path.lastIndexOf('['))===paths[0].slice(0,paths[0].lastIndexOf('[')));
          if(children.length===released.length)select(children);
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
    const area = byId('basis').value==='canvas'?{x:0,y:0,width:480,height:480}:extent();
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
    else setNotice('已满足当前排版条件');
  }
  for (const button of arrange.querySelectorAll('[data-arrange]')) button.onclick = () => arrangeBoxes(button.dataset.arrange);
  function outline() {
    if(editorView!=='graph')return;
    paintGuides();
    if(marquee)paintBox();
    if (!boxes.length) return;
    const {dx=0,dy=0} = gesture || {};
    ctx.save();
    ctx.strokeStyle = '#5ce5bb'; ctx.lineWidth = 1;
    ctx.setLineDash([4,3]);
    for (const b of boxes) ctx.strokeRect(b.x+dx,b.y+dy,b.width,b.height);
    ctx.setLineDash([]);
    const b = extent();
    ctx.strokeRect(b.x+dx,b.y+dy,b.width,b.height);
    ctx.restore();
  }
  canvas.addEventListener('pointerdown', e => {
    if (marquee||pan)return;
    if ((selected.length<2 && !groupSelected()) || e.button!==0) return;
    if(groupSelected() && (!boxes.length||!canvasPointFrom(e)))return;
    e.stopImmediatePropagation();
    if (blocked() || !boxes.length) return;
    const p = canvasPointFrom(e), b = extent();
    if (!p || p.x<b.x || p.y<b.y || p.x>b.x+b.width || p.y>b.y+b.height) {
      clearSelection(); draw();
      void refreshGraphModel().then(()=>{if(p)void hitTest(p,false);});return;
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
    if(!g.dx&&!g.dy&&Math.hypot(p.x-g.p.x,p.y-g.p.y)<=2)return;
    Object.assign(g,snapDelta(b,p.x-g.p.x,p.y-g.p.y,selected.map(n=>n.path),e.altKey,e.shiftKey));
    draw();
  },true);
  canvas.addEventListener('pointerup', e => {
    if (gesture?.pointer!==e.pointerId) return;
    const point=canvasPointFrom(e);
    if(point&&gesture.p&&(gesture.dx||gesture.dy||Math.abs(point.x-gesture.p.x)>2||Math.abs(point.y-gesture.p.y)>2)){
      Object.assign(gesture,snapDelta(gesture.b,point.x-gesture.p.x,point.y-gesture.p.y,selected.map(n=>n.path),e.altKey,e.shiftKey));
    }
    const {dx,dy}=gesture;
    gesture=null;
    draw();
    if (dx||dy) batch('move',[{paths:selected.map(n=>n.path),dx,dy}]);
  },true);
  canvas.addEventListener('click', e=>{ if (selected.length>1||groupSelected()) e.stopImmediatePropagation(); },true);
  function cancel() { if (gesture) {gesture=null; draw();} }
  canvas.addEventListener('lostpointercapture',cancel);
  canvas.addEventListener('pointercancel',cancel);
  window.addEventListener('keydown', e=>{
    if(document.querySelector('dialog[open]'))return;
    if (e.key==='Escape') { if (gesture) cancel(); else if (selected.length>1) byId('clear-selection').click(); }
    if(editorView==='graph' && selected.length && !blocked() && !e.target.closest?.('input,textarea,select,[contenteditable]')){
      if(e.ctrlKey && e.key.toLowerCase()==='d'){e.preventDefault();operate('copy',selected);return;}
      if(e.key==='Delete' && selected.length>1){e.preventDefault();operate('delete',selected);return;}
    }
    if (editorView!=='graph' || blocked() || !e.ctrlKey || e.key.toLowerCase()!=='g') return;
    e.preventDefault();
    if (selected.length>1 && !e.shiftKey) batch('group');
    else if (selected.length===1 && selected[0].kind==='group' && e.shiftKey) batch('ungroup');
  });

  const galleryDialog = byId('gauge-gallery');
  let gaugeStyle = 'ticks';
  function gallery() {
    if (blocked() || editorView !== 'graph') return;
    const current = rows.find(r=>r.node.path===graphSelection)?.node;
    const replace = current?.fields?.gauge && !current.fields.locked && selected.length<2;
    byId('replace-gauge').hidden = !replace;
    gaugeStyle = replace ? current.fields.gauge : 'ticks';
    const cards=byId('gauge-cards');
    cards.replaceChildren();
    for(const [style,label] of Object.entries(GAUGE_STYLES)) {
      const card=document.createElement('button'), sample=document.createElement('canvas');
      sample.width=300; sample.height=176;
      const c=sample.getContext('2d');
      c.translate(150,91);
      const mint='#5ce5bb',grey='#364554',start=-222,span=264;
      const rad=d=>d*Math.PI/180;
      function arc(r,w,part,color){
        c.beginPath();c.arc(0,0,r,rad(start),rad(start+span*part));c.strokeStyle=color;c.lineWidth=w;c.stroke();
      }
      if (['arc','double','needle'].includes(style)) {
        arc(74,8,1,grey);arc(74,8,.63,mint);
        if(style==='double'){arc(62,4,1,grey);arc(62,4,.63,mint);}
      }
      const ticks=style==='bars'?24:48;
      for(let i=0;i<ticks;i++){
        c.fillStyle=i/ticks<.63?mint:grey;
        c.save();
        if(style==='bars')c.fillRect(-108+i*9,-15,7,30);
        else {
          c.rotate(rad(-132+span*i/ticks));
          if(style==='dots'){c.beginPath();c.arc(0,-72,2.9,0,2*Math.PI);c.fill();}
          else if(style==='ticks')c.fillRect(-2,-78,4,i%5?9:16);
          else if(style!=='double')c.fillRect(-.8,-65,1.6,5);
        }
        c.restore();
      }
      if(style==='needle'){c.rotate(rad(-132+span*.63));c.fillStyle=mint;c.fillRect(-1.6,-62,3.2,62);c.beginPath();c.arc(0,0,5,0,Math.PI*2);c.fill();}
      card.append(sample,label);
      card.setAttribute('aria-pressed',String(style===gaugeStyle));
      card.onclick=()=>{
        gaugeStyle=style;
        for(const b of cards.children)b.setAttribute('aria-pressed',String(b===card));
      };
      cards.append(card);
    }
    galleryDialog.showModal();
  }
  byId('close-gallery').onclick=()=>galleryDialog.close();
  for(const replace of [true,false]){
    byId(replace?'replace-gauge':'add-gauge').onclick=()=>{
      galleryDialog.close();
      if(blocked())return;
      const path=graphSelection;
      const next='$.nodes['+rows.filter(r=>r.node.depth===0).length+']';
      void queueGraphEdit(async()=>{
        try{
          if(replace)await applyGraphEdit(COMMAND.graphUpdate,{nodePath:path,key:'gauge',value:gaugeStyle},path);
          else await applyGraphEdit(COMMAND.graphAdd,{kind:'gauge-'+gaugeStyle},next);
          locate();
          setNotice('仪表已更新 · 仅修改草稿');
        }catch(e){setNotice(errorMessage(e),true)}
      });
    };
  }
  let targets={},targetRevisionId=-1;
  async function loadTargets(text,ticket){
    try{
      const result=await invoke('editor_snap_boxes',{text});
      if(ticket===revision && source.value===text){
        targets=result||{};targetRevisionId=ticket;
        for(const {node} of rows.slice().reverse()){
          if(node.kind!=='group'||node.fields.hidden)continue;
          const parts=childrenOf(node).map(n=>targets[n.path]).filter(b=>b&&validBounds(b));
          if(!parts.length)continue;
          const x=Math.min(...parts.map(b=>b.x)),y=Math.min(...parts.map(b=>b.y));
          targets[node.path]={x,y,width:Math.max(...parts.map(b=>b.x+b.width))-x,
            height:Math.max(...parts.map(b=>b.y+b.height))-y};
        }
        if(!gesture)void measure();
      }
    }catch{targets={};}
  }
  for(const name of ['snap-selection','guide-lines']){
    const button=byId(name);
    button.onclick=()=>{
      button.setAttribute('aria-pressed',String(button.getAttribute('aria-pressed')!=='true'));
      draw();
    };
  }
  function snapDelta(b,dx,dy,excluded,alt,shift){
    const lines=[];
    const enabled=byId('snap-selection').getAttribute('aria-pressed')==='true';
    const others=targetRevisionId===revision?Object.entries(targets).filter(([path,r])=>
      validBounds(r)&&!excluded.some(key=>key===path||path.startsWith(key+'.children[')||key.startsWith(path+'.children['))):[];
    const horizontal=Math.abs(dx)>=Math.abs(dy);
    // Show clearances only between neighbors that overlap on the other axis.
    function gaps(k,size,d){
      if(alt)return;
      const vertical=k==='y',cross=vertical?'x':'y',span=vertical?'width':'height';
      const start=b[cross]+(vertical?dx:dy),end=start+b[span];
      const low=b[k]+d,high=low+b[size];
      let left=-Infinity,right=Infinity;
      for(const [,r] of others){
        if(r[cross]>=end||r[cross]+r[span]<=start)continue;
        if(r[k]+r[size]<=low)left=Math.max(left,r[k]+r[size]);
        if(r[k]>=high)right=Math.min(right,r[k]);
      }
      if(Number.isFinite(left+right)&&Math.abs((low-left)-(right-high))<=1){
        lines.push(['gap',vertical,left,low,high,right,(start+end)/2]);
      }
    }
    function axis(k,size,d){
      if(shift&&horizontal!==(k==='x'))return 0;
      if(alt)return d;
      const candidates=[240,0,480];
      for(const [,r] of others)candidates.push(r[k],r[k]+r[size]/2,r[k]+r[size]);
      let best=enabled?Math.min(24,(prefs.distance||5)*480/Math.max(1,canvas.getBoundingClientRect().width)):.51;
      let result=d,guide;
      for(const t of candidates){
        if(t<0||t>480)continue;
        for(const f of [.5,0,1]){
          const diff=t-(b[k]+b[size]*f+d);
          if(Math.abs(diff)<best){
            best=Math.abs(diff);result=enabled?Math.round(d+diff):d;guide=t;
          }
        }
      }
      if(guide!==undefined)lines.push([k,guide]);
      return result;
    }
    dx=axis('x','width',dx);dy=axis('y','height',dy);
    gaps('x','width',dx);gaps('y','height',dy);
    return {dx,dy,lines};
  }
  function snapPoint(state,point){
    if(state.mode!=='move'||!validBounds(state.startBounds))return point;
    const dx=point.x-state.from.x,dy=point.y-state.from.y;
    if(Math.max(Math.abs(dx),Math.abs(dy))<=2){state.lines=[];return point;}
    const match=snapDelta(state.startBounds,dx,dy,[state.nodePath],state.noSnap,state.axisLock);
    state.lines=match.lines;
    return {x:state.from.x+match.dx,y:state.from.y+match.dy};
  }
  function paintGuides(){
    if(byId('guide-lines').getAttribute('aria-pressed')!=='true')return;
    ctx.save();ctx.strokeStyle='#ff83c8';ctx.lineWidth=1.3;ctx.setLineDash([5,3]);
    for(const [axis,v,l,a,b,r,c] of (gesture||dragState)?.lines||[]){
      if(axis==='gap'){
        ctx.save();ctx.fillStyle='#ffb0dd';ctx.font='bold 14px sans-serif';
        ctx.textAlign='center';ctx.setLineDash([]);
        if(v)ctx.transform(0,1,-1,0,480,0);
        const y=v?480-c:c;
        for(const [from,to] of [[l,a],[b,r]]){
          ctx.beginPath();ctx.moveTo(from,y);ctx.lineTo(to,y);ctx.stroke();
          ctx.fillText(Math.round(to-from)+' px',(from+to)/2,y-6);
        }
        ctx.restore();continue;
      }
      ctx.beginPath();ctx.moveTo(axis==='x'?v:0,axis==='y'?v:0);
      ctx.lineTo(axis==='x'?v:480,axis==='y'?v:480);ctx.stroke();
    }
    ctx.restore();
  }
  function operate(operation,nodes){
    if(blocked()||!nodes.length)return;
    if(operation==='delete'&&nodes.some(n=>n.fields.locked))return setNotice('请先解锁后再删除',true);
    if(operation==='delete'&&!window.confirm('删除选中的 '+nodes.length+' 个图层及其子层？仅修改草稿，可撤销。'))return;
    batch(operation,null,nodes);
  }
  for(const button of tools.querySelectorAll('[data-bulk]')){
    button.onclick=()=>operate(button.dataset.bulk,selected);
  }
  function decorateLayer(item,node){
    if(!node.path.startsWith('$.nodes['))return;
    if(node.kind==='group'){
      item.querySelector('.layer-glyph').textContent='⊞';
      item.classList.add('folder-row');
    }
    if(node.depth){
      const name=item.querySelector('.layer-name');
      name.textContent='└ '+name.textContent;
      name.title=node.id;
    }
    if(node.fields?.gauge){
      item.querySelector('.layer-glyph').textContent='◴';
      item.querySelector('[data-node-path]').title=GAUGE_STYLES[node.fields.gauge]+' · '+node.id;
    }
    for(const key of ['locked','hidden']){
      const button=document.createElement('button'),active=!!node.fields?.[key];
      const op=key==='locked'?(active?'unlock':'lock'):(active?'show':'hide');
      button.type='button';button.className='layer-flag';
      button.title=({unlock:'解锁',lock:'锁定',show:'显示',hide:'隐藏'})[op]+ ' · '+node.id;
      button.setAttribute('aria-label',button.title);button.setAttribute('aria-pressed',String(active));
      const svg=document.createElementNS('http://www.w3.org/2000/svg','svg');
      svg.setAttribute('viewBox','0 0 24 24');
      const path=document.createElementNS(svg.namespaceURI,'path');
      path.setAttribute('d',key==='locked'?'M5 10H19V21H5ZM8 10V7A4 4 0 0 1 16 7'+(active?'V10':''):'M2 12Q12 -2 22 12Q12 26 2 12ZM15 12A3 3 0 1 1 9 12A3 3 0 1 1 15 12'+(active?'M3 3L21 21':''));
      svg.append(path);button.append(svg);
      button.onclick=()=>operate(op,[node]);item.append(button);
    }
  }

  view();
  // Commands share the same undoable JSONC transaction as the inspector.
  const menu=byId('layer-menu'), renameDialog=byId('rename-dialog'), idInput=byId('layer-id');
  let clip=null, pressed=null, drop=null, lastClick=null;
  const layerAt=el=>rows.find(r=>r.item.contains(el)&&r.node.path.startsWith('$.nodes['));
  function rename(node){
    if(!node||blocked())return;
    idInput.value=node.id;
    renameDialog.querySelector('form').onsubmit=e=>{
      e.preventDefault();renameDialog.close();
      if(node.id!==idInput.value.trim())batch('rename',null,[node],idInput.value);
    };
    renameDialog.showModal();idInput.select();
  }
  byId('rename-cancel').onclick=()=>renameDialog.close();
  function copyLayers(nodes){
    clip={gen:documentGeneration,data:JSON.stringify([source.value,nodes.map(n=>n.path)])};
    setNotice('已复制 '+nodes.length+' 层 · Ctrl+V 粘贴至目标层之后');
  }
  function paste(node){
    if(!clip||clip.gen!==documentGeneration)return setNotice('请先在当前布局复制图层');
    batch('paste',null,[node],clip.data);
  }
  document.addEventListener('pointerdown',e=>{if(!menu.contains(e.target))menu.hidden=true;},true);
  graphNodes.addEventListener('contextmenu',e=>{
    e.preventDefault();
    const n=layerAt(e.target)?.node;
    if(!n||blocked())return;
    const list=selected.includes(n)?selected:[n];
    menu.replaceChildren();
    function option(label,run){
      const btn=document.createElement('button');btn.textContent=label;
      btn.onclick=()=>{menu.hidden=true;run();};menu.append(btn);
    }
    if(list.length===1)option('重命名   F2',()=>rename(n));
    option('复制   Ctrl+C',()=>copyLayers(list));
    option('粘贴到此层后',()=>paste(n));
    option('快速复制   Ctrl+D',()=>operate('copy',list));
    if(list.length>1)option('编组',()=>batch('group',null,list));
    else if(n.kind==='group')option('解组',()=>batch('ungroup',null,[n]));
    option(n.fields.hidden?'显示':'隐藏',()=>operate(n.fields.hidden?'show':'hide',list));
    option(n.fields.locked?'解锁':'锁定',()=>operate(n.fields.locked?'unlock':'lock',list));
    option('删除',()=>operate('delete',list));
    menu.hidden=false;
    menu.style.left=Math.max(0,Math.min(e.clientX,innerWidth-menu.offsetWidth-6))+'px';
    menu.style.top=Math.max(0,Math.min(e.clientY,innerHeight-menu.offsetHeight-6))+'px';
  });
  graphNodes.addEventListener('pointerdown',e=>{
    const row=layerAt(e.target);
    if(!row||!e.target.closest('[data-node-path]')||e.button||blocked()||e.shiftKey||e.ctrlKey)return;
    pressed={row,x:e.clientX,y:e.clientY,rev:revision};
  });
  function cleanDrop(){
    drop?.row.item.removeAttribute('data-drop');drop=null;
  }
  let edgeTimer;
  function trackDrop(e){
    clearTimeout(edgeTimer);
    if(!pressed||!(e.buttons&1))return;
    const rect=graphNodes.getBoundingClientRect();
    if(e.clientX>=rect.left&&e.clientX<=rect.right&&e.clientY>=rect.top&&e.clientY<=rect.bottom){
      const pos=prefs.bottom?e.clientX-rect.left:e.clientY-rect.top;
      const size=prefs.bottom?rect.width:rect.height;
      const delta=pos<18?-12:pos>size-18?12:0;
      if(delta&&pressed.drag){
        const prop=prefs.bottom?'scrollLeft':'scrollTop',previous=graphNodes[prop];
        graphNodes[prop]+=delta;
        if(graphNodes[prop]!==previous)edgeTimer=setTimeout(()=>trackDrop(e),45);
      }
    }
    if(!pressed.drag&&Math.hypot(pressed.x-e.clientX,pressed.y-e.clientY)<6)return;
    pressed.drag=true;cleanDrop();
    const row=layerAt(document.elementFromPoint(e.clientX,e.clientY));
    if(!row||row===pressed.row)return;
    const r=row.item.getBoundingClientRect();
    const f=prefs.bottom?(e.clientX-r.left)/r.width:(e.clientY-r.top)/r.height;
    const op=row.node.kind==='group'&&f>.24&&f<.76?'inside':f<.5?'before':'after';
    row.item.dataset.drop=op;drop={row,op};
    setNotice(({inside:'移入组',before:'移至前方',after:'移至后方'})[op]+' · '+row.node.id);
  }
  document.addEventListener('pointermove',trackDrop);
  document.addEventListener('pointerup',()=>{
    const from=pressed,to=drop;pressed=null;cleanDrop();
    if(from?.drag&&to&&from.rev===revision)batch(to.op,null,[from.row.node],to.row.node.path);
  });
  document.addEventListener('pointercancel',()=>{pressed=null;cleanDrop();});
  graphNodes.addEventListener('click',e=>{
    const n=layerAt(e.target)?.node;
    if(!n||!e.target.closest('[data-node-path]')||e.ctrlKey||e.shiftKey)return;
    if(lastClick?.path===n.path&&performance.now()-lastClick.at<380){
      e.stopImmediatePropagation();lastClick=null;rename(n);
    }else lastClick={path:n.path,at:performance.now()};
  },true);
  window.addEventListener('keydown',e=>{
    if(e.key==='Escape'){boxButton.setAttribute('aria-pressed','false');menu.hidden=true;pressed=null;cleanDrop();marquee=null;draw();}
    if(editorView!=='graph'||blocked()||!selected.length||e.altKey||e.isComposing||
      e.target.closest?.('input,textarea,select,[contenteditable],#resize-layers'))return;
    if(e.target.closest?.('#layer-query')||source.value!==modelText)return;
    const n=selected[0],key=e.key.toLowerCase();
    let action;
    if(e.ctrlKey){
      if(key==='a')action=()=>{
        const siblings=rows.filter(r=>!r.item.hidden&&r.node.path.split('[').slice(0,-1).join('[')===n.path.split('[').slice(0,-1).join('['));
        if(siblings.length>64)return setNotice('一次最多选择 64 层');
        if(siblings.length>1)select(siblings.map(r=>r.node));
      };
      if(key==='c')action=()=>copyLayers(selected);
      if(key==='v')action=()=>paste(n);
    }else if(key==='f2')action=()=>rename(n);
    else if(key.startsWith('arrow')){
      const step=e.shiftKey?10:1;
      const dx=key==='arrowleft'?-step:key==='arrowright'?step:0;
      const dy=key==='arrowup'?-step:key==='arrowdown'?step:0;
      action=()=>batch('move',[{paths:selected.map(n=>n.path),dx,dy}]);
    }
    if(action){e.preventDefault();e.stopImmediatePropagation();action();}
  },true);

  const viewport=canvas.closest('.preview-wrap'),disc=canvas.closest('.canvas-frame');
  const boxButton=byId('select-box'),distance=byId('distance');
  let zoom=1,px=0,py=0,pan=null,marquee=null;
  distance.value=String(prefs.distance||5);
  distance.onchange=()=>{prefs.distance=Number(distance.value);persist();};
  function scaleView(next){
    zoom=Math.min(3,Math.max(.5,next));
    const limit=disc.offsetWidth*zoom*.45;
    px=Math.max(-limit,Math.min(limit,px));py=Math.max(-limit,Math.min(limit,py));
    disc.style.transform='translate('+px+'px,'+py+'px) scale('+zoom+')';
    byId('zoom-fit').textContent=Math.round(zoom*100)+'%';
  }
  byId('zoom-less').onclick=()=>scaleView(zoom-.25);
  byId('zoom-more').onclick=()=>scaleView(zoom+.25);
  byId('zoom-fit').onclick=()=>{px=py=0;scaleView(1);};
  viewport.addEventListener('wheel',e=>{
    if(!e.ctrlKey)return;
    e.preventDefault();scaleView(zoom-Math.sign(e.deltaY)*.25);
  },{passive:false});
  boxButton.onclick=()=>boxButton.setAttribute('aria-pressed',String(boxButton.getAttribute('aria-pressed')!=='true'));
  function paintBox(){
    const {a,b}=marquee;
    ctx.save();ctx.strokeStyle='#58e6bc';ctx.fillStyle='#58e6bc26';
    ctx.fillRect(a.x,a.y,b.x-a.x,b.y-a.y);ctx.strokeRect(a.x,a.y,b.x-a.x,b.y-a.y);ctx.restore();
  }
  viewport.addEventListener('pointerdown',e=>{
    if(e.target.closest('#viewport-tools')||blocked())return;
    if(e.button===1)pan={x:e.clientX-px,y:e.clientY-py};
    else if(!e.button&&editorView==='graph'&&boxButton.getAttribute('aria-pressed')==='true'){
      const a=canvasPointFrom(e);marquee={a,b:a};
    }else return;
    e.preventDefault();e.stopPropagation();viewport.setPointerCapture(e.pointerId);
  },true);
  viewport.addEventListener('pointermove',e=>{
    if(pan){px=e.clientX-pan.x;py=e.clientY-pan.y;scaleView(zoom);}
    if(marquee){marquee.b=canvasPointFrom(e);draw();}
  });
  viewport.addEventListener('pointerup',e=>{
    pan=null;
    if(!marquee)return;
    const {a}=marquee,b=canvasPointFrom(e);marquee=null;draw();
    boxButton.setAttribute('aria-pressed','false');
    const parent=selected[0]?.path.split('.children[').slice(0,-1).join('.children[')||'';
    const found=rows.filter(({node:n,item,parents})=>{
      const r=targets[n.path];
      return (parents.at(-1)||'')===parent&&!item.hidden&&!n.fields.locked&&!n.fields.hidden&&
        targetRevisionId===revision&&validBounds(r)&&r.x>=Math.min(a.x,b.x)&&r.y>=Math.min(a.y,b.y)&&
        r.x+r.width<=Math.max(a.x,b.x)&&r.y+r.height<=Math.max(a.y,b.y);
    }).map(r=>r.node);
    if(found.length===1)void selectGraphNode(found[0]);
    else if(found.length>1&&found.length<=64)select(found);
    else setNotice('请完整框住当前层级的 1–64 个可见对象');
  });
  viewport.addEventListener('lostpointercapture',()=>{pan=null;marquee=null;draw();});

  const library=byId('dial-library'),sim=byId('simulate'),slider=byId('sim-load'),play=byId('sim-play');
  let playing=false,phase=0;
  function showLoad(value){
    previewLoad=value;
    slider.value=value;
    byId('sim-percent').textContent=value+'%';
    livePreviewNeeded=true;
    void refreshLivePreview();
  }
  function simulate(enabled){
    playing=enabled;
    phase=0;
    sim.textContent=enabled?'退出模拟':'▷ 模拟';
    sim.setAttribute('aria-pressed',String(enabled));
    byId('sim-strip').hidden=!enabled;
    play.textContent='暂停';
    if(enabled)showLoad(50);
    else{
      previewLoad=null;livePreviewNeeded=true;void refreshLivePreview();
    }
  }
  sim.onclick=()=>{simulate(previewLoad===null);showBindingSignal();};
  play.onclick=()=>{
    playing=!playing;play.textContent=playing?'暂停':'播放';
  };
  slider.oninput=()=>{
    playing=false;play.textContent='播放';
    phase=Math.asin((Number(slider.value)-50)/50);
    showLoad(Number(slider.value));
  };
  setInterval(()=>{
    if(document.hidden||parking||livePreviewInFlight||gesture||dragBusy()||library.open||previewWork)return;
    if(playing){
      phase+=.14;showLoad(Math.round(50+50*Math.sin(phase)));
    } else if(livePreviewNeeded)void refreshLivePreview();
  },240);
  byId('templates').onclick=async()=>{
    if(blocked())return;
    library.showModal();
    const images=library.querySelectorAll('img');
    if(!images[0].src){
      try{
        const art=await invoke('editor_dial_art');
        images.forEach((img,i)=>img.src='data:image/png;base64,'+art[i]);
      }catch(e){setNotice(errorMessage(e),true);}
    }
  };
  byId('close-library').onclick=()=>library.close();
  for(const [id,name,info] of [
    ['tide','潮汐','温度 · 渐变双环'],['linen','象牙白','转速 · 机械指针'],
    ['orbit','双星','双核负载 · 点阵'],['grid','脉冲','功耗 · 分段能量条']
  ]){
    const card=document.createElement('button');
    card.dataset.dial=id;
    const image=new Image();image.alt='';
    const title=document.createElement('strong');title.textContent=name;
    const detail=document.createElement('small');detail.textContent=info;
    card.append(image,title,detail);
    card.onclick=async()=>{
      const gen=documentGeneration,old=source.value;
      try{
        const next=await invoke('editor_dial_template',{id});
        if(!library.open||gen!==documentGeneration||old!==source.value)return;
        library.close();
        if(blocked())return;
        typing=0;graphSelection=null;collapsed.clear();query.value='';
        source.value=next;source.dispatchEvent(new Event('input'));
        typing=0;
        setNotice('已载入「'+name+'」草稿 · 可撤销，保存将写回当前文件');
      }catch(e){library.close();setNotice(errorMessage(e),true);}
    };
    byId('dial-cards').append(card);
  }
  window.studio = { gallery, loadTargets, snapPoint, reset, begin, sync, layers, filter, pick, outline, measure, moving: () => !!gesture };
  if (openedPath) { begin(); updateDocumentState(); if (editorView === 'graph') void refreshGraphModel(); }
})();
