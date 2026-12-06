/**
 * Runtime Tauri v2 bridge.
 *
 * Talks to the desktop shell through `window.__TAURI_INTERNALS__.invoke` so the
 * web bundle never needs `@tauri-apps/api` as a hard dependency. Every helper
 * degrades gracefully in a plain browser: reads resolve to `null`, writes are
 * no-ops that report `false`.
 *
 * Commands mirror `apps/desktop/src-tauri/src/lib.rs`:
 *   get_desktop_env, get_coordinator_url, set_coordinator_url { url }
 */

export const DEFAULT_COORDINATOR_URL = 'http://127.0.0.1:8787';

export interface DesktopEnv {
  isDesktop: boolean;
  os: string;
  arch: string;
  version: string;
}

type InvokeFn = (cmd: string, args?: Record<string, unknown>) => Promise<unknown>;

function tauriInvoke(): InvokeFn | null {
  const internals: unknown = (globalThis as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__;
  if (!internals || typeof internals !== 'object') return null;
  const invoke: unknown = (internals as { invoke?: unknown }).invoke;
  return typeof invoke === 'function' ? (invoke as InvokeFn) : null;
}

function toError(reason: unknown): Error {
  if (reason instanceof Error) return reason;
  if (typeof reason === 'string' && reason) return new Error(reason);
  return new Error('Desktop command failed');
}

/** Invoke a desktop command. Resolves `null` outside Tauri; rejects with an `Error` on command failure. */
async function invokeDesktop(cmd: string, args?: Record<string, unknown>): Promise<unknown> {
  const invoke = tauriInvoke();
  if (!invoke) return null;
  try {
    return await invoke.call((globalThis as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__, cmd, args ?? {});
  } catch (reason) {
    throw toError(reason);
  }
}

/** True when running inside the Factory Tauri desktop shell. */
export function isTauriDesktop(): boolean {
  return tauriInvoke() !== null;
}

/** Best-effort macOS detection (used for traffic-light insets and ⌘ hints). */
export function isMacPlatform(): boolean {
  const nav = globalThis.navigator as (Navigator & { userAgentData?: { platform?: string } }) | undefined;
  const platform = nav?.userAgentData?.platform ?? nav?.platform ?? '';
  return /mac|iphone|ipad/i.test(platform);
}

/** Desktop runtime metadata, or `null` in browser mode / on failure. */
export async function getDesktopEnv(): Promise<DesktopEnv | null> {
  if (!isTauriDesktop()) return null;
  try {
    const raw = await invokeDesktop('get_desktop_env');
    if (!raw || typeof raw !== 'object') return null;
    const env = raw as Partial<Record<keyof DesktopEnv, unknown>>;
    return {
      isDesktop: env.isDesktop === true,
      os: typeof env.os === 'string' ? env.os : 'unknown',
      arch: typeof env.arch === 'string' ? env.arch : 'unknown',
      version: typeof env.version === 'string' ? env.version : '0.0.0',
    };
  } catch {
    return null;
  }
}

/**
 * Validate a Coordinator URL with the same rules the desktop shell enforces:
 * absolute http(s), a host, no credentials, query, or fragment.
 * Returns the trimmed URL without trailing slashes, or `null` when invalid.
 */
export function normalizeCoordinatorUrl(raw: unknown): string | null {
  if (typeof raw !== 'string') return null;
  const value = raw.trim();
  if (!value || /[\u0000-\u001f\u007f\s\\]/.test(value)) return null;
  const scheme = /^([a-z][a-z0-9+.-]*):\/\//i.exec(value)?.[1]?.toLowerCase();
  if (scheme !== 'http' && scheme !== 'https') return null;
  let url: URL;
  try {
    url = new URL(value);
  } catch {
    return null;
  }
  if (
    (url.protocol !== 'http:' && url.protocol !== 'https:') || !url.hostname || url.username ||
    url.password || url.search || url.hash || value.includes('?') || value.includes('#')
  ) {
    return null;
  }
  return value.replace(/\/+$/, '');
}

/** Persisted Coordinator URL from the desktop shell, or `null` in browser mode / on failure. */
export async function getCoordinatorUrl(): Promise<string | null> {
  if (!isTauriDesktop()) return null;
  try {
    const raw = await invokeDesktop('get_coordinator_url');
    return normalizeCoordinatorUrl(raw);
  } catch {
    return null;
  }
}

/**
 * Persist the Coordinator URL in the desktop shell.
 * Resolves `true` when saved, `false` in browser mode (no-op).
 * Rejects with a descriptive `Error` for invalid URLs or desktop write failures.
 */
export async function setCoordinatorUrl(url: string): Promise<boolean> {
  if (!isTauriDesktop()) return false;
  const normalized = normalizeCoordinatorUrl(url);
  if (!normalized) {
    throw new Error('Coordinator URL must be an absolute HTTP(S) URL without credentials, a query, or a fragment');
  }
  await invokeDesktop('set_coordinator_url', { url: normalized });
  return true;
}
