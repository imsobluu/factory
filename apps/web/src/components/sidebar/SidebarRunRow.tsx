// Run row cards, slim settled/snoozed rows, project folder headers, collapsible section headers,
// drag boundaries, jump hint badges, inline rename, search result rows, and interactive hover cards
// adapted from pingdotgg/t3code (MIT):
// SidebarThreadRow.tsx, ThreadHoverCard.tsx, SidebarProjectFolderHeader.tsx,
// SidebarListMarkers.tsx, collapsible-section-header.tsx.
import {
  AlarmClock,
  AlarmClockOff,
  Check,
  ChevronDown,
  CircleAlert,
  CircleCheck,
  CircleDashed,
  CircleDot,
  CircleDotDashed,
  Clock,
  ExternalLink,
  GitBranch,
  GitPullRequest,
  Laptop,
  Monitor,
  Pin,
  PinOff,
  Plus,
  Server,
  Undo2,
} from 'lucide-react';
import { useEffect, useLayoutEffect, useRef, useState } from 'react';
import type { DragEvent, KeyboardEvent, MouseEvent, ReactNode } from 'react';
import {
  formatCompactQuotaWait,
  formatDurationMs,
  formatRelativeTime,
  formatUsd,
  parseTimestampMs,
  runQuotaWaitLabel,
  shortId,
  statusMeta,
} from '../../lib/format';
import { safeUrl } from '../../lib/safeUrl';
import type { RunSummary, Worker } from '../../types/factory';
import { ProviderIcon } from '../ProviderIcon';
import { ProjectMonogram } from './ProjectMonogram';

export type SidebarRowVariant = 'card' | 'slim' | 'folder';

export function runTitle(run: RunSummary, customTitle?: string | null): string {
  const custom = typeof customTitle === 'string' ? customTitle.trim() : '';
  if (custom) return custom;
  const task = typeof run.task === 'string' ? run.task.trim() : '';
  if (task) return task.split('\n')[0];
  if (run.issue !== null && run.issue !== undefined && run.issue !== '') return `Issue #${run.issue}`;
  return run.branch || run.run_id;
}

export function runTimestampMs(run: RunSummary): number {
  return parseTimestampMs(run.updated_at) ?? parseTimestampMs(run.created_at) ?? 0;
}

export function compactRelativeTime(timestamp: number | string | null | undefined): string {
  const label = formatRelativeTime(timestamp);
  if (label === 'just now') return 'now';
  return label.replace(' ago', '');
}

export function formatSnoozeWakeLabel(wakeAtMs: number, nowMs: number): string {
  const diffMs = wakeAtMs - nowMs;
  if (diffMs <= 60_000) return '<1m';
  if (diffMs < 3_600_000) return `${Math.ceil(diffMs / 60_000)}m`;
  if (diffMs < 18 * 3_600_000) {
    return new Date(wakeAtMs).toLocaleTimeString(undefined, { hour: 'numeric', minute: '2-digit' });
  }
  return new Date(wakeAtMs).toLocaleDateString(undefined, { weekday: 'short', hour: 'numeric' });
}

export function extractPrNumber(url: string | null | undefined): string | null {
  if (!url) return null;
  const match = /\/(?:pull|merge_requests)\/(\d+)/.exec(url);
  return match ? `#${match[1]}` : null;
}

/**
 * Responsive middle-truncation for long git branch names: keeps the distinguishing tail
 * visible when narrow while rendering short strings as a single unbroken node.
 */
function MiddleTruncate({
  text,
  className = '',
}: {
  readonly text: string;
  readonly className?: string;
}) {
  if (text.length <= 18) {
    return (
      <span className={`min-w-0 truncate ${className}`} title={text}>
        {text}
      </span>
    );
  }
  const tailLen = Math.min(10, Math.floor(text.length / 3));
  const head = text.slice(0, text.length - tailLen);
  const tail = text.slice(text.length - tailLen);
  return (
    <span className={`inline-flex min-w-0 max-w-full items-baseline ${className}`} title={text}>
      <span className="min-w-0 truncate">{head}</span>
      <span className="shrink-0">{tail}</span>
    </span>
  );
}

function WorkerMachineIcon({
  worker,
  className = 'size-3 shrink-0',
}: {
  readonly worker: Worker | null;
  readonly className?: string;
}) {
  const os = (worker?.os ?? '').toLowerCase();
  if (os.includes('mac') || os.includes('darwin')) {
    return <Laptop className={className} aria-hidden="true" />;
  }
  if (os.includes('win')) {
    return <Monitor className={className} aria-hidden="true" />;
  }
  return <Server className={className} aria-hidden="true" />;
}

interface TopStatusBadge {
  readonly kind: 'working' | 'queued' | 'quota' | 'failed' | 'done' | 'woke';
  readonly label: string;
  readonly className: string;
}

function resolveTopStatus(
  run: RunSummary,
  isUnseen: boolean,
  isWoke: boolean,
  isQuotaWaiting: boolean,
): TopStatusBadge | null {
  const meta = statusMeta(run.status);
  if (meta.key === 'running') {
    return { kind: 'working', label: 'Working', className: 'text-running' };
  }
  if (meta.key === 'queued') {
    if (isQuotaWaiting) {
      return { kind: 'quota', label: 'Quota', className: 'text-queued' };
    }
    return { kind: 'queued', label: 'Queued', className: 'text-queued' };
  }
  if (meta.group === 'block' || meta.cls === 'badge-fail') {
    return {
      kind: 'failed',
      label: meta.group === 'block' ? 'Blocked' : 'Failed',
      className: 'text-block',
    };
  }
  if (isWoke) {
    return { kind: 'woke', label: 'Woke', className: 'text-queued' };
  }
  if (meta.group === 'pass' && isUnseen) {
    return { kind: 'done', label: 'Done', className: 'text-pass' };
  }
  return null;
}

function TopStatusGlyph({ kind, className }: { readonly kind: TopStatusBadge['kind']; readonly className: string }) {
  switch (kind) {
    case 'working':
      return <CircleDashed className={`shrink-0 ${className}`} aria-hidden="true" />;
    case 'queued':
      return <CircleDotDashed className={`shrink-0 ${className}`} aria-hidden="true" />;
    case 'quota':
      return <Clock className={`shrink-0 ${className}`} aria-hidden="true" />;
    case 'failed':
      return <CircleAlert className={`shrink-0 ${className}`} aria-hidden="true" />;
    case 'done':
      return <CircleCheck className={`shrink-0 ${className}`} aria-hidden="true" />;
    case 'woke':
      return <AlarmClock className={`shrink-0 ${className}`} aria-hidden="true" />;
  }
}

export function JumpHintBadge({ label }: { readonly label: string }) {
  return (
    <span
      data-testid="sidebar-jump-hint"
      data-jump-hint="true"
      aria-hidden="true"
      className="kbd pointer-events-none shrink-0 bg-elevated! font-mono text-[10px]! text-fg!"
    >
      {label}
    </span>
  );
}

/** T3 Code SidebarDragBoundary: non-shifting hairline labeled divider shown while dragging rows between sections. */
export function SidebarDragBoundary({
  label,
  visible,
  isDropTarget,
  onDragOver,
  onDrop,
}: {
  readonly label: string;
  readonly visible: boolean;
  readonly isDropTarget: boolean;
  readonly onDragOver?: (event: DragEvent<HTMLLIElement>) => void;
  readonly onDrop?: (event: DragEvent<HTMLLIElement>) => void;
}) {
  if (!visible) return null;
  return (
    <li
      data-testid={`sidebar-drag-boundary-${label.toLowerCase()}`}
      onDragOver={onDragOver}
      onDrop={onDrop}
      className="relative z-20 h-0 list-none overflow-visible"
    >
      <div className="pointer-events-auto absolute inset-x-0.5 -top-3 flex h-6 items-center gap-2 rounded bg-sidebar/90 px-2 backdrop-blur-xs">
        <span
          className={`shrink-0 text-xs font-medium ${
            isDropTarget ? 'text-fg' : 'text-sidebar-fg/70'
          }`}
        >
          {label}
        </span>
        <span
          aria-hidden="true"
          className={`h-px flex-1 transition-colors ${
            isDropTarget ? 'bg-fg/60' : 'bg-sidebar-fg/20'
          }`}
        />
      </div>
    </li>
  );
}

/** T3 Code SidebarSectionPlaceholder: dashed drop hint when dragging into an empty section. */
export function SidebarSectionPlaceholder({
  label,
  isDropTarget,
  onDragOver,
  onDrop,
}: {
  readonly label: string;
  readonly isDropTarget: boolean;
  readonly onDragOver?: (event: DragEvent<HTMLLIElement>) => void;
  readonly onDrop?: (event: DragEvent<HTMLLIElement>) => void;
}) {
  return (
    <li
      data-testid={`sidebar-drop-placeholder-${label.toLowerCase()}`}
      onDragOver={onDragOver}
      onDrop={onDrop}
      className="mx-0.5 my-0.5 list-none"
    >
      <div
        className={`flex h-9 items-center justify-center rounded-md border border-dashed text-xs transition-colors ${
          isDropTarget
            ? 'border-fg/50 bg-sidebar-row-active text-fg'
            : 'border-sidebar-fg/25 text-sidebar-fg/70'
        }`}
      >
        {label}
      </div>
    </li>
  );
}

export function CollapsibleSectionHeader({
  children,
  expanded,
  count,
  dragging = false,
  isDropTarget = false,
  className = '',
  onToggle,
  onDragOver,
  onDrop,
}: {
  readonly children: ReactNode;
  readonly expanded: boolean;
  readonly count: number;
  readonly dragging?: boolean;
  readonly isDropTarget?: boolean;
  readonly className?: string;
  readonly onToggle: () => void;
  readonly onDragOver?: (event: DragEvent<HTMLLIElement>) => void;
  readonly onDrop?: (event: DragEvent<HTMLLIElement>) => void;
}) {
  return (
    <li
      onDragOver={onDragOver}
      onDrop={onDrop}
      className={`relative mx-0.5 min-h-8 list-none ${className}`}
    >
      <button
        type="button"
        data-sidebar-row="true"
        aria-expanded={expanded}
        onClick={onToggle}
        className={`flex h-8 w-full cursor-pointer items-center gap-2 rounded-md px-2 text-left text-xs font-medium transition-colors outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-[var(--focus-ring)] ${
          isDropTarget
            ? 'text-fg'
            : dragging
              ? 'text-sidebar-fg/85 hover:text-sidebar-fg'
              : 'text-sidebar-muted hover:text-sidebar-fg'
        }`}
      >
        <span className="min-w-0 truncate">{children}</span>
        <span aria-hidden="true" className="invisible h-px min-w-2 flex-1 bg-sidebar-border/50" />
        <span className="tnum font-normal">{count}</span>
        <ChevronDown
          aria-hidden="true"
          className={`size-3 shrink-0 transition-transform ${expanded ? '' : '-rotate-90'}`}
        />
      </button>
    </li>
  );
}

export function SidebarProjectFolderHeader({
  repo,
  collapsed,
  hiddenCount,
  hiddenDotClass,
  sectionId,
  onToggle,
  onNewRun,
  onContextMenu,
  onKeyboardContextMenu,
}: {
  readonly repo: string;
  readonly collapsed: boolean;
  readonly hiddenCount: number;
  readonly hiddenDotClass: string | null;
  readonly sectionId: string;
  readonly onToggle: () => void;
  readonly onNewRun: () => void;
  readonly onContextMenu?: (event: MouseEvent<HTMLButtonElement>) => void;
  readonly onKeyboardContextMenu?: (coords: { x: number; y: number }) => void;
}) {
  const hasCount = collapsed && hiddenCount > 0;
  return (
    <li
      data-testid="sidebar-project-folder"
      className="group/project-folder relative mt-2 list-none first:mt-0"
    >
      <button
        type="button"
        data-sidebar-row="true"
        aria-expanded={!collapsed}
        aria-controls={sectionId}
        onClick={onToggle}
        onContextMenu={onContextMenu}
        onKeyDown={(event) => {
          if (
            onKeyboardContextMenu &&
            ((event.shiftKey && event.key === 'F10') || event.key === 'ContextMenu')
          ) {
            event.preventDefault();
            const rect = event.currentTarget.getBoundingClientRect();
            onKeyboardContextMenu({
              x: rect.left + Math.min(rect.width / 2, 120),
              y: rect.bottom,
            });
          }
        }}
        className="flex h-8 w-full cursor-pointer items-center gap-2.5 rounded-[var(--control-radius)] px-[var(--sidebar-row-content-inset)] text-left outline-none transition-colors hover:bg-sidebar-row-hover focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-[var(--focus-ring)]"
      >
        <ProjectMonogram name={repo} className="size-4 shrink-0" />
        <span className="min-w-0 flex-1 truncate text-sm font-medium text-sidebar-fg/90">
          {repo}
        </span>
        {hiddenDotClass && (
          <span className={`size-1.5 shrink-0 rounded-full ${hiddenDotClass}`} aria-hidden="true" />
        )}
        <span
          className={`flex min-w-0 shrink-0 justify-end group-hover/project-folder:min-w-4 ${
            hasCount ? '' : '-ml-2.5 group-hover/project-folder:ml-0'
          }`}
        >
          {hasCount && (
            <span className="tnum text-xs text-sidebar-muted group-hover/project-folder:invisible">
              {hiddenCount}
            </span>
          )}
        </span>
        <ChevronDown
          aria-hidden="true"
          className={`size-3 shrink-0 text-sidebar-muted transition-transform ${
            collapsed ? '-rotate-90' : ''
          }`}
        />
      </button>
      <span className="absolute inset-y-0 right-6 flex items-center opacity-0 transition-opacity focus-within:opacity-100 group-hover/project-folder:opacity-100">
        <button
          type="button"
          aria-label={`New run in ${repo}`}
          title={`New run in ${repo}`}
          onClick={(event) => {
            event.stopPropagation();
            onNewRun();
          }}
          className="grid size-6 place-items-center rounded-md text-sidebar-muted transition-colors hover:bg-sidebar-row-active hover:text-sidebar-fg"
        >
          <Plus className="size-3.5" aria-hidden="true" />
        </button>
      </span>
    </li>
  );
}

function InlineRenameInput({
  value,
  onChange,
  onCommit,
  onCancel,
}: {
  readonly value: string;
  readonly onChange: (next: string) => void;
  readonly onCommit: () => void;
  readonly onCancel: () => void;
}) {
  const inputRef = useRef<HTMLInputElement | null>(null);
  const settledRef = useRef(false);

  useEffect(() => {
    const el = inputRef.current;
    if (!el) return;
    el.focus();
    el.select();
  }, []);

  function commitOnce() {
    if (settledRef.current) return;
    settledRef.current = true;
    onCommit();
  }

  function cancelOnce() {
    if (settledRef.current) return;
    settledRef.current = true;
    onCancel();
  }

  function handleKeyDown(event: KeyboardEvent<HTMLInputElement>) {
    event.stopPropagation();
    if (event.nativeEvent.isComposing || event.keyCode === 229) return;
    if (event.key === 'Enter') {
      event.preventDefault();
      commitOnce();
    } else if (event.key === 'Escape') {
      event.preventDefault();
      cancelOnce();
    }
  }

  return (
    <input
      ref={inputRef}
      type="text"
      aria-label="Rename run"
      data-testid="sidebar-rename-input"
      value={value}
      onChange={(event) => onChange(event.target.value)}
      onKeyDown={handleKeyDown}
      onBlur={commitOnce}
      onClick={(event) => event.stopPropagation()}
      onDoubleClick={(event) => event.stopPropagation()}
      className="h-5 min-w-0 flex-1 rounded bg-input px-1 text-sm font-medium text-fg outline-none ring-1 ring-inset ring-[var(--focus-ring)]"
    />
  );
}

export function SidebarRunRow({
  run,
  customTitle,
  worker,
  variant,
  isActive,
  isPinned,
  isSettled,
  isSnoozed = false,
  snoozeWakeLabel = null,
  isWoke = false,
  isUnseen,
  isRenaming = false,
  renamingValue = '',
  jumpLabel = null,
  draggable = false,
  isDragging = false,
  isDropOver = false,
  dropIndicator = null,
  nowMs,
  onSelect,
  onTogglePin,
  onSettle,
  onUnsettle,
  onSnoozeQuick,
  onWake,
  onDismissWoke,
  onStartRename,
  onRenameChange,
  onCommitRename,
  onCancelRename,
  onContextMenu,
  onKeyboardContextMenu,
  onDragStart,
  onDragOver,
  onDragEnd,
  onDrop,
  onHoverStart,
  onHoverEnd,
}: {
  readonly run: RunSummary;
  readonly customTitle?: string | null;
  readonly worker: Worker | null;
  readonly variant: SidebarRowVariant;
  readonly isActive: boolean;
  readonly isPinned: boolean;
  readonly isSettled: boolean;
  readonly isSnoozed?: boolean;
  readonly snoozeWakeLabel?: string | null;
  readonly isWoke?: boolean;
  readonly isUnseen: boolean;
  readonly isRenaming?: boolean;
  readonly renamingValue?: string;
  readonly jumpLabel?: string | null;
  readonly draggable?: boolean;
  readonly isDragging?: boolean;
  readonly isDropOver?: boolean;
  readonly dropIndicator?: 'before' | 'after' | null;
  readonly nowMs: number;
  readonly onSelect: (runId: string) => void;
  readonly onTogglePin: (runId: string) => void;
  readonly onSettle: (runId: string) => void;
  readonly onUnsettle: (runId: string) => void;
  readonly onSnoozeQuick?: (runId: string) => void;
  readonly onWake?: (runId: string) => void;
  readonly onDismissWoke?: (runId: string) => void;
  readonly onStartRename?: (runId: string, currentTitle: string) => void;
  readonly onRenameChange?: (value: string) => void;
  readonly onCommitRename?: () => void;
  readonly onCancelRename?: () => void;
  readonly onContextMenu?: (run: RunSummary, event: MouseEvent<HTMLElement>) => void;
  readonly onKeyboardContextMenu?: (run: RunSummary, coords: { x: number; y: number }) => void;
  readonly onDragStart?: (event: DragEvent<HTMLLIElement>) => void;
  readonly onDragOver?: (event: DragEvent<HTMLLIElement>) => void;
  readonly onDragEnd?: () => void;
  readonly onDrop?: (event: DragEvent<HTMLLIElement>) => void;
  readonly onHoverStart: (run: RunSummary, element: HTMLElement) => void;
  readonly onHoverEnd: () => void;
}) {
  const title = runTitle(run, customTitle);
  const meta = statusMeta(run.status);
  const nowSec = Math.floor(nowMs / 1000);
  const quotaWait = runQuotaWaitLabel(run, nowSec);
  const quotaCompact = quotaWait ? formatCompactQuotaWait(run.retry_after, nowSec) : null;
  const topStatus = resolveTopStatus(run, isUnseen, isWoke, Boolean(quotaWait));
  const startedMs = parseTimestampMs(run.created_at);
  const elapsedLabel =
    meta.key === 'running' && startedMs && nowMs >= startedMs
      ? formatDurationMs(nowMs - startedMs)
      : null;
  const branch = run.branch ?? run.proof_packet?.branch ?? null;
  const prNumber = extractPrNumber(run.proof_packet?.pr_url);
  const issueLabel =
    run.issue !== null && run.issue !== undefined && String(run.issue).trim() !== ''
      ? `#${String(run.issue).replace(/^#/, '')}`
      : null;
  const workerLabel = worker?.label || run.assigned_worker_id || run.worker_id || null;
  const canSettle = !meta.isActive;
  const timeText = compactRelativeTime(run.updated_at ?? run.created_at);

  function handleActivate() {
    if (isRenaming) return;
    onHoverEnd();
    onSelect(run.run_id);
  }

  function handleDoubleClick(event: MouseEvent) {
    if (!onStartRename || isRenaming) return;
    if (event.metaKey || event.ctrlKey || event.altKey || event.shiftKey) return;
    if ((event.target as HTMLElement).closest('button, a, input')) return;
    event.preventDefault();
    onHoverEnd();
    onStartRename(run.run_id, title);
  }

  function handleKeyDown(event: KeyboardEvent<HTMLDivElement>) {
    if (event.target !== event.currentTarget || isRenaming) return;
    if (
      onKeyboardContextMenu &&
      ((event.shiftKey && event.key === 'F10') || event.key === 'ContextMenu')
    ) {
      event.preventDefault();
      onHoverEnd();
      const rect = event.currentTarget.getBoundingClientRect();
      onKeyboardContextMenu(run, {
        x: rect.left + Math.min(rect.width / 2, 120),
        y: rect.bottom,
      });
      return;
    }
    if (event.key === 'F2' && onStartRename) {
      event.preventDefault();
      onHoverEnd();
      onStartRename(run.run_id, title);
      return;
    }
    if (event.key === 'Enter' || event.key === ' ') {
      event.preventDefault();
      handleActivate();
    }
  }

  function handlePinClick(event: MouseEvent) {
    event.preventDefault();
    event.stopPropagation();
    onTogglePin(run.run_id);
  }

  function handleSettleClick(event: MouseEvent) {
    event.preventDefault();
    event.stopPropagation();
    onHoverEnd();
    onSettle(run.run_id);
  }

  function handleUnsettleClick(event: MouseEvent) {
    event.preventDefault();
    event.stopPropagation();
    onHoverEnd();
    onUnsettle(run.run_id);
  }

  function handleSnoozeClick(event: MouseEvent) {
    event.preventDefault();
    event.stopPropagation();
    onHoverEnd();
    onSnoozeQuick?.(run.run_id);
  }

  function handleWakeClick(event: MouseEvent) {
    event.preventDefault();
    event.stopPropagation();
    onHoverEnd();
    onWake?.(run.run_id);
  }

  function handleDismissWokeClick(event: MouseEvent) {
    event.preventDefault();
    event.stopPropagation();
    onDismissWoke?.(run.run_id);
  }

  function handleRowContextMenu(event: MouseEvent<HTMLElement>) {
    if (!onContextMenu) return;
    event.preventDefault();
    onHoverEnd();
    onContextMenu(run, event);
  }

  const surfaceClass = `group/sidebar-row relative w-full cursor-pointer overflow-hidden rounded-md text-left outline-none select-none transition-colors focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-[var(--focus-ring)] ${
    isActive
      ? 'bg-sidebar-row-active text-sidebar-fg light:ring-1 light:ring-inset light:ring-sidebar-border/70'
      : isSettled || isSnoozed
        ? 'text-sidebar-muted/75 hover:bg-sidebar-row-hover hover:text-sidebar-fg'
        : 'bg-transparent text-sidebar-fg hover:bg-sidebar-row-hover'
  } ${isDragging ? 'opacity-50 shadow-lg' : ''} ${
    isDropOver && !dropIndicator ? 'ring-1 ring-inset ring-fg/40' : ''
  }`;

  const dropIndicatorLine = dropIndicator ? (
    <span
      aria-hidden="true"
      data-drop-indicator={dropIndicator}
      className={`pointer-events-none absolute inset-x-1 z-20 h-0.5 rounded-full bg-accent/80 ${
        dropIndicator === 'before' ? 'top-0' : 'bottom-0'
      }`}
    />
  ) : null;

  const titleNode =
    isRenaming && onRenameChange && onCommitRename && onCancelRename ? (
      <InlineRenameInput
        value={renamingValue}
        onChange={onRenameChange}
        onCommit={onCommitRename}
        onCancel={onCancelRename}
      />
    ) : (
      <span
        className={`min-w-0 flex-1 truncate text-start text-sm ${
          variant !== 'card' && (isSettled || isSnoozed) && !isActive
            ? 'font-normal text-secondary-label/75 group-hover/sidebar-row:text-sidebar-fg'
            : variant === 'card' || isActive
              ? 'font-medium text-sidebar-fg'
              : 'font-medium text-sidebar-fg/90'
        }`}
      >
        {title}
      </span>
    );

  // Slim settled/snoozed row or folder row (T3 Code lines 1783-2068)
  if (variant !== 'card') {
    const inFolder = variant === 'folder';
    return (
      <li
        draggable={draggable && !isRenaming}
        onDragStart={onDragStart}
        onDragOver={onDragOver}
        onDragEnd={onDragEnd}
        onDrop={onDrop}
        className="relative list-none"
      >
        {dropIndicatorLine}
        <div
          role="button"
          tabIndex={0}
          data-sidebar-row="true"
          data-run-id={run.run_id}
          aria-current={isActive ? 'page' : undefined}
          data-testid={
            inFolder
              ? 'sidebar-row-folder'
              : isSnoozed
                ? 'sidebar-row-snoozed'
                : 'sidebar-row-slim'
          }
          onClick={handleActivate}
          onDoubleClick={handleDoubleClick}
          onKeyDown={handleKeyDown}
          onContextMenu={handleRowContextMenu}
          onMouseEnter={(event) => {
            if (!isRenaming && !isDragging) onHoverStart(run, event.currentTarget);
          }}
          onMouseLeave={onHoverEnd}
          className={`${surfaceClass} flex h-9 items-center gap-2.5 px-2.5 ${inFolder ? 'ps-9' : ''}`}
        >
          {!inFolder && (
            <span
              className={`flex shrink-0 items-center transition-opacity ${
                isActive
                  ? ''
                  : 'opacity-45 grayscale group-hover/sidebar-row:opacity-100 group-hover/sidebar-row:grayscale-0 group-focus-within/sidebar-row:opacity-100 group-focus-within/sidebar-row:grayscale-0'
              }`}
            >
              <ProjectMonogram name={run.repo || 'unknown'} className="size-4" />
            </span>
          )}
          {titleNode}
          {isPinned && (
            <button
              type="button"
              aria-label="Unpin run"
              onClick={handlePinClick}
              className="group/unpin inline-flex shrink-0 cursor-pointer items-center rounded-sm text-sidebar-muted/70 transition-colors hover:text-sidebar-fg"
            >
              <Pin className="size-3 group-hover/unpin:hidden group-focus-visible/unpin:hidden" aria-hidden="true" />
              <PinOff className="hidden size-3 group-hover/unpin:block group-focus-visible/unpin:block" aria-hidden="true" />
            </button>
          )}
          <span className="relative ml-auto grid h-6 min-w-8 shrink-0 items-center justify-items-end [&>*]:col-start-1 [&>*]:row-start-1">
            <span
              className={`tnum inline-flex justify-end text-xs text-secondary-label transition-opacity ${
                jumpLabel
                  ? 'invisible pointer-events-none'
                  : 'group-hover/sidebar-row:pointer-events-none group-hover/sidebar-row:opacity-0'
              }`}
            >
              {isSnoozed && snoozeWakeLabel ? (
                <span className="inline-flex items-center gap-1 text-xs text-running tabular-nums">
                  <AlarmClock className="size-3 shrink-0" aria-hidden="true" />
                  <span>{snoozeWakeLabel}</span>
                </span>
              ) : inFolder && topStatus ? (
                <span
                  data-testid={topStatus.kind === 'quota' ? 'sidebar-quota-wait' : undefined}
                  title={quotaWait ? `Waiting for quota · ${quotaWait}` : undefined}
                  className={`inline-flex items-center gap-1 font-medium ${topStatus.className}`}
                >
                  <TopStatusGlyph kind={topStatus.kind} className="size-3.5" />
                  <span>{topStatus.label}</span>
                  {topStatus.kind === 'quota' && quotaCompact && (
                    <span className="tnum font-normal opacity-80">{quotaCompact}</span>
                  )}
                </span>
              ) : (
                timeText
              )}
            </span>
            {!jumpLabel && (
              isSnoozed ? (
                <button
                  type="button"
                  aria-label="Wake run now"
                  title="Wake run now"
                  onClick={handleWakeClick}
                  className="pointer-events-none -mr-1 inline-flex h-6 cursor-pointer items-center rounded-md px-1.5 text-xs text-sidebar-muted opacity-0 transition-opacity hover:text-sidebar-fg focus-visible:pointer-events-auto focus-visible:opacity-100 group-hover/sidebar-row:pointer-events-auto group-hover/sidebar-row:opacity-100"
                >
                  <AlarmClockOff className="size-3.5" />
                </button>
              ) : isSettled ? (
                <button
                  type="button"
                  aria-label="Un-settle run"
                  title="Un-settle run"
                  onClick={handleUnsettleClick}
                  className="pointer-events-none -mr-1 inline-flex h-6 cursor-pointer items-center rounded-md px-1.5 text-xs text-sidebar-muted opacity-0 transition-opacity hover:text-sidebar-fg focus-visible:pointer-events-auto focus-visible:opacity-100 group-hover/sidebar-row:pointer-events-auto group-hover/sidebar-row:opacity-100"
                >
                  <Undo2 className="size-3.5" />
                </button>
              ) : (
                <span className="pointer-events-none -mr-1 flex items-center gap-0.5 opacity-0 transition-opacity focus-within:pointer-events-auto focus-within:opacity-100 group-hover/sidebar-row:pointer-events-auto group-hover/sidebar-row:opacity-100">
                  <button
                    type="button"
                    aria-label={isPinned ? 'Unpin run' : 'Pin run'}
                    title={isPinned ? 'Unpin run' : 'Pin run'}
                    onClick={handlePinClick}
                    className="inline-flex h-6 cursor-pointer items-center rounded-md px-1 text-xs text-sidebar-muted hover:text-sidebar-fg"
                  >
                    {isPinned ? <PinOff className="size-3" /> : <Pin className="size-3" />}
                  </button>
                  {canSettle && (
                    <button
                      type="button"
                      aria-label="Settle run"
                      title="Settle run"
                      onClick={handleSettleClick}
                      className="inline-flex h-6 cursor-pointer items-center rounded-md px-1 text-xs text-sidebar-muted hover:text-sidebar-fg"
                    >
                      <Check className="size-3.5" />
                    </button>
                  )}
                </span>
              )
            )}
            {jumpLabel && <JumpHintBadge label={jumpLabel} />}
          </span>
        </div>
      </li>
    );
  }

  // Default T3 Code 3-line Card Row (SidebarThreadRow.tsx lines 2071-2260)
  return (
    <li
      draggable={draggable && !isRenaming}
      onDragStart={onDragStart}
      onDragOver={onDragOver}
      onDragEnd={onDragEnd}
      onDrop={onDrop}
      className="relative list-none py-0.5"
    >
      {dropIndicatorLine}
      <div
        role="button"
        tabIndex={0}
        data-sidebar-row="true"
        data-run-id={run.run_id}
        aria-current={isActive ? 'page' : undefined}
        data-testid="sidebar-row-card"
        onClick={handleActivate}
        onDoubleClick={handleDoubleClick}
        onKeyDown={handleKeyDown}
        onContextMenu={handleRowContextMenu}
        onMouseEnter={(event) => {
          if (!isRenaming && !isDragging) onHoverStart(run, event.currentTarget);
        }}
        onMouseLeave={onHoverEnd}
        className={surfaceClass}
      >
        <div className="relative z-10 px-[var(--sidebar-row-content-inset)] py-[var(--sidebar-content-inset)]">
          {/* Top line: Project icon + Pin + Project name | Status / Time (swaps to Snooze & Settle on hover) */}
          <div className="flex h-5 min-w-0 items-center gap-1.5">
            <div className="flex min-w-0 flex-1 items-center gap-1.5 overflow-x-clip">
              <ProjectMonogram name={run.repo || 'unknown'} className="size-4 shrink-0" />
              {isPinned && (
                <button
                  type="button"
                  aria-label="Unpin run"
                  title="Unpin run"
                  onClick={handlePinClick}
                  className="group/unpin inline-flex shrink-0 cursor-pointer items-center rounded-sm text-sidebar-muted/70 transition-colors hover:text-sidebar-fg"
                >
                  <Pin className="size-3 shrink-0 group-hover/unpin:hidden group-focus-visible/unpin:hidden" aria-hidden="true" />
                  <PinOff className="hidden size-3 shrink-0 group-hover/unpin:block group-focus-visible/unpin:block" aria-hidden="true" />
                </button>
              )}
              <span className="min-w-0 truncate text-xs font-normal text-secondary-label">
                {run.repo || 'unknown'}
              </span>
            </div>

            <span className="group/sidebar-status-slot relative ml-auto grid h-5 shrink-0 items-center justify-items-end text-xs [&>*]:col-start-1 [&>*]:row-start-1">
              <span
                className={`tnum flex items-center text-secondary-label ${
                  jumpLabel
                    ? 'invisible pointer-events-none'
                    : topStatus?.kind === 'woke'
                      ? 'pointer-events-auto'
                      : 'pointer-events-none group-hover/sidebar-row:opacity-0 group-has-[:focus-visible]/sidebar-status-slot:opacity-0'
                }`}
              >
                {topStatus ? (
                  topStatus.kind === 'woke' ? (
                    <button
                      type="button"
                      aria-label="Dismiss Woke notification"
                      title="Dismiss Woke notification"
                      onClick={handleDismissWokeClick}
                      className="inline-flex cursor-pointer items-center gap-1 rounded-sm font-medium text-queued hover:underline"
                    >
                      <AlarmClock className="size-4 shrink-0" aria-hidden="true" />
                      <span>Woke</span>
                    </button>
                  ) : (
                    <span
                      data-testid={topStatus.kind === 'quota' ? 'sidebar-quota-wait' : undefined}
                      title={quotaWait ? `Waiting for quota · ${quotaWait}` : undefined}
                      className={`inline-flex items-center gap-1 font-medium ${topStatus.className}`}
                    >
                      <TopStatusGlyph kind={topStatus.kind} className="size-4" />
                      <span>{topStatus.label}</span>
                      {elapsedLabel && <span className="tnum font-normal opacity-80">{elapsedLabel}</span>}
                      {topStatus.kind === 'quota' && quotaCompact && (
                        <span className="tnum font-normal opacity-80">{quotaCompact}</span>
                      )}
                    </span>
                  )
                ) : (
                  <span>{timeText}</span>
                )}
              </span>

              {!jumpLabel && topStatus?.kind !== 'woke' && (
                <span className="pointer-events-none flex h-5 items-stretch opacity-0 transition-opacity has-[:focus-visible]:pointer-events-auto has-[:focus-visible]:opacity-100 group-hover/sidebar-row:pointer-events-auto group-hover/sidebar-row:opacity-100">
                  <button
                    type="button"
                    aria-label={isPinned ? 'Unpin run' : 'Pin run'}
                    title={isPinned ? 'Unpin run' : 'Pin run'}
                    onClick={handlePinClick}
                    className="inline-flex cursor-pointer items-center rounded-md bg-transparent px-1 text-xs text-sidebar-muted hover:text-sidebar-fg"
                  >
                    {isPinned ? <PinOff className="size-3" /> : <Pin className="size-3" />}
                  </button>
                  {canSettle && onSnoozeQuick && (
                    <button
                      type="button"
                      aria-label="Snooze run 1 hour"
                      title="Snooze 1 hour (right-click for more)"
                      onClick={handleSnoozeClick}
                      className="inline-flex cursor-pointer items-center rounded-md bg-transparent px-1 text-xs text-sidebar-muted hover:text-sidebar-fg"
                    >
                      <AlarmClock className="size-3" />
                    </button>
                  )}
                  {canSettle && (
                    <button
                      type="button"
                      aria-label="Settle run"
                      title="Move to Settled"
                      onClick={handleSettleClick}
                      className="-mr-1 inline-flex cursor-pointer items-center gap-1 rounded-md bg-transparent px-1.5 text-xs text-sidebar-muted hover:text-sidebar-fg"
                    >
                      <Check className="size-3.5" />
                      <span>Settle</span>
                    </button>
                  )}
                </span>
              )}

              {jumpLabel && <JumpHintBadge label={jumpLabel} />}
            </span>
          </div>

          {/* Middle line: Run title (or inline rename input) */}
          <div className="mt-1 flex h-5 min-w-0 items-center gap-1.5 overflow-hidden">
            {titleNode}
          </div>

          {/* Bottom line: Worker/Branch | Issue + PR + Provider logo */}
          <div className="mt-0.5 flex min-h-4 min-w-0 items-center gap-1.5 overflow-x-clip text-xs text-secondary-label">
            {workerLabel ? (
              <span className="flex min-w-0 items-center gap-1.5 text-xs text-secondary-label">
                <WorkerMachineIcon worker={worker} className="size-3.5 shrink-0 text-[var(--sidebar-icon-color)]" />
                <span className="min-w-0 truncate">{workerLabel}</span>
              </span>
            ) : branch ? (
              <span className="flex min-w-0 items-center gap-1.5 text-xs text-secondary-label">
                <GitBranch className="size-3 shrink-0 text-[var(--sidebar-icon-color)]" aria-hidden="true" />
                <MiddleTruncate text={branch} />
              </span>
            ) : (
              <span className="min-w-0 truncate text-xs capitalize text-secondary-label">
                {run.blueprint || 'run'}
              </span>
            )}

            <span className="min-w-0 flex-1 -ml-1.5" />

            {issueLabel && (
              <span
                className="inline-flex shrink-0 items-center gap-0.5 text-[11px] tabular-nums text-secondary-label"
                title={`Issue ${issueLabel}`}
              >
                <CircleDot className="size-3 shrink-0 text-[var(--sidebar-icon-color)]" aria-hidden="true" />
                <span>{issueLabel}</span>
              </span>
            )}

            {prNumber && (
              <span
                className="inline-flex shrink-0 items-center gap-0.5 text-[11px] tabular-nums text-pass"
                title={`Pull Request ${prNumber}`}
              >
                <GitPullRequest className="size-3 shrink-0" aria-hidden="true" />
                <span>{prNumber}</span>
              </span>
            )}

            <span aria-hidden="true" className="pointer-events-none inline-flex shrink-0 items-center">
              <ProviderIcon provider={run.builder} className="size-3.5 opacity-60" />
            </span>
          </div>
        </div>
      </div>
    </li>
  );
}

export function SidebarSearchResultRow({
  run,
  customTitle,
  resultId,
  isHighlighted,
  isActive,
  isSettled,
  onHighlight,
  onSelect,
  onContextMenu,
  onHoverStart,
  onHoverEnd,
}: {
  readonly run: RunSummary;
  readonly customTitle?: string | null;
  readonly resultId: string;
  readonly isHighlighted: boolean;
  readonly isActive: boolean;
  readonly isSettled: boolean;
  readonly onHighlight: () => void;
  readonly onSelect: () => void;
  readonly onContextMenu?: (run: RunSummary, event: MouseEvent<HTMLElement>) => void;
  readonly onHoverStart: (run: RunSummary, element: HTMLElement) => void;
  readonly onHoverEnd: () => void;
}) {
  const title = runTitle(run, customTitle);
  const branch = run.branch ?? run.proof_packet?.branch ?? null;
  const highlighted = isHighlighted || isActive;

  return (
    <li role="presentation" className="list-none">
      <button
        id={resultId}
        type="button"
        role="option"
        tabIndex={-1}
        aria-selected={isHighlighted}
        aria-current={isActive ? 'page' : undefined}
        onMouseMove={onHighlight}
        onMouseEnter={(event) => onHoverStart(run, event.currentTarget)}
        onMouseLeave={onHoverEnd}
        onPointerDown={(event) => event.preventDefault()}
        onContextMenu={(event) => {
          if (!onContextMenu) return;
          event.preventDefault();
          onHoverEnd();
          onContextMenu(run, event);
        }}
        onClick={() => {
          onHoverEnd();
          onSelect();
        }}
        className={`group/sidebar-row flex min-h-9 w-full cursor-pointer items-center gap-2.5 rounded-md px-2.5 py-1 text-left text-sm outline-none transition-colors ${
          highlighted
            ? 'bg-sidebar-row-active text-sidebar-fg'
            : 'text-sidebar-muted/75 hover:bg-sidebar-row-hover hover:text-sidebar-fg'
        }`}
      >
        <span
          className={`flex shrink-0 transition-opacity ${
            isSettled && !highlighted
              ? 'opacity-40 grayscale group-hover/sidebar-row:opacity-100 group-hover/sidebar-row:grayscale-0'
              : ''
          }`}
        >
          <ProjectMonogram name={run.repo || 'unknown'} className="size-4" />
        </span>
        <span className="flex min-w-0 flex-1 flex-col">
          <span className="flex min-w-0 items-center gap-2.5">
            <span
              className={`min-w-0 flex-1 truncate ${
                isSettled ? 'font-normal' : 'font-medium'
              } ${
                isSettled && !highlighted
                  ? 'text-secondary-label/75 group-hover/sidebar-row:text-sidebar-fg'
                  : 'text-sidebar-fg'
              }`}
            >
              {title}
            </span>
            <span className="tnum min-w-8 shrink-0 text-right text-xs text-sidebar-muted/60">
              {compactRelativeTime(run.updated_at ?? run.created_at)}
            </span>
          </span>
          {(run.repo || branch) && (
            <span className="truncate text-xs text-sidebar-muted/75">
              {run.repo}
              {branch ? ` · ${branch}` : ''}
            </span>
          )}
        </span>
      </button>
    </li>
  );
}

const HOVER_CARD_PADDING = 10;

export function RunHoverCard({
  run,
  customTitle,
  worker,
  top,
  left,
  onMouseEnter,
  onMouseLeave,
}: {
  readonly run: RunSummary;
  readonly customTitle?: string | null;
  readonly worker: Worker | null;
  readonly top: number;
  readonly left: number;
  readonly onMouseEnter?: () => void;
  readonly onMouseLeave?: () => void;
}) {
  const cardRef = useRef<HTMLDivElement | null>(null);
  const [clampedPos, setClampedPos] = useState<{ top: number; left: number }>({ top, left });

  useLayoutEffect(() => {
    const el = cardRef.current;
    if (!el || typeof window === 'undefined') {
      setClampedPos({ top, left });
      return;
    }
    const rect = el.getBoundingClientRect();
    const maxLeft = Math.max(HOVER_CARD_PADDING, window.innerWidth - rect.width - HOVER_CARD_PADDING);
    const maxTop = Math.max(HOVER_CARD_PADDING, window.innerHeight - rect.height - HOVER_CARD_PADDING);
    const nextLeft = Math.min(Math.max(HOVER_CARD_PADDING, left), maxLeft);
    const nextTop = Math.min(Math.max(HOVER_CARD_PADDING, top), maxTop);
    setClampedPos((prev) =>
      prev.top === nextTop && prev.left === nextLeft ? prev : { top: nextTop, left: nextLeft },
    );
  }, [top, left, run.run_id]);

  const meta = statusMeta(run.status);
  const quotaWait = runQuotaWaitLabel(run);
  const title = runTitle(run, customTitle);
  const branch = run.branch ?? run.proof_packet?.branch ?? null;
  const cost = Number.isFinite(Number(run.cost_usd)) ? run.cost_usd : run.usage?.cost_usd;
  const started = parseTimestampMs(run.created_at);
  const ended = parseTimestampMs(run.updated_at);
  const duration = started && ended && ended >= started ? formatDurationMs(ended - started) : null;
  const workerLabel = worker?.label || run.assigned_worker_id || run.worker_id || null;
  const prUrl = safeUrl(run.proof_packet?.pr_url ?? '');
  const prNumber = extractPrNumber(run.proof_packet?.pr_url);
  const issueLabel =
    run.issue !== null && run.issue !== undefined && String(run.issue).trim() !== ''
      ? `#${String(run.issue).replace(/^#/, '')}`
      : null;

  const statusTone =
    meta.group === 'pass'
      ? 'text-pass'
      : meta.key === 'running'
        ? 'text-running'
        : meta.key === 'queued'
          ? 'text-queued'
          : meta.group === 'block' || meta.cls === 'badge-fail'
            ? 'text-block'
            : 'text-fg-muted';

  return (
    <div
      ref={cardRef}
      role="tooltip"
      style={{ top: clampedPos.top, left: clampedPos.left }}
      onMouseEnter={onMouseEnter}
      onMouseLeave={onMouseLeave}
      className="animate-pop-in dropdown-glass fixed z-[140] w-max max-w-80 min-w-52 rounded-lg px-3 py-2.5 text-left text-xs shadow-xl shadow-black/25"
    >
      <div className="flex min-w-0 flex-col gap-2">
        <div className="min-w-0 truncate text-xs font-medium leading-tight text-fg">
          {title}
        </div>
        <div className="grid gap-1.5 pl-0.5 text-xs text-fg-muted">
          {run.repo && (
            <div className="flex min-w-0 items-center gap-2">
              <ProjectMonogram name={run.repo} className="size-3 shrink-0" />
              <div className="min-w-0 truncate text-fg/80">{run.repo}</div>
            </div>
          )}
          {workerLabel && (
            <div className="flex min-w-0 items-center gap-2">
              <WorkerMachineIcon worker={worker} className="size-3 shrink-0 text-fg-muted" />
              <div className="min-w-0 truncate text-fg/80">{workerLabel}</div>
            </div>
          )}
          <div className="flex min-w-0 items-center gap-2">
            <GitBranch className="size-3 shrink-0 text-fg-muted" aria-hidden="true" />
            <div className="min-w-0 flex-1 font-mono text-[11px] text-fg/75">
              <MiddleTruncate text={branch || shortId(run.run_id)} />
            </div>
          </div>
          <div className="flex min-w-0 items-center gap-2">
            <ProviderIcon provider={run.builder} className="size-3 shrink-0 opacity-60" />
            <div className="min-w-0 truncate text-fg/80">
              <span className="capitalize">{run.builder}</span>
              {run.blueprint ? ` · ${run.blueprint}` : ''}
              {cost != null && Number.isFinite(cost) && cost > 0 ? ` · ${formatUsd(cost)}` : ''}
            </div>
          </div>
          <div className="flex min-w-0 items-center justify-between gap-2">
            <span className={`inline-flex items-center gap-1.5 font-medium ${statusTone}`}>
              {meta.group === 'pass' ? (
                <CircleCheck className="size-3 shrink-0" aria-hidden="true" />
              ) : meta.key === 'running' ? (
                <CircleDashed className="size-3 shrink-0" aria-hidden="true" />
              ) : meta.key === 'queued' ? (
                <CircleDotDashed className="size-3 shrink-0" aria-hidden="true" />
              ) : (
                <CircleAlert className="size-3 shrink-0" aria-hidden="true" />
              )}
              <span>
                {meta.label}
                {run.phase && run.phase !== 'done' && run.phase !== 'failed'
                  ? ` · ${String(run.phase).replace(/_/g, ' ')}`
                  : ''}
              </span>
            </span>
            <span className="tnum shrink-0 text-fg-muted">
              {duration ?? compactRelativeTime(run.updated_at ?? run.created_at)}
            </span>
          </div>
          {quotaWait && (
            <div data-testid="hover-card-quota-wait" className="flex min-w-0 items-center gap-2 text-queued">
              <Clock className="size-3 shrink-0" aria-hidden="true" />
              <div className="tnum min-w-0 truncate font-medium">
                Waiting for quota · {quotaWait}
              </div>
            </div>
          )}
        </div>
        {(issueLabel || prNumber) && (
          <div className="flex items-center gap-3 border-t border-sidebar-border/60 pt-2 pl-0.5 text-xs text-fg-muted">
            {issueLabel && (
              <span className="inline-flex items-center gap-1 text-fg/80">
                <CircleDot className="size-3 text-fg-muted" aria-hidden="true" />
                <span>Issue {issueLabel}</span>
              </span>
            )}
            {prNumber && (
              prUrl ? (
                <a
                  href={prUrl}
                  target="_blank"
                  rel="noopener noreferrer"
                  className="inline-flex items-center gap-1 text-pass hover:underline"
                >
                  <GitPullRequest className="size-3" aria-hidden="true" />
                  <span>PR {prNumber}</span>
                  <ExternalLink className="size-2.5 opacity-75" aria-hidden="true" />
                </a>
              ) : (
                <span className="inline-flex items-center gap-1 text-pass">
                  <GitPullRequest className="size-3" aria-hidden="true" />
                  <span>PR {prNumber}</span>
                </span>
              )
            )}
          </div>
        )}
      </div>
    </div>
  );
}
