// Slash commands (/) and @ mentions floating menu for the New Run composer,
// adapted from pingdotgg/t3code (MIT) ChatComposer command menu.
import {
  Bookmark,
  Bug,
  Eraser,
  GitCommitHorizontal,
  GitPullRequest,
  Hash,
  Layers,
  ListTree,
  Server,
  Shield,
  ShieldAlert,
  Sparkles,
  Trash2,
} from 'lucide-react';
import { useEffect, useRef } from 'react';
import type { ReactNode } from 'react';
import type { AgentCli, BlueprintKind, RiskTier, RunSummary, Worker } from '../../types/factory';
import { ProviderIcon } from '../ProviderIcon';
import { ProjectMonogram } from '../sidebar/ProjectMonogram';

export interface ComposerTriggerMatch {
  readonly kind: 'slash' | 'mention';
  readonly query: string;
  readonly start: number;
  readonly end: number;
}

export interface ComposerCommandItem {
  readonly id: string;
  readonly kind: 'slash' | 'mention';
  readonly label: string;
  readonly description: string;
  readonly badge?: string;
  readonly icon: ReactNode;
  readonly action:
    | { type: 'blueprint'; blueprint: BlueprintKind }
    | { type: 'builder'; builder: AgentCli | '' }
    | { type: 'delivery'; draftPr: boolean }
    | { type: 'risk'; riskTier: RiskTier }
    | { type: 'plan' }
    | { type: 'stash' }
    | { type: 'clear' }
    | { type: 'mention-repo'; repo: string }
    | { type: 'mention-worker'; worker: Worker }
    | { type: 'mention-run'; run: RunSummary };
}

/** Detect an active `/` slash command or `@` mention immediately preceding the caret. */
export function detectComposerTrigger(
  text: string,
  caretIndex: number,
): ComposerTriggerMatch | null {
  const before = text.slice(0, caretIndex);
  const slashMatch = /(?:^|\s)(\/([a-zA-Z0-9_-]*))$/.exec(before);
  if (slashMatch) {
    const token = slashMatch[1];
    return {
      kind: 'slash',
      query: slashMatch[2].toLowerCase(),
      start: caretIndex - token.length,
      end: caretIndex,
    };
  }

  const mentionMatch = /(?:^|\s)(@([a-zA-Z0-9_.:/-]*))$/.exec(before);
  if (mentionMatch) {
    const token = mentionMatch[1];
    return {
      kind: 'mention',
      query: mentionMatch[2].toLowerCase(),
      start: caretIndex - token.length,
      end: caretIndex,
    };
  }

  return null;
}

export function buildSlashCommandItems(query: string): ComposerCommandItem[] {
  const all: ComposerCommandItem[] = [
    {
      id: 'slash:bugfix',
      kind: 'slash',
      label: '/bugfix',
      description: 'Switch blueprint to Bugfix (repro-first)',
      badge: 'Blueprint',
      icon: <Bug className="size-3.5" />,
      action: { type: 'blueprint', blueprint: 'bugfix' },
    },
    {
      id: 'slash:feature',
      kind: 'slash',
      label: '/feature',
      description: 'Switch blueprint to Feature',
      badge: 'Blueprint',
      icon: <Sparkles className="size-3.5" />,
      action: { type: 'blueprint', blueprint: 'feature' },
    },
    {
      id: 'slash:security',
      kind: 'slash',
      label: '/security',
      description: 'Switch blueprint to Security regression',
      badge: 'Blueprint',
      icon: <ShieldAlert className="size-3.5" />,
      action: { type: 'blueprint', blueprint: 'security' },
    },
    {
      id: 'slash:gc',
      kind: 'slash',
      label: '/gc',
      description: 'Switch blueprint to repository GC / drift cleanup',
      badge: 'Blueprint',
      icon: <Trash2 className="size-3.5" />,
      action: { type: 'blueprint', blueprint: 'gc' },
    },
    {
      id: 'slash:compact',
      kind: 'slash',
      label: '/compact',
      description: 'Switch blueprint to rule compaction',
      badge: 'Blueprint',
      icon: <Layers className="size-3.5" />,
      action: { type: 'blueprint', blueprint: 'compact' },
    },
    {
      id: 'slash:draft-pr',
      kind: 'slash',
      label: '/draft-pr',
      description: 'Push branch and open a Draft PR/MR',
      badge: 'Delivery',
      icon: <GitPullRequest className="size-3.5" />,
      action: { type: 'delivery', draftPr: true },
    },
    {
      id: 'slash:local',
      kind: 'slash',
      label: '/local',
      description: 'Commit locally without pushing',
      badge: 'Delivery',
      icon: <GitCommitHorizontal className="size-3.5" />,
      action: { type: 'delivery', draftPr: false },
    },
    {
      id: 'slash:codex',
      kind: 'slash',
      label: '/codex',
      description: 'Use OpenAI Codex builder',
      badge: 'Builder',
      icon: <ProviderIcon provider="codex" className="size-3.5" />,
      action: { type: 'builder', builder: 'codex' },
    },
    {
      id: 'slash:claude',
      kind: 'slash',
      label: '/claude',
      description: 'Use Anthropic Claude builder',
      badge: 'Builder',
      icon: <ProviderIcon provider="claude" className="size-3.5" />,
      action: { type: 'builder', builder: 'claude' },
    },
    {
      id: 'slash:antigravity',
      kind: 'slash',
      label: '/antigravity',
      description: 'Use Google Antigravity builder',
      badge: 'Builder',
      icon: <ProviderIcon provider="antigravity" className="size-3.5" />,
      action: { type: 'builder', builder: 'antigravity' },
    },
    {
      id: 'slash:auto',
      kind: 'slash',
      label: '/auto',
      description: 'Reset builder to coordinator auto-routing',
      badge: 'Builder',
      icon: <Sparkles className="size-3.5" />,
      action: { type: 'builder', builder: '' },
    },
    {
      id: 'slash:t0',
      kind: 'slash',
      label: '/t0',
      description: 'Set risk tier to T0 (low risk)',
      badge: 'Risk',
      icon: <Shield className="size-3.5" />,
      action: { type: 'risk', riskTier: 't0' },
    },
    {
      id: 'slash:t1',
      kind: 'slash',
      label: '/t1',
      description: 'Set risk tier to T1 (standard)',
      badge: 'Risk',
      icon: <Shield className="size-3.5" />,
      action: { type: 'risk', riskTier: 't1' },
    },
    {
      id: 'slash:t2',
      kind: 'slash',
      label: '/t2',
      description: 'Set risk tier to T2 (high-risk boundary)',
      badge: 'Risk',
      icon: <Shield className="size-3.5" />,
      action: { type: 'risk', riskTier: 't2' },
    },
    {
      id: 'slash:plan',
      kind: 'slash',
      label: '/plan',
      description: 'Preview coordinator execution plan',
      badge: 'Action',
      icon: <ListTree className="size-3.5" />,
      action: { type: 'plan' },
    },
    {
      id: 'slash:stash',
      kind: 'slash',
      label: '/stash',
      description: 'Save prompt to stash queue for later (⌥S)',
      badge: 'Action',
      icon: <Bookmark className="size-3.5" />,
      action: { type: 'stash' },
    },
    {
      id: 'slash:clear',
      kind: 'slash',
      label: '/clear',
      description: 'Clear current prompt text',
      badge: 'Action',
      icon: <Eraser className="size-3.5" />,
      action: { type: 'clear' },
    },
  ];

  if (!query) return all;
  return all.filter(
    (item) =>
      item.label.toLowerCase().includes(query) ||
      item.description.toLowerCase().includes(query) ||
      (item.badge?.toLowerCase().includes(query) ?? false),
  );
}

export function buildMentionItems({
  query,
  repoNames,
  workers,
  runs,
}: {
  readonly query: string;
  readonly repoNames: readonly string[];
  readonly workers: readonly Worker[];
  readonly runs: readonly RunSummary[];
}): ComposerCommandItem[] {
  const items: ComposerCommandItem[] = [];

  for (const name of repoNames) {
    if (!query || name.toLowerCase().includes(query)) {
      items.push({
        id: `mention:repo:${name}`,
        kind: 'mention',
        label: `@${name}`,
        description: 'Target repository',
        badge: 'Repo',
        icon: <ProjectMonogram name={name} className="size-3.5" />,
        action: { type: 'mention-repo', repo: name },
      });
    }
  }

  for (const worker of workers) {
    const label = worker.label || worker.worker_id;
    const hay = `${label} ${worker.worker_id} ${worker.os} ${worker.tags.join(' ')}`.toLowerCase();
    if (!query || hay.includes(query)) {
      items.push({
        id: `mention:worker:${worker.worker_id}`,
        kind: 'mention',
        label: `@${label}`,
        description: `${worker.os}/${worker.arch} · ${worker.status}`,
        badge: 'Worker',
        icon: <Server className="size-3.5" />,
        action: { type: 'mention-worker', worker },
      });
    }
  }

  for (const run of runs.slice(0, 12)) {
    const title = (run.task || run.branch || run.run_id).split('\n')[0];
    const hay = `${run.run_id} ${run.repo} ${title} ${run.issue ?? ''}`.toLowerCase();
    if (!query || hay.includes(query)) {
      items.push({
        id: `mention:run:${run.run_id}`,
        kind: 'mention',
        label: run.issue ? `#${run.issue}` : `@${run.run_id.slice(0, 10)}`,
        description: `${run.repo} · ${title}`,
        badge: run.issue ? 'Issue' : 'Run',
        icon: <Hash className="size-3.5" />,
        action: { type: 'mention-run', run },
      });
    }
  }

  return items.slice(0, 8);
}

export const COMPOSER_COMMAND_LISTBOX_ID = 'composer-command-menu-listbox';

export function getComposerCommandOptionId(itemId: string): string {
  return `composer-cmd-opt-${itemId.replace(/[^a-zA-Z0-9_-]/g, '-')}`;
}

export function ComposerCommandMenu({
  triggerKind,
  items,
  selectedIndex,
  onHoverIndex,
  onSelect,
}: {
  readonly triggerKind: 'slash' | 'mention';
  readonly items: readonly ComposerCommandItem[];
  readonly selectedIndex: number;
  readonly onHoverIndex: (index: number) => void;
  readonly onSelect: (item: ComposerCommandItem) => void;
}) {
  const listRef = useRef<HTMLDivElement | null>(null);

  useEffect(() => {
    const list = listRef.current;
    if (!list) return;
    const activeEl = list.querySelector<HTMLElement>('[aria-selected="true"]');
    activeEl?.scrollIntoView({ block: 'nearest' });
  }, [selectedIndex, items]);

  if (items.length === 0) return null;

  return (
    <div
      id={COMPOSER_COMMAND_LISTBOX_ID}
      role="listbox"
      aria-label={triggerKind === 'slash' ? 'Slash commands' : 'Mentions'}
      data-testid="composer-command-menu"
      className="animate-pop-in dropdown-glass absolute bottom-full left-0 right-0 z-40 mb-2 overflow-hidden rounded-xl p-1 shadow-xl shadow-black/25"
    >
      <div className="flex items-center justify-between px-2 py-1 text-[10.5px] font-medium text-fg-faint">
        <span>{triggerKind === 'slash' ? 'Slash commands' : 'Mention repo, worker, or run'}</span>
        <span>↑↓ navigate · ↵ apply</span>
      </div>
      <div ref={listRef} className="max-h-56 overflow-y-auto">
        {items.map((item, index) => {
          const active = index === selectedIndex;
          return (
            <button
              key={item.id}
              id={getComposerCommandOptionId(item.id)}
              type="button"
              role="option"
              aria-selected={active}
              onMouseEnter={() => onHoverIndex(index)}
              onMouseDown={(event) => {
                // Keep textarea focus intact when clicking a command.
                event.preventDefault();
                onSelect(item);
              }}
              className={`flex h-8 w-full cursor-pointer items-center gap-2.5 rounded-lg px-2 text-left text-xs transition-colors ${
                active ? 'bg-active text-fg' : 'text-fg hover:bg-hover'
              }`}
            >
              <span className="grid size-4 shrink-0 place-items-center text-fg-muted">
                {item.icon}
              </span>
              <span className="shrink-0 font-mono text-xs font-medium text-fg">{item.label}</span>
              <span className="min-w-0 flex-1 truncate text-[11.5px] text-fg-muted">
                {item.description}
              </span>
              {item.badge && (
                <span className="shrink-0 rounded bg-input px-1.5 py-0.5 text-[10px] font-medium text-fg-faint">
                  {item.badge}
                </span>
              )}
            </button>
          );
        })}
      </div>
    </div>
  );
}
