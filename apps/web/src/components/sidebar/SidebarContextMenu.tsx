// Context menu for sidebar run rows, drafts, and project folders adapted from pingdotgg/t3code (MIT).
import { useEffect, useLayoutEffect, useRef, useState } from 'react';
import type { ReactNode } from 'react';

export type ContextMenuEntry =
  | { readonly kind: 'separator'; readonly id: string }
  | {
      readonly kind: 'item';
      readonly id: string;
      readonly label: string;
      readonly icon?: ReactNode;
      readonly shortcut?: string;
      readonly tone?: 'default' | 'danger';
      readonly disabled?: boolean;
      readonly onSelect: () => void;
    };

export interface SidebarContextMenuState {
  readonly x: number;
  readonly y: number;
  readonly items: readonly ContextMenuEntry[];
}

export function SidebarContextMenu({
  menu,
  onClose,
}: {
  readonly menu: SidebarContextMenuState | null;
  readonly onClose: () => void;
}) {
  const ref = useRef<HTMLDivElement | null>(null);
  const [coords, setCoords] = useState<{ left: number; top: number } | null>(null);

  useLayoutEffect(() => {
    if (!menu) {
      setCoords(null);
      return;
    }
    const el = ref.current;
    const width = el?.offsetWidth ?? 208;
    const height = el?.offsetHeight ?? 220;
    const left = Math.min(Math.max(8, menu.x), Math.max(8, window.innerWidth - width - 8));
    const top = Math.min(Math.max(8, menu.y), Math.max(8, window.innerHeight - height - 8));
    setCoords({ left, top });
  }, [menu]);

  useEffect(() => {
    if (!menu) return;
    function onPointerDown(event: PointerEvent) {
      if (ref.current?.contains(event.target as Node | null)) return;
      onClose();
    }
    function onKeyDown(event: KeyboardEvent) {
      if (event.key === 'Escape') {
        event.preventDefault();
        event.stopPropagation();
        onClose();
      }
    }
    function onScroll() {
      onClose();
    }
    window.addEventListener('pointerdown', onPointerDown, true);
    window.addEventListener('keydown', onKeyDown, true);
    window.addEventListener('scroll', onScroll, true);
    return () => {
      window.removeEventListener('pointerdown', onPointerDown, true);
      window.removeEventListener('keydown', onKeyDown, true);
      window.removeEventListener('scroll', onScroll, true);
    };
  }, [menu, onClose]);

  if (!menu) return null;

  return (
    <div
      ref={ref}
      role="menu"
      data-testid="sidebar-context-menu"
      style={{ left: coords?.left ?? menu.x, top: coords?.top ?? menu.y }}
      className="animate-pop-in dropdown-glass fixed z-[150] min-w-48 max-w-60 overflow-hidden rounded-xl p-1 text-xs shadow-xl shadow-black/25"
    >
      {menu.items.map((entry) => {
        if (entry.kind === 'separator') {
          return <div key={entry.id} role="separator" className="my-1 h-px bg-sidebar-border" />;
        }
        return (
          <button
            key={entry.id}
            type="button"
            role="menuitem"
            disabled={entry.disabled}
            onClick={() => {
              onClose();
              entry.onSelect();
            }}
            className={`flex h-7 w-full cursor-pointer items-center gap-2 rounded-lg px-2 text-left transition-colors disabled:pointer-events-none disabled:opacity-40 ${
              entry.tone === 'danger'
                ? 'text-block hover:bg-[var(--status-block-bg)]'
                : 'text-fg hover:bg-sidebar-row-hover'
            }`}
          >
            {entry.icon && (
              <span className="grid size-3.5 shrink-0 place-items-center text-sidebar-muted">
                {entry.icon}
              </span>
            )}
            <span className="min-w-0 flex-1 truncate">{entry.label}</span>
            {entry.shortcut && (
              <span className="shrink-0 text-[10.5px] text-fg-faint">{entry.shortcut}</span>
            )}
          </button>
        );
      })}
    </div>
  );
}
