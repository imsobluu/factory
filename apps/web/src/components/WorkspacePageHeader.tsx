// Unified borderless WorkspacePageHeader adapted from pingdotgg/t3code (MIT) WorkspacePageHeader.tsx.
import type { ReactNode } from 'react';

export function WorkspacePageHeader({
  title,
  subtitle,
  sidebarCollapsed = false,
  actions,
  children,
}: {
  readonly title: string;
  readonly subtitle?: string;
  readonly sidebarCollapsed?: boolean;
  readonly actions?: ReactNode;
  readonly children?: ReactNode;
}) {
  return (
    <header
      data-tauri-drag-region
      data-slot="workspace-page-header"
      className={`flex h-[var(--topbar-height)] min-h-[var(--topbar-height)] max-h-[var(--topbar-height)] shrink-0 items-center justify-between gap-3 bg-canvas pr-4 sm:pr-6 ${
        sidebarCollapsed
          ? 'pl-[var(--workspace-titlebar-content-left)]'
          : 'pl-[var(--workspace-titlebar-content-left)] md:pl-6'
      }`}
    >
      <div data-tauri-drag-region className="flex min-w-0 items-baseline gap-2.5">
        <h1
          data-tauri-drag-region
          className="truncate text-[14px] font-semibold tracking-tight text-fg"
        >
          {title}
        </h1>
        {subtitle && (
          <span
            data-tauri-drag-region
            className="hidden min-w-0 truncate text-xs text-fg-muted sm:inline"
          >
            {subtitle}
          </span>
        )}
        {children}
      </div>
      {actions && (
        <div className="flex shrink-0 items-center gap-2">
          {actions}
        </div>
      )}
    </header>
  );
}
