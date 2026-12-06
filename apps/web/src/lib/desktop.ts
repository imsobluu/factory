/**
 * Runtime Tauri v2 bridge.
 *
 * Talks to the desktop shell through `window.__TAURI_INTERNALS__.invoke` so the
 * web bundle never needs `@tauri-apps/api` as a hard dependency. Every helper
 * degrades gracefully in a plain browser, with `null` reads and no-op writes.
 *
 * Commands mirror `apps/desktop/src-tauri/src/lib.rs`.
 */

import type { RunSummary, StreamEvent } from '../types/factory';
import { statusMeta } from './format';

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

export async function updateTrayStatus(active: number, queued: number, onlineWorkers: number): Promise<void> {
  await invokeDesktop('update_tray_status', { active, queued, onlineWorkers });
}

export interface RunNotification {
  runId: string;
  repo: string;
  status: string;
  summary: string;
}

export async function notifyRunComplete(run: RunNotification): Promise<void> {
  await invokeDesktop('notify_run_complete', { ...run });
}

export async function getSavedToken(): Promise<string | null> {
  const token = await invokeDesktop('get_saved_token');
  return typeof token === 'string' ? token : null;
}

export async function setSavedToken(token: string): Promise<boolean> {
  return await invokeDesktop('set_saved_token', { token }) === true;
}

export async function clearSavedToken(): Promise<boolean> {
  return await invokeDesktop('clear_saved_token') === true;
}

export function createRunCompletionTracker(notify: (run: RunNotification) => Promise<void>) {
  let previous = new Map<string, RunSummary>();
  const reported = new Set<string>();

  function complete(runId: string, repo: string, status: string, summary: string) {
    if (reported.has(runId) || statusMeta(status).isActive) return;
    const oldest = reported.values().next().value;
    if (reported.size >= 500 && oldest !== undefined) reported.delete(oldest);
    reported.add(runId);
    void notify({ runId, repo, status, summary }).catch(() => {});
  }

  return {
    observe(runs: RunSummary[]) {
      for (const run of runs) {
        const before = previous.get(run.run_id);
        if (before && statusMeta(before.status).isActive) {
          complete(run.run_id, run.repo, run.status, run.task);
        }
      }
      previous = new Map(runs.map((run) => [run.run_id, run]));
    },
    event({ type, data }: StreamEvent) {
      if (type !== 'run_completed' && !(type === 'run_updated' && data.type === 'run_cancelled')) return;
      const { run_id: id, repo, status } = data;
      if (typeof id !== 'string' || typeof status !== 'string') return;
      const before = previous.get(id);
      const name = typeof repo === 'string' ? repo : before?.repo;
      if (name) complete(id, name, status, before?.task ?? '');
    },
  };
}
