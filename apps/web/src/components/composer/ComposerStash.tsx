// Prompt Stash shoulder tab & floating dropdown menu adapted from pingdotgg/t3code (MIT):
// ComposerStashBadge.tsx & ComposerStashMenu.tsx.
import { Bookmark, FileText, X } from 'lucide-react';
import { useEffect, useRef, useState } from 'react';
import type { RefObject } from 'react';
import { formatRelativeTime } from '../../lib/format';
import { stashSnippet } from '../../lib/composerStore';
import type { PromptStashEntry } from '../../lib/composerStore';

const COMPOSER_TEXTBOX_SELECTOR = 'textarea, [role="textbox"]';

// A stash action can close the menu before a held Enter/Backspace stops repeating.
function suppressHeldKey(key: 'Backspace' | 'Enter', composerContainer: HTMLElement | null) {
  const heldKey = new AbortController();
  const capture = { capture: true, signal: heldKey.signal };
  const onKey = (event: KeyboardEvent) => {
    if (event.key !== key) return;
    if (event.type === 'keyup' || !event.repeat) {
      heldKey.abort();
      return;
    }
    if (
      composerContainer &&
      !(event.target instanceof Node && composerContainer.contains(event.target))
    ) {
      return;
    }
    event.preventDefault();
    event.stopPropagation();
  };
  window.addEventListener('keydown', onKey, capture);
  window.addEventListener('keyup', onKey, capture);
  window.addEventListener('blur', () => heldKey.abort(), { signal: heldKey.signal });
}

export function ComposerStashBadge({
  count,
  menuOpen,
  onToggleMenu,
}: {
  readonly count: number;
  readonly menuOpen: boolean;
  readonly onToggleMenu: () => void;
}) {
  if (count === 0) return null;
  return (
    <div
      data-composer-shoulder-tab=""
      data-composer-popover
      className="flex w-full justify-end px-3"
    >
      <button
        type="button"
        data-prompt-stash-badge="true"
        aria-label={`Stashed prompts: ${count}. Open stash.`}
        aria-expanded={menuOpen}
        onPointerDown={(event) => event.preventDefault()}
        onMouseDown={(event) => event.preventDefault()}
        onClick={onToggleMenu}
        className={`inline-flex h-6 cursor-pointer items-center gap-1.5 rounded-t-lg border border-b-0 border-[var(--composer-outline)] bg-[var(--composer-surface)] px-2.5 text-xs transition-colors outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-[var(--focus-ring)] ${
          menuOpen ? 'pointer-events-none text-fg' : 'text-fg-muted hover:text-fg'
        }`}
      >
        <Bookmark className="size-3 shrink-0" aria-hidden="true" />
        <span>Stash</span>
        <span className="tnum rounded bg-input px-1 text-[10.5px] text-fg-muted">{count}</span>
      </button>
    </div>
  );
}

export function ComposerStashMenu({
  entries,
  composerContainerRef,
  onRestore,
  onDelete,
  onClose,
}: {
  readonly entries: readonly PromptStashEntry[];
  readonly composerContainerRef?: RefObject<HTMLElement | null>;
  readonly onRestore: (entry: PromptStashEntry) => void;
  readonly onDelete: (entry: PromptStashEntry) => void;
  readonly onClose: () => void;
}) {
  const [highlightedId, setHighlightedId] = useState<string | null>(entries[0]?.id ?? null);
  const highlightedEntry = entries.find((entry) => entry.id === highlightedId) ?? entries[0];
  const drawerRef = useRef<HTMLDivElement | null>(null);
  const focusBeforeOpenRef = useRef<HTMLElement | null>(null);

  const latestRef = useRef({
    entries,
    highlightedEntry,
    composerContainerRef,
    onRestore,
    onDelete,
    onClose,
  });
  latestRef.current = {
    entries,
    highlightedEntry,
    composerContainerRef,
    onRestore,
    onDelete,
    onClose,
  };

  useEffect(() => {
    const drawer = drawerRef.current;
    const active = document.activeElement;
    if (
      drawer &&
      active instanceof HTMLElement &&
      active !== document.body &&
      !drawer.contains(active) &&
      !focusBeforeOpenRef.current
    ) {
      focusBeforeOpenRef.current = active;
    }

    const onKeyDown = (event: KeyboardEvent) => {
      if (event.isComposing || event.keyCode === 229) return;
      const currentDrawer = drawerRef.current;
      if (!currentDrawer) return;

      const {
        entries: currentEntries,
        highlightedEntry: currentHighlighted,
        composerContainerRef: containerRef,
        onRestore: restore,
        onDelete: remove,
        onClose: close,
      } = latestRef.current;

      const target = event.target;
      const container = containerRef?.current ?? null;
      const textbox = container?.querySelector<HTMLElement>(COMPOSER_TEXTBOX_SELECTOR) ?? null;
      if (
        !(target instanceof Node) ||
        (target !== document.body &&
          !(target instanceof Element && target.closest('[data-prompt-stash-badge="true"]')) &&
          !currentDrawer.contains(target) &&
          !(textbox ? textbox.contains(target) : container?.contains(target)))
      ) {
        return;
      }

      if (event.key === 'Escape') {
        event.preventDefault();
        event.stopPropagation();
        close();
        const focusBeforeOpen = focusBeforeOpenRef.current;
        if (focusBeforeOpen?.isConnected) {
          focusBeforeOpen.focus({ preventScroll: true });
        } else {
          textbox?.focus({ preventScroll: true });
        }
        return;
      }

      if (event.key === 'ArrowDown' || event.key === 'ArrowUp') {
        if (currentEntries.length === 0) return;
        if (event.shiftKey || event.altKey || event.metaKey || event.ctrlKey) return;
        event.preventDefault();
        event.stopPropagation();
        const currentIndex = currentEntries.findIndex(
          (entry) => entry.id === currentHighlighted?.id,
        );
        const offset = event.key === 'ArrowDown' ? 1 : -1;
        const normalizedIndex = currentIndex >= 0 ? currentIndex : offset === 1 ? -1 : 0;
        const nextIndex = (normalizedIndex + offset + currentEntries.length) % currentEntries.length;
        setHighlightedId(currentEntries[nextIndex]?.id ?? null);
        const nextButton =
          currentDrawer.querySelectorAll<HTMLButtonElement>('[data-stash-restore]')[nextIndex];
        nextButton?.scrollIntoView({ block: 'nearest' });
        if (currentDrawer.contains(document.activeElement)) {
          nextButton?.focus({ preventScroll: true });
        }
        return;
      }

      if (event.key === 'Enter') {
        if (event.shiftKey || event.altKey || event.metaKey || event.ctrlKey) {
          if (
            target instanceof Element &&
            currentDrawer.contains(target) &&
            target.closest('[data-stash-restore]')
          ) {
            event.preventDefault();
          }
          return;
        }
        if (
          currentDrawer.contains(target) &&
          target instanceof Element &&
          target.closest('button:not([data-stash-restore])')
        ) {
          return;
        }
        if (!currentHighlighted) return;
        event.preventDefault();
        event.stopPropagation();
        if (event.repeat) return;
        suppressHeldKey('Enter', container);
        restore(currentHighlighted);
        return;
      }

      if (
        event.key === 'Backspace' &&
        (event.metaKey || event.ctrlKey) &&
        !event.shiftKey &&
        !event.altKey
      ) {
        if (!currentHighlighted) return;
        event.preventDefault();
        event.stopPropagation();
        if (event.repeat) return;
        suppressHeldKey('Backspace', container);
        remove(currentHighlighted);
      }
    };

    window.addEventListener('keydown', onKeyDown, true);
    return () => {
      window.removeEventListener('keydown', onKeyDown, true);
    };
  }, []);

  return (
    <div
      ref={drawerRef}
      tabIndex={-1}
      role="dialog"
      aria-label="Stashed prompts"
      data-testid="composer-stash-menu"
      data-composer-popover
      className="animate-pop-in dropdown-glass absolute bottom-full left-0 right-0 z-40 mb-2 overflow-hidden rounded-xl border border-sidebar-border p-1.5 shadow-xl shadow-black/25 outline-none"
    >
      <div className="flex items-center justify-between px-2 py-1 text-[11px] font-medium text-fg-muted">
        <span className="inline-flex items-center gap-1.5">
          <Bookmark className="size-3" aria-hidden="true" />
          <span>Stashed prompts</span>
          <span className="text-fg-faint">· ⌥S to stash</span>
        </span>
        <button
          type="button"
          aria-label="Close stash"
          onPointerDown={(event) => event.preventDefault()}
          onClick={onClose}
          className="grid size-5 cursor-pointer place-items-center rounded text-fg-muted hover:bg-hover hover:text-fg"
        >
          <X className="size-3" />
        </button>
      </div>
      {entries.length === 0 ? (
        <p className="px-2 py-3 text-center text-xs text-fg-muted">
          No stashed prompts. Press ⌥S to set a draft aside.
        </p>
      ) : (
        <ul role="list" className="max-h-48 space-y-0.5 overflow-y-auto">
          {entries.map((entry) => {
            const snippet = stashSnippet(entry);
            const isHighlighted = highlightedEntry?.id === entry.id;
            return (
              <li
                key={entry.id}
                data-stash-entry={entry.id}
                data-highlighted={isHighlighted ? 'true' : undefined}
                onMouseMove={() => {
                  if (highlightedId !== entry.id) setHighlightedId(entry.id);
                }}
                onFocus={() => setHighlightedId(entry.id)}
                className={`group/stash relative flex items-center gap-2 rounded-lg px-2 py-1.5 transition-colors ${
                  isHighlighted ? 'bg-active text-fg' : 'text-fg hover:bg-hover'
                }`}
              >
                <FileText className="size-3.5 shrink-0 text-fg-muted" aria-hidden="true" />
                <button
                  type="button"
                  data-stash-restore={entry.id}
                  aria-label={`Restore stashed prompt: ${snippet}`}
                  onPointerDown={(event) => event.preventDefault()}
                  onClick={() => onRestore(entry)}
                  className="min-w-0 flex-1 cursor-pointer truncate text-left text-xs text-fg/85 outline-none before:absolute before:inset-0 before:rounded-lg hover:text-fg focus-visible:before:ring-2 focus-visible:before:ring-inset focus-visible:before:ring-[var(--focus-ring)]"
                >
                  {snippet}
                </button>
                <time
                  dateTime={new Date(entry.createdAt).toISOString()}
                  className="tnum shrink-0 text-[10.5px] text-fg-faint max-sm:hidden"
                >
                  {formatRelativeTime(Math.floor(entry.createdAt / 1000))}
                </time>
                <button
                  type="button"
                  aria-label="Delete stashed prompt"
                  onPointerDown={(event) => event.preventDefault()}
                  onClick={(event) => {
                    event.stopPropagation();
                    onDelete(entry);
                  }}
                  className="relative z-10 grid size-5 shrink-0 cursor-pointer place-items-center rounded text-fg-muted opacity-70 transition-opacity hover:bg-hover hover:text-fg hover:opacity-100"
                >
                  <X className="size-3" />
                </button>
              </li>
            );
          })}
        </ul>
      )}
    </div>
  );
}
