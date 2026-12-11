// Full-canvas New Run composer adapted from pingdotgg/t3code (MIT):
// DraftHeroHeadline.tsx, DraftHeroProjectHeading.tsx, ComposerSurface.tsx,
// ComposerFooterControls.tsx, ComposerPrimaryActions.tsx, ProviderModelPicker.tsx,
// ComposerStashBadge.tsx, ComposerStashMenu.tsx, and BranchToolbar.tsx.
import {
  Bookmark,
  Bug,
  Check,
  ChevronDown,
  ChevronRight,
  CircleDot,
  GitBranch,
  GitCommitHorizontal,
  GitPullRequest,
  Laptop,
  Layers,
  ListTree,
  Loader2,
  Monitor,
  Plus,
  Search,
  Server,
  Shield,
  ShieldAlert,
  Sparkles,
  Tag,
  Trash2,
  X,
} from 'lucide-react';
import { Fragment, useEffect, useMemo, useRef, useState } from 'react';
import type { ComponentType, KeyboardEvent } from 'react';
import {
  addPromptStashEntry,
  loadPromptHistory,
  loadPromptStash,
  pushPromptHistory,
  removePromptStashEntry,
} from '../lib/composerStore';
import type { PromptStashEntry } from '../lib/composerStore';
import { useFactory } from '../store/FactoryContext';
import type {
  AgentCli,
  BlueprintKind,
  EnqueuePayload,
  ExecutionOptions,
  PlanResponse,
  RiskTier,
  Worker,
} from '../types/factory';
import {
  ComposerCommandMenu,
  COMPOSER_COMMAND_LISTBOX_ID,
  buildMentionItems,
  buildSlashCommandItems,
  detectComposerTrigger,
  getComposerCommandOptionId,
} from './composer/ComposerCommandMenu';
import type { ComposerCommandItem } from './composer/ComposerCommandMenu';
import { ComposerStashBadge, ComposerStashMenu } from './composer/ComposerStash';
import { DraftHeroProjectHeading } from './composer/DraftHeroProjectHeading';
import { ModelEffortPicker } from './composer/ModelEffortPicker';
import { ProjectMonogram } from './sidebar/ProjectMonogram';

export interface NewRunDraft {
  repo?: string;
  task: string;
  issue: string;
  blueprint: BlueprintKind;
  riskTier?: RiskTier;
  builder: AgentCli | '';
  model?: string;
  effort?: string;
  baseBranch?: string;
  draftPr: boolean;
  tags?: string;
}

export const EMPTY_NEW_RUN_DRAFT: NewRunDraft = {
  task: '',
  issue: '',
  blueprint: 'bugfix',
  builder: '',
  draftPr: false,
};

export interface NewRunComposerProps {
  draft: NewRunDraft;
  onChangeDraft: (updater: (prev: NewRunDraft) => NewRunDraft) => void;
  onSelectRepo?: (repo: string) => void;
  onEnqueued: (runId: string) => void;
  onDiscard?: () => void;
}

interface BlueprintMeta {
  readonly kind: BlueprintKind;
  readonly label: string;
  readonly description: string;
  readonly icon: ComponentType<{ className?: string }>;
  readonly steps: readonly string[];
}

const BLUEPRINTS: readonly BlueprintMeta[] = [
  {
    kind: 'bugfix',
    label: 'Bugfix',
    description: 'Reproduces the failing case on base first, then fixes and verifies.',
    icon: Bug,
    steps: ['Hydrate', 'Reproduce', 'Implement', 'Verify', 'Holdout', 'Seal', 'Review', 'Commit'],
  },
  {
    kind: 'feature',
    label: 'Feature',
    description: 'Implements a new capability with deterministic checks and cross-model review.',
    icon: Sparkles,
    steps: ['Hydrate', 'Implement', 'Verify', 'Holdout', 'Seal', 'Review', 'Commit'],
  },
  {
    kind: 'security',
    label: 'Security',
    description: 'Proves a security regression on base before patching and running strict review.',
    icon: ShieldAlert,
    steps: ['Hydrate', 'Security regression', 'Patch', 'Verify', 'Holdout', 'Seal', 'Review', 'Commit'],
  },
  {
    kind: 'gc',
    label: 'GC',
    description: 'Scans repository drift and cleans up dead or stale artifacts.',
    icon: Trash2,
    steps: ['Hydrate', 'Scan drift', 'Fix', 'Verify', 'Seal', 'Review', 'Commit'],
  },
  {
    kind: 'compact',
    label: 'Compact',
    description: 'Promotes recurring reviewer BLOCK findings into static repository rules.',
    icon: Layers,
    steps: ['Analyze findings', 'Generate rule', 'Verify', 'Seal', 'Review', 'Commit'],
  },
];

const BLUEPRINT_BY_KIND = Object.fromEntries(
  BLUEPRINTS.map((entry) => [entry.kind, entry]),
) as Record<BlueprintKind, BlueprintMeta>;

const RISK_OPTIONS: readonly { readonly tier: RiskTier; readonly label: string; readonly hint: string }[] = [
  { tier: 't0', label: 'T0', hint: 'Low-risk localized change' },
  { tier: 't1', label: 'T1', hint: 'Standard review & verification' },
  { tier: 't2', label: 'T2', hint: 'High-risk security / core boundary' },
];

type OpenMenu =
  | 'repo'
  | 'attach'
  | 'builder'
  | 'blueprint'
  | 'delivery'
  | 'risk'
  | 'branch'
  | 'worker'
  | null;

function WorkerGlyph({ os, className = 'size-3 shrink-0' }: { readonly os?: string; readonly className?: string }) {
  const lower = (os ?? '').toLowerCase();
  if (lower.includes('mac') || lower.includes('darwin')) {
    return <Laptop className={className} aria-hidden="true" />;
  }
  if (lower.includes('win')) {
    return <Monitor className={className} aria-hidden="true" />;
  }
  return <Server className={className} aria-hidden="true" />;
}

/** Build the ExecutionOptions object only when at least one override is present. */
export function buildExecutionOptions(
  draft: Pick<NewRunDraft, 'model' | 'effort' | 'baseBranch'>,
  defaultBranch?: string | null,
): ExecutionOptions | undefined {
  const model = draft.model?.trim() || undefined;
  const effort = draft.effort?.trim() || undefined;
  const rawBase = draft.baseBranch?.trim() || undefined;
  const base = rawBase && rawBase !== defaultBranch ? rawBase : undefined;
  if (!model && !effort && !base) return undefined;
  return {
    ...(model ? { model } : {}),
    ...(effort ? { effort } : {}),
    ...(base ? { base } : {}),
  };
}

function workerRoutingTags(worker: Worker): string[] {
  const out: string[] = [];
  if (worker.os) out.push(`os:${worker.os.toLowerCase()}`);
  if (worker.arch) out.push(`arch:${worker.arch.toLowerCase()}`);
  return out;
}

function removeTriggerToken(
  text: string,
  start: number,
  end: number,
): { readonly text: string; readonly caret: number } {
  const before = text.slice(0, start);
  const after = text.slice(end);
  if (/(?:^|\n)[ \t]*$/.test(before)) {
    const trimmedAfter = after.replace(/^[ \t]+/, '');
    return { text: `${before}${trimmedAfter}`, caret: before.length };
  }
  if (/[ \t]+$/.test(before) && /^[ \t]+/.test(after)) {
    const trimmedBefore = before.replace(/[ \t]+$/, '');
    const trimmedAfter = after.replace(/^[ \t]+/, '');
    return { text: `${trimmedBefore} ${trimmedAfter}`, caret: trimmedBefore.length + 1 };
  }
  if (!after || /^\n/.test(after)) {
    const trimmedBefore = before.replace(/[ \t]+$/, '');
    return { text: `${trimmedBefore}${after}`, caret: trimmedBefore.length };
  }
  return { text: `${before}${after}`, caret: before.length };
}

export function NewRunComposer({
  draft,
  onChangeDraft,
  onSelectRepo,
  onEnqueued,
  onDiscard,
}: NewRunComposerProps) {
  const { status, config, runs, workers, filters, providerModels, plan, enqueue } = useFactory();

  const repoNames = useMemo(() => {
    const catalogNames = Array.from(
      (config?.toml ?? '').matchAll(/^\s*\[repos\.(?:"([^"\n]+)"|'([^'\n]+)'|([\w-]+))\][ \t]*(?:#.*)?$/gm),
      (entry) => entry[1] ?? entry[2] ?? entry[3],
    );
    const merged = [
      ...new Set(
        [
          ...(status?.repos.map((entry) => entry.name) ?? []),
          ...catalogNames,
          ...runs.map((entry) => entry.repo),
          draft.repo,
          filters.repo,
        ].filter((name): name is string => Boolean(name)),
      ),
    ].sort();
    return merged.length > 0 ? merged : ['factory'];
  }, [config?.toml, draft.repo, filters.repo, runs, status?.repos]);

  const repo = draft.repo ?? (draft.blueprint === 'compact' ? '' : filters.repo || repoNames[0]);
  const repoDefaults = status?.repos.find((entry) => entry.name === repo);
  const minimumRisk = repoDefaults?.risk_tier;
  const riskTier: RiskTier =
    minimumRisk && (!draft.riskTier || draft.riskTier < minimumRisk)
      ? minimumRisk
      : draft.riskTier ?? 't1';
  const effectiveTags = draft.tags ?? repoDefaults?.required_tags.join(', ') ?? '';
  const parsedTagList = useMemo(
    () =>
      [
        ...new Set(
          effectiveTags
            .split(',')
            .map((tag) => tag.trim())
            .filter(Boolean),
        ),
      ],
    [effectiveTags],
  );

  // Known branches for the selected repo (default branch + checkout branch + recent run branches).
  const branchSuggestions = useMemo(() => {
    const list: string[] = [];
    const seen = new Set<string>();
    const add = (value: string | null | undefined) => {
      const trimmed = value?.trim();
      if (!trimmed || seen.has(trimmed)) return;
      seen.add(trimmed);
      list.push(trimmed);
    };
    add(repoDefaults?.default_branch);
    add(repoDefaults?.checkout?.branch);
    add(draft.baseBranch);
    for (const run of runs) {
      if (run.repo === repo && run.branch) add(run.branch);
      if (list.length >= 10) break;
    }
    return list.length > 0 ? list : ['main'];
  }, [draft.baseBranch, repo, repoDefaults?.checkout?.branch, repoDefaults?.default_branch, runs]);

  const activeBranchDisplay = draft.baseBranch?.trim() || repoDefaults?.default_branch || 'main';
  const isCustomBranch =
    Boolean(draft.baseBranch?.trim()) && draft.baseBranch?.trim() !== repoDefaults?.default_branch;

  // Match the currently selected worker if its os:/arch: tags are all present in parsedTagList.
  const matchedWorker = useMemo(() => {
    if (workers.length === 0) return null;
    return (
      workers.find((w) => {
        const wTags = workerRoutingTags(w);
        return wTags.length > 0 && wTags.every((t) => parsedTagList.includes(t));
      }) ?? null
    );
  }, [parsedTagList, workers]);

  const [openMenu, setOpenMenu] = useState<OpenMenu>(null);
  const [repoSearch, setRepoSearch] = useState('');
  const [repoHighlightedIndex, setRepoHighlightedIndex] = useState(0);
  const [branchInput, setBranchInput] = useState('');
  const [branchHighlightedIndex, setBranchHighlightedIndex] = useState(0);
  const [previewBlueprint, setPreviewBlueprint] = useState<BlueprintKind | null>(null);
  const [preview, setPreview] = useState<PlanResponse | null>(null);
  const [error, setError] = useState('');
  const [busy, setBusy] = useState<'plan' | 'enqueue' | null>(null);
  const [transitioningOut, setTransitioningOut] = useState(false);

  // Slash commands & @ mentions state.
  const [caretIndex, setCaretIndex] = useState(0);
  const [commandMenuIndex, setCommandMenuIndex] = useState(0);
  const [commandMenuDismissedAt, setCommandMenuDismissedAt] = useState<string | null>(null);

  // Prompt history recall (↑/↓) and Prompt Stash queue (⌥S).
  const [promptHistory, setPromptHistory] = useState<string[]>(() => loadPromptHistory());
  const historyCursorRef = useRef<{ index: number; savedDraft: string } | null>(null);
  const [stashEntries, setStashEntries] = useState<PromptStashEntry[]>(() => loadPromptStash());
  const [stashMenuOpen, setStashMenuOpen] = useState(false);

  const stackRef = useRef<HTMLDivElement | null>(null);
  const composerShellRef = useRef<HTMLDivElement | null>(null);
  const promptRef = useRef<HTMLTextAreaElement | null>(null);
  const repoSearchRef = useRef<HTMLInputElement | null>(null);
  const repoListRef = useRef<HTMLDivElement | null>(null);
  const branchInputRef = useRef<HTMLInputElement | null>(null);
  const branchListRef = useRef<HTMLDivElement | null>(null);
  const blueprintGroupRef = useRef<HTMLDivElement | null>(null);
  const transitionTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);

  function toggleMenu(menu: Exclude<OpenMenu, null>) {
    setStashMenuOpen(false);
    setOpenMenu((prev) => (prev === menu ? null : menu));
  }

  function openMenuOnly(menu: OpenMenu) {
    if (menu) setStashMenuOpen(false);
    setOpenMenu(menu);
  }

  function toggleStashMenu() {
    setStashMenuOpen((prev) => {
      const next = !prev;
      if (next) setOpenMenu(null);
      return next;
    });
  }

  // Cleanup any pending submit transition timer on unmount.
  useEffect(() => {
    return () => {
      if (transitionTimerRef.current) clearTimeout(transitionTimerRef.current);
    };
  }, []);

  // Focus prompt on mount.
  useEffect(() => {
    promptRef.current?.focus();
  }, []);

  // Auto-size textarea like T3 Code's composer input.
  useEffect(() => {
    const el = promptRef.current;
    if (!el) return;
    el.style.height = 'auto';
    el.style.height = `${Math.min(Math.max(el.scrollHeight, 52), 240)}px`;
  }, [draft.task]);

  // Focus search input or active option when repo, branch, or blueprint popover opens.
  useEffect(() => {
    if (openMenu === 'repo') {
      const initialIdx = repoNames.indexOf(repo);
      setRepoHighlightedIndex(initialIdx >= 0 ? initialIdx : 0);
      const timer = setTimeout(() => repoSearchRef.current?.focus(), 10);
      return () => clearTimeout(timer);
    }
    if (openMenu === 'branch') {
      setBranchInput(draft.baseBranch ?? '');
      const initialIdx = branchSuggestions.indexOf(activeBranchDisplay);
      setBranchHighlightedIndex(initialIdx >= 0 ? initialIdx : 0);
      const timer = setTimeout(() => branchInputRef.current?.focus(), 10);
      return () => clearTimeout(timer);
    }
    if (openMenu === 'blueprint') {
      const timer = setTimeout(() => {
        const selected = blueprintGroupRef.current?.querySelector<HTMLButtonElement>(
          '[aria-checked="true"]',
        );
        selected?.focus();
      }, 10);
      return () => clearTimeout(timer);
    }
    return undefined;
  }, [openMenu]); // eslint-disable-line react-hooks/exhaustive-deps

  // Dismiss any open popover or stash menu on outside click or Escape.
  useEffect(() => {
    if (!openMenu && !stashMenuOpen) return;
    function onPointerDown(event: PointerEvent) {
      const target = event.target as HTMLElement | null;
      if (target?.closest('[data-composer-popover]')) return;
      setOpenMenu(null);
      setStashMenuOpen(false);
    }
    function onKeyDown(event: globalThis.KeyboardEvent) {
      if (event.key === 'Escape' && !event.defaultPrevented) {
        event.stopPropagation();
        setOpenMenu(null);
        setStashMenuOpen(false);
        promptRef.current?.focus();
      }
    }
    window.addEventListener('pointerdown', onPointerDown, true);
    window.addEventListener('keydown', onKeyDown, true);
    return () => {
      window.removeEventListener('pointerdown', onPointerDown, true);
      window.removeEventListener('keydown', onKeyDown, true);
    };
  }, [openMenu, stashMenuOpen]);

  const filteredRepoNames = useMemo(() => {
    const q = repoSearch.trim().toLowerCase();
    if (!q) return repoNames;
    return repoNames.filter((name) => name.toLowerCase().includes(q));
  }, [repoNames, repoSearch]);

  const safeRepoHighlightedIndex =
    filteredRepoNames.length > 0 ? Math.min(repoHighlightedIndex, filteredRepoNames.length - 1) : -1;

  const filteredBranches = useMemo(() => {
    const q = branchInput.trim().toLowerCase();
    if (!q) return branchSuggestions;
    return branchSuggestions.filter((b) => b.toLowerCase().includes(q));
  }, [branchInput, branchSuggestions]);

  const branchMenuItems = useMemo(() => {
    const items: Array<{ readonly kind: 'branch' | 'custom'; readonly value: string; readonly isDefault: boolean }> =
      filteredBranches.map((branch) => ({
        kind: 'branch',
        value: branch,
        isDefault: branch === repoDefaults?.default_branch,
      }));
    const trimmed = branchInput.trim();
    if (trimmed && !branchSuggestions.includes(trimmed)) {
      items.push({
        kind: 'custom',
        value: trimmed,
        isDefault: trimmed === repoDefaults?.default_branch,
      });
    }
    return items;
  }, [branchInput, branchSuggestions, filteredBranches, repoDefaults?.default_branch]);

  const safeBranchHighlightedIndex =
    branchMenuItems.length > 0 ? Math.min(branchHighlightedIndex, branchMenuItems.length - 1) : -1;

  useEffect(() => {
    if (openMenu !== 'repo' || safeRepoHighlightedIndex < 0) return;
    repoListRef.current
      ?.querySelector<HTMLElement>('[data-highlighted="true"]')
      ?.scrollIntoView({ block: 'nearest' });
  }, [openMenu, safeRepoHighlightedIndex]);

  useEffect(() => {
    if (openMenu !== 'branch' || safeBranchHighlightedIndex < 0) return;
    branchListRef.current
      ?.querySelector<HTMLElement>('[data-highlighted="true"]')
      ?.scrollIntoView({ block: 'nearest' });
  }, [openMenu, safeBranchHighlightedIndex]);

  // Detect active `/` or `@` trigger at caret.
  const activeTrigger = useMemo(() => {
    if (openMenu || stashMenuOpen || busy) return null;
    const match = detectComposerTrigger(draft.task, caretIndex);
    if (!match) return null;
    const key = `${match.kind}:${match.start}:${match.query}`;
    if (commandMenuDismissedAt === key) return null;
    return match;
  }, [busy, caretIndex, commandMenuDismissedAt, draft.task, openMenu, stashMenuOpen]);

  const commandItems = useMemo(() => {
    if (!activeTrigger) return [];
    if (activeTrigger.kind === 'slash') {
      return buildSlashCommandItems(activeTrigger.query);
    }
    return buildMentionItems({
      query: activeTrigger.query,
      repoNames,
      workers,
      runs,
    });
  }, [activeTrigger, repoNames, runs, workers]);

  // Clamp highlight index whenever command items change.
  const safeCommandIndex =
    commandItems.length > 0 ? Math.min(commandMenuIndex, commandItems.length - 1) : 0;

  const commandMenuOpen = Boolean(activeTrigger && commandItems.length > 0);
  const activeCommandOptionId = commandMenuOpen
    ? getComposerCommandOptionId(commandItems[safeCommandIndex].id)
    : undefined;

  // Dismiss slash/mention menu on outside pointerdown.
  useEffect(() => {
    if (!commandMenuOpen || !activeTrigger) return;
    const triggerKey = `${activeTrigger.kind}:${activeTrigger.start}:${activeTrigger.query}`;
    function onPointerDown(event: PointerEvent) {
      const target = event.target as HTMLElement | null;
      if (!target) return;
      if (target === promptRef.current) return;
      if (target.closest('[data-testid="composer-command-menu"]')) return;
      setCommandMenuDismissedAt(triggerKey);
    }
    window.addEventListener('pointerdown', onPointerDown, true);
    return () => window.removeEventListener('pointerdown', onPointerDown, true);
  }, [activeTrigger, commandMenuOpen]);

  const activeBlueprintMeta = BLUEPRINT_BY_KIND[draft.blueprint];
  const shownBlueprintMeta = BLUEPRINT_BY_KIND[previewBlueprint ?? draft.blueprint];
  const ActiveBlueprintIcon = activeBlueprintMeta.icon;
  const hasSendableContent = Boolean(draft.task.trim() || draft.issue.trim());

  function clearFeedback() {
    if (error) setError('');
    if (preview) setPreview(null);
  }

  function stashCurrentPrompt() {
    if (!draft.task.trim() && !draft.issue.trim()) return;
    const result = addPromptStashEntry(stashEntries, draft.task, draft.issue);
    setStashEntries(result.entries);
    if (result.added) {
      onChangeDraft((prev) => ({ ...prev, task: '', issue: '' }));
      historyCursorRef.current = null;
      clearFeedback();
      promptRef.current?.focus();
    }
  }

  function restoreStashEntry(entry: PromptStashEntry) {
    let nextEntries = removePromptStashEntry(stashEntries, entry.id);
    if (draft.task.trim() || draft.issue.trim()) {
      const stashed = addPromptStashEntry(nextEntries, draft.task, draft.issue);
      nextEntries = stashed.entries;
    }
    setStashEntries(nextEntries);
    onChangeDraft((prev) => ({
      ...prev,
      task: entry.prompt,
      issue: entry.issue,
    }));
    historyCursorRef.current = null;
    setStashMenuOpen(false);
    clearFeedback();
    window.requestAnimationFrame(() => {
      const el = promptRef.current;
      if (el) {
        el.focus();
        el.setSelectionRange(entry.prompt.length, entry.prompt.length);
        setCaretIndex(entry.prompt.length);
      }
    });
  }

  function deleteStashEntry(entry: PromptStashEntry) {
    const next = removePromptStashEntry(stashEntries, entry.id);
    setStashEntries(next);
    if (next.length === 0) setStashMenuOpen(false);
  }

  function selectRepoName(name: string) {
    if (onSelectRepo) {
      onSelectRepo(name);
    } else {
      onChangeDraft((prev) => ({
        ...prev,
        repo: name,
        riskTier: undefined,
        baseBranch: undefined,
        tags: undefined,
      }));
    }
    clearFeedback();
    setOpenMenu(null);
    promptRef.current?.focus();
  }

  function selectBranchValue(branch: string, isDefault: boolean) {
    const trimmed = branch.trim();
    onChangeDraft((prev) => ({
      ...prev,
      baseBranch: !trimmed || isDefault || trimmed === repoDefaults?.default_branch ? undefined : trimmed,
    }));
    clearFeedback();
    setOpenMenu(null);
    promptRef.current?.focus();
  }

  function selectWorkerTarget(worker: Worker | null) {
    const baseTags = repoDefaults?.required_tags ?? [];
    const stripped = baseTags.filter((tag) => !tag.startsWith('os:') && !tag.startsWith('arch:'));
    if (!worker) {
      onChangeDraft((prev) => ({ ...prev, tags: undefined }));
    } else {
      const merged = [...new Set([...stripped, ...workerRoutingTags(worker)])];
      onChangeDraft((prev) => ({ ...prev, tags: merged.join(', ') }));
    }
    clearFeedback();
    setOpenMenu(null);
  }

  function applyCommandItem(item: ComposerCommandItem) {
    if (!activeTrigger) return;
    const before = draft.task.slice(0, activeTrigger.start);
    const after = draft.task.slice(activeTrigger.end);
    const removed = removeTriggerToken(draft.task, activeTrigger.start, activeTrigger.end);
    const strippedTask = removed.text;
    let nextCaret = removed.caret;

    const { action } = item;
    if (action.type === 'blueprint') {
      onChangeDraft((prev) => ({ ...prev, task: strippedTask, blueprint: action.blueprint }));
    } else if (action.type === 'builder') {
      onChangeDraft((prev) => ({ ...prev, task: strippedTask, builder: action.builder, model: undefined }));
    } else if (action.type === 'delivery') {
      onChangeDraft((prev) => ({ ...prev, task: strippedTask, draftPr: action.draftPr }));
    } else if (action.type === 'risk') {
      onChangeDraft((prev) => ({ ...prev, task: strippedTask, riskTier: action.riskTier }));
    } else if (action.type === 'clear') {
      onChangeDraft((prev) => ({ ...prev, task: '' }));
      nextCaret = 0;
    } else if (action.type === 'stash') {
      const cleaned = strippedTask.trim();
      if (cleaned || draft.issue.trim()) {
        const res = addPromptStashEntry(stashEntries, cleaned, draft.issue);
        setStashEntries(res.entries);
      }
      onChangeDraft((prev) => ({ ...prev, task: '', issue: '' }));
      nextCaret = 0;
    } else if (action.type === 'plan') {
      onChangeDraft((prev) => ({ ...prev, task: strippedTask }));
      window.requestAnimationFrame(() => void submit('plan', strippedTask));
    } else if (action.type === 'mention-repo') {
      if (onSelectRepo) {
        onSelectRepo(action.repo);
      } else {
        onChangeDraft((prev) => ({
          ...prev,
          repo: action.repo,
          riskTier: undefined,
          baseBranch: undefined,
          tags: undefined,
        }));
      }
      onChangeDraft((prev) => ({ ...prev, task: strippedTask }));
    } else if (action.type === 'mention-worker') {
      selectWorkerTarget(action.worker);
      onChangeDraft((prev) => ({ ...prev, task: strippedTask }));
    } else if (action.type === 'mention-run') {
      const insertion = action.run.issue
        ? `#${action.run.issue}`
        : `run ${action.run.run_id}`;
      const afterClean = after.replace(/^[ \t]+/, '');
      const prefix = before.length > 0 && !/\s$/.test(before) ? `${before} ` : before;
      const nextText = afterClean ? `${prefix}${insertion} ${afterClean}` : `${prefix}${insertion} `;
      nextCaret = prefix.length + insertion.length + 1;
      onChangeDraft((prev) => ({
        ...prev,
        task: nextText,
        ...(action.run.issue && !prev.issue ? { issue: String(action.run.issue) } : {}),
      }));
    }

    setCommandMenuIndex(0);
    setCommandMenuDismissedAt(null);
    clearFeedback();
    window.requestAnimationFrame(() => {
      const el = promptRef.current;
      if (el) {
        el.focus();
        el.setSelectionRange(nextCaret, nextCaret);
        setCaretIndex(nextCaret);
      }
    });
  }

  async function submit(action: 'plan' | 'enqueue', taskOverride?: string) {
    if (busy || transitioningOut) return;
    setError('');
    setPreview(null);
    const task = (taskOverride ?? draft.task).trim();
    const issue = draft.issue.trim().replace(/^#/, '');
    if (!repo) {
      setError('Choose a repository for this run.');
      openMenuOnly('repo');
      return;
    }
    if (!task && !issue) {
      setError('Describe the task or attach an issue/MR number.');
      promptRef.current?.focus();
      return;
    }
    if (
      parsedTagList.length > 32 ||
      parsedTagList.some((tag) => !/^[a-zA-Z0-9:._+-]{1,64}$/.test(tag))
    ) {
      setError('Use up to 32 comma-separated tags, each with 1–64 letters, digits, or : . _ + - characters.');
      return;
    }

    const execution = buildExecutionOptions(draft, repoDefaults?.default_branch);
    const payload: EnqueuePayload = {
      repo,
      blueprint: draft.blueprint,
      risk_tier: riskTier,
      draft_pr: draft.draftPr,
      required_tags: parsedTagList,
      ...(task && { task }),
      ...(draft.builder && { builder: draft.builder }),
      ...(issue && {
        issue: /^\d+$/.test(issue) && Number.isSafeInteger(Number(issue)) ? Number(issue) : issue,
      }),
      ...(execution && { execution }),
    };

    setBusy(action);
    setOpenMenu(null);
    setStashMenuOpen(false);
    try {
      if (action === 'plan') {
        setPreview(await plan(payload));
      } else {
        const run = await enqueue(payload);
        if (task) {
          setPromptHistory((prev) => pushPromptHistory(task, prev));
        }
        historyCursorRef.current = null;
        const reducedMotion =
          typeof window !== 'undefined' &&
          window.matchMedia?.('(prefers-reduced-motion: reduce)').matches;
        if (reducedMotion) {
          onEnqueued(run.run_id);
        } else {
          setTransitioningOut(true);
          transitionTimerRef.current = setTimeout(() => {
            onEnqueued(run.run_id);
          }, 180);
        }
      }
    } catch (reason) {
      setError(
        reason instanceof Error ? reason.message : 'The coordinator could not complete this request.',
      );
    } finally {
      setBusy(null);
    }
  }

  function handlePromptKeyDown(event: KeyboardEvent<HTMLTextAreaElement>) {
    if (event.nativeEvent.isComposing) return;

    // ⌥S / Alt+S stashes the current prompt into the stash queue.
    // Check event.code === 'KeyS' so macOS Option+S (which emits 'ß') works reliably.
    if (
      event.altKey &&
      !event.metaKey &&
      !event.ctrlKey &&
      !event.shiftKey &&
      (event.code === 'KeyS' || (!event.code && event.key.toLowerCase() === 's'))
    ) {
      if (hasSendableContent) {
        event.preventDefault();
        stashCurrentPrompt();
      }
      return;
    }

    // Active `/` or `@` menu keyboard navigation.
    if (activeTrigger && commandItems.length > 0) {
      if (event.key === 'ArrowDown') {
        event.preventDefault();
        setCommandMenuIndex((prev) => (prev + 1) % commandItems.length);
        return;
      }
      if (event.key === 'ArrowUp') {
        event.preventDefault();
        setCommandMenuIndex((prev) => (prev - 1 + commandItems.length) % commandItems.length);
        return;
      }
      if (event.key === 'Enter' || event.key === 'Tab') {
        event.preventDefault();
        const chosen = commandItems[safeCommandIndex];
        if (chosen) applyCommandItem(chosen);
        return;
      }
      if (event.key === 'Escape') {
        event.preventDefault();
        event.stopPropagation();
        setCommandMenuDismissedAt(
          `${activeTrigger.kind}:${activeTrigger.start}:${activeTrigger.query}`,
        );
        return;
      }
    }

    // ↑ / ↓ prompt history recall when cursor sits on the first/last line.
    const el = event.currentTarget;
    if (
      (event.key === 'ArrowUp' || event.key === 'ArrowDown') &&
      !event.shiftKey &&
      !event.altKey &&
      !event.metaKey &&
      !event.ctrlKey &&
      promptHistory.length > 0 &&
      el.selectionStart === el.selectionEnd
    ) {
      const pos = el.selectionStart ?? 0;
      const beforeCursor = draft.task.slice(0, pos);
      const afterCursor = draft.task.slice(pos);
      const onFirstLine = !beforeCursor.includes('\n');
      const onLastLine = !afterCursor.includes('\n');

      if (event.key === 'ArrowUp' && onFirstLine) {
        const current = historyCursorRef.current;
        const nextIndex = current ? current.index + 1 : 0;
        if (nextIndex < promptHistory.length) {
          event.preventDefault();
          const savedDraft = current ? current.savedDraft : draft.task;
          historyCursorRef.current = { index: nextIndex, savedDraft };
          const recalled = promptHistory[nextIndex];
          onChangeDraft((prev) => ({ ...prev, task: recalled }));
          window.requestAnimationFrame(() => {
            promptRef.current?.setSelectionRange(recalled.length, recalled.length);
            setCaretIndex(recalled.length);
          });
          return;
        }
      } else if (event.key === 'ArrowDown' && onLastLine && historyCursorRef.current) {
        event.preventDefault();
        const current = historyCursorRef.current;
        const nextIndex = current.index - 1;
        if (nextIndex >= 0) {
          historyCursorRef.current = { index: nextIndex, savedDraft: current.savedDraft };
          const recalled = promptHistory[nextIndex];
          onChangeDraft((prev) => ({ ...prev, task: recalled }));
          window.requestAnimationFrame(() => {
            promptRef.current?.setSelectionRange(recalled.length, recalled.length);
            setCaretIndex(recalled.length);
          });
        } else {
          const restored = current.savedDraft;
          historyCursorRef.current = null;
          onChangeDraft((prev) => ({ ...prev, task: restored }));
          window.requestAnimationFrame(() => {
            promptRef.current?.setSelectionRange(restored.length, restored.length);
            setCaretIndex(restored.length);
          });
        }
        return;
      }
    }

    // Submit on Enter (without Shift/Alt) or Cmd/Ctrl+Enter, matching T3 Code's composer.
    if (event.key === 'Enter' && !event.altKey && (!event.shiftKey || event.metaKey || event.ctrlKey)) {
      event.preventDefault();
      if (hasSendableContent && !busy && !transitioningOut) {
        void submit('enqueue');
      }
    }
  }

  const issueDisplay = draft.issue.trim()
    ? `#${draft.issue.trim().replace(/^#/, '')}`
    : null;
  const customTagsChanged =
    draft.tags !== undefined &&
    draft.tags.trim() !== (repoDefaults?.required_tags.join(', ') ?? '').trim();
  const sendTooltip =
    busy === 'enqueue'
      ? 'Enqueuing run…'
      : hasSendableContent
        ? 'Enqueue run (Enter)'
        : 'Describe a task or attach an issue to enqueue';

  return (
    <div
      data-new-run-canvas="true"
      data-submitting-transition={transitioningOut ? 'true' : undefined}
      className="relative flex h-full w-full flex-col overflow-y-auto px-4 sm:px-6"
    >
      {/* Centered hero + composer stack (T3 Code ChatView isDraftHeroState geometry) */}
      <div
        ref={stackRef}
        className={`mx-auto my-auto flex w-full max-w-[var(--chat-content-max-width)] flex-col pb-16 pt-8 transition-[opacity,transform] duration-200 ease-out motion-reduce:transition-none ${
          transitioningOut ? 'translate-y-8 opacity-0' : 'translate-y-0 opacity-100'
        }`}
      >
        {/* Responsive Draft Hero Headline: "What should we build in <repo>?" / stacked when narrow */}
        <div
          className={`mb-5 flex w-full flex-col items-center transition-[opacity,transform] duration-150 ease-out motion-reduce:transition-none ${
            transitioningOut ? '-translate-y-2 opacity-0' : 'translate-y-0 opacity-100'
          }`}
        >
          <DraftHeroProjectHeading projectName={repo || 'Choose a repository'}>
            <span className="relative inline-flex items-baseline" data-composer-popover>
              <button
                type="button"
                data-draft-project-trigger=""
                aria-label={repo || 'Choose a repository'}
                aria-haspopup="menu"
                aria-expanded={openMenu === 'repo'}
                onClick={() => {
                  setRepoSearch('');
                  toggleMenu('repo');
                }}
                className="inline-flex max-w-[18rem] cursor-pointer items-baseline truncate border-b border-dotted border-fg-muted/45 font-medium text-fg transition-colors hover:border-fg-muted/85 focus-visible:rounded-sm focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-[var(--focus-ring)]"
              >
                <span className="truncate">{repo || 'Choose a repository'}</span>
              </button>

              {openMenu === 'repo' && (
                <div
                  role="menu"
                  aria-label="Choose repository"
                  className="animate-pop-in dropdown-glass absolute left-1/2 top-full z-50 mt-2.5 flex w-72 -translate-x-1/2 flex-col overflow-hidden rounded-xl text-left shadow-xl shadow-black/25"
                >
                  <div className="flex items-center gap-2 border-b border-sidebar-border px-2.5 py-2">
                    <Search className="size-3.5 shrink-0 text-sidebar-muted" aria-hidden="true" />
                    <input
                      ref={repoSearchRef}
                      type="search"
                      value={repoSearch}
                      onChange={(event) => {
                        setRepoSearch(event.target.value);
                        setRepoHighlightedIndex(0);
                      }}
                      onKeyDown={(event) => {
                        if (event.nativeEvent.isComposing) return;
                        if (event.key === 'ArrowDown') {
                          if (filteredRepoNames.length === 0) return;
                          event.preventDefault();
                          event.stopPropagation();
                          setRepoHighlightedIndex((prev) => (prev + 1) % filteredRepoNames.length);
                          return;
                        }
                        if (event.key === 'ArrowUp') {
                          if (filteredRepoNames.length === 0) return;
                          event.preventDefault();
                          event.stopPropagation();
                          setRepoHighlightedIndex(
                            (prev) => (prev - 1 + filteredRepoNames.length) % filteredRepoNames.length,
                          );
                          return;
                        }
                        if (event.key === 'Enter') {
                          event.preventDefault();
                          event.stopPropagation();
                          const chosen =
                            safeRepoHighlightedIndex >= 0
                              ? filteredRepoNames[safeRepoHighlightedIndex]
                              : undefined;
                          if (chosen) selectRepoName(chosen);
                        }
                      }}
                      placeholder="Search repositories..."
                      aria-label="Search repositories"
                      spellCheck={false}
                      autoComplete="off"
                      className="min-w-0 flex-1 bg-transparent text-xs text-fg outline-none placeholder:text-sidebar-muted [&::-webkit-search-cancel-button]:hidden"
                    />
                  </div>
                  <div ref={repoListRef} className="max-h-60 overflow-y-auto p-1">
                    {filteredRepoNames.length === 0 ? (
                      <p className="px-2 py-4 text-center text-xs text-sidebar-muted">
                        No matching repositories.
                      </p>
                    ) : (
                      filteredRepoNames.map((name, index) => {
                        const selected = name === repo;
                        const highlighted = index === safeRepoHighlightedIndex;
                        const entry = status?.repos.find((item) => item.name === name);
                        return (
                          <button
                            key={name}
                            type="button"
                            role="menuitemradio"
                            aria-checked={selected}
                            data-highlighted={highlighted ? 'true' : undefined}
                            onMouseMove={() => {
                              if (repoHighlightedIndex !== index) setRepoHighlightedIndex(index);
                            }}
                            onClick={() => selectRepoName(name)}
                            className={`flex h-8 w-full cursor-pointer items-center gap-2.5 rounded-md px-2 text-left text-sm transition-colors ${
                              highlighted
                                ? 'bg-active text-fg ring-1 ring-inset ring-line-subtle'
                                : selected
                                  ? 'bg-active/70 text-fg'
                                  : 'text-fg hover:bg-hover'
                            }`}
                          >
                            <ProjectMonogram name={name} className="size-4 shrink-0" />
                            <span className="min-w-0 flex-1 truncate">{name}</span>
                            {entry?.default_branch && (
                              <span className="truncate font-mono text-[11px] text-sidebar-muted">
                                {entry.default_branch}
                              </span>
                            )}
                            {selected && <Check className="size-3.5 shrink-0 text-fg" />}
                          </button>
                        );
                      })
                    )}
                  </div>
                </div>
              )}
            </span>
          </DraftHeroProjectHeading>
        </div>

        {/* Attached error / plan preview banners (T3 Code ComposerBanner) */}
        {error && (
          <div
            role="alert"
            className="mb-2.5 flex items-center justify-between gap-2 rounded-xl border border-[var(--status-block-border)] bg-[var(--status-block-bg)] px-3.5 py-2 text-xs text-block"
          >
            <span className="min-w-0 flex-1">{error}</span>
            <button
              type="button"
              aria-label="Dismiss error"
              onClick={() => setError('')}
              className="grid size-5 shrink-0 cursor-pointer place-items-center rounded hover:bg-hover"
            >
              <X className="size-3" />
            </button>
          </div>
        )}

        {preview && (
          <section
            role="status"
            className="animate-pop-in mb-2.5 space-y-1.5 rounded-xl border border-sidebar-border bg-elevated px-3.5 py-3 text-xs text-fg-secondary"
          >
            <div className="flex items-center justify-between gap-2">
              <div className="flex items-center gap-1.5 font-medium text-fg">
                <ListTree className="size-3.5 text-fg-muted" aria-hidden="true" />
                <span>Execution plan</span>
              </div>
              <button
                type="button"
                aria-label="Dismiss plan preview"
                onClick={() => setPreview(null)}
                className="grid size-5 cursor-pointer place-items-center rounded text-fg-muted hover:bg-hover hover:text-fg"
              >
                <X className="size-3" />
              </button>
            </div>
            <p className="break-words text-fg-secondary">{preview.task}</p>
            <p className="metric text-fg-muted">
              {preview.repo} · {preview.blueprint} · {preview.risk_tier.toUpperCase()} · {preview.builder}
              {preview.options.execution.model && ` (${preview.options.execution.model})`}
              {preview.options.execution.effort && ` · ${preview.options.execution.effort} effort`}
              {preview.options.execution.base && ` · base ${preview.options.execution.base}`}
              {' · '}
              {preview.max_attempts} attempts
              {preview.options.draft_pr && ' · Draft PR'}
            </p>
            {preview.required_tags.length > 0 && (
              <p className="break-words text-fg-muted">
                Required tags · {preview.required_tags.join(', ')}
              </p>
            )}
          </section>
        )}

        {/* ComposerSurface.Shell + Host (exact T3 Code rounded-2xl floating card; non-form prevents accidental Enter submits from popovers) */}
        <div
          ref={composerShellRef}
          data-slot="composer-shell"
          className="relative isolate w-full"
        >
          {/* Floating / slash commands and @ mentions menu */}
          {activeTrigger && commandItems.length > 0 && (
            <ComposerCommandMenu
              triggerKind={activeTrigger.kind}
              items={commandItems}
              selectedIndex={safeCommandIndex}
              onHoverIndex={setCommandMenuIndex}
              onSelect={applyCommandItem}
            />
          )}

          {/* Floating Prompt Stash overlay above composer card (never shifts layout vertically) */}
          {stashMenuOpen && (
            <ComposerStashMenu
              entries={stashEntries}
              composerContainerRef={composerShellRef}
              onRestore={restoreStashEntry}
              onDelete={deleteStashEntry}
              onClose={() => setStashMenuOpen(false)}
            />
          )}

          {/* Docked Prompt Stash right shoulder tab */}
          <ComposerStashBadge
            count={stashEntries.length}
            menuOpen={stashMenuOpen}
            onToggleMenu={toggleStashMenu}
          />

          <div
            data-slot="composer-host"
            className="relative z-10 w-full rounded-2xl border border-[var(--composer-outline)] bg-[var(--composer-surface)] shadow-[var(--shadow-composer)] inset-shadow-[0_1px_0_var(--composer-highlight)] transition-colors focus-within:border-line-strong"
          >
            {/* Attached context chips (Issue #, custom tags) */}
            {(issueDisplay || customTagsChanged) && (
              <div className="flex flex-wrap items-center gap-1.5 px-3.5 pt-3">
                {issueDisplay && (
                  <span className="inline-flex h-6 items-center gap-1.5 rounded-md border border-sidebar-border bg-input px-2 text-xs text-fg-secondary">
                    <CircleDot className="size-3 shrink-0 text-fg-muted" aria-hidden="true" />
                    <span className="tnum font-medium text-fg">Issue {issueDisplay}</span>
                    <button
                      type="button"
                      aria-label="Remove attached issue"
                      onClick={() => {
                        onChangeDraft((prev) => ({ ...prev, issue: '' }));
                        clearFeedback();
                      }}
                      className="grid size-3.5 cursor-pointer place-items-center rounded text-fg-muted hover:text-fg"
                    >
                      <X className="size-2.5" />
                    </button>
                  </span>
                )}
                {customTagsChanged && parsedTagList.length > 0 && (
                  <span className="inline-flex h-6 items-center gap-1.5 rounded-md border border-sidebar-border bg-input px-2 text-xs text-fg-secondary">
                    <Tag className="size-3 shrink-0 text-fg-muted" aria-hidden="true" />
                    <span className="truncate">{parsedTagList.join(', ')}</span>
                    <button
                      type="button"
                      aria-label="Reset worker tags"
                      onClick={() => {
                        onChangeDraft((prev) => ({ ...prev, tags: undefined }));
                        clearFeedback();
                      }}
                      className="grid size-3.5 cursor-pointer place-items-center rounded text-fg-muted hover:text-fg"
                    >
                      <X className="size-2.5" />
                    </button>
                  </span>
                )}
              </div>
            )}

            {/* Prompt textarea body (T3 Code ChatComposer px-4 pt-3.5 sm:pt-4 pb-2) */}
            <div className="relative px-4 pb-2 pt-3.5 sm:pt-4">
              <label className="block">
                <span className="sr-only">Task</span>
                <textarea
                  ref={promptRef}
                  name="task"
                  value={draft.task}
                  disabled={Boolean(busy) || transitioningOut}
                  aria-autocomplete="list"
                  aria-expanded={commandMenuOpen || undefined}
                  aria-controls={commandMenuOpen ? COMPOSER_COMMAND_LISTBOX_ID : undefined}
                  aria-activedescendant={activeCommandOptionId}
                  onChange={(event) => {
                    const value = event.target.value;
                    const nextCaret = event.target.selectionStart ?? value.length;
                    historyCursorRef.current = null;
                    setCaretIndex(nextCaret);
                    setCommandMenuIndex(0);
                    setCommandMenuDismissedAt(null);
                    onChangeDraft((prev) => ({ ...prev, task: value }));
                    clearFeedback();
                  }}
                  onClick={(event) => setCaretIndex(event.currentTarget.selectionStart ?? 0)}
                  onKeyUp={(event) => setCaretIndex(event.currentTarget.selectionStart ?? 0)}
                  onKeyDown={handlePromptKeyDown}
                  onBlur={(event) => {
                    const nextFocus = event.relatedTarget as HTMLElement | null;
                    if (nextFocus?.closest('[data-testid="composer-command-menu"]')) return;
                    if (activeTrigger) {
                      setCommandMenuDismissedAt(
                        `${activeTrigger.kind}:${activeTrigger.start}:${activeTrigger.query}`,
                      );
                    }
                  }}
                  rows={2}
                  maxLength={32768}
                  placeholder="Ask anything… Type / for commands, @ to mention"
                  className="min-h-[3.25rem] w-full resize-none bg-transparent text-[15px] leading-relaxed text-fg outline-none placeholder:text-fg-muted focus-visible:outline-none disabled:opacity-60"
                />
              </label>
            </div>

            {/* Composer footer controls bar (T3 Code ChatComposer lines 4888-4972) */}
            <div
              data-chat-composer-footer="true"
              className="flex min-w-0 flex-nowrap items-center justify-between gap-2 px-2 pb-2"
            >
              {/* Left: + attach / options menu (only + on the left, matching T3 Code) */}
              <div className="relative flex shrink-0 items-center" data-composer-popover>
                <button
                  type="button"
                  aria-label="Attach issue or worker tags"
                  aria-haspopup="menu"
                  aria-expanded={openMenu === 'attach'}
                  disabled={Boolean(busy)}
                  onClick={() => toggleMenu('attach')}
                  className={`grid size-8 cursor-pointer place-items-center rounded-lg transition-colors outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-[var(--focus-ring)] ${
                    openMenu === 'attach'
                      ? 'bg-active text-fg'
                      : 'text-fg-muted hover:bg-hover hover:text-fg'
                  }`}
                >
                  <Plus className="size-4" />
                </button>

                {openMenu === 'attach' && (
                  <div
                    role="dialog"
                    aria-label="Run context options"
                    className="animate-pop-in dropdown-glass absolute bottom-full left-0 z-50 mb-2 w-72 space-y-3 rounded-xl p-3 shadow-xl shadow-black/25"
                  >
                    <label className="grid gap-1 text-xs">
                      <span className="font-medium text-fg-muted">Issue / MR #</span>
                      <input
                        type="text"
                        value={draft.issue}
                        onChange={(event) => {
                          const value = event.target.value;
                          onChangeDraft((prev) => ({ ...prev, issue: value }));
                          clearFeedback();
                        }}
                        onKeyDown={(event) => {
                          if (event.key === 'Enter') {
                            event.preventDefault();
                            event.stopPropagation();
                            setOpenMenu(null);
                            promptRef.current?.focus();
                          }
                        }}
                        placeholder="#123"
                        maxLength={256}
                        className="h-8 w-full rounded-md border border-sidebar-border bg-input px-2.5 text-xs text-fg placeholder:text-fg-faint focus:border-line-strong"
                      />
                    </label>
                    <label className="grid gap-1 text-xs">
                      <span className="font-medium text-fg-muted">Required worker tags</span>
                      <input
                        type="text"
                        value={effectiveTags}
                        onChange={(event) => {
                          const value = event.target.value;
                          onChangeDraft((prev) => ({ ...prev, tags: value }));
                          clearFeedback();
                        }}
                        onKeyDown={(event) => {
                          if (event.key === 'Enter') {
                            event.preventDefault();
                            event.stopPropagation();
                            setOpenMenu(null);
                            promptRef.current?.focus();
                          }
                        }}
                        placeholder="rust, os:macos"
                        className="h-8 w-full rounded-md border border-sidebar-border bg-input px-2.5 text-xs text-fg placeholder:text-fg-faint focus:border-line-strong"
                      />
                    </label>
                    {hasSendableContent && (
                      <div className="space-y-0.5 border-t border-sidebar-border pt-2">
                        <button
                          type="button"
                          onClick={() => {
                            setOpenMenu(null);
                            stashCurrentPrompt();
                          }}
                          className="flex h-7 w-full cursor-pointer items-center gap-2 rounded-md px-2 text-left text-xs text-fg-secondary transition-colors hover:bg-hover hover:text-fg"
                        >
                          <Bookmark className="size-3.5 shrink-0 text-fg-muted" aria-hidden="true" />
                          <span className="min-w-0 flex-1">Stash prompt</span>
                          <span className="text-[10.5px] text-fg-faint">⌥S</span>
                        </button>
                        {onDiscard && (
                          <button
                            type="button"
                            onClick={() => {
                              setOpenMenu(null);
                              onDiscard();
                            }}
                            className="flex h-7 w-full cursor-pointer items-center gap-2 rounded-md px-2 text-left text-xs text-block transition-colors hover:bg-hover"
                          >
                            <Trash2 className="size-3.5 shrink-0" aria-hidden="true" />
                            <span className="min-w-0 flex-1">Discard draft</span>
                          </button>
                        )}
                      </div>
                    )}
                    <div className="flex items-center justify-between border-t border-sidebar-border pt-2">
                      <span className="text-[11px] text-fg-faint">Allow config edit: CLI only</span>
                      <button
                        type="button"
                        onClick={() => {
                          setOpenMenu(null);
                          promptRef.current?.focus();
                        }}
                        className="cursor-pointer rounded-md px-2 py-1 text-xs font-medium text-fg-secondary hover:bg-hover hover:text-fg"
                      >
                        Done
                      </button>
                    </div>
                  </div>
                )}
              </div>

              {/* Right: Two-column Provider/Model/Effort picker + Blueprint picker + Circular Send button */}
              <div className="flex min-w-0 flex-1 flex-nowrap items-center justify-end gap-1.5">
                <ModelEffortPicker
                  open={openMenu === 'builder'}
                  disabled={Boolean(busy)}
                  builder={draft.builder}
                  model={draft.model}
                  effort={draft.effort}
                  catalogToml={config?.toml}
                  providerModels={providerModels}
                  onToggleOpen={() => toggleMenu('builder')}
                  onClose={() => {
                    setOpenMenu(null);
                    promptRef.current?.focus();
                  }}
                  onChangeSelection={({ builder, model, effort }) => {
                    onChangeDraft((prev) => ({ ...prev, builder, model, effort }));
                    clearFeedback();
                  }}
                />

                {/* Blueprint selector (T3 Code ComposerPermissionsSection segmented popover) */}
                <div className="relative flex shrink-0 items-center" data-composer-popover>
                  <button
                    type="button"
                    aria-label={`Blueprint: ${activeBlueprintMeta.label}`}
                    aria-haspopup="menu"
                    aria-expanded={openMenu === 'blueprint'}
                    disabled={Boolean(busy)}
                    onClick={() => {
                      setPreviewBlueprint(null);
                      toggleMenu('blueprint');
                    }}
                    className={`inline-flex h-7 cursor-pointer items-center gap-1.5 rounded-lg px-2 text-xs font-medium transition-colors outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-[var(--focus-ring)] ${
                      openMenu === 'blueprint'
                        ? 'bg-active text-fg'
                        : 'text-fg-muted hover:bg-hover hover:text-fg'
                    }`}
                  >
                    <ActiveBlueprintIcon className="size-3.5 shrink-0" />
                    <span>{activeBlueprintMeta.label}</span>
                    <ChevronDown className="size-3 shrink-0 opacity-65" aria-hidden="true" />
                  </button>

                  {openMenu === 'blueprint' && (
                    <div
                      role="menu"
                      aria-label="Blueprint"
                      className="animate-pop-in dropdown-glass absolute bottom-full right-0 z-50 mb-2 grid w-76 gap-2 rounded-xl p-2.5 shadow-xl shadow-black/25"
                    >
                      <div className="text-xs font-medium text-fg-muted">Blueprint</div>
                      <div
                        ref={blueprintGroupRef}
                        role="radiogroup"
                        aria-label="Blueprint workflow"
                        onKeyDown={(event) => {
                          if (
                            event.key !== 'ArrowLeft' &&
                            event.key !== 'ArrowRight' &&
                            event.key !== 'Home' &&
                            event.key !== 'End'
                          ) {
                            return;
                          }
                          const buttons = Array.from(
                            blueprintGroupRef.current?.querySelectorAll<HTMLButtonElement>(
                              '[role="menuitemradio"]',
                            ) ?? [],
                          );
                          if (buttons.length === 0) return;
                          event.preventDefault();
                          event.stopPropagation();
                          const currentIdx = buttons.findIndex((btn) => btn === document.activeElement);
                          let nextIdx = currentIdx >= 0 ? currentIdx : 0;
                          if (event.key === 'ArrowRight') {
                            nextIdx = (nextIdx + 1) % buttons.length;
                          } else if (event.key === 'ArrowLeft') {
                            nextIdx = (nextIdx - 1 + buttons.length) % buttons.length;
                          } else if (event.key === 'Home') {
                            nextIdx = 0;
                          } else if (event.key === 'End') {
                            nextIdx = buttons.length - 1;
                          }
                          buttons[nextIdx]?.focus();
                          const nextBp = BLUEPRINTS[nextIdx];
                          if (nextBp) setPreviewBlueprint(nextBp.kind);
                        }}
                        className="flex rounded-lg bg-input p-0.5"
                      >
                        {BLUEPRINTS.map((bp) => {
                          const Icon = bp.icon;
                          const selected = draft.blueprint === bp.kind;
                          return (
                            <button
                              key={bp.kind}
                              type="button"
                              role="menuitemradio"
                              aria-checked={selected}
                              aria-label={bp.label}
                              title={bp.label}
                              onMouseEnter={() => setPreviewBlueprint(bp.kind)}
                              onMouseLeave={() => setPreviewBlueprint(null)}
                              onFocus={() => setPreviewBlueprint(bp.kind)}
                              onBlur={() => setPreviewBlueprint(null)}
                              onClick={() => {
                                onChangeDraft((prev) => ({ ...prev, blueprint: bp.kind }));
                                clearFeedback();
                                setOpenMenu(null);
                                promptRef.current?.focus();
                              }}
                              className={`flex h-7 flex-1 cursor-pointer items-center justify-center rounded-md transition-colors outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-[var(--focus-ring)] ${
                                selected
                                  ? 'bg-active text-fg shadow-xs ring-1 ring-inset ring-line-subtle'
                                  : 'text-fg-muted hover:bg-hover hover:text-fg'
                              }`}
                            >
                              <Icon className="size-3.5" />
                            </button>
                          );
                        })}
                      </div>
                      <div className="grid gap-1">
                        <span
                          className={`text-sm font-medium ${
                            shownBlueprintMeta.kind === draft.blueprint ? 'text-fg' : 'text-fg-muted'
                          }`}
                        >
                          {shownBlueprintMeta.label}
                        </span>
                        <span className="min-h-8 text-xs leading-4 text-fg-muted">
                          {shownBlueprintMeta.description}
                        </span>
                        <div className="mt-0.5 flex flex-wrap items-center gap-1 border-t border-sidebar-border pt-2 text-[10.5px] text-fg-faint">
                          {shownBlueprintMeta.steps.map((step, index) => (
                            <Fragment key={step}>
                              {index > 0 && <ChevronRight className="size-2.5 shrink-0" aria-hidden="true" />}
                              <span>{step}</span>
                            </Fragment>
                          ))}
                        </div>
                      </div>
                    </div>
                  )}
                </div>

                {/* Circular primary Send button (exact T3 Code ComposerPrimaryActions) */}
                <span className="inline-flex shrink-0" title={sendTooltip}>
                  <button
                    type="button"
                    disabled={Boolean(busy) || transitioningOut || !hasSendableContent}
                    aria-label={busy === 'enqueue' ? 'Enqueuing run' : 'Enqueue run'}
                    onClick={() => void submit('enqueue')}
                    className="relative isolate flex h-9 w-9 shrink-0 items-center justify-center overflow-hidden rounded-full bg-accent text-accent-fg shadow-xs transition-all duration-150 enabled:cursor-pointer hover:scale-105 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-[var(--focus-ring)] disabled:pointer-events-none disabled:bg-fg/12 disabled:text-fg-muted disabled:shadow-none disabled:hover:scale-100 sm:h-8 sm:w-8"
                  >
                    {busy === 'enqueue' ? (
                      <Loader2 className="size-4 animate-spin" aria-hidden="true" />
                    ) : (
                      <svg width="14" height="14" viewBox="0 0 14 14" fill="none" aria-hidden="true">
                        <path
                          d="M7 11.5V2.5M7 2.5L3 6.5M7 2.5L11 6.5"
                          stroke="currentColor"
                          strokeWidth="1.75"
                          strokeLinecap="round"
                          strokeLinejoin="round"
                        />
                      </svg>
                    )}
                  </button>
                </span>
              </div>
            </div>
          </div>

          {/* ComposerSurface.ContextStrip (exact T3 Code BranchToolbar single-line strip below card; popovers open upward) */}
          <div
            data-slot="composer-context-strip"
            className="flex min-w-0 flex-nowrap items-center gap-1 whitespace-nowrap px-2 pt-2 text-xs font-normal text-fg-muted"
          >
            {/* Delivery mode: Local commit vs Draft PR (mirrors T3 Code Local / Worktree pill) */}
            <div className="relative flex shrink-0 items-center" data-composer-popover>
              <button
                type="button"
                aria-haspopup="menu"
                aria-expanded={openMenu === 'delivery'}
                disabled={Boolean(busy)}
                onClick={() => toggleMenu('delivery')}
                className="inline-flex h-6 cursor-pointer items-center gap-1.5 rounded-md px-1.5 text-xs text-fg-muted transition-colors hover:bg-hover hover:text-fg"
              >
                {draft.draftPr ? (
                  <GitPullRequest className="size-3.5 shrink-0" aria-hidden="true" />
                ) : (
                  <GitCommitHorizontal className="size-3.5 shrink-0" aria-hidden="true" />
                )}
                <span>{draft.draftPr ? 'Draft PR' : 'Local commit'}</span>
                <ChevronDown className="size-3 shrink-0 opacity-60" aria-hidden="true" />
              </button>

              {openMenu === 'delivery' && (
                <div
                  role="menu"
                  aria-label="Delivery mode"
                  className="animate-pop-in dropdown-glass absolute bottom-full left-0 z-50 mb-1.5 w-60 overflow-hidden rounded-xl p-1 whitespace-normal shadow-xl shadow-black/25"
                >
                  <button
                    type="button"
                    role="menuitemradio"
                    aria-checked={!draft.draftPr}
                    onClick={() => {
                      onChangeDraft((prev) => ({ ...prev, draftPr: false }));
                      clearFeedback();
                      setOpenMenu(null);
                    }}
                    className={`flex w-full cursor-pointer items-start gap-2 rounded-lg px-2 py-1.5 text-left transition-colors ${
                      !draft.draftPr
                        ? 'bg-active text-fg ring-1 ring-inset ring-line-subtle'
                        : 'text-fg hover:bg-hover'
                    }`}
                  >
                    <GitCommitHorizontal className="mt-0.5 size-3.5 shrink-0 text-fg-muted" />
                    <span className="flex min-w-0 flex-1 flex-col">
                      <span className="text-xs font-medium">Local commit</span>
                      <span className="text-[11px] text-fg-muted">Commit locally without pushing</span>
                    </span>
                    {!draft.draftPr && <Check className="mt-0.5 size-3.5 shrink-0" />}
                  </button>
                  <button
                    type="button"
                    role="menuitemradio"
                    aria-checked={draft.draftPr}
                    onClick={() => {
                      onChangeDraft((prev) => ({ ...prev, draftPr: true }));
                      clearFeedback();
                      setOpenMenu(null);
                    }}
                    className={`flex w-full cursor-pointer items-start gap-2 rounded-lg px-2 py-1.5 text-left transition-colors ${
                      draft.draftPr
                        ? 'bg-active text-fg ring-1 ring-inset ring-line-subtle'
                        : 'text-fg hover:bg-hover'
                    }`}
                  >
                    <GitPullRequest className="mt-0.5 size-3.5 shrink-0 text-fg-muted" />
                    <span className="flex min-w-0 flex-1 flex-col">
                      <span className="text-xs font-medium">Draft PR</span>
                      <span className="text-[11px] text-fg-muted">Push branch and open a draft PR/MR</span>
                    </span>
                    {draft.draftPr && <Check className="mt-0.5 size-3.5 shrink-0" />}
                  </button>
                </div>
              )}
            </div>

            {/* Editable Base Branch picker (mirrors T3 Code BranchToolbarBranchSelector) */}
            <div className="relative flex min-w-0 shrink items-center" data-composer-popover>
              <button
                type="button"
                data-testid="composer-base-branch-trigger"
                aria-label={`Base branch: ${activeBranchDisplay}`}
                aria-haspopup="dialog"
                aria-expanded={openMenu === 'branch'}
                disabled={Boolean(busy)}
                onClick={() => toggleMenu('branch')}
                className={`inline-flex h-6 max-w-44 cursor-pointer items-center gap-1 rounded-md px-1.5 font-mono text-[11.5px] transition-colors hover:bg-hover hover:text-fg ${
                  isCustomBranch ? 'text-fg' : 'text-fg-muted'
                }`}
              >
                <GitBranch className="size-3 shrink-0 opacity-75" aria-hidden="true" />
                <span className="truncate">{activeBranchDisplay}</span>
                <ChevronDown className="size-3 shrink-0 opacity-60" aria-hidden="true" />
              </button>

              {openMenu === 'branch' && (
                <div
                  role="dialog"
                  aria-label="Choose base branch"
                  data-testid="composer-base-branch-menu"
                  className="animate-pop-in dropdown-glass absolute bottom-full left-0 z-50 mb-1.5 flex w-64 flex-col overflow-hidden rounded-xl whitespace-normal shadow-xl shadow-black/25"
                >
                  <div className="flex items-center gap-2 border-b border-sidebar-border px-2.5 py-2">
                    <GitBranch className="size-3.5 shrink-0 text-sidebar-muted" aria-hidden="true" />
                    <input
                      ref={branchInputRef}
                      type="text"
                      value={branchInput}
                      onChange={(event) => {
                        setBranchInput(event.target.value);
                        setBranchHighlightedIndex(0);
                      }}
                      onKeyDown={(event) => {
                        if (event.nativeEvent.isComposing) return;
                        if (event.key === 'ArrowDown') {
                          if (branchMenuItems.length === 0) return;
                          event.preventDefault();
                          event.stopPropagation();
                          setBranchHighlightedIndex((prev) => (prev + 1) % branchMenuItems.length);
                          return;
                        }
                        if (event.key === 'ArrowUp') {
                          if (branchMenuItems.length === 0) return;
                          event.preventDefault();
                          event.stopPropagation();
                          setBranchHighlightedIndex(
                            (prev) => (prev - 1 + branchMenuItems.length) % branchMenuItems.length,
                          );
                          return;
                        }
                        if (event.key === 'Enter') {
                          event.preventDefault();
                          event.stopPropagation();
                          const chosen =
                            safeBranchHighlightedIndex >= 0
                              ? branchMenuItems[safeBranchHighlightedIndex]
                              : undefined;
                          if (chosen) {
                            selectBranchValue(chosen.value, chosen.isDefault);
                          } else {
                            selectBranchValue(branchInput.trim(), false);
                          }
                        }
                      }}
                      placeholder="Base branch or ref..."
                      aria-label="Base branch or git ref"
                      spellCheck={false}
                      autoComplete="off"
                      className="min-w-0 flex-1 bg-transparent font-mono text-xs text-fg outline-none placeholder:font-sans placeholder:text-sidebar-muted"
                    />
                  </div>
                  <div ref={branchListRef} className="max-h-48 overflow-y-auto p-1">
                    {branchMenuItems.map((item, index) => {
                      const highlighted = index === safeBranchHighlightedIndex;
                      if (item.kind === 'custom') {
                        return (
                          <button
                            key={`custom:${item.value}`}
                            type="button"
                            data-highlighted={highlighted ? 'true' : undefined}
                            onMouseMove={() => {
                              if (branchHighlightedIndex !== index) setBranchHighlightedIndex(index);
                            }}
                            onClick={() => selectBranchValue(item.value, item.isDefault)}
                            className={`mt-1 flex h-7 w-full cursor-pointer items-center gap-2 rounded-lg border border-dashed border-sidebar-border px-2 text-left text-xs text-fg transition-colors ${
                              highlighted ? 'bg-active' : 'hover:bg-hover'
                            }`}
                          >
                            <span className="min-w-0 flex-1 truncate">
                              Use ref <span className="font-mono font-medium">{item.value}</span>
                            </span>
                          </button>
                        );
                      }
                      const selected = activeBranchDisplay === item.value;
                      return (
                        <button
                          key={item.value}
                          type="button"
                          role="menuitemradio"
                          aria-checked={selected}
                          data-highlighted={highlighted ? 'true' : undefined}
                          onMouseMove={() => {
                            if (branchHighlightedIndex !== index) setBranchHighlightedIndex(index);
                          }}
                          onClick={() => selectBranchValue(item.value, item.isDefault)}
                          className={`flex h-7 w-full cursor-pointer items-center gap-2 rounded-lg px-2 text-left text-xs transition-colors ${
                            highlighted
                              ? 'bg-active text-fg ring-1 ring-inset ring-line-subtle'
                              : selected
                                ? 'bg-active/70 text-fg'
                                : 'text-fg hover:bg-hover'
                          }`}
                        >
                          <span className="min-w-0 flex-1 truncate font-mono">{item.value}</span>
                          {item.isDefault && (
                            <span className="shrink-0 text-[10px] text-fg-faint">default</span>
                          )}
                          {selected && <Check className="size-3.5 shrink-0" />}
                        </button>
                      );
                    })}
                  </div>
                </div>
              )}
            </div>

            {/* Worker / Machine selector (mirrors T3 Code BranchToolbarEnvironmentSelector) */}
            {workers.length > 0 && (
              <div className="relative flex min-w-0 shrink items-center" data-composer-popover>
                <button
                  type="button"
                  data-testid="composer-worker-trigger"
                  aria-label={`Worker target: ${matchedWorker ? matchedWorker.label || matchedWorker.worker_id : 'Any worker'}`}
                  aria-haspopup="menu"
                  aria-expanded={openMenu === 'worker'}
                  disabled={Boolean(busy)}
                  onClick={() => toggleMenu('worker')}
                  className={`inline-flex h-6 max-w-44 cursor-pointer items-center gap-1 rounded-md px-1.5 text-xs transition-colors hover:bg-hover hover:text-fg ${
                    matchedWorker ? 'text-fg' : 'text-fg-muted'
                  }`}
                >
                  <WorkerGlyph os={matchedWorker?.os} className="size-3 shrink-0 opacity-75" />
                  <span className="truncate">
                    {matchedWorker ? matchedWorker.label || matchedWorker.worker_id : 'Any worker'}
                  </span>
                  <ChevronDown className="size-3 shrink-0 opacity-60" aria-hidden="true" />
                </button>

                {openMenu === 'worker' && (
                  <div
                    role="menu"
                    aria-label="Target worker machine"
                    className="animate-pop-in dropdown-glass absolute bottom-full left-0 z-50 mb-1.5 w-64 overflow-hidden rounded-xl p-1 whitespace-normal shadow-xl shadow-black/25"
                  >
                    <button
                      type="button"
                      role="menuitemradio"
                      aria-checked={!matchedWorker}
                      onClick={() => selectWorkerTarget(null)}
                      className={`flex w-full cursor-pointer items-center gap-2 rounded-lg px-2 py-1.5 text-left transition-colors ${
                        !matchedWorker
                          ? 'bg-active text-fg ring-1 ring-inset ring-line-subtle'
                          : 'text-fg hover:bg-hover'
                      }`}
                    >
                      <Server className="size-3.5 shrink-0 text-fg-muted" />
                      <span className="flex min-w-0 flex-1 flex-col">
                        <span className="text-xs font-medium">Any matching worker</span>
                        <span className="text-[11px] text-fg-muted">Schedule via coordinator capacity</span>
                      </span>
                      {!matchedWorker && <Check className="size-3.5 shrink-0" />}
                    </button>
                    <div className="my-1 h-px bg-sidebar-border" />
                    {workers.map((worker) => {
                      const selected = matchedWorker?.worker_id === worker.worker_id;
                      const dotCls =
                        worker.status === 'online'
                          ? 'dot-pass'
                          : worker.status === 'stale'
                            ? 'dot-queued'
                            : 'dot-muted';
                      return (
                        <button
                          key={worker.worker_id}
                          type="button"
                          role="menuitemradio"
                          aria-checked={selected}
                          onClick={() => selectWorkerTarget(worker)}
                          className={`flex w-full cursor-pointer items-center gap-2 rounded-lg px-2 py-1.5 text-left transition-colors ${
                            selected
                              ? 'bg-active text-fg ring-1 ring-inset ring-line-subtle'
                              : 'text-fg hover:bg-hover'
                          }`}
                        >
                          <WorkerGlyph os={worker.os} className="size-3.5 shrink-0 text-fg-muted" />
                          <span className="flex min-w-0 flex-1 flex-col">
                            <span className="flex items-center gap-1.5 text-xs font-medium">
                              <span className="truncate">{worker.label || worker.worker_id}</span>
                              <span className={`dot size-1.5 shrink-0 ${dotCls}`} aria-hidden="true" />
                            </span>
                            <span className="truncate text-[11px] text-fg-muted">
                              {worker.os}/{worker.arch} · {worker.status}
                            </span>
                          </span>
                          {selected && <Check className="size-3.5 shrink-0" />}
                        </button>
                      );
                    })}
                  </div>
                )}
              </div>
            )}

            {/* Risk tier selector */}
            <div className="relative flex shrink-0 items-center" data-composer-popover>
              <button
                type="button"
                aria-haspopup="menu"
                aria-expanded={openMenu === 'risk'}
                disabled={Boolean(busy)}
                onClick={() => toggleMenu('risk')}
                className="inline-flex h-6 cursor-pointer items-center gap-1 rounded-md px-1.5 text-xs text-fg-muted transition-colors hover:bg-hover hover:text-fg"
              >
                <Shield className="size-3 shrink-0" aria-hidden="true" />
                <span>{riskTier.toUpperCase()}</span>
                <ChevronDown className="size-3 shrink-0 opacity-60" aria-hidden="true" />
              </button>

              {openMenu === 'risk' && (
                <div
                  role="menu"
                  aria-label="Risk tier"
                  className="animate-pop-in dropdown-glass absolute bottom-full left-0 z-50 mb-1.5 w-56 overflow-hidden rounded-xl p-1 whitespace-normal shadow-xl shadow-black/25"
                >
                  {RISK_OPTIONS.map((option) => {
                    const disabled = Boolean(minimumRisk && option.tier < minimumRisk);
                    const selected = riskTier === option.tier;
                    return (
                      <button
                        key={option.tier}
                        type="button"
                        role="menuitemradio"
                        aria-checked={selected}
                        disabled={disabled}
                        onClick={() => {
                          onChangeDraft((prev) => ({ ...prev, riskTier: option.tier }));
                          clearFeedback();
                          setOpenMenu(null);
                        }}
                        className={`flex w-full cursor-pointer items-start gap-2 rounded-lg px-2 py-1.5 text-left transition-colors disabled:opacity-40 ${
                          selected
                            ? 'bg-active text-fg ring-1 ring-inset ring-line-subtle'
                            : 'text-fg hover:bg-hover'
                        }`}
                      >
                        <span className="flex min-w-0 flex-1 flex-col">
                          <span className="text-xs font-medium">{option.label}</span>
                          <span className="text-[11px] text-fg-muted">{option.hint}</span>
                        </span>
                        {selected && <Check className="mt-0.5 size-3.5 shrink-0" />}
                      </button>
                    );
                  })}
                </div>
              )}
            </div>

            {/* Required tags summary (opens attach popover) */}
            {parsedTagList.length > 0 && (
              <button
                type="button"
                onClick={() => toggleMenu('attach')}
                className="inline-flex h-6 min-w-0 max-w-36 shrink cursor-pointer items-center gap-1 rounded-md px-1.5 text-xs text-fg-muted transition-colors hover:bg-hover hover:text-fg sm:max-w-44"
              >
                <Tag className="size-3 shrink-0 opacity-75" aria-hidden="true" />
                <span className="truncate">{parsedTagList.join(', ')}</span>
              </button>
            )}

            {/* Right-aligned Preview Plan button */}
            <button
              type="button"
              disabled={Boolean(busy) || !hasSendableContent}
              onClick={() => void submit('plan')}
              className="ml-auto inline-flex h-6 shrink-0 cursor-pointer items-center gap-1 rounded-md px-1.5 text-xs text-fg-muted transition-colors hover:bg-hover hover:text-fg disabled:cursor-not-allowed disabled:opacity-40"
            >
              <ListTree className="size-3 shrink-0" aria-hidden="true" />
              <span>{busy === 'plan' ? 'Planning…' : 'Preview plan'}</span>
            </button>
          </div>
        </div>
      </div>
    </div>
  );
}
