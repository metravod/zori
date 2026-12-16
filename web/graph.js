// Pure graph helpers for the canvas (no DOM): levels, auto-layout, cycle
// checks and the server-facing task shape. Covered by graph.test.mjs.

export const W = 236, H = 134, STEP_X = 300, STEP_Y = 160;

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

// Positions for every task: its saved `pos`, else a slot in its level column.
export function layout(tasks) {
  const lv = levels(tasks), rows = new Map(), out = {};
  for (const t of tasks) {
    const l = lv.get(t.id);
    const row = rows.get(l) || 0;
    rows.set(l, row + 1);
    out[t.id] = t.pos && Number.isFinite(t.pos.x) ? { x: t.pos.x, y: t.pos.y } : { x: l * STEP_X, y: row * STEP_Y };
  }
  return out;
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
// output port sits just left of the drop point.
export function nearestOut(nodes, wx, wy) {
  let best = null, bd = Infinity;
  for (const n of nodes) {
    const dx = wx - (n.x + W), dy = wy - (n.y + H / 2);
    if (dx < 30 || dx > 320 || Math.abs(dy) > 160) continue;
    const d = Math.hypot(dx, dy * 1.6);
    if (d < bd) bd = d, best = n;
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
