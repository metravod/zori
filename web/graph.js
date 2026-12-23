// Pure graph helpers for the canvas (no DOM): levels, auto-layout, cycle
// checks, orientation-aware edge routing, and the server-facing task shape.
// Covered by graph.test.mjs.

export const W = 300, H = 146, STEP_X = 340, STEP_Y = 200;

// Longest-path level of every task; ids in a cycle get the level they reached.
export function levels(tasks) {
  const deps = new Map(tasks.map((t) => [t.id, (t.depends_on || []).filter((d) => d !== t.id)]));
  const memo = new Map(), stack = new Set();
  const lvl = (id) => {
    if (memo.has(id)) return memo.get(id);
    if (stack.has(id) || !deps.has(id)) return -1;
    stack.add(id);
    const v = Math.max(-1, ...deps.get(id).map(lvl)) + 1;
    stack.delete(id);
    memo.set(id, v);
    return v;
  };
  return new Map(tasks.map((t) => [t.id, lvl(t.id)]));
}

// Positions for every task: preserves saved `pos`, and lays out unpositioned
// tasks top-down by longest-path level with parallel branches side-by-side.
export function layout(tasks, crew = false) {
  if (crew) {
    const cols = Math.min(3, Math.ceil(Math.sqrt(tasks.length)));
    const out = Object.fromEntries(tasks.filter(t => Number.isFinite(t.pos?.x) && Number.isFinite(t.pos?.y)).map(t => [t.id, t.pos]));
    let i = 0;
    for (const t of tasks) {
      if (Object.hasOwn(out, t.id)) continue;
      let x, y;
      do {
        x = i % cols * STEP_X;
        y = Math.floor(i++ / cols) * STEP_Y;
      } while (Object.values(out).some(p => Math.abs(p.x - x) < W + 20 && Math.abs(p.y - y) < H + 16));
      out[t.id] = { x, y };
    }
    return out;
  }
  const lv = levels(tasks), out = {}, placed = [];
  const byLevel = new Map();
  for (const t of tasks) {
    if (t.pos && Number.isFinite(t.pos.x) && Number.isFinite(t.pos.y)) {
      const p = { x: t.pos.x, y: t.pos.y };
      out[t.id] = p;
      placed.push(p);
    } else {
      const l = lv.get(t.id) ?? 0;
      if (!byLevel.has(l)) byLevel.set(l, []);
      byLevel.get(l).push(t);
    }
  }
  const maxCols = Math.max(1, ...[...byLevel.values()].map((row) => row.length));
  const overlaps = (x, y) => placed.some((p) => Math.abs(p.x - x) < W + 20 && Math.abs(p.y - y) < H + 16);
  const sortedLevels = [...byLevel.keys()].sort((a, b) => a - b);
  for (const l of sortedLevels) {
    const row = byLevel.get(l);
    const rowStart = ((maxCols - row.length) * STEP_X) / 2;
    const y = l * STEP_Y;
    for (let col = 0; col < row.length; col++) {
      let x = Math.round((rowStart + col * STEP_X) / 10) * 10;
      while (overlaps(x, y)) x += STEP_X;
      const p = { x, y };
      out[row[col].id] = p;
      placed.push(p);
    }
  }
  return out;
}

// Infer graph flow direction from positioned edges so newly laid-out top-down
// graphs use top/bottom ports while legacy saved horizontal graphs keep
// clean left/right routing without rewriting manual positions.
export function graphOrientation(ns, es = []) {
  if (!es || !es.length) return 'vertical';
  const byId = new Map((ns || []).map((n) => [n.id, n]));
  let hScore = 0, vScore = 0;
  for (const [a, b] of es) {
    const A = byId.get(a), B = byId.get(b);
    if (!A || !B) continue;
    const dx = B.x - A.x, dy = B.y - A.y;
    if (dx > 40 && Math.abs(dx) > Math.abs(dy) * 1.15) hScore++;
    else if (dy > 40 && Math.abs(dy) >= Math.abs(dx) * 0.6) vScore++;
  }
  if (hScore > 0 && (vScore === 0 || hScore > vScore * 1.5)) return 'horizontal';
  return 'vertical';
}

export function portOut(n, orient = 'vertical') {
  return orient === 'horizontal' ? [n.x + W, n.y + H / 2] : [n.x + W / 2, n.y + H];
}

export function portIn(n, orient = 'vertical') {
  return orient === 'horizontal' ? [n.x, n.y + H / 2] : [n.x + W / 2, n.y];
}

export function liveEdgePath([x1, y1], [x2, y2], orient = 'vertical') {
  if (orient === 'horizontal') {
    const dx = Math.max(50, Math.abs(x2 - x1) * 0.5);
    return `M${x1},${y1} C${x1 + dx},${y1} ${x2 - dx},${y2} ${x2},${y2}`;
  }
  const dy = y2 - y1;
  const len = dy >= 0 ? Math.max(24, dy * 0.56) : Math.max(54, Math.abs(dy) * 0.45);
  return `M${x1},${y1} C${x1},${y1 + len} ${x2},${y2 - len} ${x2},${y2}`;
}

export function edgePath(A, B, orient = 'vertical', ns = []) {
  const from = portOut(A, orient), to = portIn(B, orient);
  if (orient !== 'vertical') return liveEdgePath(from, to, 'horizontal');
  const [x1, y1] = from, [x2, y2] = to;
  if (y2 - y1 > STEP_Y * 0.9 && ns && ns.length > 2) {
    const segMinX = Math.min(x1, x2), segMaxX = Math.max(x1, x2);
    const blocked = ns.some((m) => m.id !== A.id && m.id !== B.id
      && m.y + H > y1 + 8 && m.y < y2 - 8
      && m.x - 16 <= segMaxX && m.x + W + 16 >= segMinX);
    if (blocked) {
      const minX = Math.min(...ns.map((n) => n.x));
      const maxX = Math.max(...ns.map((n) => n.x + W));
      const leftGutter = minX - 28, rightGutter = maxX + 28;
      const midX = (x1 + x2) / 2;
      const gutter = Math.abs(midX - leftGutter) <= Math.abs(midX - rightGutter) ? leftGutter : rightGutter;
      const r = Math.min(55, (y2 - y1) * 0.22);
      return `M${x1},${y1} C${x1},${y1 + 36} ${gutter},${y1 + 12} ${gutter},${y1 + r} V${y2 - r} C${gutter},${y2 - 12} ${x2},${y2 - 36} ${x2},${y2}`;
    }
  }
  return liveEdgePath(from, to, 'vertical');
}

// Directed curved link between two Crew member cards (no fixed DAG ports).
// Anchors intersect the card perimeter; opposite pairs bow symmetrically apart
// along each direction's left-hand normal so A→B and B→A never overlap.
export function crewLinkPath(A, B, opposite = false) {
  if (!A || !B || A.id === B.id) return null;
  const cAx = A.x + W / 2, cAy = A.y + H / 2;
  const cBx = B.x + W / 2, cBy = B.y + H / 2;
  const dx = cBx - cAx, dy = cBy - cAy;
  const dist = Math.hypot(dx, dy);
  if (dist < 1) return null;
  const ux = dx / dist, uy = dy / dist;
  const nx = -uy, ny = ux;

  const hwA = W / 2, hhA = H / 2;
  const hwB = W / 2 + 5, hhB = H / 2 + 5;
  const hitVert = Math.abs(ux) / hwA >= Math.abs(uy) / hhA;
  const tStart = 1 / Math.max(Math.abs(ux) / hwA, Math.abs(uy) / hhA);
  const tEnd = 1 / Math.max(Math.abs(ux) / hwB, Math.abs(uy) / hhB);
  const overlap = tStart + tEnd >= dist - 4;

  let x1 = overlap ? cAx : cAx + ux * tStart;
  let y1 = overlap ? cAy : cAy + uy * tStart;
  let x2 = overlap ? cBx : cBx - ux * tEnd;
  let y2 = overlap ? cBy : cBy - uy * tEnd;

  if (opposite && !overlap) {
    const shift = 14;
    if (hitVert) {
      y1 = Math.max(A.y + 18, Math.min(A.y + H - 18, y1 + ny * shift));
      y2 = Math.max(B.y + 18, Math.min(B.y + H - 18, y2 + ny * shift));
    } else {
      x1 = Math.max(A.x + 18, Math.min(A.x + W - 18, x1 + nx * shift));
      x2 = Math.max(B.x + 18, Math.min(B.x + W - 18, x2 + nx * shift));
    }
  }

  const span = Math.hypot(x2 - x1, y2 - y1);
  const bow = opposite ? Math.min(48, Math.max(14, span * 0.22)) : Math.min(20, span * 0.08);
  const mx = (x1 + x2) / 2 + nx * bow;
  const my = (y1 + y2) / 2 + ny * bow;
  const f = (n) => Math.round(n * 10) / 10;
  return `M${f(x1)},${f(y1)} Q${f(mx)},${f(my)} ${f(x2)},${f(y2)}`;
}

export function hitNode(ns, wx, wy, except) {
  return ns.find((n) => n.id !== except && wx >= n.x - 24 && wx <= n.x + W + 24 && wy >= n.y - 24 && wy <= n.y + H + 24);
}

export function computeFitView(ns, rect) {
  if (!rect || rect.width <= 0 || rect.height <= 0) return null;
  if (!ns || !ns.length) return { x: rect.width / 2 - W / 2, y: rect.height / 2 - H / 2, k: 1 };
  const x0 = Math.min(...ns.map((n) => n.x)), y0 = Math.min(...ns.map((n) => n.y));
  const x1 = Math.max(...ns.map((n) => n.x + W)), y1 = Math.max(...ns.map((n) => n.y + H));
  const padTop = 94, padBottom = 64, padX = 56;
  const availW = Math.max(120, rect.width - padX * 2);
  const availH = Math.max(120, rect.height - padTop - padBottom);
  const gw = Math.max(W, x1 - x0), gh = Math.max(H, y1 - y0);
  const k = Math.max(0.35, Math.min(1.08, availW / gw, availH / gh));
  return {
    k,
    x: padX + (availW - gw * k) / 2 - x0 * k,
    y: padTop + (availH - gh * k) / 2 - y0 * k,
  };
}

// Re-frame the viewport when the canvas container resizes (for instance when
// the right inspector opens/closes or the rail folds) without mutating node
// positions. Auto-fitted canvases re-fit to the new space; manually panned or
// zoomed canvases keep their visual center anchored.
export function adjustViewForResize(view, ns, prevRect, nextRect, autoFitted = false) {
  if (!view || !prevRect || !nextRect || nextRect.width <= 0 || nextRect.height <= 0) return null;
  const dw = nextRect.width - prevRect.width;
  const dh = nextRect.height - prevRect.height;
  if (Math.abs(dw) < 4 && Math.abs(dh) < 4) return null;
  if (autoFitted && ns && ns.length) return computeFitView(ns, nextRect);
  return { ...view, x: view.x + dw / 2, y: view.y + dh / 2 };
}

// Keep model size/variant legible on 300px cards while preserving the full
// provider/model string in the element title.
export function compactModelName(model) {
  if (!model) return 'default model';
  const raw = String(model).trim();
  if (!raw) return 'default model';
  const parts = raw.split('/').filter(Boolean);
  return parts.length ? parts[parts.length - 1] : raw;
}

// Real activity sparkline projection (up to 44 columns). Never fabricates
// synthetic bars when there are no non-zero samples.
export function sparkBars(samples, count = 44) {
  const clean = Array.isArray(samples) ? samples.slice(-count).map((n) => (Number.isFinite(n) && n > 0 ? n : 0)) : [];
  const max = Math.max(0, ...clean);
  if (max <= 0) return { hasData: false, max: 0, bars: Array(count).fill(0) };
  const pad = Math.max(0, count - clean.length);
  const values = pad ? [...Array(pad).fill(0), ...clean] : clean;
  return { hasData: true, max, bars: values.map((v) => v / max) };
}

// Would the edge from → to (to reads from) close a cycle in `edges` ([from,to] pairs)?
export function wouldCycle(edges, from, to) {
  if (from === to) return true;
  const up = new Map();
  for (const [a, b] of edges) up.set(b, [...(up.get(b) || []), a]);
  const seen = new Set(), stack = [from];
  while (stack.length) {
    const cur = stack.pop();
    if (cur === to) return true;
    for (const p of up.get(cur) || []) if (!seen.has(p)) seen.add(p), stack.push(p);
  }
  return false;
}

// A unique, slug-safe id derived from `base`.
export function uniqueId(base, taken) {
  const b = String(base).toLowerCase().replace(/[^a-z0-9._-]+/g, '-').replace(/^-+|-+$/g, '') || 'node';
  if (!taken.has(b)) return b;
  for (let i = 2; ; i++) if (!taken.has(`${b}-${i}`)) return `${b}-${i}`;
}

// The task as the server's `Task` expects it: canvas-only keys dropped,
// everything else (skills, env, args, cwd, …) kept verbatim.
export function serverTask(t) {
  const { feeds, born, newEdge, x, y, chain, ...task } = t;
  if (x != null && y != null) task.pos = { x: Math.round(x), y: Math.round(y) };
  if (task.model == null || task.model === '') delete task.model;
  if (task.cwd == null || task.cwd === '') delete task.cwd;
  if (task.permission_mode == null || task.permission_mode === '') delete task.permission_mode;
  if (!task.depends_on?.length) delete task.depends_on;
  if (!task.allow_missing?.length) delete task.allow_missing;
  for (const rel of ['spawned_by', 'reviews', 'continues']) if (task[rel] == null || task[rel] === '') delete task[rel];
  if (task.in == null) task.in = '';
  return task;
}

// Resolve cwd for a node coming from a planner proposal.
// When merging onto existing nodes, preserve the existing node's cwd.
// For new nodes: use the proposal's own cwd if present, otherwise defaultCwd.
export function proposedTask(spec, defaultCwd, existingNode) {
  const task = { ...spec };
  if (existingNode) {
    const existing = existingNode.task ?? existingNode;
    if (existing.cwd != null) task.cwd = existing.cwd;
    else delete task.cwd;
    return task;
  }
  if (!task.cwd && defaultCwd) task.cwd = defaultCwd;
  if (task.cwd == null || task.cwd === '') delete task.cwd;
  return task;
}

// The upstream that a node dropped at (wx, wy) should auto-wire to: a card whose
// output port sits just above (vertical) or left (horizontal) of the drop point.
export function nearestOut(nodes, wx, wy, orient = 'auto') {
  let best = null, bd = Infinity;
  const checkV = orient === 'vertical' || orient === 'auto';
  const checkH = orient === 'horizontal' || orient === 'auto';
  for (const n of nodes) {
    if (checkV) {
      const dx = wx - (n.x + W / 2), dy = wy - (n.y + H);
      if (dy >= 16 && dy <= 280 && Math.abs(dx) <= W * 0.9) {
        const d = Math.hypot(dx * 1.4, dy);
        if (d < bd) bd = d, best = n;
      }
    }
    if (checkH) {
      const dx = wx - (n.x + W), dy = wy - (n.y + H / 2);
      if (dx >= 24 && dx <= 340 && Math.abs(dy) <= H * 1.15) {
        const d = Math.hypot(dx, dy * 1.6);
        if (d < bd) bd = d, best = n;
      }
    }
  }
  return best;
}

// A free y near `y` in the column at `x` so a new card does not land on another.
export function freeSpot(nodes, x, y) {
  const hit = (yy) => nodes.some((n) => Math.abs(n.x - x) < W + 20 && Math.abs(n.y - yy) < H + 16);
  for (let i = 0; i < 16; i++) for (const yy of [y + i * STEP_Y, y - i * STEP_Y]) if (!hit(yy)) return yy;
  return y;
}

// Non-scheduling orchestration relations for the canvas. `depends_on` remains
// the only execution edge; review/iteration/provenance edges are drawn with
// distinct dashed styling so a feedback loop cannot be mistaken for a cycle.
export function relationEdges(ns) {
  const ids = new Set((ns || []).map((n) => n.id));
  const out = [];
  for (const n of ns || []) {
    if (n.continues && ids.has(n.continues)) out.push({ from: n.continues, to: n.id, kind: 'continues' });
    if (n.spawned_by && ids.has(n.spawned_by) && !(n.depends_on || []).includes(n.spawned_by)) {
      out.push({ from: n.spawned_by, to: n.id, kind: 'spawned_by' });
    }
  }
  return out;
}

// Detect `continues` iteration chains (v1 -> v2 -> ...) among `ns`, guarding
// against missing parents and cycles. Returns `{ chains, byNode }` where each
// chain has length >= 2 in chronological order and `byNode` maps nodeId -> chain.
export function iterationChains(ns) {
  const list = ns || [];
  const byId = new Map(list.map((n) => [n.id, n]));
  const parentOf = new Map();
  const children = new Map();
  for (const n of list) {
    const p = n.continues;
    if (p && p !== n.id && byId.has(p)) {
      parentOf.set(n.id, p);
      if (!children.has(p)) children.set(p, []);
      children.get(p).push(n.id);
    }
  }
  for (const kids of children.values()) {
    if (kids.length > 1) {
      kids.sort((a, b) => (byId.get(a)?.iteration ?? Infinity) - (byId.get(b)?.iteration ?? Infinity));
    }
  }
  const chains = [];
  const byNode = new Map();
  const visited = new Set();
  for (const n of list) {
    if (parentOf.has(n.id) || visited.has(n.id)) continue;
    const ids = [];
    const stack = [n.id];
    while (stack.length) {
      const cur = stack.pop();
      if (visited.has(cur)) continue;
      visited.add(cur);
      ids.push(cur);
      const kids = children.get(cur) || [];
      for (let i = kids.length - 1; i >= 0; i--) stack.push(kids[i]);
    }
    if (ids.length >= 2) {
      const chain = { rootId: ids[0], ids, latestId: ids[ids.length - 1] };
      chains.push(chain);
      for (const id of ids) byNode.set(id, chain);
    }
  }
  return { chains, byNode };
}

// Fold `continues` chains into single representative cards unless their `rootId`
// is in `opts.expanded`. Representative defaults to `latestId` or `opts.picked[rootId]`,
// positioned at the chain root's (x, y) so switching versions never jumps on canvas.
export function foldedGraph(ns, es = [], rels = [], opts = {}) {
  const list = ns || [];
  if (opts.isCrew) return { nodes: list, edges: [], rels: [] };
  const exp = opts?.expanded instanceof Set ? opts.expanded : new Set(opts?.expanded || []);
  const pick = opts?.picked || {};
  const { chains, byNode } = iterationChains(list);
  const nodeMap = new Map(list.map((n) => [n.id, n]));
  const metaByRoot = new Map();
  const remap = new Map();

  for (const ch of chains) {
    const versions = ch.ids.map((id, i) => {
      const m = nodeMap.get(id);
      return {
        id,
        iteration: m?.iteration ?? (i + 1),
        status: m?.status ?? 'pending',
        verdict: m?.review_verdict?.verdict ?? null,
      };
    });
    const isExpanded = exp.has(ch.rootId);
    const pickedId = pick[ch.rootId];
    const repId = pickedId && ch.ids.includes(pickedId) ? pickedId : ch.latestId;
    metaByRoot.set(ch.rootId, { chain: ch, versions, isExpanded, repId });
    if (!isExpanded) {
      for (const id of ch.ids) remap.set(id, repId);
    }
  }

  const outNodes = [];
  for (const n of list) {
    const ch = byNode.get(n.id);
    if (!ch) {
      outNodes.push(n);
      continue;
    }
    const meta = metaByRoot.get(ch.rootId);
    if (meta.isExpanded) {
      outNodes.push({
        ...n,
        chain: { rootId: ch.rootId, ids: ch.ids, currentId: n.id, expanded: true, versions: meta.versions },
      });
    } else if (n.id === ch.rootId) {
      const rep = nodeMap.get(meta.repId);
      const folded = {
        ...rep,
        chain: { rootId: ch.rootId, ids: ch.ids, currentId: meta.repId, expanded: false, versions: meta.versions },
      };
      if (n.x != null) folded.x = n.x;
      if (n.y != null) folded.y = n.y;
      outNodes.push(folded);
    }
  }

  const mapId = (id) => remap.get(id) ?? id;
  const outEdges = [];
  const seenEdges = new Set();
  for (const [a, b] of es || []) {
    const ma = mapId(a), mb = mapId(b);
    if (ma === mb) continue;
    const key = `${ma}\0${mb}`;
    if (seenEdges.has(key)) continue;
    seenEdges.add(key);
    outEdges.push([ma, mb]);
  }

  const outRels = [];
  const seenRels = new Set();
  for (const r of rels || []) {
    const chFrom = byNode.get(r.from);
    const chTo = byNode.get(r.to);
    if (r.kind === 'continues' && chFrom && chTo && chFrom.rootId === chTo.rootId && !exp.has(chFrom.rootId)) {
      continue;
    }
    const mf = mapId(r.from), mt = mapId(r.to);
    if (mf === mt) continue;
    const key = `${r.kind}\0${mf}\0${mt}`;
    if (seenRels.has(key)) continue;
    seenRels.add(key);
    outRels.push({ ...r, from: mf, to: mt });
  }

  return { nodes: outNodes, edges: outEdges, rels: outRels, chains, byNode };
}
