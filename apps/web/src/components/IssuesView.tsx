import {
  Bookmark,
  CalendarArrowDown,
  CheckCircle2,
  CircleDot,
  Clock,
  ExternalLink,
  FolderGit2,
  GitBranch,
  Layers,
  MessageSquare,
  Play,
  RotateCw,
  Search,
  Tag,
  Trash2,
  X,
} from 'lucide-react';
import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { formatRelativeTime, statusMeta } from '../lib/format';
import { safeUrl } from '../lib/safeUrl';
import { useFactory } from '../store/FactoryContext';
import type {
  BlueprintKind,
  IssueActor,
  IssueDetail,
  IssueItem,
  IssueLabel,
  IssueListSort,
  IssueListState,
  IssuesResponse,
  IssueTrackerKind,
  RunSummary,
} from '../types/factory';

const SAVED_VIEWS_KEY = 'factory.issues.savedViews';

interface SavedIssueView {
  id: string;
  name: string;
  state: IssueListState;
  sort: IssueListSort;
  repo: string;
  tracker: '' | IssueTrackerKind;
  label: string;
  query: string;
}

function loadSavedViews(): SavedIssueView[] {
  try {
    const raw = globalThis.localStorage?.getItem(SAVED_VIEWS_KEY);
    if (!raw) return [];
    const parsed = JSON.parse(raw);
    return Array.isArray(parsed) ? parsed : [];
  } catch {
    return [];
  }
}

function saveSavedViews(views: SavedIssueView[]) {
  try {
    globalThis.localStorage?.setItem(SAVED_VIEWS_KEY, JSON.stringify(views));
  } catch {
    // Ignore storage errors in restricted environments.
  }
}

const STATE_TABS: { value: IssueListState; label: string; Icon: typeof CircleDot }[] = [
  { value: 'open', label: 'Open', Icon: CircleDot },
  { value: 'closed', label: 'Closed', Icon: CheckCircle2 },
  { value: 'all', label: 'All', Icon: Layers },
];

const SORT_OPTIONS: { value: IssueListSort; label: string; Icon: typeof Clock }[] = [
  { value: 'updated', label: 'Recently updated', Icon: Clock },
  { value: 'created', label: 'Newest', Icon: CalendarArrowDown },
];

function inferBlueprint(issue: IssueItem): BlueprintKind {
  const names = issue.labels.map((l) => l.name.toLowerCase());
  if (names.some((n) => n.includes('security') || n.includes('vuln') || n.includes('cve'))) {
    return 'security';
  }
  if (names.some((n) => n.includes('feature') || n.includes('enhancement'))) {
    return 'feature';
  }
  return 'bugfix';
}

function IssueStateGlyph({ state, className = 'size-4' }: { state: 'open' | 'closed'; className?: string }) {
  if (state === 'closed') {
    return <CheckCircle2 aria-label="Closed" className={`${className} shrink-0 text-[#a855f7]`} />;
  }
  return <CircleDot aria-label="Open" className={`${className} shrink-0 text-[#3fb950]`} />;
}

function TrackerIcon({ tracker, className = 'size-3.5' }: { tracker: IssueTrackerKind; className?: string }) {
  if (tracker === 'gitlab') {
    return (
      <svg viewBox="0 0 24 24" fill="currentColor" aria-hidden="true" className={`${className} shrink-0`}>
        <path d="M22.65 14.39 12 22.13 1.35 14.39a.84.84 0 0 1-.3-.94l1.22-3.78 2.44-7.51A.42.42 0 0 1 4.82 2a.43.43 0 0 1 .58 0 .42.42 0 0 1 .11.18l2.44 7.49h8.1l2.44-7.51A.42.42 0 0 1 18.6 2a.43.43 0 0 1 .58 0 .42.42 0 0 1 .11.18l2.44 7.51L23 13.45a.84.84 0 0 1-.35.94Z" />
      </svg>
    );
  }
  return (
    <svg viewBox="0 0 24 24" fill="currentColor" aria-hidden="true" className={`${className} shrink-0`}>
      <path d="M12 2C6.475 2 2 6.475 2 12a9.994 9.994 0 0 0 6.838 9.488c.5.087.687-.213.687-.476 0-.237-.013-1.024-.013-1.862-2.512.463-3.162-.612-3.362-1.175-.113-.288-.6-1.175-1.025-1.413-.35-.187-.85-.65-.013-.662.788-.013 1.35.725 1.538 1.025.9 1.512 2.338 1.087 2.912.825.088-.65.35-1.087.638-1.337-2.225-.25-4.55-1.113-4.55-4.938 0-1.088.387-1.987 1.025-2.688-.1-.25-.45-1.275.1-2.65 0 0 .837-.262 2.75 1.026a9.28 9.28 0 0 1 2.5-.338c.85 0 1.7.112 2.5.337 1.912-1.3 2.75-1.024 2.75-1.024.55 1.375.2 2.4.1 2.65.637.7 1.025 1.587 1.025 2.687 0 3.838-2.337 4.688-4.562 4.938.362.312.675.912.675 1.85 0 1.337-.013 2.412-.013 2.75 0 .262.188.574.688.474A10.016 10.016 0 0 0 22 12c0-5.525-4.475-10-10-10Z" />
    </svg>
  );
}

function ActorAvatar({ actor, size = 'size-4' }: { actor: IssueActor; size?: string }) {
  const safeAvatar = actor.avatar_url ? safeUrl(actor.avatar_url) : null;
  if (safeAvatar) {
    return (
      <img
        src={safeAvatar}
        alt={actor.login}
        title={actor.login}
        className={`${size} rounded-full object-cover ring-1 ring-canvas`}
        loading="lazy"
      />
    );
  }
  return (
    <span
      title={actor.login}
      className={`${size} inline-flex items-center justify-center rounded-full bg-elevated text-[9px] font-semibold uppercase text-fg-secondary ring-1 ring-canvas`}
    >
      {actor.login.slice(0, 1)}
    </span>
  );
}

function LabelChip({ label }: { label: IssueLabel }) {
  const accent = label.color && /^#[0-9a-f]{6}$/i.test(label.color) ? label.color : null;
  return (
    <span
      className="inline-flex max-w-36 items-center gap-1 truncate rounded-full border border-line-subtle bg-input/70 px-1.5 py-0.5 text-[10.5px] font-medium text-fg-secondary"
      style={accent ? { borderColor: `${accent}40`, backgroundColor: `${accent}18` } : undefined}
    >
      {accent && (
        <span
          aria-hidden="true"
          className="size-1.5 shrink-0 rounded-full"
          style={{ backgroundColor: accent }}
        />
      )}
      <span className="truncate">{label.name}</span>
    </span>
  );
}

function issueKey(issue: Pick<IssueItem, 'repo' | 'number'>): string {
  return `${issue.repo}#${issue.number}`;
}

export interface IssuesViewProps {
  onRunIssue: (draft: { repo: string; issue: number; blueprint: BlueprintKind; task: string }) => void;
  onSelectRun: (runId: string) => void;
}

export function IssuesView({ onRunIssue, onSelectRun }: IssuesViewProps) {
  const { loadIssues, loadIssueDetail, runs, status, usageRevision } = useFactory();
  const [state, setState] = useState<IssueListState>('open');
  const [sort, setSort] = useState<IssueListSort>('updated');
  const [repoFilter, setRepoFilter] = useState('');
  const [trackerFilter, setTrackerFilter] = useState<'' | IssueTrackerKind>('');
  const [labelFilter, setLabelFilter] = useState('');
  const [query, setQuery] = useState('');
  const [refreshTick, setRefreshTick] = useState(0);
  const [forceRefresh, setForceRefresh] = useState(false);

  const [data, setData] = useState<IssuesResponse | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);

  const [selected, setSelected] = useState<IssueItem | null>(null);
  const [detail, setDetail] = useState<IssueDetail | null>(null);
  const [detailLoading, setDetailLoading] = useState(false);
  const [detailError, setDetailError] = useState<string | null>(null);

  const [savedViews, setSavedViews] = useState<SavedIssueView[]>(loadSavedViews);
  const [viewsOpen, setViewsOpen] = useState(false);
  const [newViewName, setNewViewName] = useState('');
  const searchRef = useRef<HTMLInputElement>(null);
  const viewsMenuRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    const controller = new AbortController();
    setLoading(true);
    setError(null);
    void loadIssues(
      {
        state,
        sort,
        repo: repoFilter || undefined,
        refresh: forceRefresh || undefined,
      },
      controller.signal,
    ).then(
      (res) => {
        if (controller.signal.aborted) return;
        setData(res);
        setLoading(false);
        setForceRefresh(false);
      },
      (err: unknown) => {
        if (controller.signal.aborted) return;
        setError(err instanceof Error ? err.message : String(err));
        setLoading(false);
        setForceRefresh(false);
      },
    );
    return () => controller.abort();
  }, [loadIssues, state, sort, repoFilter, refreshTick, forceRefresh, usageRevision]);

  useEffect(() => {
    if (!selected) {
      setDetail(null);
      setDetailError(null);
      return;
    }
    const controller = new AbortController();
    setDetailLoading(true);
    setDetailError(null);
    void loadIssueDetail(selected.repo, selected.number, controller.signal).then(
      (res) => {
        if (controller.signal.aborted) return;
        setDetail(res);
        setDetailLoading(false);
      },
      (err: unknown) => {
        if (controller.signal.aborted) return;
        setDetailError(err instanceof Error ? err.message : String(err));
        setDetailLoading(false);
      },
    );
    return () => controller.abort();
  }, [loadIssueDetail, selected]);

  useEffect(() => {
    if (!viewsOpen) return;
    const onDown = (e: MouseEvent) => {
      if (viewsMenuRef.current && !viewsMenuRef.current.contains(e.target as Node)) {
        setViewsOpen(false);
      }
    };
    window.addEventListener('mousedown', onDown);
    return () => window.removeEventListener('mousedown', onDown);
  }, [viewsOpen]);

  const runsByIssue = useMemo(() => {
    const map = new Map<string, RunSummary[]>();
    for (const run of runs) {
      const num = typeof run.issue === 'number' ? run.issue : Number(run.issue);
      if (!Number.isFinite(num) || num <= 0 || !run.repo) continue;
      const key = `${run.repo}#${num}`;
      const list = map.get(key);
      if (list) list.push(run);
      else map.set(key, [run]);
    }
    return map;
  }, [runs]);

  const allRepos = useMemo(() => {
    const set = new Set<string>();
    for (const r of status?.repos ?? []) set.add(r.name);
    for (const i of data?.issues ?? []) set.add(i.repo);
    return [...set].sort();
  }, [status, data]);

  const allLabels = useMemo(() => {
    const set = new Set<string>();
    for (const i of data?.issues ?? []) {
      for (const l of i.labels) set.add(l.name);
    }
    return [...set].sort((a, b) => a.localeCompare(b));
  }, [data]);

  const filteredIssues = useMemo(() => {
    const q = query.trim().toLowerCase();
    return (data?.issues ?? []).filter((item) => {
      if (trackerFilter && item.tracker !== trackerFilter) return false;
      if (labelFilter && !item.labels.some((l) => l.name === labelFilter)) return false;
      if (q) {
        const hay = [
          item.display_key,
          item.title,
          item.repo,
          item.scope,
          item.author?.login ?? '',
          ...item.labels.map((l) => l.name),
          ...item.assignees.map((a) => a.login),
        ]
          .join(' ')
          .toLowerCase();
        if (!hay.includes(q)) return false;
      }
      return true;
    });
  }, [data, trackerFilter, labelFilter, query]);

  const groupedByTracker = useMemo(() => {
    const groups = new Map<
      string,
      {
        key: string;
        tracker: IssueTrackerKind;
        host: string;
        repoCount: number;
        rows: IssueItem[];
        errors: { repo: string; message: string }[];
      }
    >();
    for (const t of data?.trackers ?? []) {
      if (trackerFilter && t.tracker !== trackerFilter) continue;
      const key = `${t.tracker}:${t.host}`;
      groups.set(key, {
        key,
        tracker: t.tracker,
        host: t.host,
        repoCount: t.repo_count,
        rows: [],
        errors: [],
      });
    }
    for (const row of filteredIssues) {
      const key = `${row.tracker}:${row.host}`;
      const group = groups.get(key) ?? {
        key,
        tracker: row.tracker,
        host: row.host,
        repoCount: 1,
        rows: [],
        errors: [],
      };
      group.rows.push(row);
      groups.set(key, group);
    }
    for (const err of data?.errors ?? []) {
      if (trackerFilter && err.tracker !== trackerFilter) continue;
      const key = `${err.tracker}:${err.host}`;
      const group = groups.get(key);
      if (group) group.errors.push({ repo: err.repo, message: err.message });
    }
    return [...groups.values()];
  }, [data, filteredIssues, trackerFilter]);

  const handleRefresh = useCallback(() => {
    setForceRefresh(true);
    setRefreshTick((n) => n + 1);
  }, []);

  const handleSaveView = useCallback(() => {
    const name = newViewName.trim();
    if (!name) return;
    const next: SavedIssueView[] = [
      ...savedViews,
      {
        id: `${Date.now()}`,
        name,
        state,
        sort,
        repo: repoFilter,
        tracker: trackerFilter,
        label: labelFilter,
        query,
      },
    ];
    setSavedViews(next);
    saveSavedViews(next);
    setNewViewName('');
  }, [newViewName, savedViews, state, sort, repoFilter, trackerFilter, labelFilter, query]);

  const applySavedView = useCallback((view: SavedIssueView) => {
    setState(view.state);
    setSort(view.sort);
    setRepoFilter(view.repo);
    setTrackerFilter(view.tracker);
    setLabelFilter(view.label);
    setQuery(view.query);
    setViewsOpen(false);
  }, []);

  const deleteSavedView = useCallback((id: string) => {
    setSavedViews((prev) => {
      const next = prev.filter((v) => v.id !== id);
      saveSavedViews(next);
      return next;
    });
  }, []);

  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      const target = event.target;
      const editable =
        target instanceof HTMLElement &&
        (target.tagName === 'INPUT' || target.tagName === 'TEXTAREA' || target.tagName === 'SELECT' || target.isContentEditable);
      if (event.key === 'Escape' && selected) {
        setSelected(null);
        return;
      }
      if (editable) return;
      if (event.key === '/') {
        event.preventDefault();
        searchRef.current?.focus();
        return;
      }
      if ((event.key === 'j' || event.key === 'ArrowDown') && filteredIssues.length > 0) {
        event.preventDefault();
        const idx = selected ? filteredIssues.findIndex((i) => issueKey(i) === issueKey(selected)) : -1;
        setSelected(filteredIssues[Math.min(filteredIssues.length - 1, idx + 1)]);
      } else if ((event.key === 'k' || event.key === 'ArrowUp') && filteredIssues.length > 0) {
        event.preventDefault();
        const idx = selected ? filteredIssues.findIndex((i) => issueKey(i) === issueKey(selected)) : 0;
        setSelected(filteredIssues[Math.max(0, idx - 1)]);
      }
    };
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, [filteredIssues, selected]);

  const activeIssue = detail ?? selected;
  const activeLinkedRuns = activeIssue ? (runsByIssue.get(issueKey(activeIssue)) ?? []) : [];

  return (
    <div className="flex h-full min-h-0 flex-1 overflow-hidden">
      <div className="flex min-w-0 flex-1 flex-col overflow-y-auto">
        <div className="mx-auto flex w-full max-w-5xl flex-col gap-5 px-4 py-6 sm:px-8 sm:py-8">
          {/* Header (T3 Code WorkspacePageHeader style) */}
          <header className="flex flex-wrap items-center justify-between gap-3 border-b border-line-subtle pb-4">
            <div className="flex items-center gap-2">
              <h1 className="text-sm font-semibold tracking-tight text-fg">Issues</h1>
              {data && (
                <span className="tnum rounded-md bg-input px-1.5 py-0.5 text-[11px] font-medium text-fg-muted">
                  {filteredIssues.length}
                </span>
              )}
            </div>
            <div className="flex flex-wrap items-center gap-2">
              {/* Saved views menu */}
              <div ref={viewsMenuRef} className="relative">
                <button
                  type="button"
                  onClick={() => setViewsOpen((v) => !v)}
                  className="inline-flex h-7 items-center gap-1.5 rounded-md border border-line-subtle bg-input/60 px-2.5 text-xs font-medium text-fg-secondary transition-colors hover:bg-hover hover:text-fg"
                >
                  <Bookmark className="size-3.5" aria-hidden="true" />
                  <span>Views</span>
                  {savedViews.length > 0 && (
                    <span className="tnum text-[10.5px] text-fg-faint">{savedViews.length}</span>
                  )}
                </button>
                {viewsOpen && (
                  <div className="animate-pop-in absolute right-0 top-full z-30 mt-1.5 w-64 rounded-lg border border-line bg-surface p-2 shadow-[var(--shadow-pop)]">
                    <p className="px-2 py-1 text-[11px] font-medium text-fg-muted">Saved views</p>
                    {savedViews.length === 0 ? (
                      <p className="px-2 py-2 text-xs text-fg-faint">No saved views yet.</p>
                    ) : (
                      <ul className="mb-2 space-y-0.5">
                        {savedViews.map((view) => (
                          <li key={view.id} className="flex items-center gap-1">
                            <button
                              type="button"
                              onClick={() => applySavedView(view)}
                              className="min-w-0 flex-1 truncate rounded-md px-2 py-1.5 text-left text-xs text-fg-secondary transition-colors hover:bg-hover hover:text-fg"
                            >
                              {view.name}
                            </button>
                            <button
                              type="button"
                              aria-label={`Delete ${view.name}`}
                              onClick={() => deleteSavedView(view.id)}
                              className="rounded-md p-1 text-fg-faint transition-colors hover:bg-hover hover:text-block"
                            >
                              <Trash2 className="size-3" />
                            </button>
                          </li>
                        ))}
                      </ul>
                    )}
                    <div className="flex items-center gap-1.5 border-t border-line-subtle pt-2">
                      <input
                        type="text"
                        value={newViewName}
                        onChange={(e) => setNewViewName(e.target.value)}
                        onKeyDown={(e) => {
                          if (e.key === 'Enter') handleSaveView();
                        }}
                        placeholder="Save current filters…"
                        className="h-7 min-w-0 flex-1 rounded-md border border-line-subtle bg-input px-2 text-xs text-fg placeholder:text-fg-faint"
                      />
                      <button
                        type="button"
                        onClick={handleSaveView}
                        className="h-7 rounded-md bg-active px-2 text-xs font-medium text-fg transition-colors hover:bg-hover"
                      >
                        Save
                      </button>
                    </div>
                  </div>
                )}
              </div>

              <button
                type="button"
                aria-busy={loading}
                onClick={handleRefresh}
                className="inline-flex h-7 items-center gap-1.5 rounded-md border border-line-subtle bg-input/60 px-2.5 text-xs font-medium text-fg-secondary transition-colors hover:bg-hover hover:text-fg"
                title="Refresh issues from GitHub & GitLab"
              >
                <RotateCw className={`size-3.5 ${loading ? 'animate-spin' : ''}`} aria-hidden="true" />
                <span>Refresh</span>
              </button>
            </div>
          </header>

          {/* Filter Bar (T3 Code state tabs + search + pickers) */}
          <div className="flex flex-wrap items-center gap-2">
            <div role="group" aria-label="Issue state" className="inline-flex items-center gap-0.5 rounded-lg bg-input p-0.5">
              {STATE_TABS.map(({ value, label, Icon }) => (
                <button
                  key={value}
                  type="button"
                  aria-pressed={state === value}
                  onClick={() => setState(value)}
                  className="inline-flex h-6 items-center gap-1.5 rounded-md px-2.5 text-xs font-medium text-fg-muted transition-colors hover:bg-hover hover:text-fg aria-pressed:bg-active aria-pressed:text-fg aria-pressed:shadow-xs"
                >
                  <Icon className="size-3.5" aria-hidden="true" />
                  <span>{label}</span>
                </button>
              ))}
            </div>

            <label className="flex h-7 min-w-[12rem] flex-1 items-center gap-1.5 rounded-md border border-line-subtle bg-input/60 px-2.5 text-xs text-fg-muted focus-within:border-line-strong focus-within:text-fg">
              <Search className="size-3.5 shrink-0" aria-hidden="true" />
              <input
                ref={searchRef}
                type="search"
                value={query}
                onChange={(e) => setQuery(e.target.value)}
                placeholder="Search issues… (/)"
                className="w-full bg-transparent text-xs text-fg outline-none placeholder:text-fg-faint"
              />
              {query && (
                <button
                  type="button"
                  aria-label="Clear search"
                  onClick={() => setQuery('')}
                  className="text-fg-faint hover:text-fg"
                >
                  <X className="size-3" />
                </button>
              )}
            </label>

            {allRepos.length > 1 && (
              <label className="inline-flex h-7 items-center gap-1.5 rounded-md border border-line-subtle bg-input/60 px-2 text-xs text-fg-secondary">
                <FolderGit2 className="size-3.5 text-fg-muted" aria-hidden="true" />
                <select
                  aria-label="Filter by repository"
                  value={repoFilter}
                  onChange={(e) => setRepoFilter(e.target.value)}
                  className="bg-transparent text-xs text-fg outline-none"
                >
                  <option value="">All repos</option>
                  {allRepos.map((r) => (
                    <option key={r} value={r}>{r}</option>
                  ))}
                </select>
              </label>
            )}

            {(data?.trackers.length ?? 0) > 1 && (
              <select
                aria-label="Filter by tracker"
                value={trackerFilter}
                onChange={(e) => setTrackerFilter(e.target.value as '' | IssueTrackerKind)}
                className="h-7 rounded-md border border-line-subtle bg-input/60 px-2 text-xs text-fg outline-none"
              >
                <option value="">All trackers</option>
                <option value="github">GitHub</option>
                <option value="gitlab">GitLab</option>
              </select>
            )}

            {allLabels.length > 0 && (
              <label className="inline-flex h-7 items-center gap-1.5 rounded-md border border-line-subtle bg-input/60 px-2 text-xs text-fg-secondary">
                <Tag className="size-3 text-fg-muted" aria-hidden="true" />
                <select
                  aria-label="Filter by label"
                  value={labelFilter}
                  onChange={(e) => setLabelFilter(e.target.value)}
                  className="max-w-32 bg-transparent text-xs text-fg outline-none"
                >
                  <option value="">All labels</option>
                  {allLabels.map((l) => (
                    <option key={l} value={l}>{l}</option>
                  ))}
                </select>
              </label>
            )}

            <select
              aria-label="Sort issues"
              value={sort}
              onChange={(e) => setSort(e.target.value as IssueListSort)}
              className="h-7 rounded-md border border-line-subtle bg-input/60 px-2 text-xs text-fg outline-none"
            >
              {SORT_OPTIONS.map((opt) => (
                <option key={opt.value} value={opt.value}>{opt.label}</option>
              ))}
            </select>
          </div>

          {/* Body */}
          {error && (
            <div role="alert" className="flex items-center justify-between gap-3 rounded-lg border border-block/30 bg-[var(--status-block-bg)] px-3.5 py-2.5 text-xs text-block">
              <span>{error}</span>
              <button
                type="button"
                onClick={handleRefresh}
                className="rounded-md border border-line bg-surface px-2.5 py-1 text-xs font-medium text-fg hover:bg-hover"
              >
                Retry
              </button>
            </div>
          )}

          {loading && !data ? (
            <div role="status" className="space-y-2 py-4">
              {[0, 1, 2, 3, 4].map((n) => (
                <div key={n} className="h-14 animate-pulse rounded-md bg-input/50" />
              ))}
            </div>
          ) : groupedByTracker.length === 0 ? (
            <div className="flex flex-col items-center justify-center gap-2 rounded-lg border border-line-subtle py-16 text-center">
              <CircleDot className="size-6 text-fg-faint" aria-hidden="true" />
              <p className="text-sm font-medium text-fg">No trackers configured</p>
              <p className="max-w-sm text-xs text-fg-muted">
                Add a repository with a GitHub or GitLab remote in Coordinator Config to browse issues here.
              </p>
            </div>
          ) : (
            <div className="flex flex-col gap-6">
              {groupedByTracker.map((group) => {
                const providerName = group.tracker === 'gitlab' ? 'GitLab' : 'GitHub';
                const showScope = new Set(group.rows.map((r) => r.scope.toLowerCase())).size > 1;
                return (
                  <section key={group.key} className="flex flex-col gap-1">
                    <h2 className="flex items-center gap-1.5 px-3 pb-1 text-xs font-medium text-fg-muted">
                      <TrackerIcon tracker={group.tracker} />
                      <span>{providerName}</span>
                      <span className="font-normal text-fg-faint">
                        {group.host !== 'github.com' && group.host !== 'gitlab.com' ? `· ${group.host} ` : ''}
                        · {group.repoCount} {group.repoCount === 1 ? 'repo' : 'repos'}
                      </span>
                    </h2>

                    {group.errors.map((err) => (
                      <p key={err.repo} className="px-3 py-1 text-xs text-block">
                        {err.repo}: {err.message}
                      </p>
                    ))}

                    {group.rows.length === 0 && group.errors.length === 0 ? (
                      <p className="px-3 py-3 text-xs text-fg-muted">No matching issues.</p>
                    ) : (
                      <div className="flex flex-col">
                        {group.rows.map((row) => {
                          const isSelected = selected !== null && issueKey(selected) === issueKey(row);
                          const linked = runsByIssue.get(issueKey(row)) ?? [];
                          const latestRun = linked[0];
                          return (
                            <button
                              key={issueKey(row)}
                              type="button"
                              aria-current={isSelected ? 'true' : undefined}
                              onClick={() => setSelected(row)}
                              className={`group flex w-full items-start gap-2.5 rounded-md px-3 py-2.5 text-left transition-colors ${
                                isSelected ? 'bg-active' : 'hover:bg-hover/70'
                              }`}
                            >
                              <span className="pt-0.5">
                                <IssueStateGlyph state={row.state} />
                              </span>
                              <span className="flex min-w-0 flex-1 flex-col gap-1">
                                <span className="flex items-baseline justify-between gap-3">
                                  <span className="flex min-w-0 items-baseline gap-1.5">
                                    <span className="tnum shrink-0 font-mono text-xs text-fg-muted">
                                      {row.display_key}
                                    </span>
                                    <span className="truncate text-sm font-medium text-fg">
                                      {row.title}
                                    </span>
                                  </span>
                                  <span className="flex shrink-0 items-center gap-2 text-xs text-fg-muted">
                                    {latestRun && (
                                      <span className={`badge ${statusMeta(latestRun.status).cls} h-4! px-1.5! text-[10px]!`}>
                                        {linked.length > 1 ? `${linked.length} runs` : statusMeta(latestRun.status).label}
                                      </span>
                                    )}
                                    {row.assignees.length > 0 && (
                                      <span className="flex items-center -space-x-1">
                                        {row.assignees.slice(0, 3).map((a) => (
                                          <ActorAvatar key={a.login} actor={a} />
                                        ))}
                                      </span>
                                    )}
                                    {row.comment_count > 0 && (
                                      <span className="tnum inline-flex items-center gap-0.5 text-[11px]">
                                        <MessageSquare className="size-3" aria-hidden="true" />
                                        {row.comment_count}
                                      </span>
                                    )}
                                    <span className="tnum w-14 text-right text-[11px] text-fg-faint">
                                      {formatRelativeTime(row.updated_at)}
                                    </span>
                                  </span>
                                </span>
                                <span className="flex flex-wrap items-center gap-x-2 gap-y-1 text-[11.5px] text-fg-muted">
                                  {row.author && <span>@{row.author.login}</span>}
                                  {showScope && <span className="truncate text-fg-faint">{row.scope}</span>}
                                  {row.labels.length > 0 && (
                                    <span className="flex items-center gap-1">
                                      {row.labels.slice(0, 3).map((label) => (
                                        <LabelChip key={label.name} label={label} />
                                      ))}
                                      {row.labels.length > 3 && (
                                        <span className="text-[10.5px] text-fg-faint">
                                          +{row.labels.length - 3}
                                        </span>
                                      )}
                                    </span>
                                  )}
                                </span>
                              </span>
                            </button>
                          );
                        })}
                      </div>
                    )}
                  </section>
                );
              })}
            </div>
          )}
        </div>
      </div>

      {/* Right-hand Issue Detail Panel (T3 Code RightPanelSurface style) */}
      {activeIssue && (
        <aside
          aria-label="Issue details"
          className="flex w-[26rem] max-w-[48vw] shrink-0 flex-col border-l border-line-subtle bg-surface"
        >
          <div className="flex items-center justify-between gap-2 border-b border-line-subtle px-4 py-3">
            <div className="flex min-w-0 items-center gap-2 text-xs text-fg-muted">
              <IssueStateGlyph state={activeIssue.state} />
              <span className="truncate font-mono">{activeIssue.scope}{activeIssue.display_key}</span>
            </div>
            <div className="flex shrink-0 items-center gap-1">
              {(() => {
                const externalHref = activeIssue.url ? safeUrl(activeIssue.url) : null;
                return externalHref ? (
                  <a
                    href={externalHref}
                    target="_blank"
                    rel="noopener noreferrer"
                    className="inline-flex h-7 items-center gap-1 rounded-md px-2 text-xs text-fg-secondary transition-colors hover:bg-hover hover:text-fg"
                    title="Open on forge"
                  >
                    <ExternalLink className="size-3.5" aria-hidden="true" />
                  </a>
                ) : null;
              })()}
              <button
                type="button"
                aria-label="Close issue panel"
                onClick={() => setSelected(null)}
                className="inline-flex size-7 items-center justify-center rounded-md text-fg-muted transition-colors hover:bg-hover hover:text-fg"
              >
                <X className="size-4" />
              </button>
            </div>
          </div>

          <div className="flex-1 space-y-5 overflow-y-auto px-4 py-4">
            <div className="space-y-3">
              <h2 className="text-base font-semibold leading-snug text-fg">{activeIssue.title}</h2>
              <div className="flex flex-wrap items-center gap-2">
                <button
                  type="button"
                  onClick={() =>
                    onRunIssue({
                      repo: activeIssue.repo,
                      issue: activeIssue.number,
                      blueprint: inferBlueprint(activeIssue),
                      task: `Resolve ${activeIssue.display_key}: ${activeIssue.title}`,
                    })
                  }
                  className="inline-flex h-7 items-center gap-1.5 rounded-md bg-fg px-2.5 text-xs font-medium text-canvas transition-opacity hover:opacity-90"
                >
                  <Play className="size-3" aria-hidden="true" />
                  <span>Run in Factory</span>
                </button>
                <span className="text-xs text-fg-muted">
                  {activeIssue.author ? `Opened by @${activeIssue.author.login}` : 'Opened'}{' '}
                  {formatRelativeTime(activeIssue.created_at)}
                </span>
              </div>

              {(activeIssue.labels.length > 0 || activeIssue.assignees.length > 0) && (
                <div className="flex flex-wrap items-center gap-1.5 pt-1">
                  {activeIssue.assignees.map((a) => (
                    <span
                      key={a.login}
                      className="inline-flex items-center gap-1.5 rounded-full border border-line-subtle bg-input/60 py-0.5 pl-1 pr-2 text-[11px] text-fg-secondary"
                    >
                      <ActorAvatar actor={a} size="size-3.5" />
                      <span>@{a.login}</span>
                    </span>
                  ))}
                  {activeIssue.labels.map((label) => (
                    <LabelChip key={label.name} label={label} />
                  ))}
                </div>
              )}
            </div>

            {activeLinkedRuns.length > 0 && (
              <div className="space-y-1.5 border-t border-line-subtle pt-4">
                <h3 className="text-[11px] font-medium uppercase tracking-wider text-fg-muted">
                  Linked Factory Runs
                </h3>
                <div className="flex flex-col gap-1">
                  {activeLinkedRuns.map((run) => {
                    const meta = statusMeta(run.status);
                    return (
                      <button
                        key={run.run_id}
                        type="button"
                        onClick={() => onSelectRun(run.run_id)}
                        className="flex items-center justify-between gap-2 rounded-md border border-line-subtle bg-canvas/60 px-2.5 py-2 text-left text-xs transition-colors hover:bg-hover"
                      >
                        <span className="flex min-w-0 items-center gap-2">
                          <GitBranch className="size-3.5 shrink-0 text-fg-muted" aria-hidden="true" />
                          <span className="truncate font-medium text-fg">{run.branch || run.run_id}</span>
                        </span>
                        <span className={`badge ${meta.cls} shrink-0`}>{meta.label}</span>
                      </button>
                    );
                  })}
                </div>
              </div>
            )}

            <div className="space-y-3 border-t border-line-subtle pt-4">
              {detailLoading && !detail ? (
                <div className="space-y-2">
                  <div className="h-4 w-3/4 animate-pulse rounded bg-input/60" />
                  <div className="h-4 w-full animate-pulse rounded bg-input/60" />
                  <div className="h-4 w-5/6 animate-pulse rounded bg-input/60" />
                </div>
              ) : detailError ? (
                <p className="text-xs text-block">{detailError}</p>
              ) : (
                <>
                  <div className="whitespace-pre-wrap break-words text-xs leading-relaxed text-fg-secondary">
                    {detail?.body?.trim() ? detail.body : 'No description provided.'}
                  </div>
                  {detail && detail.comments.length > 0 && (
                    <div className="space-y-2.5 border-t border-line-subtle pt-4">
                      <h3 className="text-[11px] font-medium uppercase tracking-wider text-fg-muted">
                        Comments ({detail.comments.length})
                      </h3>
                      {detail.comments.map((comment) => (
                        <div
                          key={comment.id}
                          className="rounded-lg border border-line-subtle bg-canvas/60 p-3 text-xs"
                        >
                          <div className="mb-1.5 flex items-center justify-between gap-2 text-[11px] text-fg-muted">
                            <span className="flex items-center gap-1.5 font-medium text-fg">
                              {comment.author && <ActorAvatar actor={comment.author} size="size-4" />}
                              <span>{comment.author ? `@${comment.author.login}` : 'Comment'}</span>
                            </span>
                            <span className="tnum text-fg-faint">
                              {formatRelativeTime(comment.created_at)}
                            </span>
                          </div>
                          <div className="whitespace-pre-wrap break-words leading-relaxed text-fg-secondary">
                            {comment.body}
                          </div>
                        </div>
                      ))}
                    </div>
                  )}
                </>
              )}
            </div>
          </div>
        </aside>
      )}
    </div>
  );
}
