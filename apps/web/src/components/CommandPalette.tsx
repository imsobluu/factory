import {
  ChartNoAxesColumn, CornerDownLeft, FlaskConical, Layers, Monitor, Moon, Plus, RotateCw, Search, Server, Settings, Sun,
} from 'lucide-react';
import { useEffect, useId, useMemo, useRef, useState } from 'react';
import type { KeyboardEvent, ReactNode } from 'react';
import { formatRelativeTime, shortId, statusMeta } from '../lib/format';
import type { ThemePreference } from '../lib/theme';
import { useFactory } from '../store/FactoryContext';
import type { ActiveView, RunSummary } from '../types/factory';

export interface CommandPaletteProps {
  open: boolean;
  onClose: () => void;
  onSelectRun: (id: string) => void;
  onChangeView: (v: ActiveView) => void;
  onOpenNewRun: () => void;
  onOpenSettings: () => void;
  theme: ThemePreference;
  onChangeTheme: (theme: ThemePreference) => void;
}

interface PaletteItem {
  id: string;
  group: 'Actions' | 'Runs';
  label: string;
  hint?: string;
  keywords: string;
  icon: ReactNode;
  trailing?: ReactNode;
  run: () => void;
}

const MAX_RUN_RESULTS = 50;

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

export function CommandPalette(props: CommandPaletteProps) {
  if (!props.open) return null;
  // Mounted fresh on every open, so query/selection reset naturally.
  return <PaletteDialog {...props} />;
}

function PaletteDialog({
  onClose,
  onSelectRun,
  onChangeView,
  onOpenNewRun,
  onOpenSettings,
  theme,
  onChangeTheme,
}: CommandPaletteProps) {
  const { runs, demoMode, setDemoMode, refresh } = useFactory();
  const [query, setQuery] = useState('');
  const [activeIndex, setActiveIndex] = useState(0);
  const inputRef = useRef<HTMLInputElement>(null);
  const listRef = useRef<HTMLDivElement>(null);
  const baseId = useId();
  const listId = `${baseId}-list`;

  // Focus the input on open; restore previous focus on close.
  useEffect(() => {
    const previous = document.activeElement instanceof HTMLElement ? document.activeElement : null;
    inputRef.current?.focus();
    return () => previous?.focus?.();
  }, []);

  const items = useMemo<PaletteItem[]>(() => {
    const act = (fn: () => void) => () => {
      onClose();
      fn();
    };
    const actions: PaletteItem[] = [
      {
        id: 'new-run', group: 'Actions', label: 'New Run', hint: 'Start a blueprint run',
        keywords: 'new run create start enqueue task', icon: <Plus size={14} />,
        trailing: <span className="kbd">⌘N</span>, run: act(onOpenNewRun),
      },
      {
        id: 'view-fleet', group: 'Actions', label: 'Go to Fleet', hint: 'Workers & capacity',
        keywords: 'fleet workers nodes capacity go view', icon: <Server size={14} />,
        trailing: <span className="kbd">2</span>, run: act(() => onChangeView('fleet')),
      },
      {
        id: 'view-compaction', group: 'Actions', label: 'Go to Compaction', hint: 'Recurring BLOCK findings',
        keywords: 'compaction compact findings recurring block go view', icon: <Layers size={14} />,
        trailing: <span className="kbd">3</span>, run: act(() => onChangeView('compaction')),
      },
      {
        id: 'view-usage', group: 'Actions', label: 'Go to Usage', hint: 'Fleet spend & tokens',
        keywords: 'usage spend cost cache tokens go view', icon: <ChartNoAxesColumn size={14} />,
        trailing: <span className="kbd">4</span>, run: act(() => onChangeView('usage')),
      },
      {
        id: 'view-config', group: 'Actions', label: 'Go to Coordinator Config', hint: 'Edit factory.toml',
        keywords: 'config toml coordinator settings', icon: <Settings size={14} />,
        run: act(() => onChangeView('config')),
      },
      {
        id: 'theme-light', group: 'Actions', label: 'Theme: Light',
        hint: theme === 'light' ? 'Current' : 'Switch to light mode',
        keywords: 'theme appearance light mode bright', icon: <Sun size={14} />,
        run: act(() => onChangeTheme('light')),
      },
      {
        id: 'theme-dark', group: 'Actions', label: 'Theme: Dark',
        hint: theme === 'dark' ? 'Current' : 'Switch to dark mode',
        keywords: 'theme appearance dark mode black', icon: <Moon size={14} />,
        run: act(() => onChangeTheme('dark')),
      },
      {
        id: 'theme-system', group: 'Actions', label: 'Theme: System',
        hint: theme === 'system' ? 'Current' : 'Follow OS appearance',
        keywords: 'theme appearance system auto os', icon: <Monitor size={14} />,
        run: act(() => onChangeTheme('system')),
      },
      {
        id: 'toggle-demo', group: 'Actions', label: demoMode ? 'Exit Demo Mode' : 'Enter Demo Mode',
        hint: demoMode ? 'Back to live coordinator' : 'Explore with sample data',
        keywords: 'demo mode toggle sample data', icon: <FlaskConical size={14} />,
        run: act(() => setDemoMode(!demoMode)),
      },
      {
        id: 'settings', group: 'Actions', label: 'Settings', hint: 'Token, theme & coordinator',
        keywords: 'settings preferences token auth coordinator url theme', icon: <Settings size={14} />,
        run: act(onOpenSettings),
      },
      {
        id: 'refresh', group: 'Actions', label: 'Refresh', hint: 'Reload coordinator data',
        keywords: 'refresh reload sync', icon: <RotateCw size={14} />,
        trailing: <span className="kbd">R</span>, run: act(refresh),
      },
    ];
    const runItems: PaletteItem[] = runs.map((run) => {
      const meta = statusMeta(run.status);
      return {
        id: `run:${run.run_id}`,
        group: 'Runs',
        label: runLabel(run),
        hint: [run.repo, run.branch].filter(Boolean).join(' / '),
        keywords: [run.run_id, run.repo, run.branch, run.task, run.blueprint, run.issue, meta.label, run.phase]
          .filter((part) => part !== null && part !== undefined)
          .join(' '),
        icon: <span className={`dot ${runDotClass(run.status)}`} aria-label={meta.label} role="img" />,
        trailing: (
          <span className="flex items-center gap-2 text-[11px] text-fg-faint">
            <span className="metric">{shortId(run.run_id)}</span>
            <span className="tnum w-12 text-right">{formatRelativeTime(run.updated_at ?? run.created_at)}</span>
          </span>
        ),
        run: act(() => onSelectRun(run.run_id)),
      };
    });
    return [...actions, ...runItems];
  }, [runs, demoMode, setDemoMode, refresh, onClose, onSelectRun, onChangeView, onOpenNewRun, onOpenSettings, theme, onChangeTheme]);

  const filtered = useMemo(() => {
    const tokens = query.trim().toLowerCase().split(/\s+/).filter(Boolean);
    const result: PaletteItem[] = [];
    let runCount = 0;
    for (const item of items) {
      const haystack = `${item.label} ${item.hint ?? ''} ${item.keywords}`.toLowerCase();
      if (tokens.length && !matches(haystack, tokens)) continue;
      if (item.group === 'Runs') {
        if (runCount >= MAX_RUN_RESULTS) continue;
        runCount += 1;
      }
      result.push(item);
    }
    return result;
  }, [items, query]);

  const safeIndex = filtered.length ? Math.min(activeIndex, filtered.length - 1) : -1;
  const activeItem = safeIndex >= 0 ? filtered[safeIndex] : undefined;
  const optionId = (item: PaletteItem) => `${baseId}-opt-${item.id.replace(/[^a-zA-Z0-9_-]/g, '_')}`;

  useEffect(() => {
    if (!activeItem) return;
    const node = listRef.current?.querySelector<HTMLElement>(`[data-palette-id="${CSS.escape(activeItem.id)}"]`);
    node?.scrollIntoView({ block: 'nearest' });
  }, [activeItem]);

  function onKeyDown(event: KeyboardEvent<HTMLDivElement>) {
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
        onClose();
        break;
      case 'Tab':
        // Keep focus inside the palette.
        event.preventDefault();
        inputRef.current?.focus();
        break;
      default:
        break;
    }
  }

  let lastGroup: PaletteItem['group'] | null = null;

  return (
    <div
      className="animate-fade-in fixed inset-0 z-50 flex items-start justify-center bg-[var(--bg-overlay)] px-4 pt-[14vh] backdrop-blur-[3px]"
      onMouseDown={(event) => {
        if (event.target === event.currentTarget) onClose();
      }}
    >
      <div
        role="dialog"
        aria-modal="true"
        aria-label="Command palette"
        onKeyDown={onKeyDown}
        className="animate-pop-in surface-glass flex max-h-[min(560px,70vh)] w-full max-w-[600px] flex-col overflow-hidden rounded-[var(--radius-lg)] border border-line shadow-[var(--shadow-pop)]"
      >
        <div className="flex h-12 shrink-0 items-center gap-2.5 border-b border-line-subtle px-4">
          <Search size={15} className="shrink-0 text-fg-muted" aria-hidden="true" />
          <input
            ref={inputRef}
            type="text"
            role="combobox"
            aria-expanded="true"
            aria-controls={listId}
            aria-autocomplete="list"
            aria-activedescendant={activeItem ? optionId(activeItem) : undefined}
            aria-label="Search runs and commands"
            placeholder="Search runs by repo, branch, task, ID — or type a command…"
            value={query}
            onChange={(event) => {
              setQuery(event.target.value);
              setActiveIndex(0);
            }}
            spellCheck={false}
            autoComplete="off"
            className="h-full min-w-0 flex-1 bg-transparent text-[14px] text-fg outline-none placeholder:text-fg-muted focus-visible:outline-none"
          />
          <span className="kbd">esc</span>
        </div>

        <div ref={listRef} id={listId} role="listbox" aria-label="Results" className="min-h-0 flex-1 overflow-y-auto p-1.5">
          {filtered.length === 0 && (
            <div className="px-3 py-10 text-center text-[13px] text-fg-muted">
              No results for <span className="text-fg-secondary">“{query.trim()}”</span>
            </div>
          )}
          {filtered.map((item, index) => {
            const header = item.group !== lastGroup ? item.group : null;
            lastGroup = item.group;
            const selected = index === safeIndex;
            return (
              <div key={item.id} role="presentation">
                {header && (
                  <div role="presentation" className="px-2.5 pb-1 pt-2.5 text-[10.5px] font-medium uppercase tracking-[0.06em] text-fg-faint first:pt-1">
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
                  className={`flex h-9 cursor-pointer items-center gap-3 rounded-md px-2.5 text-[13px] transition-colors ${
                    selected ? 'bg-elevated text-fg' : 'text-fg-secondary'
                  }`}
                >
                  <span className={`grid w-4 shrink-0 place-items-center ${selected ? 'text-fg' : 'text-fg-muted'}`}>
                    {item.icon}
                  </span>
                  <span className="min-w-0 flex-1 truncate">
                    <span className={selected ? 'text-fg' : 'text-fg-secondary'}>{item.label}</span>
                    {item.hint && <span className="ml-2 text-[12px] text-fg-faint">{item.hint}</span>}
                  </span>
                  {item.trailing}
                  {selected && <CornerDownLeft size={12} className="shrink-0 text-fg-muted" aria-hidden="true" />}
                </div>
              </div>
            );
          })}
        </div>

        <div className="flex h-9 shrink-0 items-center gap-4 border-t border-line-subtle px-4 text-[11px] text-fg-faint">
          <span className="flex items-center gap-1.5"><span className="kbd">↑</span><span className="kbd">↓</span> navigate</span>
          <span className="flex items-center gap-1.5"><span className="kbd">↵</span> select</span>
          <span className="flex items-center gap-1.5"><span className="kbd">esc</span> close</span>
          <span className="ml-auto tnum">{runs.length} runs</span>
        </div>
      </div>
    </div>
  );
}
