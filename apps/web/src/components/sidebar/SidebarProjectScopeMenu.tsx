// Project scope dropdown adapted from pingdotgg/t3code (MIT) SidebarProjectScopeMenu.tsx.
import { Check, Folder, FolderPlus, FolderTree, LayoutList, Pin, PinOff, Plus, Search } from 'lucide-react';
import { useEffect, useMemo, useRef, useState } from 'react';
import type { ReactNode } from 'react';
import { ProjectMonogram } from './ProjectMonogram';
import { SidebarTooltip } from './SidebarTooltip';

export interface RepoScopeOption {
  readonly name: string;
  readonly runCount: number;
  readonly activeCount: number;
  readonly pinned?: boolean;
}

const STATUS_OPTIONS: readonly { value: string; label: string }[] = [
  { value: '', label: 'All' },
  { value: 'active', label: 'Active' },
  { value: 'pass', label: 'Pass' },
  { value: 'block', label: 'Block' },
];

function ScopeIconWithCheck({
  isSelected,
  children,
}: {
  readonly isSelected: boolean;
  readonly children: ReactNode;
}) {
  return (
    <span className="relative flex shrink-0">
      {children}
      {isSelected && (
        <span className="pointer-events-none absolute -right-1 -bottom-1 grid size-3 place-items-center rounded-full bg-accent ring-2 ring-surface">
          <Check className="size-2 text-accent-fg" strokeWidth={4} aria-hidden="true" />
        </span>
      )}
    </span>
  );
}

export function SidebarProjectScopeMenu({
  repos,
  selectedRepos,
  statusFilter,
  groupByRepo,
  onSetSelectedRepos,
  onToggleRepo,
  onTogglePinRepo,
  onChangeStatusFilter,
  onToggleGroupByRepo,
  onOpenNewRunForRepo,
  onOpenConfigureRepos,
}: {
  readonly repos: readonly RepoScopeOption[];
  readonly selectedRepos: readonly string[];
  readonly statusFilter: string;
  readonly groupByRepo: boolean;
  readonly onSetSelectedRepos: (repos: readonly string[]) => void;
  readonly onToggleRepo: (repo: string) => void;
  readonly onTogglePinRepo?: (repo: string) => void;
  readonly onChangeStatusFilter: (status: string) => void;
  readonly onToggleGroupByRepo: () => void;
  readonly onOpenNewRunForRepo: (repo: string) => void;
  readonly onOpenConfigureRepos?: () => void;
}) {
  const [open, setOpen] = useState(false);
  const [query, setQuery] = useState('');
  const [coords, setCoords] = useState<{ top: number; left: number } | null>(null);
  const triggerRef = useRef<HTMLButtonElement | null>(null);
  const popupRef = useRef<HTMLDivElement | null>(null);
  const searchRef = useRef<HTMLInputElement | null>(null);

  const selectedSet = useMemo(() => new Set(selectedRepos), [selectedRepos]);
  const scopedRepos = useMemo(
    () => repos.filter((repo) => selectedSet.has(repo.name)),
    [repos, selectedSet],
  );

  const filteredRepos = useMemo(() => {
    const q = query.trim().toLowerCase();
    if (!q) return repos;
    return repos.filter((repo) => repo.name.toLowerCase().includes(q));
  }, [query, repos]);

  useEffect(() => {
    if (!open) return;
    const rect = triggerRef.current?.getBoundingClientRect();
    if (rect) {
      const width = Math.min(288, window.innerWidth - 16);
      const left = Math.min(Math.max(8, rect.left), window.innerWidth - width - 8);
      setCoords({ top: rect.bottom + 6, left });
    }
    const focusTimer = setTimeout(() => searchRef.current?.focus(), 10);

    function onPointerDown(event: PointerEvent) {
      const target = event.target as Node | null;
      if (!target) return;
      if (popupRef.current?.contains(target) || triggerRef.current?.contains(target)) return;
      setOpen(false);
    }
    function onKeyDown(event: KeyboardEvent) {
      if (event.key === 'Escape') {
        event.stopPropagation();
        setOpen(false);
        triggerRef.current?.focus();
      }
    }
    window.addEventListener('pointerdown', onPointerDown, true);
    window.addEventListener('keydown', onKeyDown, true);
    return () => {
      clearTimeout(focusTimer);
      window.removeEventListener('pointerdown', onPointerDown, true);
      window.removeEventListener('keydown', onKeyDown, true);
    };
  }, [open]);

  const tooltipLabel =
    scopedRepos.length > 0
      ? `Repositories: ${scopedRepos.map((repo) => repo.name).join(', ')}`
      : statusFilter
        ? `Repositories · Status: ${statusFilter}`
        : 'Repositories & view';

  return (
    <div className="relative flex shrink-0 items-center">
      <SidebarTooltip label={tooltipLabel} side="bottom">
        <button
          ref={triggerRef}
          type="button"
          aria-label="Filter repositories"
          aria-haspopup="menu"
          aria-expanded={open}
          onClick={() => {
            setQuery('');
            setOpen((prev) => !prev);
          }}
          className={`relative grid size-7 shrink-0 place-items-center rounded-[var(--control-radius)] transition-colors outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-[var(--focus-ring)] ${
            open || scopedRepos.length > 0 || Boolean(statusFilter)
              ? 'bg-sidebar-row-selected text-sidebar-fg'
              : 'text-[var(--sidebar-icon-color)] hover:bg-sidebar-row-hover hover:text-sidebar-fg'
          }`}
        >
          {scopedRepos.length > 1 ? (
            <span className="flex shrink-0 items-center">
              {scopedRepos.slice(0, 2).map((repo, index) => (
                <span
                  key={repo.name}
                  className={
                    index === 0 ? 'flex' : '-ml-1 flex rounded-[25%] bg-sidebar ring-2 ring-sidebar'
                  }
                >
                  <ProjectMonogram name={repo.name} className="size-3.5" />
                </span>
              ))}
            </span>
          ) : scopedRepos[0] ? (
            <ProjectMonogram name={scopedRepos[0].name} className="size-4" />
          ) : (
            <Folder className="size-4" />
          )}
          {Boolean(statusFilter) && (
            <span
              aria-hidden="true"
              className="dot dot-running absolute right-1 top-1 size-1.5!"
            />
          )}
        </button>
      </SidebarTooltip>

      {open && coords && (
        <div
          ref={popupRef}
          role="menu"
          aria-label="Repository scope"
          style={{ top: coords.top, left: coords.left }}
          className="animate-pop-in dropdown-glass fixed z-50 flex w-[min(18rem,calc(100vw-1rem))] flex-col overflow-hidden rounded-lg shadow-xl shadow-black/25"
        >
          {/* Search projects input (T3 Code ComboboxSearchInput) */}
          <div className="flex items-center gap-2 border-b border-sidebar-border px-2.5 py-2">
            <Search className="size-3.5 shrink-0 text-sidebar-muted" aria-hidden="true" />
            <input
              ref={searchRef}
              type="search"
              value={query}
              onChange={(event) => setQuery(event.target.value)}
              placeholder="Search repositories..."
              aria-label="Search repositories"
              spellCheck={false}
              autoComplete="off"
              className="min-w-0 flex-1 bg-transparent text-xs text-fg outline-none placeholder:text-sidebar-muted [&::-webkit-search-cancel-button]:hidden"
            />
          </div>

          {/* Repository list */}
          <div className="max-h-60 overflow-y-auto p-1">
            {!query.trim() && onOpenConfigureRepos && (
              <button
                type="button"
                role="menuitem"
                onClick={() => {
                  setOpen(false);
                  onOpenConfigureRepos();
                }}
                className="flex h-8 w-full items-center gap-2.5 rounded-md px-2 text-left text-sm text-fg transition-colors hover:bg-sidebar-row-hover"
              >
                <FolderPlus className="size-4 shrink-0 text-sidebar-muted" />
                <span className="min-w-0 flex-1 truncate">Add repository</span>
              </button>
            )}
            {!query.trim() && (
              <button
                type="button"
                role="menuitemradio"
                aria-checked={selectedRepos.length === 0}
                onClick={() => {
                  onSetSelectedRepos([]);
                  setOpen(false);
                }}
                className="flex h-8 w-full items-center gap-2.5 rounded-md px-2 text-left text-sm text-fg transition-colors hover:bg-sidebar-row-hover"
              >
                <ScopeIconWithCheck isSelected={selectedRepos.length === 0}>
                  <Folder className="size-4 shrink-0 text-sidebar-muted" />
                </ScopeIconWithCheck>
                <span className="min-w-0 flex-1 truncate">All repositories</span>
                <span className="size-6 shrink-0" />
              </button>
            )}

            {filteredRepos.length === 0 ? (
              <p className="px-2 py-4 text-center text-xs text-sidebar-muted">
                No matching repositories.
              </p>
            ) : (
              filteredRepos.map((repo) => {
                const isSelected = selectedSet.has(repo.name);
                return (
                  <div
                    key={repo.name}
                    className="group/scope-row relative flex items-center rounded-md hover:bg-sidebar-row-hover"
                  >
                    <button
                      type="button"
                      role="menuitemcheckbox"
                      aria-checked={isSelected}
                      onClick={(event) => {
                        if (event.shiftKey) {
                          onToggleRepo(repo.name);
                          return;
                        }
                        onSetSelectedRepos(
                          isSelected && selectedRepos.length === 1 ? [] : [repo.name],
                        );
                        setOpen(false);
                      }}
                      className="flex h-8 min-w-0 flex-1 items-center gap-2.5 rounded-md px-2 pr-14 text-left text-sm text-fg"
                    >
                      <ScopeIconWithCheck isSelected={isSelected}>
                        <ProjectMonogram name={repo.name} className="size-4" />
                      </ScopeIconWithCheck>
                      <span className="min-w-0 flex-1 truncate">{repo.name}</span>
                      {repo.activeCount > 0 && (
                        <span
                          className="dot dot-running shrink-0"
                          title={`${repo.activeCount} active`}
                        />
                      )}
                      {repo.runCount > 0 && (
                        <span className="tnum text-xs text-sidebar-muted group-hover/scope-row:invisible">
                          {repo.runCount}
                        </span>
                      )}
                    </button>
                    <span className="absolute right-1 flex items-center gap-0.5">
                      {onTogglePinRepo && (
                        <button
                          type="button"
                          aria-label={repo.pinned ? `Unpin ${repo.name}` : `Pin ${repo.name}`}
                          title={repo.pinned ? `Unpin ${repo.name}` : `Pin ${repo.name}`}
                          onClick={(event) => {
                            event.stopPropagation();
                            onTogglePinRepo(repo.name);
                          }}
                          className={`grid size-6 place-items-center rounded-md text-sidebar-muted transition-opacity hover:bg-sidebar-row-active hover:text-fg focus-visible:opacity-100 ${
                            repo.pinned ? 'opacity-100' : 'opacity-0 group-hover/scope-row:opacity-100'
                          }`}
                        >
                          {repo.pinned ? <PinOff className="size-3" /> : <Pin className="size-3" />}
                        </button>
                      )}
                      <button
                        type="button"
                        aria-label={`New run in ${repo.name}`}
                        title={`New run in ${repo.name}`}
                        onClick={(event) => {
                          event.stopPropagation();
                          setOpen(false);
                          onOpenNewRunForRepo(repo.name);
                        }}
                        className="grid size-6 place-items-center rounded-md text-sidebar-muted opacity-0 transition-opacity hover:bg-sidebar-row-active hover:text-fg focus-visible:opacity-100 group-hover/scope-row:opacity-100"
                      >
                        <Plus className="size-3.5" />
                      </button>
                    </span>
                  </div>
                );
              })
            )}
          </div>

          {/* Status filter & layout toggle footer */}
          <div className="space-y-1.5 border-t border-sidebar-border p-2">
            <div className="flex items-center justify-between gap-1">
              <span className="px-1 text-[11px] font-medium text-sidebar-muted">Status</span>
              <div role="radiogroup" aria-label="Status filter" className="flex items-center gap-0.5">
                {STATUS_OPTIONS.map((opt) => {
                  const active = statusFilter === opt.value;
                  return (
                    <button
                      key={opt.label}
                      type="button"
                      role="radio"
                      aria-checked={active}
                      onClick={() => onChangeStatusFilter(opt.value)}
                      className={`h-6 rounded-md px-2 text-[11px] font-medium transition-colors ${
                        active
                          ? 'bg-sidebar-row-active text-fg'
                          : 'text-sidebar-muted hover:bg-sidebar-row-hover hover:text-fg'
                      }`}
                    >
                      {opt.label}
                    </button>
                  );
                })}
              </div>
            </div>

            <button
              type="button"
              onClick={() => {
                onToggleGroupByRepo();
                setOpen(false);
              }}
              className="flex h-7 w-full items-center gap-2 rounded-md px-1.5 text-xs text-sidebar-muted transition-colors hover:bg-sidebar-row-hover hover:text-fg"
            >
              {groupByRepo ? (
                <LayoutList className="size-3.5 shrink-0" />
              ) : (
                <FolderTree className="size-3.5 shrink-0" />
              )}
              <span className="flex-1 text-left">
                {groupByRepo ? 'Switch to card list' : 'Group by repository'}
              </span>
              <span className="text-[10.5px] text-fg-faint">Shift+click multi</span>
            </button>
          </div>
        </div>
      )}
    </div>
  );
}
