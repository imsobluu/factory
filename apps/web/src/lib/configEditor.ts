import { getStaticTOMLValue, parseTOML } from 'toml-eslint-parser';
import type { AST } from 'toml-eslint-parser';

type Path = (string | number)[];
type Kind = 'text' | 'multiline' | 'number' | 'boolean' | 'list';
type Fields = Record<string, Kind>;

export const configSections = [
  'Builders & Routing', 'Reviewers', 'Fleet Devices', 'Scheduling & Worktree GC', 'Repositories',
] as const;

const routeFields: Fields = {
  name: 'text', repo: 'text', blueprint: 'text', risk_tier: 'text', ui: 'boolean',
  cli: 'text', model: 'text', effort: 'text', repair_effort: 'text',
};
const deviceFields: Fields = {
  label: 'text', t3_environment_id: 'text', os: 'text', arch: 'text', role: 'text',
  tags: 'list', host_group: 'text', weight: 'number', max_concurrency: 'number',
};
const repoFields: Fields = {
  path: 'text', host: 'text', remote: 'text', remote_pattern: 'text', public: 'boolean',
  default_branch: 'text', build_class: 'text', required_tags: 'list', risk_tier: 'text',
  ui_globs: 'list', security_globs: 'list', notes: 'multiline',
};

function fieldsFor(path: Path): [number, Fields] | undefined {
  const [root, table, key] = path;
  if (root === 'builder') {
    if (path.length === 2 && ['codex', 'claude', 'antigravity', 'agy'].includes(String(table))) {
      return [0, { model: 'text', effort: 'text' }];
    }
    if (path.length === 3 && table === 'routes' && typeof key === 'number') return [0, routeFields];
  }
  if (root === 'review') {
    if (path.length === 1) {
      return [1, { default_cli: 'text', cross_model_diversity: 'boolean', structured_output: 'boolean', default_timeout_sec: 'number' }];
    }
    if (path.length === 3 && table === 'roles') return [1, { label: 'text', cli: 'text', effort: 'text', model: 'text' }];
  }
  if (root === 'fleet' && table === 'devices' && path.length === 3) return [2, deviceFields];
  if (root === 'factory') {
    if (path.length === 1) {
      return [3, {
        default_builder: 'text', default_blueprint: 'text', default_concurrency: 'number',
        heavy_build_slots: 'number', light_build_slots: 'number', cargo_build_jobs: 'number',
        lease_ttl_sec: 'number', heartbeat_interval_sec: 'number', worktree_gc_enabled: 'boolean',
        worktree_retention_hours: 'number', failed_worktree_retention_hours: 'number',
      }];
    }
    if (path.length === 2 && table === 'scheduling') return [3, { max_mem_usage_pct: 'number', min_free_disk_pct: 'number' }];
    if (path.length === 3 && table === 'scheduling' && key === 'host_groups') return [3, {}];
  }
  if (root === 'repos' && path.length === 2) return [4, repoFields];
}

interface Group {
  path: Path;
  anchor?: number;
  existing: boolean;
  section: number;
  fields: Fields;
  values: Map<string, AST.TOMLContentNode>;
}

function groupTitle(path: Path) {
  if (path[0] === 'builder' && path[1] === 'routes') return 'Route ' + (Number(path[2]) + 1);
  return path.join('.');
}

export function structuredConfig(text: string) {
  try {
    const groups = new Map<string, Group>();
    const implicitTables = new Set<string>();
    const inlineTables = new Set<string>();
    let inlineRoutes = false;
    const ast = parseTOML(text, { tomlVersion: '1.1' });

    function group(path: Path, existing: boolean) {
      const id = JSON.stringify(path);
      const metadata = fieldsFor(path);
      if (!metadata) return;
      const [section, fields] = metadata;
      if (!groups.has(id)) groups.set(id, { path, existing, section, fields, values: new Map() });
      return groups.get(id);
    }

    function walk(path: Path, value: AST.TOMLContentNode) {
      for (let i = 1; i <= path.length; i++) implicitTables.add(JSON.stringify(path.slice(0, i)));
      if (value.type === 'TOMLInlineTable') {
        inlineTables.add(JSON.stringify(path));
        group(path, true);
        pairs(path, value.body);
      } else if (path.length === 2 && path[0] === 'builder' && path[1] === 'routes' && value.type === 'TOMLArray') {
        inlineRoutes = true;
        value.elements.forEach((entry, index) => walk([...path, index], entry));
      } else {
        const parent = group(path.slice(0, -1), true);
        parent?.values.set(String(path.at(-1)), value);
      }
    }

    function pairs(path: Path, entries: AST.TOMLKeyValue[]) {
      for (const entry of entries) walk([...path, ...getStaticTOMLValue(entry.key)], entry.value);
    }

    for (const node of ast.body[0].body) {
      if (node.type === 'TOMLTable') {
        const current = group(node.resolvedKey, true);
        if (current) {
          const headerEnd = text.indexOf('\n', node.key.range[1]);
          current.anchor = headerEnd < 0 ? text.length : headerEnd - Number(text[headerEnd - 1] === '\r');
        }
        pairs(node.resolvedKey, node.body);
      } else {
        pairs([], [node]);
      }
    }
    for (const provider of ['codex', 'claude', 'antigravity']) {
      if (provider === 'antigravity' && groups.has('["builder","agy"]')) continue;
      group(['builder', provider], false);
    }
    group(['factory', 'scheduling'], false);

    const sections = configSections.map((title, section) => ({
      title,
      groups: [...groups.values()].filter((group) => group.section === section).map((group) => {
        const id = JSON.stringify(group.path);
        const methods = group.section === 3 && group.path.length === 3
          ? Object.fromEntries([...group.values.keys()].map((key) => [key, 'number' as const]))
          : group.fields;
        const canAdd = group.anchor !== undefined || (!group.existing && !implicitTables.has(id) &&
          !inlineTables.has(JSON.stringify(group.path.slice(0, -1))));
        return {
          id, title: groupTitle(group.path), path: group.path, anchor: group.anchor,
          fields: Object.entries(methods).flatMap(([key, kind]) => {
            const node = group.values.get(key);
            if (!node && !canAdd) return [];
            const value = node && getStaticTOMLValue(node);
            const range = node?.range;
            const editable = key !== 'path' && (!node ||
              (kind === 'list' ? Array.isArray(value) && value.every((item) => typeof item === 'string') :
                typeof value === (kind === 'multiline' ? 'string' : kind === 'text' ? 'string' : kind)));
            return [{ key, kind, range, value, editable }];
          }),
        };
      }).filter((group) => group.fields.length),
    }));
    return { sections, addRoute: !inlineRoutes && !inlineTables.has('["builder"]') };
  } catch {
    return null;
  }
}

export function setConfigField(text: string, group: { path: Path; anchor?: number },
  field: { key: string; range?: [number, number] }, value: string | number | boolean | string[]) {
  const literal = JSON.stringify(value).replaceAll('\x7f', '\\u007f');
  if (field.range) {
    const [start, end] = field.range;
    return text.slice(0, start) + literal + text.slice(end);
  }
  const newline = text.includes('\r\n') ? '\r\n' : '\n';
  const entry = newline + field.key + ' = ' + literal;
  if (group.anchor !== undefined) return text.slice(0, group.anchor) + entry + text.slice(group.anchor);
  return text + newline + '[' + group.path.join('.') + ']' + entry + newline;
}

export function configDiff(saved: string, draft: string) {
  const before = saved.split(/(?<=\n)/);
  const after = draft.split(/(?<=\n)/);
  let start = 0;
  while (start < Math.min(before.length, after.length) && before[start] === after[start]) start++;
  let end = 0;
  while (end < Math.min(before.length, after.length) - start && before.at(-end - 1) === after.at(-end - 1)) end++;
  // shortcut: one changed block, use a line diff library if distant changes make previews too large.
  return [
    ...before.slice(start, before.length - end).map((line) => ({ line, marker: '-' })),
    ...after.slice(start, after.length - end).map((line) => ({ line, marker: '+' })),
  ];
}
