// Sidebar navigation adapted from pingdotgg/t3code (MIT) Sidebar.tsx.
import {
  AlarmClock,
  AlarmClockOff,
  Check,
  ChevronDown,
  Copy,
  Filter,
  GitBranch,
  Pencil,
  Pin,
  PinOff,
  Plus,
  RotateCcw,
  SquarePen,
  Trash2,
  Undo2,
  X,
} from 'lucide-react';
import { useEffect, useMemo, useRef, useState } from 'react';
import type { DragEvent, KeyboardEvent, MouseEvent } from 'react';
import { normalizeKey, statusMeta } from '../lib/format';
import { useFactory } from '../store/FactoryContext';
import type { ActiveView, RunSummary, Worker } from '../types/factory';
import { ResizablePane } from './ResizablePane';
import { ProjectMonogram } from './sidebar/ProjectMonogram';
import { SidebarChromeFooter, SidebarChromeHeader } from './sidebar/SidebarChrome';
import type { SidebarUndoNotice } from './sidebar/SidebarChrome';
import { SidebarContextMenu } from './sidebar/SidebarContextMenu';
import type { ContextMenuEntry, SidebarContextMenuState } from './sidebar/SidebarContextMenu';
import { SidebarProjectScopeMenu } from './sidebar/SidebarProjectScopeMenu';
import type { RepoScopeOption } from './sidebar/SidebarProjectScopeMenu';
import {
  CollapsibleSectionHeader,
  formatSnoozeWakeLabel,
  JumpHintBadge,
  RunHoverCard,
  runTimestampMs,
  runTitle,
  SidebarDragBoundary,
  SidebarProjectFolderHeader,
  SidebarRunRow,
  SidebarSearchResultRow,
  SidebarSectionPlaceholder,
} from './sidebar/SidebarRunRow';
import { SidebarThreadHeader } from './sidebar/SidebarThreadHeader';

export interface SidebarDraftSummary {
  readonly id: string;
  readonly repo: string;
  readonly preview: string;
}

export interface SidebarProps {
  activeView: ActiveView;
  onChangeView: (v: ActiveView) => void;
  onBackFromUtility?: () => void;
  onOpenNewRun: () => void;
  onOpenNewRunPicker?: () => void;
  onOpenNewRunForRepo?: (repo: string) => void;
  onOpenCommandPalette: () => void;
  onOpenSettings: () => void;
  drafts?: readonly SidebarDraftSummary[];
  activeDraftId?: string | null;
  onOpenDraft?: (draftId: string) => void;
  onDiscardDraft?: (draftId: string) => void;
  canGoBack?: boolean;
  canGoForward?: boolean;
  onGoBack?: () => void;
  onGoForward?: () => void;
  undoNotice?: SidebarUndoNotice | null;
  onUndo?: () => void;
  onNotifyUndo?: (summary: string, undo: () => void) => void;
  isDesktop: boolean;
  collapsed: boolean;
  mobileOpen?: boolean;
  onCloseMobile?: () => void;
  onCollapse?: () => void;
  onExpand?: () => void;
  onToggleCollapse: () => void;
}

const STORAGE_KEYS = {
  pinned: 'factory:sidebar:pinned',
  pinnedRepos: 'factory:palette:pinned-repos',
  settled: 'factory:sidebar:settled',
  unsettled: 'factory:sidebar:unsettled',
  snoozed: 'factory:sidebar:snoozed',
  wokeDismissed: 'factory:sidebar:woke-dismissed',
  titles: 'factory:sidebar:titles',
  visited: 'factory:sidebar:visited',
  workingExpanded: 'factory:sidebar:working-expanded',
  snoozedExpanded: 'factory:sidebar:snoozed-expanded',
  settledExpanded: 'factory:sidebar:settled-expanded',
  groupByRepo: 'factory:sidebar:group-by-repo',
  searchHistory: 'factory:sidebar:search-history',
} as const;

const ACTIVE_AGE_WINDOW_MS = 7 * 24 * 60 * 60 * 1000;
const MIN_RECENT_ACTIVE_CARDS = 8;
const SETTLED_PAGE_SIZE = 15;
const FOLDER_RUNS_LIMIT = 8;
const MAX_SEARCH_HISTORY = 6;
const JUMP_HINT_HOLD_MS = 200;

const REVEAL_ROW_CLASS_NAME =
  'flex h-9 w-full cursor-pointer items-center gap-2.5 rounded-md px-2.5 text-left text-sm text-sidebar-muted transition-colors hover:bg-sidebar-row-hover hover:text-sidebar-fg';

type DropTarget = 'pinned' | 'active' | 'settled' | `pinned:${string}` | null;
type JumpTarget = { readonly kind: 'draft'; readonly id: string } | { readonly kind: 'run'; readonly id: string };

function readJsonStorage<T>(key: string, fallback: T): T {
  try {
    const raw = window.localStorage.getItem(key);
    if (!raw) return fallback;
    return JSON.parse(raw) as T;
  } catch {
    return fallback;
  }
}

function writeJsonStorage(key: string, value: unknown): void {
  try {
    window.localStorage.setItem(key, JSON.stringify(value));
  } catch {
    // Ignore storage errors in restricted environments.
  }
}

function resolveHiddenFolderDot(runs: readonly RunSummary[]): string | null {
  let hasWorking = false;
  let hasFailed = false;
  let hasQueued = false;
  for (const run of runs) {
    const meta = statusMeta(run.status);
    if (meta.key === 'running') hasWorking = true;
    else if (meta.key === 'queued') hasQueued = true;
    else if (meta.group === 'block' || meta.cls === 'badge-fail') hasFailed = true;
  }
  if (hasWorking) return 'bg-running';
  if (hasFailed) return 'bg-block';
  if (hasQueued) return 'bg-queued';
  return null;
}

function tomorrowMorningMs(nowMs: number): number {
  const next = new Date(nowMs);
  next.setDate(next.getDate() + 1);
  next.setHours(9, 0, 0, 0);
  return next.getTime();
}

function copyText(value: string) {
  try {
    void navigator.clipboard?.writeText(value);
  } catch {
    // Ignore clipboard errors in restricted environments.
  }
}

function isEditableElement(target: EventTarget | null): boolean {
  if (!(target instanceof HTMLElement)) return false;
  const tag = target.tagName;
  return tag === 'INPUT' || tag === 'TEXTAREA' || tag === 'SELECT' || target.isContentEditable;
}

export function Sidebar({
  activeView,
  onChangeView,
  onBackFromUtility,
  onOpenNewRun,
  onOpenNewRunPicker,
  onOpenNewRunForRepo,
  onOpenSettings,
  drafts = [],
  activeDraftId = null,
  onOpenDraft,
  onDiscardDraft,
  canGoBack = false,
  canGoForward = false,
  onGoBack,
  onGoForward,
  undoNotice,
  onUndo,
  onNotifyUndo,
  collapsed,
  mobileOpen = false,
  onCloseMobile,
  onCollapse,
  onExpand,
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
    selectedRun,
    selectRun,
    sseStatus,
    connectionError,
    authRequired,
  } = useFactory();

  const [selectedRepos, setSelectedRepos] = useState<string[]>(() =>
    filters.repo ? [filters.repo] : [],
  );
  const [pinnedRepos, setPinnedRepos] = useState<string[]>(() =>
    readJsonStorage<string[]>(STORAGE_KEYS.pinnedRepos, []),
  );
  const [groupByRepo, setGroupByRepo] = useState<boolean>(() =>
    readJsonStorage(STORAGE_KEYS.groupByRepo, false),
  );
  const [workingExpanded, setWorkingExpanded] = useState<boolean>(() =>
    readJsonStorage(STORAGE_KEYS.workingExpanded, true),
  );
  const [snoozedExpanded, setSnoozedExpanded] = useState<boolean>(() =>
    readJsonStorage(STORAGE_KEYS.snoozedExpanded, false),
  );
  const [settledExpanded, setSettledExpanded] = useState<boolean>(() =>
    readJsonStorage(STORAGE_KEYS.settledExpanded, false),
  );
  const [settledVisibleCount, setSettledVisibleCount] = useState(SETTLED_PAGE_SIZE);
  const [pinnedIds, setPinnedIds] = useState<string[]>(() =>
    readJsonStorage<string[]>(STORAGE_KEYS.pinned, []),
  );
  const [settledIds, setSettledIds] = useState<string[]>(() =>
    readJsonStorage<string[]>(STORAGE_KEYS.settled, []),
  );
  const [unsettledIds, setUnsettledIds] = useState<string[]>(() =>
    readJsonStorage<string[]>(STORAGE_KEYS.unsettled, []),
  );
  const [snoozedUntilById, setSnoozedUntilById] = useState<Record<string, number>>(() =>
    readJsonStorage<Record<string, number>>(STORAGE_KEYS.snoozed, {}),
  );
  const [wokeDismissedAtById, setWokeDismissedAtById] = useState<Record<string, number>>(() =>
    readJsonStorage<Record<string, number>>(STORAGE_KEYS.wokeDismissed, {}),
  );
  const [customTitlesById, setCustomTitlesById] = useState<Record<string, string>>(() =>
    readJsonStorage<Record<string, string>>(STORAGE_KEYS.titles, {}),
  );
  const [visitedAtById, setVisitedAtById] = useState<Record<string, number>>(() =>
    readJsonStorage<Record<string, number>>(STORAGE_KEYS.visited, {}),
  );
  const [searchHistory, setSearchHistory] = useState<string[]>(() =>
    readJsonStorage<string[]>(STORAGE_KEYS.searchHistory, []),
  );
  const [collapsedRepos, setCollapsedRepos] = useState<ReadonlySet<string>>(() => new Set());
  const [expandedRepos, setExpandedRepos] = useState<ReadonlySet<string>>(() => new Set());
  const [activeSearchIndex, setActiveSearchIndex] = useState(0);
  const [hoveredRun, setHoveredRun] = useState<{ run: RunSummary; top: number; left: number } | null>(null);
  const [contextMenu, setContextMenu] = useState<SidebarContextMenuState | null>(null);
  const [renamingRunId, setRenamingRunId] = useState<string | null>(null);
  const [renamingValue, setRenamingValue] = useState('');
  const [draggingRunId, setDraggingRunId] = useState<string | null>(null);
  const [dropTarget, setDropTarget] = useState<DropTarget>(null);
  const [showJumpHints, setShowJumpHints] = useState(false);
  const [nowMs, setNowMs] = useState(() => Date.now());

  const searchInputRef = useRef<HTMLInputElement | null>(null);
  const hoverOpenTimer = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);
  const hoverCloseTimer = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);

  useEffect(() => () => {
    clearTimeout(hoverOpenTimer.current);
    clearTimeout(hoverCloseTimer.current);
  }, []);

  useEffect(() => writeJsonStorage(STORAGE_KEYS.pinned, pinnedIds), [pinnedIds]);
  useEffect(() => writeJsonStorage(STORAGE_KEYS.pinnedRepos, pinnedRepos), [pinnedRepos]);
  useEffect(() => writeJsonStorage(STORAGE_KEYS.settled, settledIds), [settledIds]);
  useEffect(() => writeJsonStorage(STORAGE_KEYS.unsettled, unsettledIds), [unsettledIds]);
  useEffect(() => writeJsonStorage(STORAGE_KEYS.snoozed, snoozedUntilById), [snoozedUntilById]);
  useEffect(() => writeJsonStorage(STORAGE_KEYS.wokeDismissed, wokeDismissedAtById), [wokeDismissedAtById]);
  useEffect(() => writeJsonStorage(STORAGE_KEYS.titles, customTitlesById), [customTitlesById]);
  useEffect(() => writeJsonStorage(STORAGE_KEYS.visited, visitedAtById), [visitedAtById]);
  useEffect(() => writeJsonStorage(STORAGE_KEYS.workingExpanded, workingExpanded), [workingExpanded]);
  useEffect(() => writeJsonStorage(STORAGE_KEYS.snoozedExpanded, snoozedExpanded), [snoozedExpanded]);
  useEffect(() => writeJsonStorage(STORAGE_KEYS.settledExpanded, settledExpanded), [settledExpanded]);
  useEffect(() => writeJsonStorage(STORAGE_KEYS.groupByRepo, groupByRepo), [groupByRepo]);
  useEffect(() => writeJsonStorage(STORAGE_KEYS.searchHistory, searchHistory), [searchHistory]);

  // Mark the currently selected run as visited & acknowledge any woke state.
  useEffect(() => {
    if (!selectedRunId || activeView !== 'runs') return;
    const now = Date.now();
    setVisitedAtById((prev) => {
      const existing = prev[selectedRunId];
      if (existing && now - existing < 5_000) return prev;
      return { ...prev, [selectedRunId]: now };
    });
    const wakeAt = snoozedUntilById[selectedRunId];
    if (wakeAt !== undefined && wakeAt <= now) {
      setWokeDismissedAtById((prev) => ({ ...prev, [selectedRunId]: now }));
    }
  }, [selectedRunId, activeView, snoozedUntilById]);

  const workerById = useMemo(() => {
    const map = new Map<string, Worker>();
    for (const worker of workers) {
      map.set(worker.worker_id, worker);
    }
    return map;
  }, [workers]);

  const repoScopeOptions = useMemo<RepoScopeOption[]>(() => {
    const counts = new Map<string, { runCount: number; activeCount: number; latest: number }>();
    for (const repo of status?.repos ?? []) {
      counts.set(repo.name, { runCount: 0, activeCount: 0, latest: 0 });
    }
    for (const run of filteredRuns) {
      const key = run.repo || 'unknown';
      const entry = counts.get(key) ?? { runCount: 0, activeCount: 0, latest: 0 };
      entry.runCount += 1;
      if (statusMeta(run.status).isActive) entry.activeCount += 1;
      entry.latest = Math.max(entry.latest, runTimestampMs(run));
      counts.set(key, entry);
    }
    const pinnedRank = new Map(pinnedRepos.map((repo, index) => [repo, index] as const));
    return [...counts.entries()]
      .map(([name, info]) => ({
        name,
        runCount: info.runCount,
        activeCount: info.activeCount,
        latest: info.latest,
        pinned: pinnedRank.has(name),
        pinIndex: pinnedRank.get(name) ?? Number.POSITIVE_INFINITY,
      }))
      .sort((a, b) => {
        if (a.pinned !== b.pinned) return a.pinned ? -1 : 1;
        if (a.pinned && b.pinned) return a.pinIndex - b.pinIndex;
        return b.latest - a.latest || a.name.localeCompare(b.name);
      })
      .map(({ name, runCount, activeCount, pinned }) => ({ name, runCount, activeCount, pinned }));
  }, [filteredRuns, pinnedRepos, status]);

  const selectedRepoSet = useMemo(() => new Set(selectedRepos), [selectedRepos]);
  const scopedRuns = useMemo(() => {
    const sorted = [...filteredRuns].sort((a, b) => runTimestampMs(b) - runTimestampMs(a));
    if (selectedRepoSet.size === 0) return sorted;
    return sorted.filter((run) => selectedRepoSet.has(run.repo || 'unknown'));
  }, [filteredRuns, selectedRepoSet]);

  const hasRunningVisible = useMemo(
    () => scopedRuns.some((run) => statusMeta(run.status).key === 'running'),
    [scopedRuns],
  );
  const nextWakeDeadlineMs = useMemo(() => {
    let earliest: number | null = null;
    for (const wakeAt of Object.values(snoozedUntilById)) {
      if (wakeAt > nowMs && (earliest === null || wakeAt < earliest)) {
        earliest = wakeAt;
      }
    }
    return earliest;
  }, [nowMs, snoozedUntilById]);

  useEffect(() => {
    if (!hasRunningVisible) return;
    const timer = setInterval(() => setNowMs(Date.now()), 1000);
    return () => clearInterval(timer);
  }, [hasRunningVisible]);

  // Advance clock right when a snoozed run wakes up (exact T3 Code useSnoozeWakeClock behavior).
  useEffect(() => {
    if (nextWakeDeadlineMs === null) return;
    const waitMs = Math.max(50, Math.min(nextWakeDeadlineMs - Date.now() + 50, 60_000));
    const timer = setTimeout(() => setNowMs(Date.now()), waitMs);
    return () => clearTimeout(timer);
  }, [nextWakeDeadlineMs]);

  const pinnedSet = useMemo(() => new Set(pinnedIds), [pinnedIds]);
  const settledSet = useMemo(() => new Set(settledIds), [settledIds]);
  const unsettledSet = useMemo(() => new Set(unsettledIds), [unsettledIds]);

  // Partition runs into T3 Code's Pinned, Active, Working, Snoozed, and Settled shelves.
  const { pinnedRuns, activeRuns, workingRuns, snoozedRuns, settledRuns, settledKeySet } = useMemo(() => {
    const pinned: RunSummary[] = [];
    const active: RunSummary[] = [];
    const working: RunSummary[] = [];
    const snoozed: RunSummary[] = [];
    const settled: RunSummary[] = [];
    const settledKeys = new Set<string>();
    const cutoff = nowMs - ACTIVE_AGE_WINDOW_MS;

    const pinnedById = new Map<string, RunSummary>();
    const unpinned: RunSummary[] = [];
    for (const run of scopedRuns) {
      if (pinnedSet.has(run.run_id)) {
        pinnedById.set(run.run_id, run);
      } else {
        unpinned.push(run);
      }
    }
    for (const id of pinnedIds) {
      const run = pinnedById.get(id);
      if (run) pinned.push(run);
    }

    let recentOpenCount = 0;
    for (const run of unpinned) {
      const meta = statusMeta(run.status);
      if (meta.isActive) {
        working.push(run);
        continue;
      }
      const wakeAt = snoozedUntilById[run.run_id];
      if (wakeAt !== undefined && wakeAt > nowMs) {
        snoozed.push(run);
        continue;
      }
      const isManuallySettled = settledSet.has(run.run_id);
      const isManuallyUnsettled = unsettledSet.has(run.run_id);
      const isRecentlyWoke =
        wakeAt !== undefined &&
        wakeAt <= nowMs &&
        (wokeDismissedAtById[run.run_id] ?? 0) < wakeAt;

      if (isManuallyUnsettled || isRecentlyWoke) {
        active.push(run);
        recentOpenCount += 1;
        continue;
      }
      if (isManuallySettled) {
        settled.push(run);
        settledKeys.add(run.run_id);
        continue;
      }
      const ts = runTimestampMs(run);
      if (ts >= cutoff || recentOpenCount < MIN_RECENT_ACTIVE_CARDS) {
        active.push(run);
        recentOpenCount += 1;
      } else {
        settled.push(run);
        settledKeys.add(run.run_id);
      }
    }

    snoozed.sort((a, b) => (snoozedUntilById[a.run_id] ?? 0) - (snoozedUntilById[b.run_id] ?? 0));

    return {
      pinnedRuns: pinned,
      activeRuns: active,
      workingRuns: working,
      snoozedRuns: snoozed,
      settledRuns: settled,
      settledKeySet: settledKeys,
    };
  }, [nowMs, pinnedIds, pinnedSet, scopedRuns, settledSet, snoozedUntilById, unsettledSet, wokeDismissedAtById]);

  // Optional "Group by repository" folders (T3 Code SidebarProjectFolderHeader mode).
  const repoFolders = useMemo(() => {
    if (!groupByRepo) return null;
    const byRepo = new Map<string, RunSummary[]>();
    for (const run of activeRuns) {
      const key = run.repo || 'unknown';
      const list = byRepo.get(key);
      if (list) list.push(run);
      else byRepo.set(key, [run]);
    }
    if (!filters.status && selectedRepoSet.size === 0) {
      for (const repo of status?.repos ?? []) {
        if (!byRepo.has(repo.name)) byRepo.set(repo.name, []);
      }
    }
    return [...byRepo.entries()]
      .map(([repo, runs]) => ({
        repo,
        runs,
        latest: runs.length ? runTimestampMs(runs[0]) : 0,
      }))
      .sort((a, b) => b.latest - a.latest || a.repo.localeCompare(b.repo));
  }, [activeRuns, filters.status, groupByRepo, selectedRepoSet, status]);

  const isSearching = filters.search.trim().length > 0;
  const effectiveSearchIndex =
    scopedRuns.length > 0 ? Math.min(activeSearchIndex, scopedRuns.length - 1) : 0;

  const onlineWorkers = workers.length
    ? workers.filter((worker) => normalizeKey(worker.status) === 'online').length
    : status?.workers_online ?? 0;
  const recurringBlocks = (compactStats ?? globalStats)?.top_recurring_findings?.length ?? 0;

  const visibleDrafts = useMemo(() => {
    if (selectedRepoSet.size === 0) return drafts;
    return drafts.filter((item) => selectedRepoSet.has(item.repo || 'unknown'));
  }, [drafts, selectedRepoSet]);

  const visibleWorkingRuns = workingExpanded ? workingRuns : [];
  const visibleSnoozedRuns = snoozedExpanded ? snoozedRuns : [];
  const visibleSettledRuns = settledExpanded ? settledRuns.slice(0, settledVisibleCount) : [];
  const hiddenSettledCount = Math.max(0, settledRuns.length - visibleSettledRuns.length);

  // Ordered jump targets for Cmd/Ctrl+1..9 badges & shortcuts (exact T3 Code jump order).
  const jumpTargets = useMemo<JumpTarget[]>(() => {
    if (isSearching || collapsed) return [];
    const list: JumpTarget[] = [];
    for (const item of visibleDrafts) list.push({ kind: 'draft', id: item.id });
    for (const run of pinnedRuns) list.push({ kind: 'run', id: run.run_id });
    if (repoFolders !== null) {
      for (const folder of repoFolders) {
        if (collapsedRepos.has(folder.repo)) continue;
        const limit = expandedRepos.has(folder.repo) ? folder.runs.length : FOLDER_RUNS_LIMIT;
        for (const run of folder.runs.slice(0, limit)) {
          list.push({ kind: 'run', id: run.run_id });
        }
      }
    } else {
      for (const run of activeRuns) list.push({ kind: 'run', id: run.run_id });
    }
    for (const run of visibleWorkingRuns) list.push({ kind: 'run', id: run.run_id });
    for (const run of visibleSnoozedRuns) list.push({ kind: 'run', id: run.run_id });
    for (const run of visibleSettledRuns) list.push({ kind: 'run', id: run.run_id });
    return list.slice(0, 9);
  }, [
    activeRuns,
    collapsed,
    collapsedRepos,
    expandedRepos,
    isSearching,
    pinnedRuns,
    repoFolders,
    visibleDrafts,
    visibleSettledRuns,
    visibleSnoozedRuns,
    visibleWorkingRuns,
  ]);

  const jumpLabelByKey = useMemo(() => {
    const map = new Map<string, string>();
    jumpTargets.forEach((target, index) => {
      map.set(`${target.kind}:${target.id}`, String(index + 1));
    });
    return map;
  }, [jumpTargets]);

  const jumpTargetsRef = useRef(jumpTargets);
  jumpTargetsRef.current = jumpTargets;

  // Cmd/Ctrl-hold numeric jump hints (200ms delay) + Cmd/Ctrl+1..9 instant jump.
  useEffect(() => {
    if (typeof window === 'undefined') return;
    let holdTimer: ReturnType<typeof setTimeout> | undefined;

    function clearHints() {
      clearTimeout(holdTimer);
      setShowJumpHints(false);
    }

    function onKeyDown(event: globalThis.KeyboardEvent) {
      if (isEditableElement(event.target)) {
        clearHints();
        return;
      }
      const mod = event.metaKey || event.ctrlKey;
      if ((event.key === 'Meta' || event.key === 'Control') && !event.altKey && !event.shiftKey) {
        clearTimeout(holdTimer);
        holdTimer = setTimeout(() => {
          if (jumpTargetsRef.current.length > 0) setShowJumpHints(true);
        }, JUMP_HINT_HOLD_MS);
        return;
      }
      if (mod && !event.altKey && !event.shiftKey && /^[1-9]$/.test(event.key)) {
        const target = jumpTargetsRef.current[Number(event.key) - 1];
        if (!target) return;
        event.preventDefault();
        clearHints();
        if (target.kind === 'draft') {
          onOpenDraft?.(target.id);
        } else {
          selectRun(target.id);
          onChangeView('runs');
        }
        onCloseMobile?.();
        return;
      }
      if (!mod) clearHints();
    }

    function onKeyUp(event: globalThis.KeyboardEvent) {
      if (event.key === 'Meta' || event.key === 'Control' || (!event.metaKey && !event.ctrlKey)) {
        clearHints();
      }
    }

    window.addEventListener('keydown', onKeyDown);
    window.addEventListener('keyup', onKeyUp);
    window.addEventListener('blur', clearHints);
    return () => {
      clearTimeout(holdTimer);
      window.removeEventListener('keydown', onKeyDown);
      window.removeEventListener('keyup', onKeyUp);
      window.removeEventListener('blur', clearHints);
    };
  }, [onChangeView, onCloseMobile, onOpenDraft, selectRun]);

  function scheduleHover(run: RunSummary, element: HTMLElement) {
    clearTimeout(hoverOpenTimer.current);
    clearTimeout(hoverCloseTimer.current);
    const rect = element.getBoundingClientRect();
    hoverOpenTimer.current = setTimeout(() => {
      const top = Math.min(Math.max(12, rect.top), Math.max(12, window.innerHeight - 210));
      setHoveredRun({ run, top, left: rect.right + 4 });
    }, 240);
  }

  function scheduleHoverClose() {
    clearTimeout(hoverOpenTimer.current);
    clearTimeout(hoverCloseTimer.current);
    hoverCloseTimer.current = setTimeout(() => setHoveredRun(null), 120);
  }

  function clearHoverImmediately() {
    clearTimeout(hoverOpenTimer.current);
    clearTimeout(hoverCloseTimer.current);
    setHoveredRun(null);
  }

  function recordSearchQuery(raw: string) {
    const cleaned = raw.trim();
    if (!cleaned) return;
    setSearchHistory((prev) => [cleaned, ...prev.filter((item) => item !== cleaned)].slice(0, MAX_SEARCH_HISTORY));
  }

  function openRun(id: string) {
    if (isSearching) recordSearchQuery(filters.search);
    selectRun(id);
    onChangeView('runs');
    onCloseMobile?.();
  }

  function handleTogglePin(runId: string) {
    setPinnedIds((prev) =>
      prev.includes(runId) ? prev.filter((id) => id !== runId) : [runId, ...prev],
    );
  }

  function handleTogglePinRepo(repoName: string) {
    setPinnedRepos((prev) =>
      prev.includes(repoName) ? prev.filter((item) => item !== repoName) : [repoName, ...prev],
    );
  }

  function handleSettle(runId: string) {
    const wasPinned = pinnedIds.includes(runId);
    const prevSnooze = snoozedUntilById[runId];
    setPinnedIds((prev) => prev.filter((id) => id !== runId));
    setUnsettledIds((prev) => prev.filter((id) => id !== runId));
    setSnoozedUntilById((prev) => {
      if (!(runId in prev)) return prev;
      const next = { ...prev };
      delete next[runId];
      return next;
    });
    setSettledIds((prev) => (prev.includes(runId) ? prev : [runId, ...prev]));
    onNotifyUndo?.('Settled,', () => {
      setSettledIds((prev) => prev.filter((id) => id !== runId));
      setUnsettledIds((prev) => (prev.includes(runId) ? prev : [runId, ...prev]));
      if (wasPinned) {
        setPinnedIds((prev) => (prev.includes(runId) ? prev : [runId, ...prev]));
      }
      if (prevSnooze !== undefined) {
        setSnoozedUntilById((prev) => ({ ...prev, [runId]: prevSnooze }));
      }
    });
  }

  function handleUnsettle(runId: string) {
    setSettledIds((prev) => prev.filter((id) => id !== runId));
    setUnsettledIds((prev) => (prev.includes(runId) ? prev : [runId, ...prev]));
  }

  function handleSnooze(runId: string, wakeAtMs: number) {
    const wasPinned = pinnedIds.includes(runId);
    const wasSettled = settledIds.includes(runId);
    setPinnedIds((prev) => prev.filter((id) => id !== runId));
    setSettledIds((prev) => prev.filter((id) => id !== runId));
    setSnoozedUntilById((prev) => ({ ...prev, [runId]: wakeAtMs }));
    onNotifyUndo?.('Snoozed,', () => {
      setSnoozedUntilById((prev) => {
        const next = { ...prev };
        delete next[runId];
        return next;
      });
      if (wasPinned) setPinnedIds((prev) => (prev.includes(runId) ? prev : [runId, ...prev]));
      if (wasSettled) setSettledIds((prev) => (prev.includes(runId) ? prev : [runId, ...prev]));
    });
  }

  function handleWake(runId: string) {
    setSnoozedUntilById((prev) => {
      if (!(runId in prev)) return prev;
      const next = { ...prev };
      delete next[runId];
      return next;
    });
    setUnsettledIds((prev) => (prev.includes(runId) ? prev : [runId, ...prev]));
  }

  function handleDismissWoke(runId: string) {
    setWokeDismissedAtById((prev) => ({ ...prev, [runId]: Date.now() }));
  }

  function handleStartRename(runId: string, currentTitle: string) {
    setRenamingRunId(runId);
    setRenamingValue(currentTitle);
  }

  function handleCommitRename() {
    if (!renamingRunId) return;
    const trimmed = renamingValue.trim();
    const targetId = renamingRunId;
    setRenamingRunId(null);
    setCustomTitlesById((prev) => {
      const next = { ...prev };
      if (trimmed) next[targetId] = trimmed;
      else delete next[targetId];
      return next;
    });
  }

  function handleCancelRename() {
    setRenamingRunId(null);
  }

  // Drag-and-drop handlers (Pinned reorder, Active <-> Pinned <-> Settled)
  function startDrag(runId: string, event: DragEvent<HTMLLIElement>) {
    clearHoverImmediately();
    event.dataTransfer.effectAllowed = 'move';
    event.dataTransfer.setData('text/plain', runId);
    setDraggingRunId(runId);
    setDropTarget(null);
  }

  function endDrag() {
    setDraggingRunId(null);
    setDropTarget(null);
  }

  function allowDrop(target: DropTarget) {
    return (event: DragEvent<HTMLLIElement>) => {
      if (!draggingRunId) return;
      event.preventDefault();
      event.dataTransfer.dropEffect = 'move';
      if (dropTarget !== target) setDropTarget(target);
    };
  }

  function commitDrop(target: DropTarget) {
    return (event: DragEvent<HTMLLIElement>) => {
      event.preventDefault();
      const sourceId = draggingRunId || event.dataTransfer.getData('text/plain');
      setDraggingRunId(null);
      setDropTarget(null);
      if (!sourceId || !target) return;

      if (target === 'settled') {
        handleSettle(sourceId);
        return;
      }
      if (target === 'active') {
        setPinnedIds((prev) => prev.filter((id) => id !== sourceId));
        setSettledIds((prev) => prev.filter((id) => id !== sourceId));
        setSnoozedUntilById((prev) => {
          if (!(sourceId in prev)) return prev;
          const next = { ...prev };
          delete next[sourceId];
          return next;
        });
        setUnsettledIds((prev) => (prev.includes(sourceId) ? prev : [sourceId, ...prev]));
        return;
      }
      if (target === 'pinned') {
        setSettledIds((prev) => prev.filter((id) => id !== sourceId));
        setPinnedIds((prev) => [sourceId, ...prev.filter((id) => id !== sourceId)]);
        return;
      }
      if (target.startsWith('pinned:')) {
        const beforeId = target.slice('pinned:'.length);
        if (beforeId === sourceId) return;
        setSettledIds((prev) => prev.filter((id) => id !== sourceId));
        setPinnedIds((prev) => {
          const without = prev.filter((id) => id !== sourceId);
          const idx = without.indexOf(beforeId);
          if (idx < 0) return [sourceId, ...without];
          return [...without.slice(0, idx), sourceId, ...without.slice(idx)];
        });
      }
    };
  }

  function openRunContextMenu(run: RunSummary, event: MouseEvent<HTMLElement>) {
    const meta = statusMeta(run.status);
    const isPinned = pinnedSet.has(run.run_id);
    const wakeAt = snoozedUntilById[run.run_id];
    const isSnoozed = wakeAt !== undefined && wakeAt > nowMs;
    const isSettled = settledKeySet.has(run.run_id);
    const branch = run.branch ?? run.proof_packet?.branch ?? null;
    const hasCustomTitle = Boolean(customTitlesById[run.run_id]);
    const currentTitle = runTitle(run, customTitlesById[run.run_id]);

    const items: ContextMenuEntry[] = [
      {
        kind: 'item',
        id: 'pin',
        label: isPinned ? 'Unpin' : 'Pin',
        icon: isPinned ? <PinOff className="size-3.5" /> : <Pin className="size-3.5" />,
        onSelect: () => handleTogglePin(run.run_id),
      },
      ...(!meta.isActive
        ? [
            isSettled
              ? ({
                  kind: 'item',
                  id: 'unsettle',
                  label: 'Un-settle',
                  icon: <Undo2 className="size-3.5" />,
                  onSelect: () => handleUnsettle(run.run_id),
                } as const)
              : ({
                  kind: 'item',
                  id: 'settle',
                  label: 'Settle',
                  icon: <Check className="size-3.5" />,
                  onSelect: () => handleSettle(run.run_id),
                } as const),
          ]
        : []),
      ...(!meta.isActive
        ? isSnoozed
          ? [
              {
                kind: 'item' as const,
                id: 'wake',
                label: 'Wake now',
                icon: <AlarmClockOff className="size-3.5" />,
                onSelect: () => handleWake(run.run_id),
              },
            ]
          : [
              {
                kind: 'item' as const,
                id: 'snooze-1h',
                label: 'Snooze 1 hour',
                icon: <AlarmClock className="size-3.5" />,
                onSelect: () => handleSnooze(run.run_id, Date.now() + 60 * 60 * 1000),
              },
              {
                kind: 'item' as const,
                id: 'snooze-3h',
                label: 'Snooze 3 hours',
                icon: <AlarmClock className="size-3.5" />,
                onSelect: () => handleSnooze(run.run_id, Date.now() + 3 * 60 * 60 * 1000),
              },
              {
                kind: 'item' as const,
                id: 'snooze-tomorrow',
                label: 'Snooze until tomorrow 9:00',
                icon: <AlarmClock className="size-3.5" />,
                onSelect: () => handleSnooze(run.run_id, tomorrowMorningMs(Date.now())),
              },
            ]
        : []),
      { kind: 'separator', id: 'sep-1' },
      {
        kind: 'item',
        id: 'rename',
        label: 'Rename',
        icon: <Pencil className="size-3.5" />,
        shortcut: 'F2',
        onSelect: () => handleStartRename(run.run_id, currentTitle),
      },
      ...(hasCustomTitle
        ? [
            {
              kind: 'item' as const,
              id: 'reset-title',
              label: 'Reset title',
              icon: <RotateCcw className="size-3.5" />,
              onSelect: () =>
                setCustomTitlesById((prev) => {
                  const next = { ...prev };
                  delete next[run.run_id];
                  return next;
                }),
            },
          ]
        : []),
      ...(run.repo
        ? [
            {
              kind: 'item' as const,
              id: 'new-in-repo',
              label: `New run in ${run.repo}`,
              icon: <SquarePen className="size-3.5" />,
              onSelect: () => {
                if (onOpenNewRunForRepo) onOpenNewRunForRepo(run.repo);
                else onOpenNewRun();
              },
            },
          ]
        : []),
      { kind: 'separator', id: 'sep-2' },
      {
        kind: 'item',
        id: 'copy-id',
        label: 'Copy run ID',
        icon: <Copy className="size-3.5" />,
        onSelect: () => copyText(run.run_id),
      },
      ...(branch
        ? [
            {
              kind: 'item' as const,
              id: 'copy-branch',
              label: 'Copy branch',
              icon: <GitBranch className="size-3.5" />,
              onSelect: () => copyText(branch),
            },
          ]
        : []),
    ];

    setContextMenu({ x: event.clientX, y: event.clientY, items });
  }

  function openDraftContextMenu(item: SidebarDraftSummary, event: MouseEvent<HTMLElement>) {
    event.preventDefault();
    setContextMenu({
      x: event.clientX,
      y: event.clientY,
      items: [
        {
          kind: 'item',
          id: 'open-draft',
          label: 'Open draft',
          icon: <SquarePen className="size-3.5" />,
          onSelect: () => {
            onCloseMobile?.();
            if (onOpenDraft) onOpenDraft(item.id);
            else onOpenNewRun();
          },
        },
        ...(onDiscardDraft
          ? [
              {
                kind: 'item' as const,
                id: 'discard-draft',
                label: 'Discard draft',
                icon: <Trash2 className="size-3.5" />,
                tone: 'danger' as const,
                onSelect: () => onDiscardDraft(item.id),
              },
            ]
          : []),
      ],
    });
  }

  function openFolderContextMenu(repo: string, isCollapsed: boolean, event: MouseEvent<HTMLElement>) {
    event.preventDefault();
    setContextMenu({
      x: event.clientX,
      y: event.clientY,
      items: [
        {
          kind: 'item',
          id: 'folder-new-run',
          label: `New run in ${repo}`,
          icon: <SquarePen className="size-3.5" />,
          onSelect: () => {
            onCloseMobile?.();
            if (onOpenNewRunForRepo) onOpenNewRunForRepo(repo);
            else onOpenNewRun();
          },
        },
        {
          kind: 'item',
          id: 'folder-toggle',
          label: isCollapsed ? 'Expand folder' : 'Collapse folder',
          icon: <ChevronDown className="size-3.5" />,
          onSelect: () => toggleSet(setCollapsedRepos, repo),
        },
        {
          kind: 'item',
          id: 'folder-scope',
          label: `Scope to ${repo}`,
          icon: <Filter className="size-3.5" />,
          onSelect: () => handleSetSelectedRepos([repo]),
        },
      ],
    });
  }

  function handleSetSelectedRepos(repos: readonly string[]) {
    setSelectedRepos([...repos]);
    if (filters.repo) {
      setFilters({ ...filters, repo: '' });
    }
  }

  function handleToggleRepo(repo: string) {
    setSelectedRepos((prev) =>
      prev.includes(repo) ? prev.filter((item) => item !== repo) : [...prev, repo],
    );
    if (filters.repo) {
      setFilters({ ...filters, repo: '' });
    }
  }

  function toggleSet(setter: typeof setCollapsedRepos, repo: string) {
    setter((previous) => {
      const next = new Set(previous);
      if (next.has(repo)) next.delete(repo);
      else next.add(repo);
      return next;
    });
  }

  function handleSearchKeyDown(event: KeyboardEvent<HTMLInputElement>) {
    if (event.key === 'Escape' && filters.search) {
      event.preventDefault();
      event.stopPropagation();
      setFilters({ ...filters, search: '' });
      setActiveSearchIndex(0);
      return;
    }
    if (!isSearching || scopedRuns.length === 0) return;
    if (event.key === 'ArrowDown') {
      event.preventDefault();
      setActiveSearchIndex((idx) => Math.min(scopedRuns.length - 1, idx + 1));
    } else if (event.key === 'ArrowUp') {
      event.preventDefault();
      setActiveSearchIndex((idx) => Math.max(0, idx - 1));
    } else if (event.key === 'Enter') {
      const target = scopedRuns[effectiveSearchIndex];
      if (target) {
        event.preventDefault();
        openRun(target.run_id);
      }
    }
  }

  function isRunUnseen(run: RunSummary): boolean {
    const meta = statusMeta(run.status);
    if (meta.group !== 'pass') return false;
    const updated = runTimestampMs(run);
    if (!updated) return false;
    if (nowMs - updated > 24 * 60 * 60 * 1000) return false;
    const visited = visitedAtById[run.run_id] ?? 0;
    return visited < updated;
  }

  function isRunWoke(run: RunSummary): boolean {
    const wakeAt = snoozedUntilById[run.run_id];
    if (wakeAt === undefined || wakeAt > nowMs) return false;
    const dismissed = wokeDismissedAtById[run.run_id] ?? 0;
    return dismissed < wakeAt;
  }

  const hasAnyRows =
    visibleDrafts.length > 0 ||
    pinnedRuns.length > 0 ||
    activeRuns.length > 0 ||
    workingRuns.length > 0 ||
    snoozedRuns.length > 0 ||
    settledRuns.length > 0;

  function handleNewRunButtonClick(event: MouseEvent<HTMLButtonElement>) {
    onCloseMobile?.();
    if (!groupByRepo && selectedRepos.length === 1 && selectedRepos[0]) {
      if (onOpenNewRunForRepo) onOpenNewRunForRepo(selectedRepos[0]);
      else onOpenNewRun();
      return;
    }
    if (event.shiftKey || repoScopeOptions.length <= 1 || !onOpenNewRunPicker) {
      const targetRepo = selectedRun?.repo || repoScopeOptions[0]?.name;
      if (targetRepo && onOpenNewRunForRepo) onOpenNewRunForRepo(targetRepo);
      else onOpenNewRun();
      return;
    }
    onOpenNewRunPicker();
  }

  const navigateView = (view: ActiveView) => {
    onChangeView(view);
    onCloseMobile?.();
  };

  const isDragging = draggingRunId !== null;

  const sidebarBody = (
    <div data-app-sidebar="" className="flex h-full w-full flex-col bg-sidebar text-sidebar-fg">
      <SidebarChromeHeader
        canGoBack={canGoBack}
        canGoForward={canGoForward}
        onGoBack={onGoBack}
        onGoForward={onGoForward}
        onGoHome={() => navigateView('runs')}
      />

      <SidebarThreadHeader
        hasRepos={repoScopeOptions.length > 0}
        showNewRunInRepoHint={repoScopeOptions.length > 1 && (groupByRepo || selectedRepos.length !== 1)}
        projectScope={
          <SidebarProjectScopeMenu
            repos={repoScopeOptions}
            selectedRepos={selectedRepos}
            statusFilter={filters.status}
            groupByRepo={groupByRepo}
            onSetSelectedRepos={handleSetSelectedRepos}
            onToggleRepo={handleToggleRepo}
            onTogglePinRepo={handleTogglePinRepo}
            onChangeStatusFilter={(statusValue) => setFilters({ ...filters, status: statusValue })}
            onToggleGroupByRepo={() => setGroupByRepo((prev) => !prev)}
            onOpenNewRunForRepo={(repo) => {
              onCloseMobile?.();
              if (onOpenNewRunForRepo) onOpenNewRunForRepo(repo);
              else onOpenNewRun();
            }}
            onOpenConfigureRepos={() => navigateView('config')}
          />
        }
        onNewRun={handleNewRunButtonClick}
        searchInputRef={searchInputRef}
        searchQuery={filters.search}
        searchHistory={searchHistory}
        onSearchQueryChange={(value) => {
          setFilters({ ...filters, search: value });
          setActiveSearchIndex(0);
        }}
        onSearchKeyDown={handleSearchKeyDown}
        onClearSearch={() => {
          setFilters({ ...filters, search: '' });
          setActiveSearchIndex(0);
        }}
        onClearSearchHistory={() => setSearchHistory([])}
        isSearching={isSearching}
        searchResultCount={scopedRuns.length}
        activeSearchResultIndex={effectiveSearchIndex}
      />

      {/* Scrollable content area (T3 Code SidebarContent with subtle scroll fade) */}
      <nav
        aria-label="Runs"
        onScroll={clearHoverImmediately}
        onMouseLeave={scheduleHoverClose}
        className="sidebar-scroll-fade min-h-0 flex-1 overflow-y-auto overflow-x-clip"
      >
        <div className="flex min-h-full w-full min-w-0 flex-col p-[var(--sidebar-content-inset)] pt-0">
          {isSearching ? (
            scopedRuns.length > 0 ? (
              <ul
                id="sidebar-run-search-results"
                role="listbox"
                aria-label="Run search results"
                className="flex flex-col gap-px"
              >
                {scopedRuns.map((run, index) => (
                  <SidebarSearchResultRow
                    key={run.run_id}
                    run={run}
                    customTitle={customTitlesById[run.run_id]}
                    resultId={`sidebar-run-search-result-${index}`}
                    isHighlighted={effectiveSearchIndex === index}
                    isActive={activeView === 'runs' && run.run_id === selectedRunId}
                    isSettled={settledKeySet.has(run.run_id)}
                    onHighlight={() => setActiveSearchIndex(index)}
                    onSelect={() => openRun(run.run_id)}
                    onHoverStart={scheduleHover}
                    onHoverEnd={scheduleHoverClose}
                  />
                ))}
              </ul>
            ) : (
              <p role="status" className="px-2 py-6 text-center text-xs text-sidebar-muted">
                No runs found
              </p>
            )
          ) : !hasAnyRows && (!repoFolders || repoFolders.length === 0) ? (
            <EmptyState
              scopedRepos={selectedRepos}
              statusFilter={filters.status}
              onResetFilters={() => {
                handleSetSelectedRepos([]);
                setFilters({ ...filters, status: '' });
              }}
              onOpenNewRun={() => {
                onCloseMobile?.();
                onOpenNewRun();
              }}
            />
          ) : (
            <ul role="presentation" className="relative flex flex-1 flex-col gap-px">
              {/* Unsent drafts listed above runs, newest first (T3 Code SidebarDraftBlock) */}
              {visibleDrafts.map((item) => {
                const isCurrentDraft = activeView === 'new-run' && item.id === activeDraftId;
                const jump = showJumpHints ? jumpLabelByKey.get(`draft:${item.id}`) ?? null : null;
                return (
                  <li key={item.id} className="list-none py-0.5">
                    <div
                      role="button"
                      tabIndex={0}
                      data-testid="sidebar-draft-row"
                      aria-current={isCurrentDraft ? 'page' : undefined}
                      onContextMenu={(event) => openDraftContextMenu(item, event)}
                      onClick={() => {
                        onCloseMobile?.();
                        if (onOpenDraft) onOpenDraft(item.id);
                        else onOpenNewRun();
                      }}
                      onKeyDown={(event) => {
                        if ((event.target as HTMLElement).closest('button')) return;
                        if (event.key === 'Enter' || event.key === ' ') {
                          event.preventDefault();
                          onCloseMobile?.();
                          if (onOpenDraft) onOpenDraft(item.id);
                          else onOpenNewRun();
                        }
                      }}
                      className={`group/sidebar-row relative w-full cursor-pointer overflow-hidden rounded-md text-left text-sidebar-fg outline-none select-none transition-colors focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-[var(--focus-ring)] ${
                        isCurrentDraft
                          ? 'bg-sidebar-row-active light:ring-1 light:ring-inset light:ring-sidebar-border/70'
                          : 'bg-sidebar-row-selected/70 hover:bg-sidebar-row-hover'
                      }`}
                    >
                      <div className="relative z-10 px-[var(--sidebar-row-content-inset)] py-[var(--sidebar-content-inset)]">
                        <div className="flex h-5 min-w-0 items-center gap-1.5">
                          <SquarePen
                            aria-hidden="true"
                            className="size-3.5 shrink-0 text-[var(--sidebar-icon-color)]"
                          />
                          <ProjectMonogram name={item.repo} className="size-4 shrink-0" />
                          <span className="min-w-0 flex-1 truncate text-xs font-medium text-secondary-label">
                            {item.repo}
                          </span>
                          {jump ? (
                            <JumpHintBadge label={jump} />
                          ) : (
                            onDiscardDraft && (
                              <button
                                type="button"
                                aria-label="Discard draft"
                                title="Discard draft"
                                onClick={(event) => {
                                  event.preventDefault();
                                  event.stopPropagation();
                                  onDiscardDraft(item.id);
                                }}
                                className="pointer-events-none ml-auto inline-flex cursor-pointer items-center rounded-md px-1 text-sidebar-muted opacity-0 transition-opacity hover:text-sidebar-fg focus-visible:pointer-events-auto focus-visible:opacity-100 group-hover/sidebar-row:pointer-events-auto group-hover/sidebar-row:opacity-100"
                              >
                                <X className="size-3" />
                              </button>
                            )
                          )}
                        </div>
                        <div className="mt-0.5 truncate text-start text-sm font-medium text-sidebar-fg/90">
                          {item.preview}
                        </div>
                      </div>
                    </div>
                  </li>
                );
              })}

              {/* Drag boundary: Pinned */}
              <SidebarDragBoundary
                label="Pinned"
                visible={isDragging}
                isDropTarget={dropTarget === 'pinned'}
                onDragOver={allowDrop('pinned')}
                onDrop={commitDrop('pinned')}
              />

              {/* Pinned runs (always 3-line cards at top, drag-reorderable) */}
              {pinnedRuns.map((run) => (
                <SidebarRunRow
                  key={run.run_id}
                  run={run}
                  customTitle={customTitlesById[run.run_id]}
                  worker={workerById.get(run.assigned_worker_id || run.worker_id || '') ?? null}
                  variant="card"
                  isActive={activeView === 'runs' && run.run_id === selectedRunId}
                  isPinned
                  isSettled={false}
                  isWoke={isRunWoke(run)}
                  isUnseen={isRunUnseen(run)}
                  isRenaming={renamingRunId === run.run_id}
                  renamingValue={renamingRunId === run.run_id ? renamingValue : ''}
                  jumpLabel={showJumpHints ? jumpLabelByKey.get(`run:${run.run_id}`) ?? null : null}
                  draggable={!statusMeta(run.status).isActive}
                  isDragging={draggingRunId === run.run_id}
                  isDropOver={dropTarget === `pinned:${run.run_id}`}
                  nowMs={nowMs}
                  onSelect={openRun}
                  onTogglePin={handleTogglePin}
                  onSettle={handleSettle}
                  onUnsettle={handleUnsettle}
                  onSnoozeQuick={(id) => handleSnooze(id, Date.now() + 60 * 60 * 1000)}
                  onDismissWoke={handleDismissWoke}
                  onStartRename={handleStartRename}
                  onRenameChange={setRenamingValue}
                  onCommitRename={handleCommitRename}
                  onCancelRename={handleCancelRename}
                  onContextMenu={openRunContextMenu}
                  onDragStart={(e) => startDrag(run.run_id, e)}
                  onDragOver={allowDrop(`pinned:${run.run_id}`)}
                  onDragEnd={endDrag}
                  onDrop={commitDrop(`pinned:${run.run_id}`)}
                  onHoverStart={scheduleHover}
                  onHoverEnd={scheduleHoverClose}
                />
              ))}

              {/* Drag boundary: Active */}
              <SidebarDragBoundary
                label="Active"
                visible={isDragging}
                isDropTarget={dropTarget === 'active'}
                onDragOver={allowDrop('active')}
                onDrop={commitDrop('active')}
              />

              {isDragging && activeRuns.length === 0 && (
                <SidebarSectionPlaceholder
                  label="Active"
                  isDropTarget={dropTarget === 'active'}
                  onDragOver={allowDrop('active')}
                  onDrop={commitDrop('active')}
                />
              )}

              {/* Active / Recent runs: T3 Code default 3-line cards OR optional Project Folders */}
              {repoFolders !== null ? (
                repoFolders.map((folder) => {
                  const isCollapsed = collapsedRepos.has(folder.repo);
                  const showAll = expandedRepos.has(folder.repo);
                  const visible = isCollapsed
                    ? []
                    : showAll
                      ? folder.runs
                      : folder.runs.slice(0, FOLDER_RUNS_LIMIT);
                  const hidden = isCollapsed
                    ? folder.runs
                    : folder.runs.slice(visible.length);
                  const sectionId = `repo-${folder.repo.replace(/[^a-zA-Z0-9_-]/g, '-')}`;
                  const showMore = !isCollapsed && hidden.length > 0;
                  const showLess = !isCollapsed && showAll && folder.runs.length > FOLDER_RUNS_LIMIT;
                  return (
                    <div key={folder.repo} className="contents">
                      <SidebarProjectFolderHeader
                        repo={folder.repo}
                        collapsed={isCollapsed}
                        hiddenCount={hidden.length}
                        hiddenDotClass={hidden.length > 0 ? resolveHiddenFolderDot(hidden) : null}
                        sectionId={sectionId}
                        onToggle={() => toggleSet(setCollapsedRepos, folder.repo)}
                        onContextMenu={(event) => openFolderContextMenu(folder.repo, isCollapsed, event)}
                        onNewRun={() => {
                          onCloseMobile?.();
                          if (onOpenNewRunForRepo) onOpenNewRunForRepo(folder.repo);
                          else onOpenNewRun();
                        }}
                      />
                      {!isCollapsed && folder.runs.length === 0 && (
                        <li className="list-none py-1.5 ps-9 text-xs text-fg-faint">No runs yet</li>
                      )}
                      {visible.map((run) => (
                        <SidebarRunRow
                          key={run.run_id}
                          run={run}
                          customTitle={customTitlesById[run.run_id]}
                          worker={workerById.get(run.assigned_worker_id || run.worker_id || '') ?? null}
                          variant="folder"
                          isActive={activeView === 'runs' && run.run_id === selectedRunId}
                          isPinned={false}
                          isSettled={false}
                          isWoke={isRunWoke(run)}
                          isUnseen={isRunUnseen(run)}
                          isRenaming={renamingRunId === run.run_id}
                          renamingValue={renamingRunId === run.run_id ? renamingValue : ''}
                          jumpLabel={showJumpHints ? jumpLabelByKey.get(`run:${run.run_id}`) ?? null : null}
                          draggable={!statusMeta(run.status).isActive}
                          isDragging={draggingRunId === run.run_id}
                          nowMs={nowMs}
                          onSelect={openRun}
                          onTogglePin={handleTogglePin}
                          onSettle={handleSettle}
                          onUnsettle={handleUnsettle}
                          onSnoozeQuick={(id) => handleSnooze(id, Date.now() + 60 * 60 * 1000)}
                          onDismissWoke={handleDismissWoke}
                          onStartRename={handleStartRename}
                          onRenameChange={setRenamingValue}
                          onCommitRename={handleCommitRename}
                          onCancelRename={handleCancelRename}
                          onContextMenu={openRunContextMenu}
                          onDragStart={(e) => startDrag(run.run_id, e)}
                          onDragOver={allowDrop('active')}
                          onDragEnd={endDrag}
                          onDrop={commitDrop('active')}
                          onHoverStart={scheduleHover}
                          onHoverEnd={scheduleHoverClose}
                        />
                      ))}
                      {(showMore || showLess) && (
                        <li className="list-none">
                          <button
                            type="button"
                            onClick={() => toggleSet(setExpandedRepos, folder.repo)}
                            className={REVEAL_ROW_CLASS_NAME}
                          >
                            <ChevronDown
                              aria-hidden="true"
                              className={`size-4 shrink-0 ${showMore ? '' : 'rotate-180'}`}
                            />
                            {showMore ? `Show ${hidden.length} more` : 'Show less'}
                          </button>
                        </li>
                      )}
                    </div>
                  );
                })
              ) : (
                activeRuns.map((run) => (
                  <SidebarRunRow
                    key={run.run_id}
                    run={run}
                    customTitle={customTitlesById[run.run_id]}
                    worker={workerById.get(run.assigned_worker_id || run.worker_id || '') ?? null}
                    variant="card"
                    isActive={activeView === 'runs' && run.run_id === selectedRunId}
                    isPinned={false}
                    isSettled={false}
                    isWoke={isRunWoke(run)}
                    isUnseen={isRunUnseen(run)}
                    isRenaming={renamingRunId === run.run_id}
                    renamingValue={renamingRunId === run.run_id ? renamingValue : ''}
                    jumpLabel={showJumpHints ? jumpLabelByKey.get(`run:${run.run_id}`) ?? null : null}
                    draggable
                    isDragging={draggingRunId === run.run_id}
                    nowMs={nowMs}
                    onSelect={openRun}
                    onTogglePin={handleTogglePin}
                    onSettle={handleSettle}
                    onUnsettle={handleUnsettle}
                    onSnoozeQuick={(id) => handleSnooze(id, Date.now() + 60 * 60 * 1000)}
                    onDismissWoke={handleDismissWoke}
                    onStartRename={handleStartRename}
                    onRenameChange={setRenamingValue}
                    onCommitRename={handleCommitRename}
                    onCancelRename={handleCancelRename}
                    onContextMenu={openRunContextMenu}
                    onDragStart={(e) => startDrag(run.run_id, e)}
                    onDragOver={allowDrop('active')}
                    onDragEnd={endDrag}
                    onDrop={commitDrop('active')}
                    onHoverStart={scheduleHover}
                    onHoverEnd={scheduleHoverClose}
                  />
                ))
              )}

              {/* Collapsible Working shelf (T3 Code AppSidebar.tsx lines 3999-4013) */}
              {workingRuns.length > 0 && (
                <>
                  <CollapsibleSectionHeader
                    className="mt-auto pt-1"
                    expanded={workingExpanded}
                    count={workingRuns.length}
                    onToggle={() => setWorkingExpanded((prev) => !prev)}
                  >
                    Working
                  </CollapsibleSectionHeader>
                  {visibleWorkingRuns.map((run) => (
                    <SidebarRunRow
                      key={run.run_id}
                      run={run}
                      customTitle={customTitlesById[run.run_id]}
                      worker={workerById.get(run.assigned_worker_id || run.worker_id || '') ?? null}
                      variant="card"
                      isActive={activeView === 'runs' && run.run_id === selectedRunId}
                      isPinned={false}
                      isSettled={false}
                      isUnseen={false}
                      isRenaming={renamingRunId === run.run_id}
                      renamingValue={renamingRunId === run.run_id ? renamingValue : ''}
                      jumpLabel={showJumpHints ? jumpLabelByKey.get(`run:${run.run_id}`) ?? null : null}
                      nowMs={nowMs}
                      onSelect={openRun}
                      onTogglePin={handleTogglePin}
                      onSettle={handleSettle}
                      onUnsettle={handleUnsettle}
                      onStartRename={handleStartRename}
                      onRenameChange={setRenamingValue}
                      onCommitRename={handleCommitRename}
                      onCancelRename={handleCancelRename}
                      onContextMenu={openRunContextMenu}
                      onHoverStart={scheduleHover}
                      onHoverEnd={scheduleHoverClose}
                    />
                  ))}
                </>
              )}

              {/* Collapsible Snoozed shelf (T3 Code AppSidebar.tsx lines 4014-4028) */}
              {snoozedRuns.length > 0 && (
                <>
                  <CollapsibleSectionHeader
                    className={workingRuns.length === 0 ? 'mt-auto pt-1' : undefined}
                    expanded={snoozedExpanded}
                    count={snoozedRuns.length}
                    onToggle={() => setSnoozedExpanded((prev) => !prev)}
                  >
                    Snoozed
                  </CollapsibleSectionHeader>
                  {visibleSnoozedRuns.map((run) => (
                    <SidebarRunRow
                      key={run.run_id}
                      run={run}
                      customTitle={customTitlesById[run.run_id]}
                      worker={workerById.get(run.assigned_worker_id || run.worker_id || '') ?? null}
                      variant="slim"
                      isActive={activeView === 'runs' && run.run_id === selectedRunId}
                      isPinned={false}
                      isSettled={false}
                      isSnoozed
                      snoozeWakeLabel={formatSnoozeWakeLabel(snoozedUntilById[run.run_id] ?? nowMs, nowMs)}
                      isUnseen={false}
                      isRenaming={renamingRunId === run.run_id}
                      renamingValue={renamingRunId === run.run_id ? renamingValue : ''}
                      jumpLabel={showJumpHints ? jumpLabelByKey.get(`run:${run.run_id}`) ?? null : null}
                      nowMs={nowMs}
                      onSelect={openRun}
                      onTogglePin={handleTogglePin}
                      onSettle={handleSettle}
                      onUnsettle={handleUnsettle}
                      onWake={handleWake}
                      onStartRename={handleStartRename}
                      onRenameChange={setRenamingValue}
                      onCommitRename={handleCommitRename}
                      onCancelRename={handleCancelRename}
                      onContextMenu={openRunContextMenu}
                      onHoverStart={scheduleHover}
                      onHoverEnd={scheduleHoverClose}
                    />
                  ))}
                </>
              )}

              {/* Collapsible Settled shelf pinned to bottom via mt-auto (T3 Code SidebarSectionHeader) */}
              {(settledRuns.length > 0 || isDragging) && (
                <>
                  <CollapsibleSectionHeader
                    className={workingRuns.length + snoozedRuns.length === 0 ? 'mt-auto pt-1' : undefined}
                    expanded={settledExpanded}
                    count={settledRuns.length}
                    dragging={isDragging}
                    isDropTarget={dropTarget === 'settled'}
                    onToggle={() => setSettledExpanded((prev) => !prev)}
                    onDragOver={allowDrop('settled')}
                    onDrop={commitDrop('settled')}
                  >
                    Settled
                  </CollapsibleSectionHeader>

                  {isDragging && settledRuns.length === 0 && (
                    <SidebarSectionPlaceholder
                      label="Settled"
                      isDropTarget={dropTarget === 'settled'}
                      onDragOver={allowDrop('settled')}
                      onDrop={commitDrop('settled')}
                    />
                  )}

                  {visibleSettledRuns.map((run) => (
                    <SidebarRunRow
                      key={run.run_id}
                      run={run}
                      customTitle={customTitlesById[run.run_id]}
                      worker={workerById.get(run.assigned_worker_id || run.worker_id || '') ?? null}
                      variant="slim"
                      isActive={activeView === 'runs' && run.run_id === selectedRunId}
                      isPinned={false}
                      isSettled
                      isUnseen={false}
                      isRenaming={renamingRunId === run.run_id}
                      renamingValue={renamingRunId === run.run_id ? renamingValue : ''}
                      jumpLabel={showJumpHints ? jumpLabelByKey.get(`run:${run.run_id}`) ?? null : null}
                      draggable
                      isDragging={draggingRunId === run.run_id}
                      nowMs={nowMs}
                      onSelect={openRun}
                      onTogglePin={handleTogglePin}
                      onSettle={handleSettle}
                      onUnsettle={handleUnsettle}
                      onStartRename={handleStartRename}
                      onRenameChange={setRenamingValue}
                      onCommitRename={handleCommitRename}
                      onCancelRename={handleCancelRename}
                      onContextMenu={openRunContextMenu}
                      onDragStart={(e) => startDrag(run.run_id, e)}
                      onDragOver={allowDrop('settled')}
                      onDragEnd={endDrag}
                      onDrop={commitDrop('settled')}
                      onHoverStart={scheduleHover}
                      onHoverEnd={scheduleHoverClose}
                    />
                  ))}

                  {settledExpanded && hiddenSettledCount > 0 && (
                    <li className="list-none">
                      <button
                        type="button"
                        onClick={() => setSettledVisibleCount((n) => n + SETTLED_PAGE_SIZE)}
                        className={REVEAL_ROW_CLASS_NAME}
                      >
                        <ChevronDown aria-hidden="true" className="size-4 shrink-0" />
                        Show {Math.min(hiddenSettledCount, SETTLED_PAGE_SIZE)} more
                      </button>
                    </li>
                  )}
                </>
              )}
            </ul>
          )}
        </div>
      </nav>

      <SidebarChromeFooter
        activeView={activeView}
        onlineWorkers={onlineWorkers}
        recurringBlocks={recurringBlocks}
        sseStatus={sseStatus}
        connectionError={connectionError}
        authRequired={authRequired}
        undoNotice={undoNotice}
        onUndo={onUndo}
        onBackFromUtility={() => {
          onCloseMobile?.();
          if (onBackFromUtility) onBackFromUtility();
          else onChangeView('runs');
        }}
        onChangeView={navigateView}
        onOpenSettings={() => {
          onCloseMobile?.();
          onOpenSettings();
        }}
      />
    </div>
  );

  return (
    <>
      {/* Desktop resizable sidebar with drag-to-collapse rail & left-edge hover restore handle */}
      <ResizablePane
        pane="sidebar"
        label="Factory navigation"
        collapsed={collapsed}
        onCollapse={onCollapse ?? onToggleCollapse}
        onExpand={onExpand ?? onToggleCollapse}
        className="hidden h-full shrink-0 flex-col overflow-hidden bg-sidebar text-sidebar-fg transition-[width] duration-200 ease-out md:flex"
      >
        <div className="h-full w-[var(--pane-width)]">{sidebarBody}</div>
        {hoveredRun && !collapsed && !contextMenu && (
          <RunHoverCard
            run={hoveredRun.run}
            customTitle={customTitlesById[hoveredRun.run.run_id]}
            worker={
              workerById.get(hoveredRun.run.assigned_worker_id || hoveredRun.run.worker_id || '') ??
              null
            }
            top={hoveredRun.top}
            left={hoveredRun.left}
            onMouseEnter={() => clearTimeout(hoverCloseTimer.current)}
            onMouseLeave={scheduleHoverClose}
          />
        )}
      </ResizablePane>

      {/* Mobile off-canvas slide-over sheet (< md, mirrors T3 Code SheetPopup sidebar) */}
      {mobileOpen && (
        <div className="fixed inset-0 z-40 flex md:hidden" data-testid="sidebar-mobile-sheet">
          <div
            aria-hidden="true"
            onClick={onCloseMobile}
            className="animate-fade-in fixed inset-0 bg-[var(--bg-overlay)] backdrop-blur-[2px]"
          />
          <aside
            aria-label="Factory navigation"
            className="relative z-10 flex h-full w-[min(18rem,85vw)] flex-col overflow-hidden border-r border-sidebar-border bg-sidebar shadow-2xl"
          >
            {sidebarBody}
          </aside>
        </div>
      )}

      {/* Right-click context menu for runs, drafts, and folders */}
      <SidebarContextMenu menu={contextMenu} onClose={() => setContextMenu(null)} />
    </>
  );
}

function EmptyState({
  scopedRepos,
  statusFilter,
  onResetFilters,
  onOpenNewRun,
}: {
  readonly scopedRepos: readonly string[];
  readonly statusFilter: string;
  readonly onResetFilters: () => void;
  readonly onOpenNewRun: () => void;
}) {
  const hasFilter = scopedRepos.length > 0 || Boolean(statusFilter);
  return (
    <div className="flex flex-col items-center gap-2 px-2 py-6 text-center text-xs text-sidebar-muted/75">
      <span>
        {scopedRepos.length > 1
          ? 'No runs in these repositories'
          : scopedRepos.length === 1
            ? `No runs in ${scopedRepos[0]}`
            : statusFilter
              ? 'No matching runs'
              : 'No runs yet'}
      </span>
      {hasFilter ? (
        <button
          type="button"
          onClick={onResetFilters}
          className="inline-flex cursor-pointer items-center gap-1.5 rounded-md border border-sidebar-border px-2.5 py-1 text-[11px] font-medium text-sidebar-muted transition-colors hover:bg-sidebar-row-hover hover:text-sidebar-fg"
        >
          Show all runs
        </button>
      ) : (
        <button
          type="button"
          onClick={onOpenNewRun}
          className="inline-flex cursor-pointer items-center gap-1.5 rounded-md border border-sidebar-border px-2.5 py-1 text-[11px] font-medium text-sidebar-muted transition-colors hover:bg-sidebar-row-hover hover:text-sidebar-fg"
        >
          <Plus className="-mx-0.5 size-3" aria-hidden="true" />
          New run
        </button>
      )}
    </div>
  );
}
