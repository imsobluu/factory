// Prompt Stash shoulder tab & dropdown menu adapted from pingdotgg/t3code (MIT):
// ComposerStashBadge.tsx & ComposerStashMenu.tsx.
import { Bookmark, FileText, X } from 'lucide-react';
import { formatRelativeTime } from '../../lib/format';
import { stashSnippet } from '../../lib/composerStore';
import type { PromptStashEntry } from '../../lib/composerStore';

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
    <div className="mb-1.5 flex w-full justify-end px-1" data-composer-popover>
      <button
        type="button"
        data-prompt-stash-badge="true"
        aria-label={`Stashed prompts: ${count}. Open stash.`}
        aria-expanded={menuOpen}
        onMouseDown={(event) => event.preventDefault()}
        onClick={onToggleMenu}
        className={`inline-flex h-6 cursor-pointer items-center gap-1.5 rounded-lg border border-sidebar-border bg-elevated px-2 text-xs transition-colors ${
          menuOpen ? 'text-fg' : 'text-fg-muted hover:text-fg'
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
  onRestore,
  onDelete,
  onClose,
}: {
  readonly entries: readonly PromptStashEntry[];
  readonly onRestore: (entry: PromptStashEntry) => void;
  readonly onDelete: (entry: PromptStashEntry) => void;
  readonly onClose: () => void;
}) {
  return (
    <div
      role="dialog"
      aria-label="Stashed prompts"
      data-testid="composer-stash-menu"
      data-composer-popover
      className="animate-pop-in dropdown-glass mb-2 overflow-hidden rounded-xl border border-sidebar-border p-1.5 shadow-lg shadow-black/20"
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
        <ul className="max-h-48 space-y-0.5 overflow-y-auto">
          {entries.map((entry) => {
            const snippet = stashSnippet(entry);
            return (
              <li
                key={entry.id}
                data-stash-entry={entry.id}
                className="group/stash flex items-center gap-2 rounded-lg px-2 py-1.5 transition-colors hover:bg-sidebar-row-hover"
              >
                <FileText className="size-3.5 shrink-0 text-fg-muted" aria-hidden="true" />
                <button
                  type="button"
                  data-stash-restore={entry.id}
                  aria-label={`Restore stashed prompt: ${snippet}`}
                  onClick={() => onRestore(entry)}
                  className="min-w-0 flex-1 cursor-pointer truncate text-left text-xs text-fg/85 hover:text-fg"
                >
                  {snippet}
                </button>
                <span className="tnum shrink-0 text-[10.5px] text-fg-faint">
                  {formatRelativeTime(Math.floor(entry.createdAt / 1000))}
                </span>
                <button
                  type="button"
                  aria-label="Delete stashed prompt"
                  onClick={() => onDelete(entry)}
                  className="grid size-5 shrink-0 cursor-pointer place-items-center rounded text-fg-muted opacity-70 transition-opacity hover:bg-hover hover:text-fg hover:opacity-100"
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
