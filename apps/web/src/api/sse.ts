import type { FactoryClient } from './client';
import type { StreamEvent } from '../types/factory';

export type SseStatus = 'connecting' | 'live' | 'reconnecting' | 'disconnected' | 'demo';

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
