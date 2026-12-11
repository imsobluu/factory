// Floating SidebarControl, SidebarChromeHeader (with Back/Forward history),
// SidebarChromeFooter (utility-page Back button + Undo notice) adapted from pingdotgg/t3code (MIT):
// AppSidebarLayout.tsx, SidebarChrome.tsx, SidebarThreadUndoNotice.tsx, ui/sidebar.tsx.
import {
  AlertTriangle,
  ArrowLeft,
  ArrowRight,
  ChartNoAxesColumn,
  CircleDot,
  FileCode2,
  KeyRound,
  Layers,
  PanelLeft,
  PanelLeftClose,
  Server,
  Settings,
  Undo2,
} from 'lucide-react';
import { useEffect, useState } from 'react';
import type { ReactNode } from 'react';
import type { SseStatus } from '../../api/sse';
import { isMacPlatform } from '../../lib/desktop';
import type { ProviderHealthSeverity } from '../settings/ProvidersSettingsSection';
import type { ActiveView } from '../../types/factory';
import { SidebarTooltip } from './SidebarTooltip';

export interface SidebarUndoNotice {
  readonly summary: string;
  readonly actionLabel?: string;
}

const SSE_META: Record<SseStatus, { label: string; dot: string }> = {
  live: { label: 'Live stream connected', dot: 'dot-pass' },
  connecting: { label: 'Connecting to coordinator', dot: 'dot-queued' },
  reconnecting: { label: 'Reconnecting to coordinator', dot: 'dot-queued' },
  disconnected: { label: 'Coordinator offline', dot: 'dot-block' },
};

function shortcutGlyph(key: string): string {
  return isMacPlatform() ? `⌘${key}` : `Ctrl+${key}`;
}

/**
 * Single fixed top-left sidebar toggle matching T3 Code's `SidebarControl` in AppSidebarLayout.tsx.
 * Stays mounted in one stationary position across open, collapsed, and utility-page states.
 */
export function SidebarControl({
  isOpen,
  onToggle,
  hidden = false,
  hiddenOnMobile = false,
}: {
  readonly isOpen: boolean;
  readonly onToggle: () => void;
  readonly hidden?: boolean;
  readonly hiddenOnMobile?: boolean;
}) {
  if (hidden) return null;
  return (
    <div
      data-sidebar-control=""
      className={`pointer-events-none fixed left-[var(--workspace-controls-left)] top-0 z-50 h-[var(--topbar-height)] items-center ${
        hiddenOnMobile ? 'hidden md:flex' : 'flex'
      }`}
    >
      <SidebarTooltip label={`Toggle sidebar (${shortcutGlyph('B')})`} side="bottom">
        <button
          type="button"
          data-sidebar="trigger"
          aria-label="Toggle sidebar"
          aria-pressed={isOpen}
          onClick={onToggle}
          className="pointer-events-auto grid size-7 shrink-0 place-items-center rounded-[var(--control-radius)] text-[var(--sidebar-icon-color)] transition-colors [-webkit-app-region:no-drag] hover:bg-sidebar-row-hover hover:text-sidebar-fg focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-[var(--focus-ring)]"
        >
          {isOpen ? (
            <PanelLeftClose className="size-4" aria-hidden="true" />
          ) : (
            <PanelLeft className="size-4" aria-hidden="true" />
          )}
        </button>
      </SidebarTooltip>
    </div>
  );
}

export function SidebarChromeHeader({
  canGoBack = false,
  canGoForward = false,
  onGoBack,
  onGoForward,
  onGoHome,
  isMobileSheet = false,
  onCloseMobile,
}: {
  readonly canGoBack?: boolean;
  readonly canGoForward?: boolean;
  readonly onGoBack?: () => void;
  readonly onGoForward?: () => void;
  readonly onGoHome: () => void;
  readonly isMobileSheet?: boolean;
  readonly onCloseMobile?: () => void;
}) {
  return (
    <div
      data-tauri-drag-region
      className={`relative flex h-[var(--topbar-height)] shrink-0 flex-row items-center gap-2 pr-3 ${
        isMobileSheet
          ? 'pl-[var(--workspace-controls-left-inset)]'
          : 'pl-[var(--workspace-titlebar-content-left)]'
      }`}
    >
      {isMobileSheet && onCloseMobile && (
        <SidebarTooltip label={`Close sidebar (${shortcutGlyph('B')})`} side="bottom">
          <button
            type="button"
            data-sidebar="mobile-trigger"
            aria-label="Close sidebar"
            onClick={onCloseMobile}
            className="grid size-7 shrink-0 place-items-center rounded-[var(--control-radius)] text-[var(--sidebar-icon-color)] transition-colors [-webkit-app-region:no-drag] hover:bg-sidebar-row-hover hover:text-sidebar-fg focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-[var(--focus-ring)]"
          >
            <PanelLeftClose className="size-4" aria-hidden="true" />
          </button>
        </SidebarTooltip>
      )}

      <div className="relative z-10 flex h-8 min-w-0 flex-1 items-center gap-1 overflow-hidden py-0.5">
        <button
          type="button"
          aria-label="Factory Console home"
          onClick={onGoHome}
          className="inline-flex h-7 w-fit min-w-0 shrink-0 items-center overflow-hidden rounded-md text-left text-sidebar-fg outline-none [-webkit-app-region:no-drag] focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-[var(--focus-ring)]"
        >
          <span className="inline-flex min-w-0 items-baseline gap-1 text-sm font-medium tracking-tight">
            <span className="font-semibold text-sidebar-fg">Factory</span>
            <span className="truncate font-normal text-sidebar-muted">Console</span>
          </span>
        </button>

        {!isMobileSheet && (onGoBack || onGoForward) && (
          <div className="flex shrink-0 items-center [-webkit-app-region:no-drag]">
            <HistoryNavButton
              direction="back"
              enabled={canGoBack}
              onClick={onGoBack}
            />
            <HistoryNavButton
              direction="forward"
              enabled={canGoForward}
              onClick={onGoForward}
            />
          </div>
        )}
      </div>
    </div>
  );
}

function HistoryNavButton({
  direction,
  enabled,
  onClick,
}: {
  readonly direction: 'back' | 'forward';
  readonly enabled: boolean;
  readonly onClick?: () => void;
}) {
  const label = direction === 'back' ? 'Go back' : 'Go forward';
  const shortcut = shortcutGlyph(direction === 'back' ? '[' : ']');
  const Icon = direction === 'back' ? ArrowLeft : ArrowRight;
  return (
    <SidebarTooltip label={`${label} (${shortcut})`} side="bottom">
      <button
        type="button"
        aria-label={label}
        disabled={!enabled || !onClick}
        onClick={onClick}
        className="grid size-7 shrink-0 place-items-center rounded-[var(--control-radius)] text-[var(--sidebar-icon-color)] transition-colors [-webkit-app-region:no-drag] hover:bg-sidebar-row-hover hover:text-sidebar-fg focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-[var(--focus-ring)] disabled:pointer-events-none disabled:opacity-35"
      >
        <Icon className="size-3.5" aria-hidden="true" />
      </button>
    </SidebarTooltip>
  );
}

export function SidebarChromeFooter({
  activeView,
  onlineWorkers,
  recurringBlocks,
  providerHealth = null,
  sseStatus,
  connectionError,
  authRequired,
  undoNotice,
  onUndo,
  onBackFromUtility,
  onChangeView,
  onOpenSettings,
}: {
  readonly activeView: ActiveView;
  readonly onlineWorkers: number;
  readonly recurringBlocks: number;
  readonly providerHealth?: ProviderHealthSeverity;
  readonly sseStatus: SseStatus;
  readonly connectionError: string | null;
  readonly authRequired: boolean;
  readonly undoNotice?: SidebarUndoNotice | null;
  readonly onUndo?: () => void;
  readonly onBackFromUtility?: () => void;
  readonly onChangeView: (view: ActiveView) => void;
  readonly onOpenSettings: () => void;
}) {
  const sse = authRequired
    ? { label: 'Authentication required', dot: 'dot-queued' }
    : connectionError
      ? { label: `Unreachable: ${connectionError}`, dot: 'dot-block' }
      : SSE_META[sseStatus];
  const isUtilityPage = activeView !== 'runs' && activeView !== 'new-run';

  // Retain the last undo notice while fading out smoothly, matching T3 Code SidebarThreadUndoNotice.
  const [shownUndo, setShownUndo] = useState<SidebarUndoNotice | null>(undoNotice ?? null);
  const activeUndo = undoNotice && onUndo ? undoNotice : null;
  if (activeUndo && activeUndo !== shownUndo) {
    setShownUndo(activeUndo);
  }
  useEffect(() => {
    if (activeUndo || !shownUndo) return;
    const timer = setTimeout(() => setShownUndo(null), 240);
    return () => clearTimeout(timer);
  }, [activeUndo, shownUndo]);
  const displayedUndo = activeUndo ?? shownUndo;
  const undoShortcut = shortcutGlyph('Z');

  return (
    <div
      data-sidebar="footer"
      className="flex shrink-0 flex-col gap-2 px-[var(--sidebar-content-inset)] pt-1 pb-[var(--sidebar-content-inset)]"
    >
      {/* T3 Code warning/update capsule slot above the utility icon bar */}
      <div className="-mb-1 flex flex-col gap-2 empty:hidden">
        {(authRequired || connectionError) && (
          <button
            type="button"
            onClick={onOpenSettings}
            className={`flex w-full items-center gap-2 rounded-[var(--control-radius)] border px-2.5 py-1.5 text-left text-xs font-medium transition-colors ${
              authRequired
                ? 'border-[var(--status-queued-border)] bg-[var(--status-queued-bg)] text-queued hover:brightness-110'
                : 'border-[var(--status-block-border)] bg-[var(--status-block-bg)] text-block hover:brightness-110'
            }`}
          >
            {authRequired ? (
              <KeyRound className="size-3.5 shrink-0" aria-hidden="true" />
            ) : (
              <AlertTriangle className="size-3.5 shrink-0" aria-hidden="true" />
            )}
            <span className="min-w-0 flex-1 truncate">
              {authRequired ? 'Configure bearer token' : 'Coordinator offline'}
            </span>
          </button>
        )}
      </div>

      {/* Exact T3 Code SidebarUtilityMenu: full-width "← Back" on utility pages, compact icons on main views */}
      <ul
        data-sidebar="menu"
        className="flex w-full min-w-0 flex-row items-center gap-1"
      >
        {isUtilityPage ? (
          <li className="min-w-0 flex-1">
            <button
              type="button"
              onClick={() => (onBackFromUtility ? onBackFromUtility() : onChangeView('runs'))}
              className="flex h-8 w-full cursor-pointer items-center gap-2 rounded-[var(--control-radius)] px-[var(--sidebar-row-content-inset)] text-left text-sm font-medium text-sidebar-muted transition-colors outline-none hover:bg-sidebar-row-hover hover:text-sidebar-fg active:bg-sidebar-row-active focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-[var(--focus-ring)]"
            >
              <ArrowLeft className="size-4 shrink-0 text-[var(--sidebar-icon-color)]" aria-hidden="true" />
              <span className="truncate">Back</span>
            </button>
          </li>
        ) : (
          <>
            <UtilityItem
              icon={<Settings className="size-4" />}
              label={
                providerHealth === 'error'
                  ? 'Connection Settings (provider error)'
                  : providerHealth === 'expired'
                    ? 'Connection Settings (provider expired)'
                    : 'Connection Settings'
              }
              active={false}
              dotClass={
                providerHealth === 'error'
                  ? 'dot-block'
                  : providerHealth === 'expired'
                    ? 'dot-queued'
                    : undefined
              }
              onClick={onOpenSettings}
            />
            <UtilityItem
              icon={<CircleDot className="size-4" />}
              label="Issues"
              active={false}
              onClick={() => onChangeView('issues')}
            />
            <UtilityItem
              icon={<Server className="size-4" />}
              label={`Fleet (${onlineWorkers} online)`}
              active={false}
              dotClass={onlineWorkers > 0 ? 'dot-pass' : undefined}
              onClick={() => onChangeView('fleet')}
            />
            <UtilityItem
              icon={<Layers className="size-4" />}
              label={recurringBlocks > 0 ? `Compaction (${recurringBlocks} recurring BLOCKs)` : 'Compaction'}
              active={false}
              dotClass={recurringBlocks > 0 ? 'dot-block' : undefined}
              onClick={() => onChangeView('compaction')}
            />
            <UtilityItem
              icon={<ChartNoAxesColumn className="size-4" />}
              label="Usage"
              active={false}
              onClick={() => onChangeView('usage')}
            />
            <UtilityItem
              icon={<FileCode2 className="size-4" />}
              label="Coordinator Config"
              active={false}
              onClick={() => onChangeView('config')}
            />
          </>
        )}

        {/* T3 Code SidebarThreadUndoNotice: fills free space in footer utility row without shifting list */}
        {displayedUndo ? (
          <li
            className="@container ml-auto flex min-w-0 flex-1 items-center"
            aria-hidden={!activeUndo || undefined}
            inert={!activeUndo || undefined}
          >
            <div
              role="status"
              data-testid="sidebar-undo-notice"
              onTransitionEnd={(event) => {
                if (!activeUndo && event.target === event.currentTarget) {
                  setShownUndo(null);
                }
              }}
              className={`flex h-6 min-w-0 flex-1 flex-row-reverse flex-wrap items-center gap-x-1 overflow-hidden whitespace-nowrap px-1 text-[11px] leading-6 text-sidebar-muted transition-opacity duration-200 ease-out starting:opacity-0 ${
                activeUndo ? 'opacity-100' : 'opacity-0'
              }`}
            >
              <button
                type="button"
                onClick={() => onUndo?.()}
                className="inline-flex h-6 min-w-0 shrink cursor-pointer items-center gap-1 rounded px-1 font-medium text-sidebar-fg transition-colors hover:bg-sidebar-row-hover"
              >
                <Undo2 className="size-3 shrink-0" aria-hidden="true" />
                <span>{`${displayedUndo.actionLabel ?? 'Undo'} ${undoShortcut}`}</span>
              </button>
              <span className="truncate">{displayedUndo.summary}</span>
            </div>
          </li>
        ) : (
          <li className="ml-auto flex shrink-0 items-center">
            <SidebarTooltip label={sse.label} side="top">
              <span
                role="status"
                aria-label={sse.label}
                className="flex size-7 items-center justify-center rounded-[var(--control-radius)] text-sidebar-muted"
              >
                <span className={`dot ${sse.dot}`} />
                <span className="sr-only">{sse.label}</span>
              </span>
            </SidebarTooltip>
          </li>
        )}
      </ul>
    </div>
  );
}

function UtilityItem({
  icon,
  label,
  active,
  dotClass,
  onClick,
}: {
  readonly icon: ReactNode;
  readonly label: string;
  readonly active: boolean;
  readonly dotClass?: string;
  readonly onClick: () => void;
}) {
  return (
    <li className="shrink-0">
      <SidebarTooltip label={label} side="top">
        <button
          type="button"
          onClick={onClick}
          aria-label={label}
          aria-current={active ? 'page' : undefined}
          data-active={active || undefined}
          className={`relative grid size-8 shrink-0 place-items-center rounded-[var(--control-radius)] transition-colors outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-[var(--focus-ring)] ${
            active
              ? 'bg-sidebar-row-selected text-sidebar-fg light:ring-1 light:ring-inset light:ring-sidebar-border/70'
              : 'text-[var(--sidebar-icon-color)] hover:bg-sidebar-row-hover hover:text-sidebar-fg active:bg-sidebar-row-active'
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
      </SidebarTooltip>
    </li>
  );
}
