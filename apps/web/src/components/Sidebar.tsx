import {
  ChartNoAxesColumn, ChevronRight, Command, Factory, FolderGit2, Layers, PanelLeftClose, Plus, Search, Server, Settings, X,
} from 'lucide-react';
import { useMemo, useState } from 'react';
import type { ReactNode } from 'react';
import type { SseStatus } from '../api/sse';
import { formatRelativeTime, normalizeKey, parseTimestampMs, statusMeta } from '../lib/format';
import { useFactory } from '../store/FactoryContext';
import type { ActiveView, RunSummary } from '../types/factory';
import { ResizablePane } from './ResizablePane';

export interface SidebarProps {
  activeView: ActiveView;
  onChangeView: (v: ActiveView) => void;
  onOpenNewRun: () => void;
  onOpenCommandPalette: () => void;
  onOpenSettings: () => void;
  isDesktop: boolean;
  collapsed: boolean;
  onToggleCollapse: () => void;
}

const STATUS_FILTERS: { value: string; label: string }[] = [
  { value: '', label: 'All' },
  { value: 'active', label: 'Active' },
  { value: 'pass', label: 'Pass' },
  { value: 'block', label: 'Block' },
];

const RUNS_PER_REPO = 8;

const SSE_META: Record<SseStatus, { label: string; dot: string }> = {
  live: { label: 'Live', dot: 'dot-pass' },
  connecting: { label: 'Connecting', dot: 'dot-queued' },
  reconnecting: { label: 'Reconnecting', dot: 'dot-queued' },
  disconnected: { label: 'Offline', dot: 'dot-block' },
  demo: { label: 'Demo data', dot: 'dot-running' },
};

function runDotClass(status: unknown) {
  const meta = statusMeta(status);
  if (meta.key === 'running') return 'dot-running';
  if (meta.key === 'queued') return 'dot-queued';
  if (meta.group === 'pass') return 'dot-pass';
  if (meta.group === 'block') return 'dot-block';
  if (meta.cls === 'badge-fail') return 'dot-fail';
  return 'dot-muted';
}

function runTitle(run: RunSummary) {
  const task = typeof run.task === 'string' ? run.task.trim() : '';
  if (task) return task.split('\n')[0];
  if (run.issue !== null && run.issue !== undefined && run.issue !== '') return `Issue #${run.issue}`;
  return run.branch || run.run_id;
}

function runTime(run: RunSummary) {
  return parseTimestampMs(run.updated_at) ?? parseTimestampMs(run.created_at) ?? 0;
}

interface RepoGroup {
  repo: string;
  runs: RunSummary[];
  latest: number;
  activeCount: number;
}

export function Sidebar({
  activeView, onChangeView, onOpenNewRun, onOpenCommandPalette, onOpenSettings,
  isDesktop, collapsed, onToggleCollapse,
}: SidebarProps) {
  const {
    filters, setFilters, filteredRuns, status, workers, compactStats, globalStats,
    selectedRunId, selectRun, sseStatus, demoMode, setDemoMode, connectionError, authRequired,
  } = useFactory();
  const [collapsedRepos, setCollapsedRepos] = useState<ReadonlySet<string>>(() => new Set());
  const [expandedRepos, setExpandedRepos] = useState<ReadonlySet<string>>(() => new Set());

  const filtering = Boolean(filters.search.trim() || filters.status);

  const groups = useMemo<RepoGroup[]>(() => {
    const byRepo = new Map<string, RunSummary[]>();
    for (const run of filteredRuns) {
      const key = run.repo || 'unknown';
      const list = byRepo.get(key);
      if (list) list.push(run);
      else byRepo.set(key, [run]);
    }
    if (!filtering && !filters.repo) {
      for (const repo of status?.repos ?? []) {
        if (!byRepo.has(repo.name)) byRepo.set(repo.name, []);
      }
    }
    return [...byRepo.entries()]
      .map(([repo, runs]) => {
        const sorted = [...runs].sort((a, b) => runTime(b) - runTime(a));
        return {
          repo,
          runs: sorted,
          latest: sorted.length ? runTime(sorted[0]) : 0,
          activeCount: sorted.filter((run) => statusMeta(run.status).isActive).length,
        };
      })
      .sort((a, b) => b.latest - a.latest || a.repo.localeCompare(b.repo));
  }, [filteredRuns, filtering, filters.repo, status]);

  const onlineWorkers = workers.length
    ? workers.filter((worker) => normalizeKey(worker.status) === 'online').length
    : status?.workers_online ?? 0;
  const recurringBlocks = (compactStats ?? globalStats)?.top_recurring_findings?.length ?? 0;
  const sse = authRequired
    ? { label: 'Auth required', dot: 'dot-queued' }
    : connectionError && sseStatus !== 'demo'
      ? { label: 'Unreachable', dot: 'dot-block' }
      : SSE_META[sseStatus];

  function toggleSet(setter: typeof setCollapsedRepos, repo: string) {
    setter((previous) => {
      const next = new Set(previous);
      if (next.has(repo)) next.delete(repo);
      else next.add(repo);
      return next;
    });
  }

  function openRun(id: string) {
    selectRun(id);
    onChangeView('runs');
  }

  return (
    <ResizablePane
      pane="sidebar"
      label="Factory navigation"
      collapsed={collapsed}
      className="flex h-full shrink-0 flex-col overflow-hidden bg-sidebar transition-[width] duration-200 ease-out"
    >
      <div className="flex h-full w-[var(--pane-width)] flex-col">
        {/* Header / drag region */}
        <div
          data-tauri-drag-region
          className={`flex h-[var(--topbar-height)] shrink-0 items-center gap-2 pr-2 ${isDesktop ? 'pl-[var(--traffic-light-inset)]' : 'pl-3.5'}`}
        >
          <div data-tauri-drag-region className="flex min-w-0 flex-1 items-center gap-2">
            <span
              data-tauri-drag-region
              className="grid size-5 place-items-center rounded-[5px] bg-fg text-canvas"
              aria-hidden="true"
            >
              <Factory size={12} strokeWidth={2.4} />
            </span>
            <span data-tauri-drag-region className="truncate text-[13px] font-semibold tracking-tight text-fg">
              Factory
            </span>
            {demoMode && (
              <span data-tauri-drag-region className="badge badge-running h-4! px-1.5! text-[9.5px]!">DEMO</span>
            )}
          </div>
          <IconButton label="Collapse sidebar" onClick={onToggleCollapse}>
            <PanelLeftClose size={15} />
          </IconButton>
        </div>

        {/* Primary actions */}
        <div className="flex shrink-0 items-center gap-1.5 px-2.5 pb-2">
          <button
            type="button"
            onClick={onOpenNewRun}
            className="flex h-8 flex-1 items-center gap-2 rounded-md border border-line-subtle bg-surface px-2.5 text-[13px] font-medium text-fg transition-colors hover:border-line hover:bg-elevated"
          >
            <Plus size={14} className="text-fg-secondary" />
            New Run
          </button>
          <button
            type="button"
            onClick={onOpenCommandPalette}
            aria-label="Open command palette"
            title="Command palette (⌘K)"
            className="flex h-8 items-center gap-1 rounded-md border border-line-subtle bg-surface px-2 text-fg-muted transition-colors hover:border-line hover:bg-elevated hover:text-fg-secondary"
          >
            <Command size={12} />
            <span className="text-[11px] font-medium">K</span>
          </button>
        </div>

        {/* Filter row */}
        <div className="shrink-0 space-y-2 px-2.5 pb-2">
          <label className="relative block">
            <span className="sr-only">Filter runs</span>
            <Search size={13} className="pointer-events-none absolute left-2.5 top-1/2 -translate-y-1/2 text-fg-muted" />
            <input
              type="search"
              value={filters.search}
              onChange={(event) => setFilters({ ...filters, search: event.target.value })}
              onKeyDown={(event) => {
                if (event.key === 'Escape' && filters.search) {
                  event.stopPropagation();
                  setFilters({ ...filters, search: '' });
                }
              }}
              placeholder="Filter runs…"
              spellCheck={false}
              autoComplete="off"
              className="h-7 w-full rounded-md border border-line-subtle bg-input pl-7 pr-7 text-[12.5px] transition-colors [&::-webkit-search-cancel-button]:hidden hover:border-line focus:border-line-strong"
            />
            {filters.search && (
              <button
                type="button"
                aria-label="Clear filter"
                onClick={() => setFilters({ ...filters, search: '' })}
                className="absolute right-1.5 top-1/2 grid size-4 -translate-y-1/2 place-items-center rounded text-fg-muted hover:text-fg"
              >
                <X size={11} />
              </button>
            )}
          </label>
          <div role="radiogroup" aria-label="Status filter" className="flex items-center gap-1">
            {STATUS_FILTERS.map((chip) => {
              const active = filters.status === chip.value;
              return (
                <button
                  key={chip.label}
                  type="button"
                  role="radio"
                  aria-checked={active}
                  onClick={() => setFilters({ ...filters, status: chip.value })}
                  className={`h-6 rounded-md px-2 text-[11.5px] font-medium transition-colors ${
                    active
                      ? 'bg-active text-fg shadow-[inset_0_0_0_1px_var(--border-default)]'
                      : 'text-fg-muted hover:bg-hover hover:text-fg-secondary'
                  }`}
                >
                  {chip.label}
                </button>
              );
            })}
          </div>
        </div>

        <div className="mx-2.5 h-px shrink-0 bg-line-subtle" />

        {/* Repos → Runs tree */}
        <nav aria-label="Runs by repository" className="mr-2 min-h-0 flex-1 overflow-y-auto py-2 pl-1.5">
          {groups.length === 0 ? (
            <EmptyTree filtering={filtering} onOpenNewRun={onOpenNewRun} />
          ) : (
            <ul className="space-y-1.5">
              {groups.map((group) => {
                const isCollapsed = collapsedRepos.has(group.repo);
                const showAll = expandedRepos.has(group.repo) || filtering;
                const visible = showAll ? group.runs : group.runs.slice(0, RUNS_PER_REPO);
                const hidden = group.runs.length - visible.length;
                const sectionId = `repo-${group.repo.replace(/[^a-zA-Z0-9_-]/g, '-')}`;
                return (
                  <li key={group.repo}>
                    <button
                      type="button"
                      aria-expanded={!isCollapsed}
                      aria-controls={sectionId}
                      onClick={() => toggleSet(setCollapsedRepos, group.repo)}
                      className="group flex h-7 w-full items-center gap-1.5 rounded-md px-1.5 text-left text-fg-secondary transition-colors hover:bg-hover hover:text-fg"
                    >
                      <ChevronRight
                        size={12}
                        className={`shrink-0 text-fg-faint transition-transform duration-150 group-hover:text-fg-muted ${isCollapsed ? '' : 'rotate-90'}`}
                      />
                      <FolderGit2 size={13} className="shrink-0 text-fg-muted" />
                      <span className="min-w-0 flex-1 truncate text-[12.5px] font-medium">{group.repo}</span>
                      {group.activeCount > 0 && (
                        <span className="dot dot-running" title={`${group.activeCount} active`} />
                      )}
                      <span className="tnum min-w-4 text-right text-[11px] text-fg-faint">{group.runs.length}</span>
                    </button>
                    {!isCollapsed && (
                      <ul id={sectionId} className="mt-0.5 space-y-px">
                        {group.runs.length === 0 && (
                          <li className="py-1 pl-[30px] text-[11.5px] text-fg-faint">No runs yet</li>
                        )}
                        {visible.map((run) => (
                          <li key={run.run_id}>
                            <RunRow run={run} selected={activeView === 'runs' && run.run_id === selectedRunId} onSelect={openRun} />
                          </li>
                        ))}
                        {hidden > 0 && (
                          <li>
                            <button
                              type="button"
                              onClick={() => toggleSet(setExpandedRepos, group.repo)}
                              className="h-6 w-full rounded-md pl-[30px] text-left text-[11.5px] text-fg-muted hover:bg-hover hover:text-fg-secondary"
                            >
                              Show {hidden} more
                            </button>
                          </li>
                        )}
                        {!filtering && expandedRepos.has(group.repo) && group.runs.length > RUNS_PER_REPO && (
                          <li>
                            <button
                              type="button"
                              onClick={() => toggleSet(setExpandedRepos, group.repo)}
                              className="h-6 w-full rounded-md pl-[30px] text-left text-[11.5px] text-fg-muted hover:bg-hover hover:text-fg-secondary"
                            >
                              Show less
                            </button>
                          </li>
                        )}
                      </ul>
                    )}
                  </li>
                );
              })}
            </ul>
          )}
        </nav>

        {/* Footer */}
        <div className="shrink-0 border-t border-line-subtle px-1.5 pb-2 pt-1.5">
          <NavItem
            icon={<Server size={14} />}
            label="Fleet"
            active={activeView === 'fleet'}
            onClick={() => onChangeView('fleet')}
            trailing={
              <span className="flex items-center gap-1.5 text-[11px] text-fg-muted">
                <span className={`dot ${onlineWorkers > 0 ? 'dot-pass' : 'dot-muted'}`} />
                <span className="tnum">{onlineWorkers} online</span>
              </span>
            }
          />
          <NavItem
            icon={<Layers size={14} />}
            label="Compaction"
            active={activeView === 'compaction'}
            onClick={() => onChangeView('compaction')}
            trailing={
              recurringBlocks > 0 ? (
                <span
                  className="badge badge-block tnum h-[18px]! px-1.5!"
                  title={`${recurringBlocks} recurring BLOCK finding${recurringBlocks === 1 ? '' : 's'}`}
                >
                  {recurringBlocks}
                </span>
              ) : null
            }
          />
          <NavItem
            icon={<ChartNoAxesColumn size={14} />}
            label="Usage"
            active={activeView === 'usage'}
            onClick={() => onChangeView('usage')}
          />
          <NavItem
            icon={<Settings size={14} />}
            label="Coordinator Config"
            active={activeView === 'config'}
            onClick={() => onChangeView('config')}
          />
          <div className="mt-1.5 flex items-center gap-1.5 px-1.5 pt-1">
            <span
              role="status"
              className="flex min-w-0 flex-1 items-center gap-1.5 text-[11.5px] text-fg-muted"
              title={connectionError ?? sse.label}
            >
              <span className={`dot ${sse.dot}`} />
              <span className="truncate">{sse.label}</span>
            </span>
            <button
              type="button"
              role="switch"
              aria-checked={demoMode}
              onClick={() => setDemoMode(!demoMode)}
              title={demoMode ? 'Exit demo mode' : 'Explore with demo data'}
              className={`flex h-6 items-center gap-1.5 rounded-full border px-2 text-[11px] font-medium transition-colors ${
                demoMode
                  ? 'border-[var(--status-running-border)] bg-[var(--status-running-bg)] text-running'
                  : 'border-line-subtle text-fg-muted hover:border-line hover:text-fg-secondary'
              }`}
            >
              <span
                aria-hidden="true"
                className={`relative h-2.5 w-[18px] rounded-full transition-colors ${demoMode ? 'bg-running/40' : 'bg-white/10'}`}
              >
                <span
                  className={`absolute top-1/2 size-2 -translate-y-1/2 rounded-full transition-all ${
                    demoMode ? 'left-[9px] bg-running' : 'left-px bg-fg-muted'
                  }`}
                />
              </span>
              Demo
            </button>
            <IconButton label="Connection Settings" onClick={onOpenSettings}>
              <Settings size={14} />
            </IconButton>
          </div>
        </div>
      </div>
    </ResizablePane>
  );
}

function RunRow({ run, selected, onSelect }: { run: RunSummary; selected: boolean; onSelect: (id: string) => void }) {
  const meta = statusMeta(run.status);
  const title = runTitle(run);
  const tooltip = [title, run.branch, `${meta.label} · ${run.run_id}`].filter(Boolean).join('\n');
  return (
    <button
      type="button"
      onClick={() => onSelect(run.run_id)}
      aria-current={selected ? 'true' : undefined}
      title={tooltip}
      className={`group relative flex h-7 w-full items-center gap-2 rounded-md pl-[22px] pr-1.5 text-left transition-colors ${
        selected ? 'bg-active text-fg' : 'text-fg-secondary hover:bg-hover hover:text-fg'
      }`}
    >
      <span className="grid w-2 shrink-0 place-items-center">
        <span className={`dot ${runDotClass(run.status)}`} aria-label={meta.label} role="img" />
      </span>
      <span className="min-w-0 flex-1 truncate text-[12.5px]">{title}</span>
      {run.blueprint && (
        <span
          className={`shrink-0 rounded px-1 text-[10px] font-medium leading-4 ${
            selected ? 'bg-white/[0.06] text-fg-secondary' : 'text-fg-faint group-hover:text-fg-muted'
          }`}
        >
          {run.blueprint}
        </span>
      )}
      <span className="tnum w-[42px] shrink-0 text-right text-[10.5px] text-fg-faint">
        {compactRelative(run)}
      </span>
    </button>
  );
}

function compactRelative(run: RunSummary) {
  const label = formatRelativeTime(run.updated_at ?? run.created_at);
  if (label === 'just now') return 'now';
  return label.replace(' ago', '');
}

function NavItem({
  icon, label, active, onClick, trailing,
}: { icon: ReactNode; label: string; active: boolean; onClick: () => void; trailing?: ReactNode }) {
  return (
    <button
      type="button"
      onClick={onClick}
      aria-current={active ? 'page' : undefined}
      className={`flex h-7 w-full items-center gap-2 rounded-md px-2 text-left text-[12.5px] transition-colors ${
        active ? 'bg-active text-fg' : 'text-fg-secondary hover:bg-hover hover:text-fg'
      }`}
    >
      <span className={active ? 'text-fg' : 'text-fg-muted'}>{icon}</span>
      <span className="flex-1 font-medium">{label}</span>
      {trailing}
    </button>
  );
}

function IconButton({ label, onClick, children }: { label: string; onClick: () => void; children: ReactNode }) {
  return (
    <button
      type="button"
      onClick={onClick}
      aria-label={label}
      title={label}
      className="grid size-7 shrink-0 place-items-center rounded-md text-fg-muted transition-colors hover:bg-hover hover:text-fg"
    >
      {children}
    </button>
  );
}

function EmptyTree({ filtering, onOpenNewRun }: { filtering: boolean; onOpenNewRun: () => void }) {
  return (
    <div className="px-3 py-8 text-center">
      <p className="text-[12.5px] text-fg-secondary">{filtering ? 'No matching runs' : 'No runs yet'}</p>
      <p className="mt-1 text-[11.5px] text-fg-muted">
        {filtering ? 'Try a different filter.' : 'Start a run to see it here.'}
      </p>
      {!filtering && (
        <button
          type="button"
          onClick={onOpenNewRun}
          className="mt-3 inline-flex h-7 items-center gap-1.5 rounded-md border border-line-subtle px-2.5 text-[12px] text-fg-secondary hover:border-line hover:bg-hover hover:text-fg"
        >
          <Plus size={12} /> New Run
        </button>
      )}
    </div>
  );
}
