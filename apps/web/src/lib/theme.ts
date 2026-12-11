export type ThemePreference = 'system' | 'dark' | 'light';
export type ResolvedTheme = 'dark' | 'light';

const STORAGE_KEY = 'factory_theme';

export function loadThemePreference(): ThemePreference {
  if (typeof window === 'undefined') return 'dark';
  try {
    const raw = window.localStorage.getItem(STORAGE_KEY);
    if (raw === 'system' || raw === 'dark' || raw === 'light') return raw;
  } catch {
    // Ignore restricted storage contexts.
  }
  return 'dark';
}

export function saveThemePreference(pref: ThemePreference): void {
  if (typeof window === 'undefined') return;
  try {
    window.localStorage.setItem(STORAGE_KEY, pref);
  } catch {
    // Ignore restricted storage contexts.
  }
}

export function resolveTheme(pref: ThemePreference, systemPrefersLight?: boolean): ResolvedTheme {
  if (pref === 'light' || pref === 'dark') return pref;
  if (typeof systemPrefersLight === 'boolean') return systemPrefersLight ? 'light' : 'dark';
  if (typeof window !== 'undefined' && typeof window.matchMedia === 'function') {
    return window.matchMedia('(prefers-color-scheme: light)').matches ? 'light' : 'dark';
  }
  return 'dark';
}

let transitionResetFrame: number | null = null;

export function applyTheme(pref: ThemePreference): ResolvedTheme {
  const resolved = resolveTheme(pref);
  if (typeof document !== 'undefined') {
    const root = document.documentElement;
    root.classList.add('no-transitions');
    root.dataset.theme = resolved;
    root.style.colorScheme = resolved;
    // Force layout reflow so the theme swap commits while transitions are suppressed.
    void root.offsetHeight;
    if (typeof window !== 'undefined' && typeof window.requestAnimationFrame === 'function') {
      if (transitionResetFrame !== null && typeof window.cancelAnimationFrame === 'function') {
        window.cancelAnimationFrame(transitionResetFrame);
      }
      transitionResetFrame = window.requestAnimationFrame(() => {
        transitionResetFrame = null;
        root.classList.remove('no-transitions');
      });
    } else {
      root.classList.remove('no-transitions');
    }
  }
  return resolved;
}
