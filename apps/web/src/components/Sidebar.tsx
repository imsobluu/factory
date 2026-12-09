import {
  ArrowLeft,
  ChartNoAxesColumn,
  Check,
  ChevronRight,
  CircleDot,
  Clock,
  Command,
  FileCode2,
  FolderGit2,
  GitBranch,
  Layers,
  ListFilter,
  Loader2,
  PanelLeftClose,
  Plus,
  Search,
  Server,
  Settings,
  SquarePen,
  Terminal,
  X,
} from 'lucide-react';
import { useEffect, useMemo, useRef, useState } from 'react';
import type { ReactNode } from 'react';
import type { SseStatus } from '../api/sse';
import {
  formatDurationMs, formatRelativeTime, formatUsd, normalizeKey, parseTimestampMs, shortId, statusMeta,
} from '../lib/format';
import { useFactory } from '../store/FactoryContext';
import type { ActiveView, RunSummary } from '../types/factory';
import { ProviderIcon } from './ProviderIcon';
import { ResizablePane } from './ResizablePane';

export interface SidebarProps {
  activeView: ActiveView;
  onChangeView: (v: ActiveView) => void;
  onOpenNewRun: () => void;
  onOpenNewRunForRepo?: (repo: string) => void;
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
  activeView,
  onChangeView,
  onOpenNewRun,
  onOpenNewRunForRepo,
  onOpenCommandPalette,
  onOpenSettings,
  isDesktop,
  collapsed,
  onToggleCollapse,
}: SidebarProps) {
  const {
    filters,
    setFilters,
    filteredRuns,
    status,
    workers,
    compactStats,
    globalStats,
    selectedRunId,
    selectRun,
    sseStatus,
    connectionError,
    authRequired,
  } = useFactory();
  const [collapsedRepos, setCollapsedRepos] = useState<ReadonlySet<string>>(() => new Set());
  const [expandedRepos, setExpandedRepos] = useState<ReadonlySet<string>>(() => new Set());
  const [filtersOpen, setFiltersOpen] = useState(false);
  const [hoveredRun, setHoveredRun] = useState<{ run: RunSummary; top: number; left: number } | null>(null);
  const hoverTimer = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);

  useEffect(() => () => clearTimeout(hoverTimer.current), []);

  function scheduleHover(run: RunSummary, element: HTMLElement) {
    clearTimeout(hoverTimer.current);
    const rect = element.getBoundingClientRect();
    hoverTimer.current = setTimeout(() => {
      const top = Math.min(Math.max(12, rect.top - 6), Math.max(12, window.innerHeight - 180));
      setHoveredRun({ run, top, left: rect.right + 10 });
    }, 220);
  }

  function clearHover() {
    clearTimeout(hoverTimer.current);
    setHoveredRun(null);
  }

  const filtering = Boolean(filters.search.trim() || filters.status);
  const showFilterRow = filtersOpen || Boolean(filters.status);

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
    : connectionError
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
        {/* Top chrome header (T3 Code proportions) */}
        <div
          data-tauri-drag-region
          className={`flex h-[var(--topbar-height)] shrink-0 items-center gap-2 pr-2 ${isDesktop ? 'pl-[var(--traffic-light-inset)]' : 'pl-3'}`}
        >
          <button
            type="button"
            data-tauri-drag-region
            onClick={() => onChangeView('runs')}
            className="flex min-w-0 flex-1 items-baseline gap-1.5 rounded-md py-1 text-left focus-visible:ring-1 focus-visible:ring-inset focus-visible:ring-line-strong"
          >
            <span data-tauri-drag-region className="truncate text-[14px] font-semibold tracking-tight text-fg">
              Factory
            </span>
            <span data-tauri-drag-region className="truncate text-[13px] font-normal tracking-tight text-fg-muted">
              Console
            </span>
          </button>
          <IconButton label="Collapse sidebar" onClick={onToggleCollapse}>
            <PanelLeftClose size={15} />
          </IconButton>
        </div>

        {/* Unified search + compose header (T3 Code SidebarThreadHeader) */}
        <div className="shrink-0 space-y-1.5 px-2 pb-2">
          <div className="flex items-center gap-0.5">
            <label className="flex h-8 min-w-0 flex-1 items-center gap-2 rounded-md px-2 text-sm text-fg-muted transition-colors hover:bg-hover hover:text-fg focus-within:bg-hover focus-within:text-fg focus-within:ring-1 focus-within:ring-inset focus-within:ring-line-strong">
              <span className="sr-only">Search runs</span>
              <Search size={14} className="shrink-0 text-fg-muted" aria-hidden="true" />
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
                placeholder="Search"
                spellCheck={false}
                autoComplete="off"
                className="min-w-0 flex-1 bg-transparent text-[13px] text-fg outline-none placeholder:text-fg-muted focus-visible:outline-none [&::-webkit-search-cancel-button]:hidden"
              />
              {filters.search && (
                <button
                  type="button"
                  aria-label="Clear filter"
                  onClick={() => setFilters({ ...filters, search: '' })}
                  className="grid size-4 shrink-0 place-items-center rounded text-fg-muted hover:text-fg"
                >
                  <X size={12} />
                </button>
              )}
            </label>
            <IconButton
              label="Filter runs by status"
              active={showFilterRow}
              dot={Boolean(filters.status)}
              onClick={() => setFiltersOpen((open) => !open)}
            >
              <ListFilter size={15} />
            </IconButton>
            <IconButton label="Command palette (⌘K)" onClick={onOpenCommandPalette}>
              <Command size={14} />
            </IconButton>
            <IconButton label="New run (⌘N)" onClick={onOpenNewRun}>
              <SquarePen size={15} />
            </IconButton>
          </div>

          {showFilterRow && (
            <div role="radiogroup" aria-label="Status filter" className="flex items-center gap-0.5 px-0.5">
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
                        ? 'bg-active text-fg'
                        : 'text-fg-muted hover:bg-hover hover:text-fg-secondary'
                    }`}
                  >
                    {chip.label}
                  </button>
                );
              })}
            </div>
          )}
        </div>

        {/* Repos → Runs tree */}
        <nav
          aria-label="Runs by repository"
          onScroll={clearHover}
          onMouseLeave={clearHover}
          className="min-h-0 flex-1 overflow-y-auto px-2 pb-2"
        >
          {groups.length === 0 ? (
            <EmptyTree filtering={filtering} onOpenNewRun={onOpenNewRun} />
          ) : (
            <ul className="space-y-1">
              {groups.map((group) => {
                const isCollapsed = collapsedRepos.has(group.repo);
                const showAll = expandedRepos.has(group.repo) || filtering;
                const visible = showAll ? group.runs : group.runs.slice(0, RUNS_PER_REPO);
                const hidden = group.runs.length - visible.length;
                const sectionId = `repo-${group.repo.replace(/[^a-zA-Z0-9_-]/g, '-')}`;
                return (
                  <li key={group.repo} className="group/project-folder mt-1.5 first:mt-0">
                    <div className="relative flex items-center">
                      <button
                        type="button"
                        aria-expanded={!isCollapsed}
                        aria-controls={sectionId}
                        onClick={() => toggleSet(setCollapsedRepos, group.repo)}
                        className="flex h-8 w-full items-center gap-2 rounded-md px-2 pr-8 text-left text-fg/90 transition-colors hover:bg-hover hover:text-fg"
                      >
                        <ChevronRight
                          size={12}
                          className={`shrink-0 text-fg-faint transition-transform duration-150 group-hover/project-folder:text-fg-muted ${isCollapsed ? '' : 'rotate-90'}`}
                        />
                        <FolderGit2 size={14} className="shrink-0 text-fg-muted" />
                        <span className="min-w-0 flex-1 truncate text-[13px] font-medium">{group.repo}</span>
                        {group.activeCount > 0 && (
                          <span className="dot dot-running" title={`${group.activeCount} active`} />
                        )}
                        {isCollapsed && group.runs.length > 0 && (
                          <span className="tnum text-[11.5px] text-fg-muted group-hover/project-folder:invisible">
                            {group.runs.length}
                          </span>
                        )}
                      </button>
                      <button
                        type="button"
                        aria-label={`New run in ${group.repo}`}
                        title={`New run in ${group.repo}`}
                        onClick={(event) => {
                          event.stopPropagation();
                          if (onOpenNewRunForRepo) onOpenNewRunForRepo(group.repo);
                          else onOpenNewRun();
                        }}
                        className="absolute right-1 grid size-6 place-items-center rounded-md text-fg-muted opacity-0 transition-opacity hover:bg-active hover:text-fg focus-visible:opacity-100 group-hover/project-folder:opacity-100"
                      >
                        <SquarePen size={13} />
                      </button>
                    </div>
                    {!isCollapsed && (
                      <ul id={sectionId} className="mt-0.5 space-y-px">
                        {group.runs.length === 0 && (
                          <li className="py-1.5 pl-7 text-[12px] text-fg-faint">No runs yet</li>
                        )}
                        {visible.map((run) => (
                          <li key={run.run_id}>
                            <RunRow
                              run={run}
                              selected={activeView === 'runs' && run.run_id === selectedRunId}
                              onSelect={openRun}
                              onHoverStart={scheduleHover}
                              onHoverEnd={clearHover}
                            />
                          </li>
                        ))}
                        {hidden > 0 && (
                          <li>
                            <button
                              type="button"
                              onClick={() => toggleSet(setExpandedRepos, group.repo)}
                              className="h-7 w-full rounded-md pl-7 text-left text-[12px] text-fg-muted transition-colors hover:bg-hover hover:text-fg-secondary"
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
                              className="h-7 w-full rounded-md pl-7 text-left text-[12px] text-fg-muted transition-colors hover:bg-hover hover:text-fg-secondary"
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

        {/* Compact horizontal utility footer (T3 Code SidebarChromeFooter) */}
        <div className="shrink-0 border-t border-line-subtle px-2 py-1.5">
          <div className="flex items-center gap-0.5">
            {activeView !== 'runs' && (
              <UtilityIcon
                icon={<ArrowLeft size={15} />}
                label="Back to Runs"
                active={false}
                onClick={() => onChangeView('runs')}
              />
            )}
            <UtilityIcon
              icon={<Settings size={15} />}
              label="Connection Settings"
              active={false}
              onClick={onOpenSettings}
            />
            <UtilityIcon
              icon={<CircleDot size={15} />}
              label="Issues"
              active={activeView === 'issues'}
              onClick={() => onChangeView('issues')}
            />
            <UtilityIcon
              icon={<Server size={15} />}
              label={`Fleet (${onlineWorkers} online)`}
              active={activeView === 'fleet'}
              dotClass={onlineWorkers > 0 ? 'dot-pass' : undefined}
              onClick={() => onChangeView('fleet')}
            />
            <UtilityIcon
              icon={<Layers size={15} />}
              label={recurringBlocks > 0 ? `Compaction (${recurringBlocks} recurring BLOCKs)` : 'Compaction'}
              active={activeView === 'compaction'}
              dotClass={recurringBlocks > 0 ? 'dot-block' : undefined}
              onClick={() => onChangeView('compaction')}
            />
            <UtilityIcon
              icon={<ChartNoAxesColumn size={15} />}
              label="Usage"
              active={activeView === 'usage'}
              onClick={() => onChangeView('usage')}
            />
            <UtilityIcon
              icon={<FileCode2 size={15} />}
              label="Coordinator Config"
              active={activeView === 'config'}
              onClick={() => onChangeView('config')}
            />

            <div className="ml-auto flex items-center gap-1.5">
              <span
                role="status"
                className="flex items-center gap-1.5 px-1 text-[11px] text-fg-muted"
                title={connectionError ?? sse.label}
              >
                <span className={`dot ${sse.dot}`} />
                <span className="sr-only">{sse.label}</span>
              </span>
            </div>
          </div>
        </div>
      </div>
      {hoveredRun && !collapsed && (
        <RunHoverCard run={hoveredRun.run} top={hoveredRun.top} left={hoveredRun.left} />
      )}
    </ResizablePane>
  );
}

function RunHoverCard({ run, top, left }: { run: RunSummary; top: number; left: number }) {
  const meta = statusMeta(run.status);
  const title = runTitle(run);
  const branch = run.branch ?? run.proof_packet?.branch;
  const cost = Number.isFinite(Number(run.cost_usd)) ? run.cost_usd : run.usage?.cost_usd;
  const started = parseTimestampMs(run.created_at);
  const ended = parseTimestampMs(run.updated_at);
  const duration = started && ended && ended >= started ? formatDurationMs(ended - started) : null;
  const statusTone =
    meta.group === 'pass'
      ? 'text-[#34d399]'
      : meta.key === 'running'
        ? 'text-[#38bdf8]'
        : meta.key === 'queued'
          ? 'text-[#fbbf24]'
          : meta.group === 'block' || meta.cls === 'badge-fail'
            ? 'text-[#f87171]'
            : 'text-fg-muted';

  return (
    <div
      role="tooltip"
      style={{ top, left }}
      className="animate-pop-in pointer-events-none fixed z-50 w-80 rounded-xl border border-line bg-surface p-3.5 text-xs shadow-[var(--shadow-pop)]"
    >
      <p className="line-clamp-2 text-[13px] font-medium leading-snug text-fg">{title}</p>
      <div className="mt-2 flex items-center gap-1.5 text-[12px] text-fg-muted">
        <ProviderIcon provider={run.builder} className="size-3.5 shrink-0" />
        <span className="capitalize text-fg-secondary">{run.builder}</span>
        {run.blueprint && (
          <>
            <span className="text-fg-faint">·</span>
            <span className="capitalize">{run.blueprint}</span>
          </>
        )}
        {run.repo && (
          <>
            <span className="text-fg-faint">·</span>
            <span className="truncate">{run.repo}</span>
          </>
        )}
        {cost != null && Number.isFinite(cost) && cost > 0 && (
          <>
            <span className="text-fg-faint">·</span>
            <span className="tnum">{formatUsd(cost)}</span>
          </>
        )}
      </div>
      <div className="mt-2.5 flex items-center justify-between gap-2 text-[12.5px]">
        <span className={`inline-flex items-center gap-1.5 font-medium ${statusTone}`}>
          {meta.group === 'pass' ? (
            <Check size={13} aria-hidden="true" />
          ) : meta.key === 'running' ? (
            <Loader2 size={13} className="animate-spin" aria-hidden="true" />
          ) : meta.key === 'queued' ? (
            <Clock size={13} aria-hidden="true" />
          ) : meta.group === 'block' || meta.cls === 'badge-fail' ? (
            <X size={13} aria-hidden="true" />
          ) : (
            <span className={`dot ${runDotClass(run.status)}`} aria-hidden="true" />
          )}
          <span>{meta.label}</span>
        </span>
        <span className="tnum text-[12px] text-fg-muted">
          {duration ?? compactRelative(run)}
        </span>
      </div>
      <div className="mt-2 flex items-center gap-1.5 text-[11.5px] text-fg-faint">
        <Terminal size={12} className="shrink-0" aria-hidden="true" />
        <span className="truncate font-mono">
          {branch || shortId(run.run_id)}
          {run.phase && run.phase !== 'done' && run.phase !== 'failed' ? ` · ${String(run.phase).replace(/_/g, ' ')}` : ''}
        </span>
      </div>
    </div>
  );
}

function RunRow({
  run,
  selected,
  onSelect,
  onHoverStart,
  onHoverEnd,
}: {
  run: RunSummary;
  selected: boolean;
  onSelect: (id: string) => void;
  onHoverStart: (run: RunSummary, element: HTMLElement) => void;
  onHoverEnd: () => void;
}) {
  const meta = statusMeta(run.status);
  const title = runTitle(run);
  return (
    <button
      type="button"
      onClick={() => {
        onHoverEnd();
        onSelect(run.run_id);
      }}
      onMouseEnter={(event) => onHoverStart(run, event.currentTarget)}
      onMouseLeave={onHoverEnd}
      aria-current={selected ? 'true' : undefined}
      className={`group relative flex h-8 w-full items-center gap-2 rounded-md pl-6 pr-2 text-left transition-colors ${
        selected ? 'bg-active text-fg' : 'text-fg-secondary hover:bg-hover hover:text-fg'
      }`}
    >
      <span
        className="relative inline-flex size-4.5 shrink-0 items-center justify-center"
        aria-label={`${run.builder} · ${meta.label}`}
        role="img"
      >
        <ProviderIcon provider={run.builder} className="size-4" />
        <span
          aria-hidden="true"
          className={`dot ${runDotClass(run.status)} absolute -right-0.5 -top-0.5 size-1.5! ring-[1.5px] ring-sidebar`}
        />
      </span>
      <span className={`min-w-0 flex-1 truncate text-[13px] ${selected ? 'font-medium' : ''}`}>{title}</span>
      <span className="tnum shrink-0 text-right text-[11px] text-fg-faint">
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

function UtilityIcon({
  icon,
  label,
  active,
  dotClass,
  onClick,
}: {
  icon: ReactNode;
  label: string;
  active: boolean;
  dotClass?: string;
  onClick: () => void;
}) {
  return (
    <button
      type="button"
      onClick={onClick}
      aria-label={label}
      aria-current={active ? 'page' : undefined}
      title={label}
      className={`relative grid size-8 shrink-0 place-items-center rounded-md transition-colors ${
        active ? 'bg-active text-fg' : 'text-fg-muted hover:bg-hover hover:text-fg'
      }`}
    >
      {icon}
      <span className="sr-only">{label}</span>
      {dotClass && (
        <span
          aria-hidden="true"
          className={`dot ${dotClass} absolute right-1.5 top-1.5 size-1.5!`}
        />
      )}
    </button>
  );
}

function IconButton({
  label,
  onClick,
  active,
  dot,
  children,
}: {
  label: string;
  onClick: () => void;
  active?: boolean;
  dot?: boolean;
  children: ReactNode;
}) {
  return (
    <button
      type="button"
      onClick={onClick}
      aria-label={label}
      aria-pressed={active}
      title={label}
      className={`relative grid size-8 shrink-0 place-items-center rounded-md transition-colors ${
        active ? 'bg-active text-fg' : 'text-fg-muted hover:bg-hover hover:text-fg'
      }`}
    >
      {children}
      {dot && (
        <span
          aria-hidden="true"
          className="dot dot-running absolute right-1.5 top-1.5 size-1.5!"
        />
      )}
    </button>
  );
}

function EmptyTree({ filtering, onOpenNewRun }: { filtering: boolean; onOpenNewRun: () => void }) {
  return (
    <div className="px-3 py-8 text-center">
      <p className="text-[13px] text-fg-secondary">{filtering ? 'No matching runs' : 'No runs yet'}</p>
      <p className="mt-1 text-[12px] text-fg-muted">
        {filtering ? 'Try a different filter.' : 'Start a run to see it here.'}
      </p>
      {!filtering && (
        <button
          type="button"
          onClick={onOpenNewRun}
          className="mt-3 inline-flex h-7 items-center gap-1.5 rounded-md border border-line-subtle px-2.5 text-[12px] text-fg-secondary transition-colors hover:border-line hover:bg-hover hover:text-fg"
        >
          <Plus size={12} /> New Run
        </button>
      )}
    </div>
  );
}
