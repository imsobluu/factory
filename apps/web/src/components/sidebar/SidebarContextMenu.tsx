// Context menu for sidebar run rows, drafts, and project folders adapted from pingdotgg/t3code (MIT).
import { ChevronRight } from 'lucide-react';
import { useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react';
import type { KeyboardEvent as ReactKeyboardEvent, ReactNode } from 'react';

export type ContextMenuEntry =
  | { readonly kind: 'separator'; readonly id: string }
  | {
      readonly kind: 'item';
      readonly id: string;
      readonly label: string;
      readonly detail?: string;
      readonly icon?: ReactNode;
      readonly shortcut?: string;
      readonly tone?: 'default' | 'danger';
      readonly disabled?: boolean;
      readonly onSelect: () => void;
    }
  | {
      readonly kind: 'submenu';
      readonly id: string;
      readonly label: string;
      readonly icon?: ReactNode;
      readonly disabled?: boolean;
      readonly items: readonly ContextMenuEntry[];
    };

export interface SidebarContextMenuState {
  readonly x: number;
  readonly y: number;
  readonly items: readonly ContextMenuEntry[];
}

type ActionableEntry = Exclude<ContextMenuEntry, { readonly kind: 'separator' }>;

function getActionableEntries(entries: readonly ContextMenuEntry[]): ActionableEntry[] {
  return entries.filter(
    (entry): entry is ActionableEntry => entry.kind !== 'separator' && !entry.disabled,
  );
}

export function SidebarContextMenu({
  menu,
  onClose,
}: {
  readonly menu: SidebarContextMenuState | null;
  readonly onClose: () => void;
}) {
  const ref = useRef<HTMLDivElement | null>(null);
  const subRef = useRef<HTMLDivElement | null>(null);
  const itemRefs = useRef<Map<string, HTMLButtonElement>>(new Map());
  const subItemRefs = useRef<Map<string, HTMLButtonElement>>(new Map());
  const [coords, setCoords] = useState<{ left: number; top: number } | null>(null);
  const [activeId, setActiveId] = useState<string | null>(null);
  const [openSubmenuId, setOpenSubmenuId] = useState<string | null>(null);
  const [subActiveId, setSubActiveId] = useState<string | null>(null);
  const [submenuCoords, setSubmenuCoords] = useState<{ left: number; top: number } | null>(null);

  const actionableRoot = useMemo(
    () => (menu ? getActionableEntries(menu.items) : []),
    [menu],
  );

  const openSubmenuEntry = useMemo(() => {
    if (!menu || !openSubmenuId) return null;
    const found = menu.items.find((item) => item.kind === 'submenu' && item.id === openSubmenuId);
    return found?.kind === 'submenu' ? found : null;
  }, [menu, openSubmenuId]);

  const actionableSub = useMemo(
    () => (openSubmenuEntry ? getActionableEntries(openSubmenuEntry.items) : []),
    [openSubmenuEntry],
  );

  useLayoutEffect(() => {
    if (!menu) {
      setCoords(null);
      setActiveId(null);
      setOpenSubmenuId(null);
      setSubActiveId(null);
      setSubmenuCoords(null);
      return;
    }
    const el = ref.current;
    const width = el?.offsetWidth ?? 208;
    const height = el?.offsetHeight ?? 220;
    const left = Math.min(Math.max(8, menu.x), Math.max(8, window.innerWidth - width - 8));
    const top = Math.min(Math.max(8, menu.y), Math.max(8, window.innerHeight - height - 8));
    setCoords({ left, top });
    const first = getActionableEntries(menu.items)[0]?.id ?? null;
    setActiveId(first);
    setOpenSubmenuId(null);
    setSubActiveId(null);
  }, [menu]);

  // Auto-focus menu on open for immediate keyboard navigation.
  useEffect(() => {
    if (!menu) return;
    const focusTimer = setTimeout(() => {
      const firstId = getActionableEntries(menu.items)[0]?.id;
      if (firstId && itemRefs.current.get(firstId)) {
        itemRefs.current.get(firstId)?.focus();
      } else {
        ref.current?.focus();
      }
    }, 0);
    return () => clearTimeout(focusTimer);
  }, [menu]);

  // Position open submenu next to its trigger button, flipping left if near viewport edge.
  useLayoutEffect(() => {
    if (!openSubmenuId) {
      setSubmenuCoords(null);
      return;
    }
    const triggerEl = itemRefs.current.get(openSubmenuId);
    if (!triggerEl) return;
    const rect = triggerEl.getBoundingClientRect();
    const subWidth = subRef.current?.offsetWidth ?? 208;
    const subHeight = subRef.current?.offsetHeight ?? 180;
    const rightSpace = window.innerWidth - rect.right - 8;
    const left =
      rightSpace >= subWidth
        ? rect.right + 4
        : Math.max(8, rect.left - subWidth - 4);
    const top = Math.min(
      Math.max(8, rect.top - 4),
      Math.max(8, window.innerHeight - subHeight - 8),
    );
    setSubmenuCoords({ left, top });
  }, [openSubmenuId, openSubmenuEntry]);

  useEffect(() => {
    if (!menu) return;
    function onPointerDown(event: PointerEvent) {
      const target = event.target as Node | null;
      if (ref.current?.contains(target) || subRef.current?.contains(target)) return;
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

  function focusRootEntry(entry: ActionableEntry | undefined) {
    if (!entry) return;
    setActiveId(entry.id);
    if (entry.kind !== 'submenu') {
      setOpenSubmenuId(null);
      setSubActiveId(null);
    }
    itemRefs.current.get(entry.id)?.focus();
  }

  function focusSubEntry(entry: ActionableEntry | undefined) {
    if (!entry) return;
    setSubActiveId(entry.id);
    subItemRefs.current.get(entry.id)?.focus();
  }

  function handleRootKeyDown(event: ReactKeyboardEvent<HTMLDivElement>) {
    if (actionableRoot.length === 0) return;
    const currentIndex = Math.max(
      0,
      actionableRoot.findIndex((entry) => entry.id === activeId),
    );
    const current = actionableRoot[currentIndex];

    if (event.key === 'ArrowDown') {
      event.preventDefault();
      focusRootEntry(actionableRoot[(currentIndex + 1) % actionableRoot.length]);
    } else if (event.key === 'ArrowUp') {
      event.preventDefault();
      focusRootEntry(
        actionableRoot[(currentIndex - 1 + actionableRoot.length) % actionableRoot.length],
      );
    } else if (event.key === 'Home') {
      event.preventDefault();
      focusRootEntry(actionableRoot[0]);
    } else if (event.key === 'End') {
      event.preventDefault();
      focusRootEntry(actionableRoot[actionableRoot.length - 1]);
    } else if (event.key === 'ArrowRight' && current?.kind === 'submenu') {
      event.preventDefault();
      setOpenSubmenuId(current.id);
      const firstSub = getActionableEntries(current.items)[0];
      if (firstSub) {
        setSubActiveId(firstSub.id);
        setTimeout(() => subItemRefs.current.get(firstSub.id)?.focus(), 0);
      }
    } else if ((event.key === 'Enter' || event.key === ' ') && current) {
      event.preventDefault();
      if (current.kind === 'submenu') {
        setOpenSubmenuId(current.id);
        const firstSub = getActionableEntries(current.items)[0];
        if (firstSub) {
          setSubActiveId(firstSub.id);
          setTimeout(() => subItemRefs.current.get(firstSub.id)?.focus(), 0);
        }
      } else {
        onClose();
        current.onSelect();
      }
    } else if (event.key === 'Escape') {
      event.preventDefault();
      event.stopPropagation();
      onClose();
    }
  }

  function handleSubmenuKeyDown(event: ReactKeyboardEvent<HTMLDivElement>) {
    if (actionableSub.length === 0) return;
    const currentIndex = Math.max(
      0,
      actionableSub.findIndex((entry) => entry.id === subActiveId),
    );
    const current = actionableSub[currentIndex];

    if (event.key === 'ArrowDown') {
      event.preventDefault();
      focusSubEntry(actionableSub[(currentIndex + 1) % actionableSub.length]);
    } else if (event.key === 'ArrowUp') {
      event.preventDefault();
      focusSubEntry(
        actionableSub[(currentIndex - 1 + actionableSub.length) % actionableSub.length],
      );
    } else if (event.key === 'Home') {
      event.preventDefault();
      focusSubEntry(actionableSub[0]);
    } else if (event.key === 'End') {
      event.preventDefault();
      focusSubEntry(actionableSub[actionableSub.length - 1]);
    } else if (event.key === 'ArrowLeft') {
      event.preventDefault();
      const parentId = openSubmenuId;
      setOpenSubmenuId(null);
      setSubActiveId(null);
      if (parentId) itemRefs.current.get(parentId)?.focus();
    } else if ((event.key === 'Enter' || event.key === ' ') && current?.kind === 'item') {
      event.preventDefault();
      onClose();
      current.onSelect();
    } else if (event.key === 'Escape') {
      event.preventDefault();
      event.stopPropagation();
      onClose();
    }
  }

  return (
    <>
      <div
        ref={ref}
        role="menu"
        tabIndex={-1}
        data-testid="sidebar-context-menu"
        onKeyDown={handleRootKeyDown}
        style={{ left: coords?.left ?? menu.x, top: coords?.top ?? menu.y }}
        className="animate-pop-in dropdown-glass fixed z-[150] min-w-48 max-w-64 overflow-hidden rounded-xl p-1 text-xs shadow-xl shadow-black/25 outline-none"
      >
        {menu.items.map((entry) => {
          if (entry.kind === 'separator') {
            return <div key={entry.id} role="separator" className="my-1 h-px bg-sidebar-border" />;
          }
          if (entry.kind === 'submenu') {
            const isSubOpen = openSubmenuId === entry.id;
            const isHighlighted = activeId === entry.id || isSubOpen;
            return (
              <button
                key={entry.id}
                ref={(el) => {
                  if (el) itemRefs.current.set(entry.id, el);
                  else itemRefs.current.delete(entry.id);
                }}
                type="button"
                role="menuitem"
                aria-haspopup="menu"
                aria-expanded={isSubOpen}
                tabIndex={activeId === entry.id ? 0 : -1}
                disabled={entry.disabled}
                onMouseEnter={() => {
                  setActiveId(entry.id);
                  setOpenSubmenuId(entry.id);
                  const firstSub = getActionableEntries(entry.items)[0]?.id ?? null;
                  setSubActiveId(firstSub);
                }}
                onClick={() => {
                  setActiveId(entry.id);
                  setOpenSubmenuId((prev) => (prev === entry.id ? null : entry.id));
                  const firstSub = getActionableEntries(entry.items)[0]?.id ?? null;
                  setSubActiveId(firstSub);
                }}
                className={`flex h-7 w-full cursor-pointer items-center gap-2 rounded-lg px-2 text-left text-fg transition-colors outline-none disabled:pointer-events-none disabled:opacity-40 ${
                  isHighlighted ? 'bg-sidebar-row-hover' : 'hover:bg-sidebar-row-hover'
                }`}
              >
                {entry.icon && (
                  <span className="grid size-3.5 shrink-0 place-items-center text-sidebar-muted">
                    {entry.icon}
                  </span>
                )}
                <span className="min-w-0 flex-1 truncate">{entry.label}</span>
                <ChevronRight className="size-3 shrink-0 text-sidebar-muted" aria-hidden="true" />
              </button>
            );
          }

          const isHighlighted = activeId === entry.id;
          return (
            <button
              key={entry.id}
              ref={(el) => {
                if (el) itemRefs.current.set(entry.id, el);
                else itemRefs.current.delete(entry.id);
              }}
              type="button"
              role="menuitem"
              tabIndex={activeId === entry.id ? 0 : -1}
              disabled={entry.disabled}
              onMouseEnter={() => {
                setActiveId(entry.id);
                setOpenSubmenuId(null);
                setSubActiveId(null);
              }}
              onClick={() => {
                onClose();
                entry.onSelect();
              }}
              className={`flex h-7 w-full cursor-pointer items-center gap-2 rounded-lg px-2 text-left transition-colors outline-none disabled:pointer-events-none disabled:opacity-40 ${
                entry.tone === 'danger'
                  ? isHighlighted
                    ? 'bg-[var(--status-block-bg)] text-block'
                    : 'text-block hover:bg-[var(--status-block-bg)]'
                  : isHighlighted
                    ? 'bg-sidebar-row-hover text-fg'
                    : 'text-fg hover:bg-sidebar-row-hover'
              }`}
            >
              {entry.icon && (
                <span className="grid size-3.5 shrink-0 place-items-center text-sidebar-muted">
                  {entry.icon}
                </span>
              )}
              <span className="min-w-0 flex-1 truncate">{entry.label}</span>
              {entry.detail && (
                <span className="tnum shrink-0 text-[10.5px] text-sidebar-muted">{entry.detail}</span>
              )}
              {entry.shortcut && (
                <span className="shrink-0 text-[10.5px] text-fg-faint">{entry.shortcut}</span>
              )}
            </button>
          );
        })}
      </div>

      {openSubmenuEntry && submenuCoords && (
        <div
          ref={subRef}
          role="menu"
          aria-label={openSubmenuEntry.label}
          data-testid="sidebar-context-submenu"
          onKeyDown={handleSubmenuKeyDown}
          style={{ left: submenuCoords.left, top: submenuCoords.top }}
          className="animate-pop-in dropdown-glass fixed z-[151] min-w-48 max-w-64 overflow-hidden rounded-xl p-1 text-xs shadow-xl shadow-black/25 outline-none"
        >
          {openSubmenuEntry.items.map((entry) => {
            if (entry.kind === 'separator') {
              return <div key={entry.id} role="separator" className="my-1 h-px bg-sidebar-border" />;
            }
            if (entry.kind === 'submenu') return null;
            const isHighlighted = subActiveId === entry.id;
            return (
              <button
                key={entry.id}
                ref={(el) => {
                  if (el) subItemRefs.current.set(entry.id, el);
                  else subItemRefs.current.delete(entry.id);
                }}
                type="button"
                role="menuitem"
                tabIndex={subActiveId === entry.id ? 0 : -1}
                disabled={entry.disabled}
                onMouseEnter={() => setSubActiveId(entry.id)}
                onClick={() => {
                  onClose();
                  entry.onSelect();
                }}
                className={`flex h-7 w-full cursor-pointer items-center gap-2 rounded-lg px-2 text-left transition-colors outline-none disabled:pointer-events-none disabled:opacity-40 ${
                  entry.tone === 'danger'
                    ? isHighlighted
                      ? 'bg-[var(--status-block-bg)] text-block'
                      : 'text-block hover:bg-[var(--status-block-bg)]'
                    : isHighlighted
                      ? 'bg-sidebar-row-hover text-fg'
                      : 'text-fg hover:bg-sidebar-row-hover'
                }`}
              >
                {entry.icon && (
                  <span className="grid size-3.5 shrink-0 place-items-center text-sidebar-muted">
                    {entry.icon}
                  </span>
                )}
                <span className="min-w-0 flex-1 truncate">{entry.label}</span>
                {entry.detail && (
                  <span className="tnum shrink-0 text-[10.5px] text-sidebar-muted">{entry.detail}</span>
                )}
                {entry.shortcut && (
                  <span className="shrink-0 text-[10.5px] text-fg-faint">{entry.shortcut}</span>
                )}
              </button>
            );
          })}
        </div>
      )}
    </>
  );
}
