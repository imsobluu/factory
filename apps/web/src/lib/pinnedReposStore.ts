// Shared reactive store for pinned repositories across Sidebar, SidebarProjectScopeMenu,
// and CommandPalette (mirrors pingdotgg/t3code's single project-pin store with cross-tab sync).
import { useSyncExternalStore } from 'react';

export const PINNED_REPOS_STORAGE_KEY = 'factory:palette:pinned-repos';

const listeners = new Set<() => void>();
let cachedRaw: string | null | undefined;
let cachedList: readonly string[] = [];

function readFromStorage(): readonly string[] {
  try {
    const raw = window.localStorage.getItem(PINNED_REPOS_STORAGE_KEY);
    if (raw === cachedRaw) return cachedList;
    cachedRaw = raw;
    if (!raw) {
      cachedList = [];
      return cachedList;
    }
    const parsed: unknown = JSON.parse(raw);
    cachedList = Array.isArray(parsed)
      ? parsed.filter((item): item is string => typeof item === 'string' && item.length > 0)
      : [];
    return cachedList;
  } catch {
    return cachedList;
  }
}

function notify() {
  for (const listener of listeners) {
    listener();
  }
}

if (typeof window !== 'undefined' && typeof window.addEventListener === 'function') {
  window.addEventListener('storage', (event) => {
    if (event.key === PINNED_REPOS_STORAGE_KEY || event.key === null) {
      cachedRaw = undefined;
      notify();
    }
  });
}

export function getPinnedReposSnapshot(): readonly string[] {
  return readFromStorage();
}

export function subscribePinnedRepos(listener: () => void): () => void {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}

export function setPinnedRepos(next: readonly string[]): void {
  const unique = [...new Set(next.filter((item) => typeof item === 'string' && item.length > 0))];
  const serialized = JSON.stringify(unique);
  cachedRaw = serialized;
  cachedList = unique;
  try {
    window.localStorage.setItem(PINNED_REPOS_STORAGE_KEY, serialized);
  } catch {
    // Ignore storage errors in restricted contexts.
  }
  notify();
}

export function togglePinnedRepo(repoName: string): void {
  const current = getPinnedReposSnapshot();
  if (current.includes(repoName)) {
    setPinnedRepos(current.filter((item) => item !== repoName));
  } else {
    setPinnedRepos([repoName, ...current]);
  }
}

const EMPTY_SERVER_SNAPSHOT: readonly string[] = [];

export function usePinnedRepos(): readonly string[] {
  return useSyncExternalStore(
    subscribePinnedRepos,
    getPinnedReposSnapshot,
    () => EMPTY_SERVER_SNAPSHOT,
  );
}
