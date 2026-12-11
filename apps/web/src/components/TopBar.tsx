import {
  ChevronRight, PanelRightClose, PanelRightOpen, Square,
} from 'lucide-react';
import { useEffect, useRef, useState } from 'react';
import type { ReactNode } from 'react';
import {
  formatClockTime, formatDurationMs, formatUsd, parseTimestampMs, runQuotaWaitLabel, shortId, statusMeta,
} from '../lib/format';
import { useFactory } from '../store/FactoryContext';
import type { ActiveView } from '../types/factory';
import { ProjectMonogram } from './sidebar/ProjectMonogram';
import { SidebarTooltip } from './sidebar/SidebarTooltip';

export interface TopBarProps {
  activeView: ActiveView;
  sidebarCollapsed: boolean;
  inspectorOpen: boolean;
  onToggleInspector: () => void;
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
  activeView, sidebarCollapsed, inspectorOpen, onToggleInspector,
}: TopBarProps) {
  const { selectedRun, selectedRunLoading, cancel } = useFactory();
  const [confirmCancel, setConfirmCancel] = useState(false);
  const [cancelling, setCancelling] = useState(false);
  const [cancelError, setCancelError] = useState<string | null>(null);
  const confirmTimer = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);

  const run = activeView === 'runs' ? selectedRun : null;
  const meta = run ? statusMeta(run.status) : null;
  const isActive = Boolean(meta?.isActive);
  const now = useNow(isActive);

  useEffect(() => () => {
    clearTimeout(confirmTimer.current);
  }, []);

  // Reset the two-step cancel confirmation whenever the selected run changes.
  const runId = run?.run_id ?? null;
  const [confirmFor, setConfirmFor] = useState<string | null>(null);
  if (confirmFor !== runId) {
    setConfirmFor(runId);
    setConfirmCancel(false);
    setCancelError(null);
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
  const quotaWait = run ? runQuotaWaitLabel(run, Math.floor(now / 1000)) : null;
  const cost = run ? (Number.isFinite(Number(run.cost_usd)) ? run.cost_usd : run.usage?.cost_usd) : null;
  const budget = run?.options?.budget?.max_budget_usd ?? null;

  return (
    <header
      data-tauri-drag-region
      data-chat-header=""
      data-slot="chat-header"
      className={`flex h-[var(--topbar-height)] min-h-[var(--topbar-height)] max-h-[var(--topbar-height)] shrink-0 items-center gap-2 bg-canvas pr-4 sm:pr-5 transition-[padding-left,padding-right] duration-200 ease-out ${
        sidebarCollapsed
          ? 'pl-[var(--workspace-titlebar-content-left)]'
          : 'pl-[var(--workspace-titlebar-content-left)] md:pl-5'
      }`}
    >
      {/* Breadcrumb */}
      <div data-tauri-drag-region className="flex min-w-0 flex-1 items-center gap-2.5">
        {activeView === 'runs' && (
          run ? (
            <>
              <nav data-tauri-drag-region aria-label="Breadcrumb" className="flex min-w-0 items-center gap-1.5 text-[13px]">
                <ProjectMonogram name={run.repo} className="size-4 shrink-0" />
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
                {quotaWait && (
                  <Meta title={`Waiting for quota — auto-resumes at ${formatClockTime(run.retry_after)}`}>
                    <span data-testid="topbar-quota-wait" className="tnum font-medium text-queued">
                      {quotaWait}
                    </span>
                  </Meta>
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
        {activeView === 'new-run' && (
          <span data-tauri-drag-region className="sr-only">New run</span>
        )}
      </div>

      {/* Actions */}
      <div className="flex shrink-0 items-center gap-1.5">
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
            className={`mr-0.5 flex h-7 items-center gap-1.5 rounded-lg border px-2.5 text-[12px] font-medium transition-colors disabled:opacity-50 ${
              confirmCancel
                ? 'border-[var(--status-block-border)] bg-[var(--status-block-bg)] text-block'
                : 'border-sidebar-border text-fg-secondary hover:border-line hover:bg-hover hover:text-fg'
            }`}
          >
            <Square size={10} className={confirmCancel ? 'fill-current' : ''} />
            {cancelling ? 'Cancelling…' : confirmCancel ? 'Confirm cancel' : 'Cancel'}
          </button>
        )}
        {activeView === 'runs' && (
          <SidebarTooltip
            side="bottom"
            label={
              <span className="inline-flex items-center gap-1.5 whitespace-nowrap">
                <span>{inspectorOpen ? 'Hide inspector' : 'Show inspector'}</span>
                <span className="kbd">⌘I</span>
              </span>
            }
          >
            <GhostIcon
              label={inspectorOpen ? 'Hide inspector' : 'Show inspector'}
              onClick={onToggleInspector}
              pressed={inspectorOpen}
            >
              {inspectorOpen ? <PanelRightClose size={15} /> : <PanelRightOpen size={15} />}
            </GhostIcon>
          </SidebarTooltip>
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
      className={`grid size-7 place-items-center rounded-[var(--control-radius)] transition-colors ${
        pressed ? 'bg-active text-fg' : 'text-fg-muted hover:bg-hover hover:text-fg'
      }`}
    >
      {children}
    </button>
  );
}
