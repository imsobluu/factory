// Prompt history recall and prompt stash queue adapted from pingdotgg/t3code (MIT):
// composerPromptHistory.ts, promptStashStore.ts, useComposerStash.ts.

export interface PromptStashEntry {
  readonly id: string;
  readonly prompt: string;
  readonly issue: string;
  readonly createdAt: number;
}

const HISTORY_STORAGE_KEY = 'factory:composer:history:v1';
const STASH_STORAGE_KEY = 'factory:composer:stash:v1';
const MAX_HISTORY_ITEMS = 50;
const MAX_STASH_ITEMS = 25;

let stashSeq = 0;

function createStashId(): string {
  stashSeq += 1;
  if (typeof globalThis.crypto?.randomUUID === 'function') {
    return `stash_${globalThis.crypto.randomUUID().slice(0, 8)}`;
  }
  return `stash_${Date.now().toString(36)}_${stashSeq}`;
}

export function loadPromptHistory(): string[] {
  try {
    const raw = window.localStorage.getItem(HISTORY_STORAGE_KEY);
    if (!raw) return [];
    const parsed = JSON.parse(raw) as unknown;
    if (!Array.isArray(parsed)) return [];
    return parsed.filter((item): item is string => typeof item === 'string' && item.trim().length > 0);
  } catch {
    return [];
  }
}

export function pushPromptHistory(prompt: string, existing?: readonly string[]): string[] {
  const trimmed = prompt.trim();
  const base = existing ? [...existing] : loadPromptHistory();
  if (!trimmed) return base;
  const next = [trimmed, ...base.filter((item) => item !== trimmed)].slice(0, MAX_HISTORY_ITEMS);
  try {
    window.localStorage.setItem(HISTORY_STORAGE_KEY, JSON.stringify(next));
  } catch {
    // Ignore storage errors in restricted contexts.
  }
  return next;
}

export function loadPromptStash(): PromptStashEntry[] {
  try {
    const raw = window.localStorage.getItem(STASH_STORAGE_KEY);
    if (!raw) return [];
    const parsed = JSON.parse(raw) as unknown;
    if (!Array.isArray(parsed)) return [];
    const entries: PromptStashEntry[] = [];
    for (const item of parsed) {
      if (!item || typeof item !== 'object') continue;
      const rec = item as Record<string, unknown>;
      const id = typeof rec.id === 'string' && rec.id ? rec.id : null;
      const prompt = typeof rec.prompt === 'string' ? rec.prompt : '';
      const issue = typeof rec.issue === 'string' ? rec.issue : '';
      if (!id || (!prompt.trim() && !issue.trim())) continue;
      entries.push({
        id,
        prompt,
        issue,
        createdAt: typeof rec.createdAt === 'number' && Number.isFinite(rec.createdAt) ? rec.createdAt : Date.now(),
      });
    }
    return entries.slice(0, MAX_STASH_ITEMS);
  } catch {
    return [];
  }
}

export function savePromptStash(entries: readonly PromptStashEntry[]): void {
  try {
    window.localStorage.setItem(STASH_STORAGE_KEY, JSON.stringify(entries.slice(0, MAX_STASH_ITEMS)));
  } catch {
    // Ignore storage errors in restricted contexts.
  }
}

export function addPromptStashEntry(
  entries: readonly PromptStashEntry[],
  prompt: string,
  issue = '',
): { readonly entries: PromptStashEntry[]; readonly added: PromptStashEntry | null } {
  if (!prompt.trim() && !issue.trim()) {
    return { entries: [...entries], added: null };
  }
  const entry: PromptStashEntry = {
    id: createStashId(),
    prompt,
    issue,
    createdAt: Date.now(),
  };
  const next = [entry, ...entries].slice(0, MAX_STASH_ITEMS);
  savePromptStash(next);
  return { entries: next, added: entry };
}

export function removePromptStashEntry(
  entries: readonly PromptStashEntry[],
  id: string,
): PromptStashEntry[] {
  const next = entries.filter((entry) => entry.id !== id);
  savePromptStash(next);
  return next;
}

const SNIPPET_MAX_CHARS = 90;
const snippetGraphemes =
  typeof Intl !== 'undefined' && typeof Intl.Segmenter === 'function'
    ? new Intl.Segmenter(undefined, { granularity: 'grapheme' })
    : null;

export function stashSnippet(
  entry: Pick<PromptStashEntry, 'prompt' | 'issue'>,
  maxChars = SNIPPET_MAX_CHARS,
): string {
  const singleLine = entry.prompt.trim().replace(/\s+/g, ' ');
  if (singleLine) {
    if (singleLine.length <= maxChars) return singleLine;
    const segmentedEnd = snippetGraphemes?.segment(singleLine).containing(maxChars)?.index;
    const end =
      segmentedEnd !== undefined && segmentedEnd > 0
        ? segmentedEnd
        : Math.max(1, maxChars - 1);
    return `${singleLine.slice(0, end).trimEnd()}…`;
  }
  const issue = entry.issue.trim().replace(/^#/, '');
  return issue ? `Issue #${issue}` : 'Stashed prompt';
}
