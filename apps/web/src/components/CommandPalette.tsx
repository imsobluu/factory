// Command Palette & "New run in..." repository picker modal adapted from pingdotgg/t3code (MIT):
// CommandPalette.tsx, CommandPaletteContent.tsx, CommandPaletteResults.tsx,
// CommandPaletteProjectItems.tsx, ThreadSearchMatch.tsx, ui/command.tsx.
import {
  ArrowDown,
  ArrowLeft,
  ArrowUp,
  ChartNoAxesColumn,
  Check,
  ChevronRight,
  CircleDot,
  CornerDownLeft,
  Layers,
  Monitor,
  Moon,
  Palette,
  Pin,
  PinOff,
  RotateCw,
  Search,
  Server,
  Settings,
  SquarePen,
  Sun,
} from 'lucide-react';
import { Fragment, useEffect, useId, useMemo, useRef, useState } from 'react';
import type { KeyboardEvent, MouseEvent, ReactNode } from 'react';
import { formatRelativeTime, shortId, statusMeta } from '../lib/format';
import type { ThemePreference } from '../lib/theme';
import { useFactory } from '../store/FactoryContext';
import type { ActiveView, RunSummary } from '../types/factory';
import { ProjectMonogram } from './sidebar/ProjectMonogram';

export type CommandPaletteMode = 'search' | 'new-run-in';
type InternalPaletteView = CommandPaletteMode | 'theme';

export interface CommandPaletteProps {
  open: boolean;
  mode?: CommandPaletteMode;
  currentRepo?: string | null;
  onClose: () => void;
  onSelectRun: (id: string) => void;
  onChangeView: (v: ActiveView) => void;
  onOpenNewRun: () => void;
  onOpenNewRunForRepo: (repo: string) => void;
  onOpenSettings: () => void;
  theme: ThemePreference;
  onChangeTheme: (theme: ThemePreference) => void;
}

export interface SearchMatchExcerpt {
  readonly label?: string;
  readonly text: string;
  readonly matchStart: number;
  readonly matchLength: number;
}

interface PaletteItem {
  id: string;
  group: 'Actions' | 'Repositories' | 'Runs' | 'Appearance';
  label: string;
  hint?: string;
  excerpt?: SearchMatchExcerpt | null;
  keywords: string;
  icon: ReactNode;
  trailing?: ReactNode;
  isSubmenu?: boolean;
  checked?: boolean;
  pin?: {
    repo: string;
    pinned: boolean;
    onToggle: () => void;
  };
  run: () => void;
}

const PINNED_REPOS_STORAGE_KEY = 'factory:palette:pinned-repos';
const MAX_RUN_RESULTS = 50;
const MAX_ROOT_REPOS_EMPTY_QUERY = 5;

function readPinnedRepos(): string[] {
  try {
    const raw = window.localStorage.getItem(PINNED_REPOS_STORAGE_KEY);
    if (!raw) return [];
    const parsed: unknown = JSON.parse(raw);
    return Array.isArray(parsed) ? parsed.filter((item): item is string => typeof item === 'string') : [];
  } catch {
    return [];
  }
}

function writePinnedRepos(repos: readonly string[]): void {
  try {
    window.localStorage.setItem(PINNED_REPOS_STORAGE_KEY, JSON.stringify(repos));
  } catch {
    // Ignore storage errors in restricted contexts.
  }
}

function runDotClass(status: unknown) {
  const meta = statusMeta(status);
  if (meta.key === 'running') return 'dot-running';
  if (meta.key === 'queued') return 'dot-queued';
  if (meta.group === 'pass') return 'dot-pass';
  if (meta.group === 'block') return 'dot-block';
  if (meta.cls === 'badge-fail') return 'dot-fail';
  return 'dot-muted';
}

function runLabel(run: RunSummary) {
  const task = typeof run.task === 'string' ? run.task.trim().split('\n')[0] : '';
  if (task) return task;
  if (run.issue !== null && run.issue !== undefined && run.issue !== '') return `Issue #${run.issue}`;
  return run.branch || run.run_id;
}

function matches(haystack: string, tokens: string[]) {
  return tokens.every((token) => haystack.includes(token));
}

function buildExcerptWindow(source: string, token: string, maxLen = 88): SearchMatchExcerpt | null {
  const normalized = source.replace(/\s+/g, ' ').trim();
  if (!normalized || !token) return null;
  const idx = normalized.toLowerCase().indexOf(token.toLowerCase());
  if (idx === -1) return null;

  let start = Math.max(0, idx - 26);
  let end = Math.min(normalized.length, start + maxLen);
  if (end - start < maxLen && start > 0) {
    start = Math.max(0, end - maxLen);
  }
  const prefix = start > 0 ? '…' : '';
  const suffix = end < normalized.length ? '…' : '';
  const slice = normalized.slice(start, end);
  return {
    text: `${prefix}${slice}${suffix}`,
    matchStart: prefix.length + (idx - start),
    matchLength: token.length,
  };
}

/**
 * Extract a T3 Code-style match snippet excerpt or field hint for a run search result.
 * Returns null when the query is empty or matches only the already-visible title line.
 */
export function extractSearchMatchExcerpt(
  run: RunSummary,
  tokens: readonly string[],
): SearchMatchExcerpt | null {
  if (tokens.length === 0) return null;
  const titleLower = runLabel(run).toLowerCase();
  const fullTask = typeof run.task === 'string' ? run.task.trim() : '';
  const lines = fullTask ? fullTask.split('\n').slice(1).join(' ').trim() : '';

  // 1. Prefer a match in secondary task body lines (beyond the first line title).
  if (lines) {
    for (const token of tokens) {
      const win = buildExcerptWindow(lines, token);
      if (win) return win;
    }
  }

  // 2. Check metadata fields when a token isn't already visible in the title.
  const missingFromTitle = tokens.filter((token) => !titleLower.includes(token));
  const candidates: Array<{ label: string; value: string | null | undefined }> = [
    { label: 'Branch', value: run.branch },
    { label: 'Issue', value: run.issue !== null && run.issue !== undefined && run.issue !== '' ? `#${run.issue}` : null },
    { label: 'Run ID', value: run.run_id },
    { label: 'Blueprint', value: run.blueprint },
    { label: 'Phase', value: run.phase },
    { label: 'Status', value: statusMeta(run.status).label },
  ];

  for (const token of missingFromTitle) {
    for (const field of candidates) {
      if (!field.value) continue;
      const win = buildExcerptWindow(field.value, token, 64);
      if (win) {
        return { ...win, label: field.label };
      }
    }
  }

  // 3. If the task title itself is long and matched deeper in the first line, surface a centered window.
  if (fullTask.length > 64) {
    for (const token of tokens) {
      const idx = fullTask.toLowerCase().indexOf(token.toLowerCase());
      if (idx > 36) {
        const win = buildExcerptWindow(fullTask, token);
        if (win) return win;
      }
    }
  }

  return null;
}

function HighlightedExcerpt({ excerpt }: { readonly excerpt: SearchMatchExcerpt }) {
  const before = excerpt.text.slice(0, excerpt.matchStart);
  const hit = excerpt.text.slice(excerpt.matchStart, excerpt.matchStart + excerpt.matchLength);
  const after = excerpt.text.slice(excerpt.matchStart + excerpt.matchLength);

  return (
    <span
      data-testid="palette-match-excerpt"
      className="flex min-w-0 items-baseline gap-1.5 truncate text-[11.5px] text-fg-muted"
    >
      {excerpt.label && (
        <span className="shrink-0 font-medium text-fg-faint">{excerpt.label}:</span>
      )}
      <span className="min-w-0 truncate">
        {before}
        <mark className="rounded-[3px] bg-fg/12 px-0.5 font-medium text-fg">{hit}</mark>
        {after}
      </span>
    </span>
  );
}

function themeLabel(theme: ThemePreference): string {
  if (theme === 'light') return 'Light';
  if (theme === 'dark') return 'Dark';
  return 'System';
}

function ThemeIcon({ theme }: { readonly theme: ThemePreference }) {
  if (theme === 'light') return <Sun size={14} />;
  if (theme === 'dark') return <Moon size={14} />;
  return <Monitor size={14} />;
}

export function CommandPalette(props: CommandPaletteProps) {
  if (!props.open) return null;
  // Mounted fresh on every open, so query/selection reset naturally.
  return <PaletteDialog key={props.mode ?? 'search'} {...props} />;
}

function PaletteDialog({
  mode: initialMode = 'search',
  currentRepo,
  onClose,
  onSelectRun,
  onChangeView,
  onOpenNewRun,
  onOpenNewRunForRepo,
  onOpenSettings,
  theme,
  onChangeTheme,
}: CommandPaletteProps) {
  const { runs, status, config, refresh } = useFactory();
  const [viewMode, setViewMode] = useState<InternalPaletteView>(initialMode);
  const [cameFromRoot, setCameFromRoot] = useState(false);
  const [query, setQuery] = useState('');
  const [activeIndex, setActiveIndex] = useState(0);
  const [pinnedRepos, setPinnedRepos] = useState<string[]>(() => readPinnedRepos());
  const inputRef = useRef<HTMLInputElement>(null);
  const listRef = useRef<HTMLDivElement>(null);
  const baseId = useId();
  const listId = `${baseId}-list`;

  useEffect(() => {
    writePinnedRepos(pinnedRepos);
  }, [pinnedRepos]);

  // Focus the input on open or view switch; restore previous focus on close.
  useEffect(() => {
    const previous = document.activeElement instanceof HTMLElement ? document.activeElement : null;
    inputRef.current?.focus();
    return () => previous?.focus?.();
  }, []);

  useEffect(() => {
    inputRef.current?.focus();
  }, [viewMode]);

  const repoEntries = useMemo(() => {
    const catalogNames = Array.from(
      (config?.toml ?? '').matchAll(/^\s*\[repos\.(?:"([^"\n]+)"|'([^'\n]+)'|([\w-]+))\][ \t]*(?:#.*)?$/gm),
      (entry) => entry[1] ?? entry[2] ?? entry[3],
    );
    const statusByRepo = new Map((status?.repos ?? []).map((repo) => [repo.name, repo] as const));
    const latestRunByRepo = new Map<string, number>();
    for (const run of runs) {
      const ts = Number(run.updated_at || run.created_at || 0);
      latestRunByRepo.set(run.repo, Math.max(latestRunByRepo.get(run.repo) ?? 0, ts));
    }
    const allNames = [
      ...new Set([
        ...(status?.repos.map((entry) => entry.name) ?? []),
        ...catalogNames,
        ...runs.map((entry) => entry.repo),
      ].filter(Boolean)),
    ];
    if (allNames.length === 0) allNames.push('factory');

    const pinnedRank = new Map(pinnedRepos.map((repo, index) => [repo, index] as const));
    return allNames
      .map((name) => {
        const repoStatus = statusByRepo.get(name);
        return {
          name,
          isCurrent: name === currentRepo,
          pinned: pinnedRank.has(name),
          pinIndex: pinnedRank.get(name) ?? Number.POSITIVE_INFINITY,
          latest: latestRunByRepo.get(name) ?? 0,
          defaultBranch: repoStatus?.default_branch ?? null,
          host: repoStatus?.host ?? null,
          tags: repoStatus?.required_tags ?? [],
        };
      })
      .sort((a, b) => {
        if (a.pinned !== b.pinned) return a.pinned ? -1 : 1;
        if (a.pinned && b.pinned) return a.pinIndex - b.pinIndex;
        if (a.isCurrent !== b.isCurrent) return a.isCurrent ? -1 : 1;
        return b.latest - a.latest || a.name.localeCompare(b.name);
      });
  }, [config?.toml, currentRepo, pinnedRepos, runs, status?.repos]);

  // Leading `>` enters T3 Code's actions-only filter mode in root search.
  const isActionsOnly = viewMode === 'search' && query.trimStart().startsWith('>');
  const normalizedQuery = isActionsOnly ? query.trimStart().slice(1).trim() : query.trim();
  const queryTokens = useMemo(
    () => normalizedQuery.toLowerCase().split(/\s+/).filter(Boolean),
    [normalizedQuery],
  );

  const items = useMemo<PaletteItem[]>(() => {
    const act = (fn: () => void) => () => {
      onClose();
      fn();
    };
    const togglePinRepo = (repoName: string) => {
      setPinnedRepos((prev) =>
        prev.includes(repoName) ? prev.filter((item) => item !== repoName) : [repoName, ...prev],
      );
    };
    const openSubmenu = (nextMode: InternalPaletteView) => () => {
      setCameFromRoot(true);
      setViewMode(nextMode);
      setQuery('');
      setActiveIndex(0);
    };

    if (viewMode === 'theme') {
      const themeOptions: Array<{ value: ThemePreference; label: string; hint: string; keywords: string }> = [
        { value: 'light', label: 'Light', hint: 'Bright workspace appearance', keywords: 'light bright day white' },
        { value: 'dark', label: 'Dark', hint: 'Low-glare dark workspace', keywords: 'dark night black' },
        { value: 'system', label: 'System', hint: 'Match operating system appearance', keywords: 'system auto os default' },
      ];
      return themeOptions.map((opt) => ({
        id: `theme:${opt.value}`,
        group: 'Appearance',
        label: opt.label,
        hint: opt.hint,
        keywords: `theme appearance ${opt.keywords}`,
        icon: <ThemeIcon theme={opt.value} />,
        checked: theme === opt.value,
        run: act(() => onChangeTheme(opt.value)),
      }));
    }

    if (viewMode === 'new-run-in') {
      return repoEntries.map((entry, index) => {
        const metaParts = [
          entry.isCurrent ? 'Current' : null,
          entry.defaultBranch,
          entry.host,
        ].filter(Boolean);
        return {
          id: `new-run-in:${entry.name}`,
          group: 'Repositories',
          label: entry.name,
          hint: metaParts.join(' · '),
          keywords: [entry.name, entry.defaultBranch, entry.host, ...entry.tags]
            .filter(Boolean)
            .join(' '),
          icon: <ProjectMonogram name={entry.name} className="size-4" />,
          pin: {
            repo: entry.name,
            pinned: entry.pinned,
            onToggle: () => togglePinRepo(entry.name),
          },
          trailing: index < 9 ? <span className="kbd">{index + 1}</span> : undefined,
          run: act(() => onOpenNewRunForRepo(entry.name)),
        };
      });
    }

    const actions: PaletteItem[] = [
      {
        id: 'new-run-in',
        group: 'Actions',
        label: 'New run in…',
        hint: 'Choose repository',
        keywords: 'new run thread create start enqueue project repo pick choose',
        icon: <SquarePen size={14} />,
        trailing: <span className="kbd">⌘N</span>,
        isSubmenu: true,
        run: openSubmenu('new-run-in'),
      },
      {
        id: 'new-run-current',
        group: 'Actions',
        label: currentRepo ? `New run in ${currentRepo}` : 'New run',
        hint: 'Open composer directly',
        keywords: 'new run create start enqueue task current repo',
        icon: <SquarePen size={14} />,
        run: act(() => (currentRepo ? onOpenNewRunForRepo(currentRepo) : onOpenNewRun())),
      },
      {
        id: 'change-theme',
        group: 'Actions',
        label: 'Change theme',
        hint: themeLabel(theme),
        keywords: 'theme appearance light dark system mode color',
        icon: <Palette size={14} />,
        isSubmenu: true,
        run: openSubmenu('theme'),
      },
      {
        id: 'view-issues',
        group: 'Actions',
        label: 'Go to Issues',
        hint: 'GitHub & GitLab issues',
        keywords: 'issues bugs github gitlab tracker go view',
        icon: <CircleDot size={14} />,
        run: act(() => onChangeView('issues')),
      },
      {
        id: 'view-fleet',
        group: 'Actions',
        label: 'Go to Fleet',
        hint: 'Workers & capacity',
        keywords: 'fleet workers nodes capacity go view',
        icon: <Server size={14} />,
        trailing: <span className="kbd">2</span>,
        run: act(() => onChangeView('fleet')),
      },
      {
        id: 'view-compaction',
        group: 'Actions',
        label: 'Go to Compaction',
        hint: 'Recurring BLOCK findings',
        keywords: 'compaction compact findings recurring block go view',
        icon: <Layers size={14} />,
        trailing: <span className="kbd">3</span>,
        run: act(() => onChangeView('compaction')),
      },
      {
        id: 'view-usage',
        group: 'Actions',
        label: 'Go to Usage',
        hint: 'Fleet spend & tokens',
        keywords: 'usage spend cost cache tokens go view',
        icon: <ChartNoAxesColumn size={14} />,
        trailing: <span className="kbd">4</span>,
        run: act(() => onChangeView('usage')),
      },
      {
        id: 'view-config',
        group: 'Actions',
        label: 'Go to Coordinator Config',
        hint: 'Edit factory.toml',
        keywords: 'config toml coordinator settings',
        icon: <Settings size={14} />,
        run: act(() => onChangeView('config')),
      },
      {
        id: 'settings',
        group: 'Actions',
        label: 'Settings',
        hint: 'Token, theme & coordinator',
        keywords: 'settings preferences token auth coordinator url',
        icon: <Settings size={14} />,
        run: act(onOpenSettings),
      },
      {
        id: 'refresh',
        group: 'Actions',
        label: 'Refresh',
        hint: 'Reload coordinator data',
        keywords: 'refresh reload sync',
        icon: <RotateCw size={14} />,
        trailing: <span className="kbd">R</span>,
        run: act(refresh),
      },
    ];

    if (isActionsOnly) {
      return actions;
    }

    // Repositories included directly in root search (mirrors T3 Code's root Projects group).
    const rootRepoItems: PaletteItem[] = repoEntries.map((entry) => {
      const metaParts = [
        entry.isCurrent ? 'Current' : null,
        entry.defaultBranch,
        entry.host,
      ].filter(Boolean);
      return {
        id: `repo:${entry.name}`,
        group: 'Repositories',
        label: entry.name,
        hint: metaParts.join(' · ') || 'New run in repository',
        keywords: ['repo project repository', entry.name, entry.defaultBranch, entry.host, ...entry.tags]
          .filter(Boolean)
          .join(' '),
        icon: <ProjectMonogram name={entry.name} className="size-4" />,
        pin: {
          repo: entry.name,
          pinned: entry.pinned,
          onToggle: () => togglePinRepo(entry.name),
        },
        run: act(() => onOpenNewRunForRepo(entry.name)),
      };
    });

    const runItems: PaletteItem[] = runs.map((run) => {
      const meta = statusMeta(run.status);
      const excerpt = extractSearchMatchExcerpt(run, queryTokens);
      return {
        id: `run:${run.run_id}`,
        group: 'Runs',
        label: runLabel(run),
        hint: [run.repo, run.branch].filter(Boolean).join(' · '),
        excerpt,
        keywords: [run.run_id, run.repo, run.branch, run.task, run.blueprint, run.issue, meta.label, run.phase]
          .filter((part) => part !== null && part !== undefined)
          .join(' '),
        icon: <span className={`dot ${runDotClass(run.status)}`} aria-label={meta.label} role="img" />,
        trailing: (
          <span className="flex shrink-0 items-center gap-2 text-[11px] text-fg-faint">
            <span className="metric">{shortId(run.run_id)}</span>
            <span className="tnum w-12 text-right">{formatRelativeTime(run.updated_at ?? run.created_at)}</span>
          </span>
        ),
        run: act(() => onSelectRun(run.run_id)),
      };
    });

    return [...actions, ...rootRepoItems, ...runItems];
  }, [
    currentRepo,
    isActionsOnly,
    onChangeTheme,
    onChangeView,
    onClose,
    onOpenNewRun,
    onOpenNewRunForRepo,
    onOpenSettings,
    onSelectRun,
    queryTokens,
    refresh,
    repoEntries,
    runs,
    theme,
    viewMode,
  ]);

  const filtered = useMemo(() => {
    const result: PaletteItem[] = [];
    let runCount = 0;
    let rootRepoCount = 0;
    for (const item of items) {
      const haystack = `${item.label} ${item.hint ?? ''} ${item.keywords}`.toLowerCase();
      if (queryTokens.length && !matches(haystack, queryTokens)) continue;
      if (item.group === 'Runs') {
        if (runCount >= MAX_RUN_RESULTS) continue;
        runCount += 1;
      }
      if (viewMode === 'search' && queryTokens.length === 0 && item.group === 'Repositories') {
        if (rootRepoCount >= MAX_ROOT_REPOS_EMPTY_QUERY) continue;
        rootRepoCount += 1;
      }
      result.push(item);
    }
    return result;
  }, [items, queryTokens, viewMode]);

  const safeIndex = filtered.length ? Math.min(activeIndex, filtered.length - 1) : -1;
  const activeItem = safeIndex >= 0 ? filtered[safeIndex] : undefined;
  const optionId = (item: PaletteItem) => `${baseId}-opt-${item.id.replace(/[^a-zA-Z0-9_-]/g, '_')}`;

  useEffect(() => {
    if (!activeItem) return;
    const node = listRef.current?.querySelector<HTMLElement>(`[data-palette-id="${CSS.escape(activeItem.id)}"]`);
    node?.scrollIntoView({ block: 'nearest' });
  }, [activeItem]);

  const isSubmenuView = viewMode !== 'search';
  const canGoBackToRoot = isSubmenuView && cameFromRoot;

  function returnToRoot() {
    setViewMode('search');
    setCameFromRoot(false);
    setQuery('');
    setActiveIndex(0);
  }

  function onKeyDown(event: KeyboardEvent<HTMLDivElement>) {
    // Number jump shortcuts (1-9) when query is empty in "New run in..." mode (T3 Code CommandPalette).
    if (
      viewMode === 'new-run-in' &&
      !query &&
      !event.altKey &&
      !event.shiftKey &&
      /^[1-9]$/.test(event.key)
    ) {
      const target = filtered[Number(event.key) - 1];
      if (target) {
        event.preventDefault();
        target.run();
        return;
      }
    }

    if (event.key === 'Backspace' && !query && canGoBackToRoot) {
      event.preventDefault();
      returnToRoot();
      return;
    }

    switch (event.key) {
      case 'ArrowDown':
        event.preventDefault();
        if (filtered.length) setActiveIndex((safeIndex + 1) % filtered.length);
        break;
      case 'ArrowUp':
        event.preventDefault();
        if (filtered.length) setActiveIndex((safeIndex - 1 + filtered.length) % filtered.length);
        break;
      case 'Home':
        if (event.target === inputRef.current && query) break;
        event.preventDefault();
        setActiveIndex(0);
        break;
      case 'End':
        if (event.target === inputRef.current && query) break;
        event.preventDefault();
        setActiveIndex(Math.max(0, filtered.length - 1));
        break;
      case 'Enter':
        event.preventDefault();
        activeItem?.run();
        break;
      case 'Escape':
        event.preventDefault();
        event.stopPropagation();
        if (canGoBackToRoot) {
          returnToRoot();
        } else {
          onClose();
        }
        break;
      case 'Tab':
        event.preventDefault();
        inputRef.current?.focus();
        break;
      default:
        break;
    }
  }

  let lastGroup: PaletteItem['group'] | null = null;
  const isNewRunPicker = viewMode === 'new-run-in';
  const isThemePicker = viewMode === 'theme';

  const dialogAriaLabel = isNewRunPicker
    ? 'New run in repository'
    : isThemePicker
      ? 'Change theme'
      : 'Command palette';

  const dialogTestId = isNewRunPicker
    ? 'command-palette-new-run-in'
    : isThemePicker
      ? 'command-palette-theme'
      : 'command-palette';

  const inputPlaceholder = isNewRunPicker
    ? 'New run in…'
    : isThemePicker
      ? 'Choose a theme…'
      : 'Search runs, repositories, or commands (type > for actions)…';

  const footerActionLabel = isNewRunPicker
    ? 'New run'
    : isThemePicker
      ? 'Apply'
      : activeItem?.isSubmenu
        ? 'Open'
        : 'Select';

  return (
    <div
      className="animate-fade-in fixed inset-0 z-50 flex items-start justify-center bg-[var(--bg-overlay)] px-4 pt-[max(4vh,1rem)] backdrop-blur-[3px] sm:pt-[min(20vh,calc(88vh-26rem))]"
      onMouseDown={(event) => {
        if (event.target === event.currentTarget) onClose();
      }}
    >
      <div
        role="dialog"
        aria-modal="true"
        aria-label={dialogAriaLabel}
        data-testid={dialogTestId}
        onKeyDown={onKeyDown}
        className="animate-pop-in dropdown-glass flex max-h-[min(34rem,78vh)] w-full max-w-xl flex-col overflow-hidden rounded-2xl text-fg shadow-[var(--shadow-pop)]"
      >
        {/* Borderless CommandInput (matches T3 Code ui/command.tsx: no hard divider, no redundant esc pill) */}
        <div
          data-slot="command-input"
          className="flex h-12 shrink-0 items-center gap-2.5 px-3.5"
        >
          {canGoBackToRoot ? (
            <button
              type="button"
              aria-label="Back to command palette"
              onClick={returnToRoot}
              className="grid size-6 shrink-0 cursor-pointer place-items-center rounded-md text-fg-muted transition-colors hover:bg-sidebar-row-hover hover:text-fg"
            >
              <ArrowLeft size={14} aria-hidden="true" />
            </button>
          ) : isNewRunPicker ? (
            <SquarePen size={15} className="shrink-0 text-fg-muted" aria-hidden="true" />
          ) : isThemePicker ? (
            <Palette size={15} className="shrink-0 text-fg-muted" aria-hidden="true" />
          ) : (
            <Search size={15} className="shrink-0 text-fg-muted" aria-hidden="true" />
          )}
          <input
            ref={inputRef}
            type="text"
            role="combobox"
            aria-expanded="true"
            aria-controls={listId}
            aria-autocomplete="list"
            aria-activedescendant={activeItem ? optionId(activeItem) : undefined}
            aria-label={
              isNewRunPicker
                ? 'Choose repository for new run'
                : isThemePicker
                  ? 'Filter themes'
                  : 'Search runs, repositories, and commands'
            }
            placeholder={inputPlaceholder}
            value={query}
            onChange={(event) => {
              setQuery(event.target.value);
              setActiveIndex(0);
            }}
            spellCheck={false}
            autoComplete="off"
            className="h-full min-w-0 flex-1 bg-transparent text-[14px] text-fg outline-none placeholder:text-fg-muted focus-visible:outline-none"
          />
        </div>

        {/* Recessed CommandPanel (subtle inner panel recess matching T3 Code CommandPanel) */}
        <div
          data-slot="command-panel"
          className="mx-1.5 mb-1.5 flex min-h-0 flex-1 flex-col overflow-hidden rounded-xl bg-fg/[0.025] ring-1 ring-inset ring-fg/[0.06]"
        >
          <div
            ref={listRef}
            id={listId}
            role="listbox"
            aria-label={
              isNewRunPicker ? 'Repositories' : isThemePicker ? 'Themes' : 'Results'
            }
            className="min-h-0 flex-1 overflow-y-auto p-1.5"
          >
            {filtered.length === 0 && (
              <div className="px-3 py-10 text-center text-sm text-fg-muted">
                {isNewRunPicker ? (
                  <>
                    No matching repositories for{' '}
                    <span className="text-fg-secondary">“{normalizedQuery}”</span>
                  </>
                ) : isActionsOnly ? (
                  <>
                    No matching actions for{' '}
                    <span className="text-fg-secondary">“{normalizedQuery}”</span>
                  </>
                ) : (
                  <>
                    No matching commands, repositories, or runs for{' '}
                    <span className="text-fg-secondary">“{normalizedQuery}”</span>
                  </>
                )}
              </div>
            )}
            {filtered.map((item, index) => {
              const header = item.group !== lastGroup ? item.group : null;
              lastGroup = item.group;
              const selected = index === safeIndex;
              const handlePinClick = (event: MouseEvent) => {
                event.preventDefault();
                event.stopPropagation();
                item.pin?.onToggle();
              };
              return (
                <Fragment key={item.id}>
                  {header && (
                    <div
                      role="presentation"
                      data-slot="command-group-label"
                      className="px-2 pb-1 pt-2 text-[11px] font-medium text-fg-muted first:pt-1"
                    >
                      {header}
                    </div>
                  )}
                  <div
                    id={optionId(item)}
                    role="option"
                    aria-selected={selected}
                    data-palette-id={item.id}
                    onMouseMove={() => {
                      if (!selected) setActiveIndex(index);
                    }}
                    onMouseDown={(event) => event.preventDefault()}
                    onClick={item.run}
                    className={`group/palette-row flex min-h-9 cursor-pointer items-center gap-2.5 rounded-lg px-2 py-1.5 text-sm transition-colors ${
                      selected
                        ? 'bg-sidebar-row-active text-fg'
                        : 'text-fg-secondary hover:bg-sidebar-row-hover'
                    }`}
                  >
                    <span
                      className={`grid size-4 shrink-0 place-items-center ${
                        selected ? 'text-fg' : 'text-fg-muted'
                      }`}
                    >
                      {item.icon}
                    </span>
                    <span className="flex min-w-0 flex-1 flex-col gap-0.5">
                      <span className="flex min-w-0 items-baseline gap-2">
                        <span className={`truncate ${selected ? 'font-medium text-fg' : 'text-fg'}`}>
                          {item.label}
                        </span>
                        {item.hint && (
                          <span className="min-w-0 max-w-[45%] shrink-0 truncate text-xs text-fg-muted/75">
                            {item.hint}
                          </span>
                        )}
                      </span>
                      {item.excerpt && <HighlightedExcerpt excerpt={item.excerpt} />}
                    </span>
                    {item.checked && <Check size={14} className="shrink-0 text-fg" aria-hidden="true" />}
                    {item.pin && (
                      <button
                        type="button"
                        aria-label={item.pin.pinned ? `Unpin ${item.pin.repo}` : `Pin ${item.pin.repo}`}
                        title={item.pin.pinned ? 'Unpin repository' : 'Pin repository'}
                        onMouseDown={(event) => event.preventDefault()}
                        onClick={handlePinClick}
                        className={`grid size-6 shrink-0 cursor-pointer place-items-center rounded-md transition-opacity hover:bg-hover hover:text-fg ${
                          item.pin.pinned
                            ? 'text-fg-muted opacity-100'
                            : 'text-fg-muted opacity-0 group-hover/palette-row:opacity-100'
                        }`}
                      >
                        {item.pin.pinned ? <PinOff size={12} /> : <Pin size={12} />}
                      </button>
                    )}
                    {item.trailing}
                    {item.isSubmenu ? (
                      <ChevronRight size={14} className="shrink-0 text-fg-muted" aria-hidden="true" />
                    ) : (
                      selected && !isNewRunPicker && !isThemePicker && (
                        <CornerDownLeft size={12} className="shrink-0 text-fg-muted" aria-hidden="true" />
                      )
                    )}
                  </div>
                </Fragment>
              );
            })}
          </div>
        </div>

        {/* CommandFooter (T3 Code ui/command.tsx recessed footer, single Esc hint here) */}
        <div
          data-slot="command-footer"
          className="flex h-9 shrink-0 items-center gap-3.5 border-t border-fg/[0.07] bg-fg/[0.025] px-3.5 text-[11px] text-fg-muted"
        >
          <span className="inline-flex items-center gap-1">
            <span className="kbd">
              <ArrowUp size={10} />
            </span>
            <span className="kbd">
              <ArrowDown size={10} />
            </span>
            <span>Navigate</span>
          </span>
          <span className="inline-flex items-center gap-1">
            <span className="kbd">Enter</span>
            <span>{footerActionLabel}</span>
          </span>
          {canGoBackToRoot && (
            <span className="inline-flex items-center gap-1">
              <span className="kbd">Backspace</span>
              <span>Back</span>
            </span>
          )}
          <span className="inline-flex items-center gap-1">
            <span className="kbd">Esc</span>
            <span>{canGoBackToRoot ? 'Back' : 'Close'}</span>
          </span>
          {isNewRunPicker && (
            <span className="ml-auto hidden items-center gap-1 sm:inline-flex">
              <span className="kbd">1–9</span>
              <span>Quick open</span>
            </span>
          )}
        </div>
      </div>
    </div>
  );
}
