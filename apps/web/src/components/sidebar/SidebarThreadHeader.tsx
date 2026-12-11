// Unified search + scope + compose header adapted from pingdotgg/t3code (MIT) SidebarThreadHeader.tsx.
import { History, Search, SquarePen, X } from 'lucide-react';
import { useEffect, useRef, useState } from 'react';
import type { KeyboardEvent, MouseEvent, ReactNode, RefObject } from 'react';
import { isMacPlatform } from '../../lib/desktop';
import { SidebarTooltip } from './SidebarTooltip';

export interface SidebarThreadHeaderProps {
  readonly hasRepos: boolean;
  readonly showNewRunInRepoHint?: boolean;
  readonly projectScope: ReactNode;
  readonly onNewRun: (event: MouseEvent<HTMLButtonElement>) => void;
  readonly searchInputRef: RefObject<HTMLInputElement | null>;
  readonly searchQuery: string;
  readonly searchHistory: readonly string[];
  readonly onSearchQueryChange: (value: string) => void;
  readonly onSearchKeyDown: (event: KeyboardEvent<HTMLInputElement>) => void;
  readonly onClearSearch: () => void;
  readonly onClearSearchHistory: () => void;
  readonly isSearching: boolean;
  readonly searchResultCount: number;
  readonly activeSearchResultIndex: number;
}

export function SidebarThreadHeader({
  hasRepos,
  showNewRunInRepoHint = false,
  projectScope,
  onNewRun,
  searchInputRef,
  searchQuery,
  searchHistory,
  onSearchQueryChange,
  onSearchKeyDown,
  onClearSearch,
  onClearSearchHistory,
  isSearching,
  searchResultCount,
  activeSearchResultIndex,
}: SidebarThreadHeaderProps) {
  const [historyOpen, setHistoryOpen] = useState(false);
  const [highlightedHistoryIndex, setHighlightedHistoryIndex] = useState(0);
  const historyRef = useRef<HTMLDivElement | null>(null);
  const historyItemRefs = useRef<Array<HTMLButtonElement | null>>([]);
  const resultsVisible = isSearching && searchResultCount > 0;
  const activeResultExists = resultsVisible && activeSearchResultIndex < searchResultCount;
  const historyTotal = searchHistory.length + 1; // entries + "Clear search history"

  const mac = isMacPlatform();
  const newRunShortcut = mac ? '⌘N' : 'Ctrl+N';
  const newRunInRepoShortcut = mac ? '⌘⇧N' : 'Ctrl+Shift+N';

  useEffect(() => {
    if (!historyOpen) return;
    setHighlightedHistoryIndex(0);
    const focusTimer = setTimeout(() => {
      historyItemRefs.current[0]?.focus();
    }, 0);

    function onPointerDown(event: PointerEvent) {
      if (!historyRef.current?.contains(event.target as Node | null)) {
        setHistoryOpen(false);
      }
    }
    function onKeyDown(event: globalThis.KeyboardEvent) {
      if (event.key === 'Escape') {
        event.preventDefault();
        event.stopPropagation();
        setHistoryOpen(false);
        searchInputRef.current?.focus();
      }
    }
    window.addEventListener('pointerdown', onPointerDown, true);
    window.addEventListener('keydown', onKeyDown, true);
    return () => {
      clearTimeout(focusTimer);
      window.removeEventListener('pointerdown', onPointerDown, true);
      window.removeEventListener('keydown', onKeyDown, true);
    };
  }, [historyOpen, searchInputRef]);

  function focusHistoryItem(index: number) {
    const clamped = ((index % historyTotal) + historyTotal) % historyTotal;
    setHighlightedHistoryIndex(clamped);
    historyItemRefs.current[clamped]?.focus();
  }

  function handleHistoryMenuKeyDown(event: KeyboardEvent<HTMLDivElement>) {
    if (event.nativeEvent.isComposing || event.keyCode === 229) return;
    if (event.key === 'ArrowDown') {
      event.preventDefault();
      focusHistoryItem(highlightedHistoryIndex + 1);
    } else if (event.key === 'ArrowUp') {
      event.preventDefault();
      focusHistoryItem(highlightedHistoryIndex - 1);
    } else if (event.key === 'Home') {
      event.preventDefault();
      focusHistoryItem(0);
    } else if (event.key === 'End') {
      event.preventDefault();
      focusHistoryItem(historyTotal - 1);
    } else if (event.key === 'Enter') {
      event.preventDefault();
      if (highlightedHistoryIndex < searchHistory.length) {
        const picked = searchHistory[highlightedHistoryIndex];
        if (picked !== undefined) {
          onSearchQueryChange(picked);
        }
      } else {
        onClearSearchHistory();
        onClearSearch();
      }
      setHistoryOpen(false);
      searchInputRef.current?.focus();
    } else if (event.key === 'Escape') {
      event.preventDefault();
      event.stopPropagation();
      setHistoryOpen(false);
      searchInputRef.current?.focus();
    }
  }

  function handleSearchInputKeyDown(event: KeyboardEvent<HTMLInputElement>) {
    if (event.nativeEvent.isComposing || event.keyCode === 229) return;
    onSearchKeyDown(event);
  }

  return (
    <div
      data-sidebar="group"
      className="relative z-[1] flex w-full min-w-0 shrink-0 flex-col p-[var(--sidebar-content-inset)]"
    >
      <div className="isolate flex items-center gap-1">
        <div className="flex h-8 min-w-0 flex-1 items-center gap-2 rounded-md px-2 py-1.5 text-sm font-medium text-sidebar-muted transition-colors hover:bg-sidebar-row-hover hover:text-sidebar-fg focus-within:bg-sidebar-row-hover focus-within:text-sidebar-fg focus-within:ring-1 focus-within:ring-inset focus-within:ring-[var(--focus-ring)]">
          <Search className="size-4 shrink-0 text-[var(--sidebar-icon-color)]" aria-hidden="true" />
          <input
            ref={searchInputRef}
            type="search"
            value={searchQuery}
            onChange={(event) => onSearchQueryChange(event.currentTarget.value)}
            onKeyDown={handleSearchInputKeyDown}
            placeholder="Search"
            aria-label="Search runs"
            role="combobox"
            aria-autocomplete="list"
            aria-expanded={resultsVisible}
            aria-controls={resultsVisible ? 'sidebar-run-search-results' : undefined}
            aria-activedescendant={
              activeResultExists ? `sidebar-run-search-result-${activeSearchResultIndex}` : undefined
            }
            spellCheck={false}
            autoComplete="off"
            className="min-w-0 flex-1 bg-transparent p-0 text-sm font-medium leading-normal text-sidebar-fg outline-none placeholder:text-sidebar-muted focus-visible:outline-none [&::-webkit-search-cancel-button]:hidden"
          />

          {searchHistory.length > 0 && (
            <div ref={historyRef} className="relative flex shrink-0 items-center">
              <button
                type="button"
                aria-label="Recent searches"
                aria-haspopup="menu"
                aria-expanded={historyOpen}
                onClick={() => setHistoryOpen((prev) => !prev)}
                onKeyDown={(event) => {
                  if (event.key === 'ArrowDown' && !historyOpen) {
                    event.preventDefault();
                    setHistoryOpen(true);
                  }
                }}
                className="grid size-5 shrink-0 place-items-center rounded text-sidebar-muted transition-colors hover:bg-sidebar-row-active hover:text-sidebar-fg"
              >
                <History className="size-3" />
              </button>
              {historyOpen && (
                <div
                  role="menu"
                  aria-label="Recent searches"
                  onKeyDown={handleHistoryMenuKeyDown}
                  className="animate-pop-in dropdown-glass absolute right-0 top-full z-50 mt-1.5 w-48 overflow-hidden rounded-lg p-1 shadow-xl shadow-black/25"
                >
                  {searchHistory.map((item, index) => (
                    <button
                      key={item}
                      ref={(el) => {
                        historyItemRefs.current[index] = el;
                      }}
                      type="button"
                      role="menuitem"
                      tabIndex={highlightedHistoryIndex === index ? 0 : -1}
                      onMouseEnter={() => setHighlightedHistoryIndex(index)}
                      onClick={() => {
                        onSearchQueryChange(item);
                        setHistoryOpen(false);
                        searchInputRef.current?.focus();
                      }}
                      className={`flex h-7 w-full items-center rounded-md px-2 text-left text-xs text-fg transition-colors ${
                        highlightedHistoryIndex === index ? 'bg-sidebar-row-hover' : 'hover:bg-sidebar-row-hover'
                      }`}
                    >
                      <span className="truncate">{item}</span>
                    </button>
                  ))}
                  <div className="my-1 h-px bg-sidebar-border" />
                  <button
                    ref={(el) => {
                      historyItemRefs.current[searchHistory.length] = el;
                    }}
                    type="button"
                    role="menuitem"
                    tabIndex={highlightedHistoryIndex === searchHistory.length ? 0 : -1}
                    onMouseEnter={() => setHighlightedHistoryIndex(searchHistory.length)}
                    onClick={() => {
                      onClearSearchHistory();
                      onClearSearch();
                      setHistoryOpen(false);
                      searchInputRef.current?.focus();
                    }}
                    className={`flex h-7 w-full items-center rounded-md px-2 text-left text-xs text-sidebar-muted transition-colors hover:text-fg ${
                      highlightedHistoryIndex === searchHistory.length
                        ? 'bg-sidebar-row-hover text-fg'
                        : 'hover:bg-sidebar-row-hover'
                    }`}
                  >
                    Clear search history
                  </button>
                </div>
              )}
            </div>
          )}

          {isSearching && (
            <button
              type="button"
              aria-label="Clear run search"
              onClick={() => {
                onClearSearch();
                searchInputRef.current?.focus();
              }}
              className="grid size-5 shrink-0 place-items-center rounded text-sidebar-muted transition-colors hover:bg-sidebar-row-active hover:text-sidebar-fg"
            >
              <X className="size-3" />
            </button>
          )}
        </div>

        <div className="flex shrink-0 items-center">
          {hasRepos ? projectScope : null}
          <SidebarTooltip
            label={
              !hasRepos ? (
                'Add a repository to start a run'
              ) : showNewRunInRepoHint ? (
                <span className="flex flex-col gap-0.5">
                  <span>{`New run (${newRunShortcut})`}</span>
                  <span className="text-fg-muted">
                    {`New run in current repo: Shift+click (${newRunInRepoShortcut})`}
                  </span>
                </span>
              ) : (
                `New run (${newRunShortcut})`
              )
            }
            side="bottom"
          >
            <button
              type="button"
              aria-label="New run"
              disabled={!hasRepos}
              onClick={onNewRun}
              className="relative grid size-7 shrink-0 place-items-center rounded-[var(--control-radius)] text-[var(--sidebar-icon-color)] transition-colors outline-none hover:bg-sidebar-row-hover hover:text-sidebar-fg active:bg-sidebar-row-active focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-[var(--focus-ring)] disabled:pointer-events-none disabled:opacity-40"
            >
              <SquarePen className="size-4" />
            </button>
          </SidebarTooltip>
        </div>
      </div>
    </div>
  );
}
