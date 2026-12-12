import { useSyncExternalStore } from 'react';

const STORAGE_KEY = 'factory:usage-limits-show-used';
let sessionOverride: boolean | undefined;

function readPreference(): boolean {
  if (typeof window === 'undefined') return false;
  if (sessionOverride !== undefined) return sessionOverride;
  try {
    return window.localStorage.getItem(STORAGE_KEY) === 'true';
  } catch {
    return false;
  }
}

function subscribe(onChange: () => void) {
  const storageChanged = (event: StorageEvent) => {
    if (event.key === STORAGE_KEY || event.key === null) onChange();
  };
  window.addEventListener('storage', storageChanged);
  window.addEventListener(STORAGE_KEY, onChange);
  return () => {
    window.removeEventListener('storage', storageChanged);
    window.removeEventListener(STORAGE_KEY, onChange);
  };
}

export function useUsageLimitsShowUsed(): boolean {
  return useSyncExternalStore(subscribe, readPreference, readPreference);
}

export function setUsageLimitsShowUsed(showUsed: boolean) {
  if (typeof window === 'undefined') return;
  try {
    if (showUsed) window.localStorage.setItem(STORAGE_KEY, 'true');
    else window.localStorage.removeItem(STORAGE_KEY);
    sessionOverride = undefined;
  } catch {
    // Keep the setting for this tab when browser storage is unavailable.
    sessionOverride = showUsed;
  }
  // The native storage event only fires in other tabs.
  window.dispatchEvent(new Event(STORAGE_KEY));
}
