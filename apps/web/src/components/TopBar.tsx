import {
  ChevronRight, Command, PanelLeftOpen, PanelRightClose, PanelRightOpen, RotateCw, Square, SquarePen,
} from 'lucide-react';
import { useEffect, useRef, useState } from 'react';
import type { ReactNode } from 'react';
import {
  formatDurationMs, formatUsd, normalizeKey, parseTimestampMs, shortId, statusMeta,
} from '../lib/format';
import { useFactory } from '../store/FactoryContext';

import type { ActiveView } from '../types/factory';

export interface TopBarProps {
  activeView: ActiveView;
  sidebarCollapsed: boolean;
  onToggleSidebar: () => void;
  inspectorOpen: boolean;
  onToggleInspector: () => void;
  onOpenNewRun: () => void;
  onOpenCommandPalette: () => void;
  isDesktop: boolean;
}

/** Re-render once per second while `enabled` (live durations for active runs). */
function useNow(enabled: boolean) {
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    if (!enabled) return;
    const timer = setInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(timer);
  }, [enabled]);
  return now;
}

export function TopBar({
  activeView, sidebarCollapsed, onToggleSidebar, inspectorOpen, onToggleInspector,
  onOpenNewRun, onOpenCommandPalette, isDesktop,
}: TopBarProps) {
  const {
    selectedRun, selectedRunLoading, refresh, triggerUpdate, cancel, workers, health, status, compactStats, globalStats, compactFilters,
  } = useFactory();
  const [refreshing, setRefreshing] = useState(false);
  const [updateNotice, setUpdateNotice] = useState<string | null>(null);
  const [confirmCancel, setConfirmCancel] = useState(false);
  const [cancelling, setCancelling] = useState(false);
  const [cancelError, setCancelError] = useState<string | null>(null);
  const confirmTimer = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);
  const refreshTimer = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);

  const run = activeView === 'runs' ? selectedRun : null;
  const meta = run ? statusMeta(run.status) : null;
  const isActive = Boolean(meta?.isActive);
  const now = useNow(isActive);

  useEffect(() => () => {
    clearTimeout(confirmTimer.current);
    clearTimeout(refreshTimer.current);
  }, []);

  // Reset the two-step cancel confirmation whenever the selected run changes.
  const runId = run?.run_id ?? null;
  const [confirmFor, setConfirmFor] = useState<string | null>(null);
  if (confirmFor !== runId) {
    setConfirmFor(runId);
    setConfirmCancel(false);
    setCancelError(null);
  }

  function handleRefresh() {
    setRefreshing(true);
    clearTimeout(refreshTimer.current);
    if (health?.update_trigger_supported) {
      setUpdateNotice('Checking for build…');
      void triggerUpdate()
        .then((res) => {
          setUpdateNotice(res.triggered ? 'Pulling latest build…' : 'Check already in progress');
        })
        .catch(() => {
          setUpdateNotice(null);
          refresh();
        })
        .finally(() => {
          refreshTimer.current = setTimeout(() => {
            setRefreshing(false);
            setUpdateNotice(null);
          }, 4000);
        });
    } else {
      refresh();
      refreshTimer.current = setTimeout(() => setRefreshing(false), 700);
    }
  }

  async function handleCancel() {
    if (!run) return;
    if (!confirmCancel) {
      setConfirmCancel(true);
      setCancelError(null);
      clearTimeout(confirmTimer.current);
      confirmTimer.current = setTimeout(() => setConfirmCancel(false), 3500);
      return;
    }
    clearTimeout(confirmTimer.current);
    setConfirmCancel(false);
    setCancelling(true);
    try {
      await cancel(run.run_id);
    } catch (reason) {
      setCancelError(reason instanceof Error ? reason.message : String(reason));
    } finally {
      setCancelling(false);
    }
  }

  const started = run ? parseTimestampMs(run.created_at) : null;
  const ended = run ? (isActive ? now : parseTimestampMs(run.updated_at)) : null;
  const duration = started && ended && ended >= started ? formatDurationMs(ended - started) : null;
  const cost = run ? (Number.isFinite(Number(run.cost_usd)) ? run.cost_usd : run.usage?.cost_usd) : null;
  const budget = run?.options?.budget?.max_budget_usd ?? null;

  const onlineWorkers = workers.length
    ? workers.filter((worker) => normalizeKey(worker.status) === 'online').length
    : status?.workers_online ?? 0;
  const recurring = (compactStats ?? globalStats)?.top_recurring_findings?.length ?? 0;
  const coordinatorBuild = status?.coordinator_build_id ?? health?.build_id;

  const insetLeft = isDesktop && sidebarCollapsed;

  return (
    <header
      data-tauri-drag-region
      className={`flex h-[var(--topbar-height)] shrink-0 items-center gap-2 border-b border-line-subtle bg-canvas pr-2 ${
        insetLeft ? 'pl-[var(--traffic-light-inset)]' : 'pl-2'
      }`}
    >
      {sidebarCollapsed && (
        <div className="flex items-center gap-0.5">
          <GhostIcon label="Expand sidebar" onClick={onToggleSidebar}>
            <PanelLeftOpen size={15} />
          </GhostIcon>
          <GhostIcon label="Command palette (⌘K)" onClick={onOpenCommandPalette}>
            <Command size={14} />
          </GhostIcon>
          <GhostIcon label="New run (⌘N)" onClick={onOpenNewRun}>
            <SquarePen size={15} />
          </GhostIcon>
        </div>
      )}

      {/* Breadcrumb */}
      <div data-tauri-drag-region className="flex min-w-0 flex-1 items-center gap-2.5 pl-1.5">
        {activeView === 'runs' && (
          run ? (
            <>
              <nav data-tauri-drag-region aria-label="Breadcrumb" className="flex min-w-0 items-center gap-1 text-[13px]">
                <span data-tauri-drag-region className="truncate text-fg-muted">{run.repo}</span>
                <ChevronRight data-tauri-drag-region size={12} className="shrink-0 text-fg-faint" aria-hidden="true" />
                <span
                  data-tauri-drag-region
                  className="truncate font-medium text-fg"
                  title={run.branch ?? run.proof_packet?.branch ?? run.run_id}
                >
                  {run.branch ?? run.proof_packet?.branch ?? shortId(run.run_id)}
                </span>
              </nav>
              {meta && (
                <span data-tauri-drag-region className={`badge ${meta.cls} shrink-0`}>
                  {isActive && <span className={`dot ${meta.key === 'running' ? 'dot-running' : 'dot-queued'} size-1.5!`} />}
                  {meta.label}
                </span>
              )}
              <span data-tauri-drag-region className="hidden min-w-0 items-center gap-2 text-[11.5px] text-fg-muted md:flex">
                {run.phase && run.phase !== 'done' && run.phase !== 'failed' && (
                  <Meta>{String(run.phase).replace(/_/g, ' ')}</Meta>
                )}
                {cost !== null && cost !== undefined && (
                  <Meta title={budget ? `Budget ${formatUsd(budget)}` : 'Cost'}>
                    <span className="metric text-fg-secondary">{formatUsd(cost)}</span>
                    {budget ? <span className="metric text-fg-faint"> / {formatUsd(budget)}</span> : null}
                  </Meta>
                )}
                {duration && (
                  <Meta title={isActive ? 'Elapsed' : 'Duration'}>
                    <span className="metric text-fg-secondary">{duration}</span>
                  </Meta>
                )}
              </span>
            </>
          ) : (
            <span data-tauri-drag-region className="text-[13px] font-medium text-fg-secondary">
              {selectedRunLoading ? 'Loading run…' : 'Runs'}
            </span>
          )
        )}
        {activeView === 'issues' && (
          <span data-tauri-drag-region className="text-[13px] font-medium text-fg">Issues</span>
        )}
        {activeView === 'fleet' && (
          <>
            <span data-tauri-drag-region className="text-[13px] font-medium text-fg">Fleet</span>
            <span data-tauri-drag-region className="flex items-center gap-1.5 text-[11.5px] text-fg-muted">
              <span className={`dot ${onlineWorkers > 0 ? 'dot-pass' : 'dot-muted'}`} />
              <span className="tnum">{onlineWorkers} online</span>
              {workers.length > 0 && <span className="tnum text-fg-faint">· {workers.length} workers</span>}
              {status && (
                <span className="tnum text-fg-faint">
                  · {status.active_runs} active · {status.queued_runs} queued
                </span>
              )}
            </span>
          </>
        )}
        {activeView === 'usage' && (
          <span data-tauri-drag-region className="text-[13px] font-medium text-fg">Usage</span>
        )}
        {activeView === 'config' && (
          <span data-tauri-drag-region className="text-[13px] font-medium text-fg">Coordinator Config</span>
        )}
        {activeView === 'compaction' && (
          <>
            <span data-tauri-drag-region className="text-[13px] font-medium text-fg">Compaction</span>
            <span data-tauri-drag-region className="tnum text-[11.5px] text-fg-muted">
              {recurring} recurring BLOCK{recurring === 1 ? '' : 's'}
              <span className="text-fg-faint"> · last {compactFilters.days}d</span>
              {compactFilters.repo && <span className="text-fg-faint"> · {compactFilters.repo}</span>}
            </span>
          </>
        )}
      </div>

      {/* Actions */}
      <div className="flex shrink-0 items-center gap-1">
        {coordinatorBuild && (
          <span
            className="metric mr-1 hidden text-[11px] text-fg-faint sm:inline"
            title={`Coordinator build ${coordinatorBuild}`}
          >
            {coordinatorBuild.slice(0, 7)}
          </span>
        )}
        {cancelError && (
          <span role="alert" className="mr-1 max-w-56 truncate text-[11.5px] text-block" title={cancelError}>
            {cancelError}
          </span>
        )}
        {run && isActive && (
          <button
            type="button"
            onClick={() => void handleCancel()}
            disabled={cancelling}
            aria-label={confirmCancel ? 'Confirm cancel run' : 'Cancel run'}
            className={`mr-1 flex h-7 items-center gap-1.5 rounded-md border px-2 text-[12px] font-medium transition-colors disabled:opacity-50 ${
              confirmCancel
                ? 'border-[var(--status-block-border)] bg-[var(--status-block-bg)] text-block'
                : 'border-line-subtle text-fg-secondary hover:border-line hover:bg-hover hover:text-fg'
            }`}
          >
            <Square size={10} className={confirmCancel ? 'fill-current' : ''} />
            {cancelling ? 'Cancelling…' : confirmCancel ? 'Confirm cancel' : 'Cancel'}
          </button>
        )}
        {updateNotice && (
          <span role="status" className="mr-1 text-[11.5px] text-fg-muted">
            {updateNotice}
          </span>
        )}
        <GhostIcon
          label={health?.update_trigger_supported ? 'Check for latest build' : 'Refresh'}
          onClick={handleRefresh}
        >
          <RotateCw size={14} className={refreshing ? 'animate-spin [animation-duration:700ms]' : ''} />
        </GhostIcon>
        {activeView === 'runs' && (
          <GhostIcon
            label={inspectorOpen ? 'Hide inspector' : 'Show inspector'}
            onClick={onToggleInspector}
            pressed={inspectorOpen}
          >
            {inspectorOpen ? <PanelRightClose size={15} /> : <PanelRightOpen size={15} />}
          </GhostIcon>
        )}
      </div>
    </header>
  );
}

function Meta({ children, title }: { children: ReactNode; title?: string }) {
  return (
    <span data-tauri-drag-region title={title} className="flex shrink-0 items-center before:mr-2 before:text-fg-faint before:content-['·']">
      {children}
    </span>
  );
}

function GhostIcon({
  label, onClick, children, pressed,
}: { label: string; onClick: () => void; children: ReactNode; pressed?: boolean }) {
  return (
    <button
      type="button"
      onClick={onClick}
      aria-label={label}
      aria-pressed={pressed}
      title={label}
      className={`grid size-7 place-items-center rounded-md transition-colors ${
        pressed ? 'bg-active text-fg' : 'text-fg-muted hover:bg-hover hover:text-fg'
      }`}
    >
      {children}
    </button>
  );
}
