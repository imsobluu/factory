import type { FactoryClient } from './client';
import type { StreamEvent } from '../types/factory';

export type SseStatus = 'connecting' | 'live' | 'reconnecting' | 'disconnected';

// A historical sync emits one event per imported day. Keep those events off
// the dashboard refresh path and only notify open Usage and provider views.
export function createUsageUpdates() {
  const listeners = new Set<() => void>();
  let timer: ReturnType<typeof setTimeout> | undefined;
  function refresh() {
    clearTimeout(timer);
    for (const listener of listeners) listener();
  }
  return {
    subscribe(listener: () => void) {
      listeners.add(listener);
      return () => {
        listeners.delete(listener);
        if (!listeners.size) clearTimeout(timer);
      };
    },
    handle(kind: string) {
      if (kind !== 'usage_rates' && kind !== 'usage_synced') return false;
      if (listeners.size) {
        clearTimeout(timer);
        timer = setTimeout(refresh, 2_000);
      }
      return true;
    },
    refresh,
  };
}

export function connectEvents(
  client: FactoryClient,
  onEvent: (event: StreamEvent) => void,
  onStatus: (status: SseStatus) => void,
): () => void {
  const controller = new AbortController();
  const { signal } = controller;
  let timer: ReturnType<typeof setTimeout> | undefined;
  let attempt = 0;

  async function connect() {
    try {
      const response = await client.events(signal);
      if (!response.body || !response.headers.get('content-type')?.startsWith('text/event-stream')) {
        await response.body?.cancel();
        throw new Error('Expected a Factory event stream');
      }
      const reader = response.body.getReader();
      try {
        if (signal.aborted) return;
        onStatus('live');
        const decoder = new TextDecoder();
        let pending = '';
        let type = 'message';
        let data: string[] = [];
        let skipLF = false;

        while (!signal.aborted) {
          const chunk = await reader.read();
          if (chunk.done || signal.aborted) break;
          const text = decoder.decode(chunk.value, { stream: true });
          if (!text) continue;
          pending += skipLF && text.startsWith('\n') ? text.slice(1) : text;
          const lines = pending.split(/\r\n|\r|\n/);
          skipLF = pending.endsWith('\r');
          pending = lines.pop() ?? '';

          for (const line of lines) {
            if (signal.aborted) return;
            if (!line) {
              if (data.length) {
                const raw = data.join('\n');
                let payload: StreamEvent['data'] = {};
                try {
                  const parsed: unknown = JSON.parse(raw);
                  if (parsed && typeof parsed === 'object' && !Array.isArray(parsed)) {
                    payload = parsed as Record<string, unknown>;
                  }
                } catch {
                  payload = { raw };
                }
                onEvent({ type, data: payload });
              }
              type = 'message';
              data = [];
              continue;
            }
            const colon = line.indexOf(':');
            const field = colon < 0 ? line : line.slice(0, colon);
            const value = colon < 0 ? '' : line.slice(colon + 1).replace(/^ /, '');
            if (field === 'event') type = value || 'message';
            if (field === 'data') data.push(value);
            // A received field or keepalive proves the stream stayed up.
            attempt = 0;
          }
        }
      } finally {
        await reader.cancel().catch(() => {});
        reader.releaseLock();
      }
    } catch {
      if (signal.aborted) return;
    }
    if (signal.aborted) return;
    onStatus('reconnecting');
    timer = setTimeout(connect, Math.min(15_000, 1000 * 1.6 ** Math.min(++attempt, 6)));
  }

  onStatus('connecting');
  void connect();
  return () => {
    controller.abort();
    clearTimeout(timer);
  };
}
