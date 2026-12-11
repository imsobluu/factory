// Multi-draft lifecycle, sticky composer preferences, empty-draft reuse, move-to-project,
// and frozen sidebar listing adapted from pingdotgg/t3code (MIT):
// composerDraftStore.ts, useHandleNewThread.ts, moveDraftToProject.ts, SidebarDraftBlock.tsx.
import type { AgentCli, BlueprintKind, RiskTier } from '../types/factory';

export interface RunDraft {
  readonly id: string;
  readonly repo: string;
  readonly task: string;
  readonly issue: string;
  readonly blueprint: BlueprintKind;
  readonly riskTier?: RiskTier;
  readonly builder: AgentCli | '';
  readonly model?: string;
  readonly effort?: string;
  readonly baseBranch?: string;
  readonly draftPr: boolean;
  readonly tags?: string;
  readonly createdAt: number;
  readonly updatedAt: number;
}

export interface StickyComposerPrefs {
  readonly builder: AgentCli | '';
  readonly model?: string;
  readonly effort?: string;
  readonly blueprint: BlueprintKind;
  readonly draftPr: boolean;
}

export interface DraftSeedOptions {
  readonly repo?: string;
  readonly task?: string;
  readonly issue?: string | number;
  readonly blueprint?: BlueprintKind;
  readonly riskTier?: RiskTier;
  readonly builder?: AgentCli | '';
  readonly model?: string;
  readonly effort?: string;
  readonly baseBranch?: string;
  readonly draftPr?: boolean;
  readonly tags?: string;
}

export interface DraftStoreState {
  readonly draftsById: Readonly<Record<string, RunDraft>>;
  readonly sticky: StickyComposerPrefs;
  readonly lastUsedRepo: string | null;
}

const DRAFTS_STORAGE_KEY = 'factory:composer-drafts:v1';
const STICKY_STORAGE_KEY = 'factory:composer-sticky:v1';
const LAST_REPO_STORAGE_KEY = 'factory:last-used-repo:v1';

const DEFAULT_STICKY: StickyComposerPrefs = {
  builder: '',
  blueprint: 'bugfix',
  draftPr: false,
};

let draftSeq = 0;

export function createDraftId(): string {
  draftSeq += 1;
  if (typeof globalThis.crypto?.randomUUID === 'function') {
    return `draft_${globalThis.crypto.randomUUID().slice(0, 8)}`;
  }
  return `draft_${Date.now().toString(36)}_${draftSeq}`;
}

export function draftHasUserContent(draft: Pick<RunDraft, 'task' | 'issue'> | null | undefined): boolean {
  if (!draft) return false;
  return draft.task.trim().length > 0 || draft.issue.trim().length > 0;
}

export function draftPreviewText(draft: Pick<RunDraft, 'task' | 'issue'>): string {
  const firstLine = draft.task.trim().split('\n', 1)[0]?.trim() ?? '';
  if (firstLine) return firstLine;
  const issue = draft.issue.trim().replace(/^#/, '');
  if (issue) return `Issue #${issue}`;
  return 'New run';
}

function isBlueprintKind(value: unknown): value is BlueprintKind {
  return value === 'bugfix' || value === 'feature' || value === 'security' || value === 'gc' || value === 'compact';
}

function isAgentCli(value: unknown): value is AgentCli | '' {
  return value === '' || value === 'codex' || value === 'claude' || value === 'antigravity';
}

function isRiskTier(value: unknown): value is RiskTier {
  return value === 't0' || value === 't1' || value === 't2';
}

export function loadDraftStoreState(): DraftStoreState {
  let sticky: StickyComposerPrefs = DEFAULT_STICKY;
  let lastUsedRepo: string | null = null;
  const draftsById: Record<string, RunDraft> = {};

  try {
    const rawSticky = window.localStorage.getItem(STICKY_STORAGE_KEY);
    if (rawSticky) {
      const parsed = JSON.parse(rawSticky) as Partial<StickyComposerPrefs>;
      sticky = {
        builder: isAgentCli(parsed.builder) ? parsed.builder : DEFAULT_STICKY.builder,
        model: typeof parsed.model === 'string' && parsed.model.trim() ? parsed.model.trim() : undefined,
        effort: typeof parsed.effort === 'string' && parsed.effort.trim() ? parsed.effort.trim() : undefined,
        blueprint: isBlueprintKind(parsed.blueprint) ? parsed.blueprint : DEFAULT_STICKY.blueprint,
        draftPr: typeof parsed.draftPr === 'boolean' ? parsed.draftPr : DEFAULT_STICKY.draftPr,
      };
    }
  } catch {
    // Ignore restricted/corrupt storage.
  }

  try {
    const rawRepo = window.localStorage.getItem(LAST_REPO_STORAGE_KEY);
    if (rawRepo?.trim()) lastUsedRepo = rawRepo.trim();
  } catch {
    // Ignore restricted storage.
  }

  try {
    const rawDrafts = window.localStorage.getItem(DRAFTS_STORAGE_KEY);
    if (rawDrafts) {
      const parsed = JSON.parse(rawDrafts) as unknown;
      if (Array.isArray(parsed)) {
        for (const item of parsed) {
          if (!item || typeof item !== 'object') continue;
          const record = item as Record<string, unknown>;
          const id = typeof record.id === 'string' && record.id ? record.id : null;
          const repo = typeof record.repo === 'string' ? record.repo : '';
          const task = typeof record.task === 'string' ? record.task : '';
          const issue = typeof record.issue === 'string' ? record.issue : '';
          if (!id || !draftHasUserContent({ task, issue })) continue;
          draftsById[id] = {
            id,
            repo,
            task,
            issue,
            blueprint: isBlueprintKind(record.blueprint) ? record.blueprint : sticky.blueprint,
            riskTier: isRiskTier(record.riskTier) ? record.riskTier : undefined,
            builder: isAgentCli(record.builder) ? record.builder : sticky.builder,
            model: typeof record.model === 'string' && record.model.trim() ? record.model.trim() : undefined,
            effort: typeof record.effort === 'string' && record.effort.trim() ? record.effort.trim() : undefined,
            baseBranch: typeof record.baseBranch === 'string' && record.baseBranch.trim() ? record.baseBranch.trim() : undefined,
            draftPr: typeof record.draftPr === 'boolean' ? record.draftPr : sticky.draftPr,
            tags: typeof record.tags === 'string' ? record.tags : undefined,
            createdAt: typeof record.createdAt === 'number' && Number.isFinite(record.createdAt) ? record.createdAt : Date.now(),
            updatedAt: typeof record.updatedAt === 'number' && Number.isFinite(record.updatedAt) ? record.updatedAt : Date.now(),
          };
        }
      }
    }
  } catch {
    // Ignore restricted/corrupt storage.
  }

  return { draftsById, sticky, lastUsedRepo };
}

/** Persist only drafts with user content (mirrors T3 Code's composerDraftHasUserContent filter). */
export function saveDraftStoreState(state: DraftStoreState): void {
  try {
    const persisted = Object.values(state.draftsById)
      .filter((draft) => draftHasUserContent(draft))
      .sort((a, b) => b.updatedAt - a.updatedAt)
      .slice(0, 20);
    window.localStorage.setItem(DRAFTS_STORAGE_KEY, JSON.stringify(persisted));
    window.localStorage.setItem(STICKY_STORAGE_KEY, JSON.stringify(state.sticky));
    if (state.lastUsedRepo) {
      window.localStorage.setItem(LAST_REPO_STORAGE_KEY, state.lastUsedRepo);
    }
  } catch {
    // Ignore storage errors in restricted contexts.
  }
}

/**
 * Open or reuse a draft for `repo` (exact T3 Code `useHandleNewThread` semantics):
 * - If an empty draft for `repo` already exists, reuse it (and seed any provided prompt/issue).
 * - If the existing draft for `repo` has user content, leave it untouched in the sidebar and create a fresh draft.
 * - New drafts inherit sticky composer preferences unless explicitly overridden.
 */
export function openDraftForRepo(
  state: DraftStoreState,
  targetRepo: string,
  options?: DraftSeedOptions,
): { readonly state: DraftStoreState; readonly draftId: string } {
  const now = Date.now();
  const normalizedIssue =
    options?.issue !== undefined && options.issue !== null ? String(options.issue) : '';
  const seededTask = options?.task ?? '';
  const hasSeedOverrides = Boolean(
    seededTask.trim() ||
      normalizedIssue.trim() ||
      options?.blueprint !== undefined ||
      options?.riskTier !== undefined ||
      options?.builder !== undefined ||
      options?.model !== undefined ||
      options?.effort !== undefined ||
      options?.baseBranch !== undefined ||
      options?.draftPr !== undefined ||
      options?.tags !== undefined,
  );

  // Look for an existing empty draft for this repo to reuse (newest first).
  const existingEmpty = Object.values(state.draftsById)
    .filter((draft) => draft.repo === targetRepo && !draftHasUserContent(draft))
    .sort((a, b) => b.createdAt - a.createdAt)[0];

  if (existingEmpty) {
    const updated: RunDraft = {
      ...existingEmpty,
      task: seededTask || existingEmpty.task,
      issue: normalizedIssue || existingEmpty.issue,
      blueprint: options?.blueprint ?? (hasSeedOverrides ? existingEmpty.blueprint : state.sticky.blueprint),
      riskTier: options?.riskTier ?? existingEmpty.riskTier,
      builder: options?.builder ?? (hasSeedOverrides ? existingEmpty.builder : state.sticky.builder),
      model: options?.model ?? (hasSeedOverrides ? existingEmpty.model : state.sticky.model),
      effort: options?.effort ?? (hasSeedOverrides ? existingEmpty.effort : state.sticky.effort),
      baseBranch: options?.baseBranch ?? existingEmpty.baseBranch,
      draftPr: options?.draftPr ?? (hasSeedOverrides ? existingEmpty.draftPr : state.sticky.draftPr),
      tags: options?.tags ?? existingEmpty.tags,
      updatedAt: now,
    };
    return {
      draftId: existingEmpty.id,
      state: {
        ...state,
        lastUsedRepo: targetRepo || state.lastUsedRepo,
        draftsById: { ...state.draftsById, [existingEmpty.id]: updated },
      },
    };
  }

  const draftId = createDraftId();
  const nextDraft: RunDraft = {
    id: draftId,
    repo: targetRepo,
    task: seededTask,
    issue: normalizedIssue,
    blueprint: options?.blueprint ?? state.sticky.blueprint,
    riskTier: options?.riskTier,
    builder: options?.builder ?? state.sticky.builder,
    model: options?.model ?? state.sticky.model,
    effort: options?.effort ?? state.sticky.effort,
    baseBranch: options?.baseBranch,
    draftPr: options?.draftPr ?? state.sticky.draftPr,
    tags: options?.tags,
    createdAt: now,
    updatedAt: now,
  };

  return {
    draftId,
    state: {
      ...state,
      lastUsedRepo: targetRepo || state.lastUsedRepo,
      draftsById: { ...state.draftsById, [draftId]: nextDraft },
    },
  };
}

/**
 * Retarget a draft to `nextRepo` (exact T3 Code `moveDraftToProject.ts` semantics):
 * - If the current draft has user content, move it to `nextRepo` (preserving prompt/issue, clearing repo-specific risk/tags).
 * - If the current draft is empty, switch to (or create) an empty draft for `nextRepo` without stranding empty drafts.
 */
export function retargetDraftRepo(
  state: DraftStoreState,
  draftId: string,
  nextRepo: string,
): { readonly state: DraftStoreState; readonly draftId: string } {
  const current = state.draftsById[draftId];
  if (!current) {
    return openDraftForRepo(state, nextRepo);
  }
  if (current.repo === nextRepo) {
    return { state, draftId };
  }

  if (draftHasUserContent(current)) {
    const moved: RunDraft = {
      ...current,
      repo: nextRepo,
      riskTier: undefined,
      baseBranch: undefined,
      tags: undefined,
      updatedAt: Date.now(),
    };
    return {
      draftId,
      state: {
        ...state,
        lastUsedRepo: nextRepo || state.lastUsedRepo,
        draftsById: { ...state.draftsById, [draftId]: moved },
      },
    };
  }

  // Empty draft: remove the old empty shell and open/reuse the target repo's empty draft.
  const remaining = { ...state.draftsById };
  delete remaining[draftId];
  return openDraftForRepo({ ...state, draftsById: remaining }, nextRepo);
}

/** Update a draft in place and sync sticky composer preferences only when sticky fields change. */
export function updateDraft(
  state: DraftStoreState,
  draftId: string,
  updater: (draft: RunDraft) => RunDraft,
): DraftStoreState {
  const existing = state.draftsById[draftId];
  if (!existing) return state;
  const next = updater(existing);
  const stamped: RunDraft = { ...next, updatedAt: Date.now() };
  const builderChanged = stamped.builder !== existing.builder;
  const modelChanged = stamped.model !== existing.model;
  const effortChanged = stamped.effort !== existing.effort;
  const blueprintChanged = stamped.blueprint !== existing.blueprint;
  const draftPrChanged = stamped.draftPr !== existing.draftPr;
  const stickyChanged =
    builderChanged || modelChanged || effortChanged || blueprintChanged || draftPrChanged;
  const sticky: StickyComposerPrefs = stickyChanged
    ? {
        builder: builderChanged ? stamped.builder : state.sticky.builder,
        model: builderChanged || modelChanged ? stamped.model : state.sticky.model,
        effort: effortChanged ? stamped.effort : state.sticky.effort,
        blueprint: blueprintChanged ? stamped.blueprint : state.sticky.blueprint,
        draftPr: draftPrChanged ? stamped.draftPr : state.sticky.draftPr,
      }
    : state.sticky;
  return {
    ...state,
    sticky,
    lastUsedRepo: stamped.repo || state.lastUsedRepo,
    draftsById: { ...state.draftsById, [draftId]: stamped },
  };
}

/** Remove a draft (discarded by user or promoted into a real run). */
export function removeDraft(state: DraftStoreState, draftId: string): DraftStoreState {
  if (!(draftId in state.draftsById)) return state;
  const nextDrafts = { ...state.draftsById };
  delete nextDrafts[draftId];
  return { ...state, draftsById: nextDrafts };
}

/** Drop empty drafts that are no longer open (keeps store clean when navigating away). */
export function pruneEmptyDrafts(state: DraftStoreState, keepDraftId: string | null): DraftStoreState {
  let changed = false;
  const nextDrafts: Record<string, RunDraft> = {};
  for (const [id, draft] of Object.entries(state.draftsById)) {
    if (id === keepDraftId || draftHasUserContent(draft)) {
      nextDrafts[id] = draft;
    } else {
      changed = true;
    }
  }
  return changed ? { ...state, draftsById: nextDrafts } : state;
}

/**
 * List drafts for the sidebar's `SidebarDraftBlock` (exact T3 Code `useSidebarDrafts` semantics):
 * - Only drafts with user content appear in the sidebar.
 * - For the currently open draft, uses `frozenOpenDraft` (the snapshot at arrival) so typing
 *   on a fresh empty draft doesn't pop a row into the sidebar mid-keystroke, and editing an
 *   existing draft keeps its row stable until you navigate away.
 * - Ordered newest-first by `createdAt`.
 */
export function listSidebarDrafts(
  state: DraftStoreState,
  activeDraftId: string | null,
  frozenOpenDraft: RunDraft | null,
): RunDraft[] {
  const result: RunDraft[] = [];
  for (const draft of Object.values(state.draftsById)) {
    if (draft.id === activeDraftId) {
      if (frozenOpenDraft && draftHasUserContent(frozenOpenDraft)) {
        result.push(frozenOpenDraft);
      }
      continue;
    }
    if (draftHasUserContent(draft)) {
      result.push(draft);
    }
  }
  result.sort((a, b) => b.createdAt - a.createdAt);
  return result;
}
