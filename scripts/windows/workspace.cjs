'use strict';

const { DatabaseSync } = require('node:sqlite');
const { join } = require('node:path');
const { existsSync } = require('node:fs');

const PAGE = 50;
const LIMIT = 100;
const prefix = 'orchestration_v2_projection_';
const thread = `
  SELECT t.thread_id id, t.title, t.archived_at, t.updated_at, t.provider_instance_id provider,
    json_extract(t.payload_json, '$.lineage.parentThreadId') parent_id,
    json_extract(t.payload_json, '$.lineage.rootThreadId') root_id,
    json_extract(t.payload_json, '$.modelSelection.model') model,
    json_extract(t.payload_json, '$.branch') branch,
    (SELECT status FROM ${prefix}runs r WHERE r.thread_id=t.thread_id ORDER BY ordinal DESC LIMIT 1) status
  FROM ${prefix}threads t WHERE t.deleted_at IS NULL
`;
const legacyThread = `
  SELECT t.thread_id id, t.title, t.archived_at, t.updated_at,
    json_extract(t.model_selection_json, '$.providerInstanceId') provider,
    json_extract(t.model_selection_json, '$.model') model, t.branch,
    (SELECT status FROM projection_thread_sessions s WHERE s.thread_id=t.thread_id) status
  FROM projection_threads t WHERE t.thread_id=? AND t.deleted_at IS NULL
    AND NOT EXISTS (SELECT 1 FROM ${prefix}threads v WHERE v.thread_id=t.thread_id)
`;
const clip = (value, width = 600) => String(value ?? '').slice(0, width);
const describe = (...parts) => parts.filter(Boolean).join(' · ');
const row = (title, detail, thread_id = null) => ({
  title: clip(title), detail: clip(detail, 1800), thread_id,
});
const section = (kind, title, rows) => ({ kind, title, rows });

function findThread(db, id) {
  return db.prepare(thread + ' AND t.thread_id=?').get(id)
    ?? db.prepare(legacyThread).get(id);
}

function decorate(data, parent) {
  return {
    id: data.id, title: clip(data.title, 300),
    status: data.archived_at ? 'Archived' : clip(data.status || '—', 80),
    parent_id: parent ?? data.parent_id ?? null,
  };
}

function hierarchy(db, fork, selected, offset) {
  const member = fork?.prepare(
    'SELECT root_thread_id, parent_thread_id FROM fork_orch_members WHERE thread_id=? AND deleted_at IS NULL',
  );
  const selectedMember = member?.get(selected.id);
  const ancestors = new Map();
  let item = selected;
  let relation = selectedMember;
  while (item && !ancestors.has(item.id) && ancestors.size < 32) {
    const entry = decorate(item, relation?.parent_thread_id);
    ancestors.set(item.id, entry);
    item = entry.parent_id ? findThread(db, entry.parent_id) : null;
    relation = item && member?.get(item.id);
  }
  const root = selectedMember?.root_thread_id ?? selected.root_id ?? [...ancestors.keys()].at(-1);
  const rootRow = findThread(db, root);
  const threads = new Map(rootRow ? [[root, decorate(rootRow)]] : []);
  for (const [id, entry] of [...ancestors].reverse()) threads.set(id, entry);
  const projected = db.prepare(thread + `
    AND (json_extract(t.payload_json, '$.lineage.rootThreadId')=?
      OR json_extract(t.payload_json, '$.lineage.parentThreadId')=?)
    ORDER BY t.created_at, t.thread_id LIMIT ? OFFSET ?
  `).all(root, root, PAGE + 1, offset);
  for (const entry of projected.slice(0, PAGE)) {
    threads.set(entry.id, decorate(entry, member?.get(entry.id)?.parent_thread_id));
  }
  const members = fork?.prepare(`
    SELECT thread_id, parent_thread_id FROM fork_orch_members
    WHERE root_thread_id=? AND deleted_at IS NULL
    ORDER BY depth, created_at, thread_id LIMIT ? OFFSET ?
  `).all(root, PAGE + 1, offset) ?? [];
  for (const entry of members.slice(0, PAGE)) {
    if (threads.has(entry.thread_id)) continue;
    const data = findThread(db, entry.thread_id);
    if (data) threads.set(data.id, decorate(data, entry.parent_thread_id));
  }
  return { root, threads: [...threads.values()], more: projected.length > PAGE || members.length > PAGE };
}

function planSections(db, fork, id, root) {
  const sections = [];
  const plans = fork?.prepare(`
    SELECT plan_id, title, state FROM fork_orch_plans WHERE root_thread_id=?
    ORDER BY state='active' DESC, updated_at DESC LIMIT 3
  `).all(root) ?? [];
  for (const plan of plans) {
    const nodes = fork.prepare(`
      SELECT node_id, title, kind, status, coalesce(thread_id,last_thread_id) thread_id
      FROM fork_orch_plan_nodes WHERE plan_id=? AND compacted_into IS NULL
      ORDER BY sort_key,node_id LIMIT ?
    `).all(plan.plan_id, LIMIT + 1);
    const edges = fork.prepare(`
      SELECT depends_on FROM fork_orch_plan_edges WHERE plan_id=? AND node_id=?
      ORDER BY depends_on LIMIT 13
    `);
    const rows = nodes.slice(0, LIMIT).map(node => {
      const deps = edges.all(plan.plan_id, node.node_id);
      const dependencies = deps.length ? 'Depends on ' + deps.slice(0, 12).map(dep => dep.depends_on).join(', ')
        + (deps.length > 12 ? ', …' : '') : '';
      return row(node.title, describe(node.node_id, node.kind, node.status, dependencies), node.thread_id);
    });
    if (nodes.length > LIMIT) rows.push(row('Additional plan nodes', 'Showing the first ' + LIMIT));
    sections.push(section('plan', describe(clip(plan.title), plan.state), rows));
  }
  const steps = db.prepare(`
    SELECT DISTINCT json_extract(j.value, '$.text') title, json_extract(j.value, '$.status') status
    FROM ${prefix}plans p, json_each(p.payload_json,'$.steps') j
    WHERE p.thread_id=? AND p.plan_id=(
      SELECT q.plan_id FROM ${prefix}plans q LEFT JOIN ${prefix}runs r ON r.run_id=q.run_id
      WHERE q.thread_id=? ORDER BY r.ordinal DESC, q.plan_id DESC LIMIT 1
    ) LIMIT ?
  `).all(id, id, LIMIT);
  if (steps.length) sections.push(section('plan', 'Thread plan', steps.map(s => row(s.title, s.status))));
  return sections;
}

function prSection(db, id) {
  const prs = db.prepare(`
    SELECT repository, number, url, source, json_extract(snapshot_json,'$.state') state
      FROM projection_thread_pull_requests WHERE thread_id=?
    UNION ALL
    SELECT json_extract(j.value,'$.repository'), json_extract(j.value,'$.number'),
      json_extract(j.value,'$.url'), json_extract(j.value,'$.source'),
      json_extract(j.value,'$.snapshot.state')
      FROM ${prefix}threads t, json_each(t.payload_json,'$.pullRequests') j
      WHERE t.thread_id=? LIMIT ?
  `).all(id, id, LIMIT);
  const seen = new Set();
  return section('prs', 'Linked pull requests', prs.filter(pr => {
    const key = pr.url ?? JSON.stringify([pr.repository, pr.number]);
    if (seen.has(key)) return false;
    seen.add(key);
    return true;
  }).map(pr => row(`${pr.repository} #${pr.number}`, describe(pr.state, pr.source, pr.url))));
}

function needsSection(db, fork, id, root) {
  const requests = db.prepare(`
    SELECT kind, status, created_at FROM ${prefix}runtime_requests WHERE thread_id=?
      AND resolved_at IS NULL ORDER BY created_at DESC LIMIT ?
  `).all(id, LIMIT).map(r => row(r.kind, describe(r.status, r.created_at)));
  const questions = fork?.prepare(`
    SELECT question, asker_thread_id FROM fork_orch_questions
      WHERE root_thread_id=? AND target_thread_id=? AND status='open'
      ORDER BY created_at DESC LIMIT ?
  `).all(root, id, LIMIT).map(q => row(q.question, 'Open question', q.asker_thread_id)) ?? [];
  const decisions = id === root ? fork?.prepare(`
    SELECT d.question, d.status FROM fork_orch_plan_decisions d JOIN fork_orch_plans p USING (plan_id)
      WHERE p.root_thread_id=? AND p.state='active' AND d.status='pending'
      ORDER BY d.created_at DESC LIMIT ?
  `).all(root, LIMIT).map(d => row(d.question, d.status)) ?? [] : [];
  return section('needs', 'Open requests', [...requests, ...questions, ...decisions]);
}

function detailsSections(fork, selected) {
  const details = [
    ['Thread ID', selected.id], ['Status', decorate(selected).status],
    ['Provider', selected.provider], ['Model', selected.model],
    ['Branch', selected.branch], ['Updated', selected.updated_at],
  ].filter(([, value]) => value).map(([title, detail]) => row(title, detail));
  const todos = fork?.prepare(`
    SELECT title,status,front_state FROM fork_orch_todos WHERE thread_id=?
    ORDER BY closed_at IS NOT NULL, sort_key, id LIMIT ?
  `).all(selected.id, LIMIT + 1) ?? [];
  const rows = todos.slice(0, LIMIT).map(todo => row(todo.title, describe(todo.status, todo.front_state)));
  if (todos.length > LIMIT) rows.push(row('Additional todos', 'Showing the first ' + LIMIT));
  return [section('details', 'Thread metadata', details), section('details', 'Todos', rows)];
}

module.exports = function workspace(db, id, offset, source) {
  const selected = findThread(db, id);
  if (!selected) throw new Error('Thread unavailable');
  const file = join(source, 'fork', 'orchestration.sqlite');
  const fork = existsSync(file) ? new DatabaseSync(file, { readOnly: true, timeout: 5000 }) : null;
  try {
    fork?.exec('PRAGMA query_only=ON; BEGIN');
    const { root, threads, more } = hierarchy(db, fork, selected, offset);
    const sections = offset === 0 ? [
      ...planSections(db, fork, id, root), prSection(db, id),
      needsSection(db, fork, id, root), ...detailsSections(fork, selected),
    ] : [];
    return { selected_id: id, threads, sections, more };
  } finally {
    fork?.close();
  }
};
