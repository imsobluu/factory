import { Fragment, useEffect, useRef, useState } from 'react';
import {
  ArrowUp,
  ChevronDown,
  ChevronRight,
  GitBranch,
  GitPullRequest,
  ListTree,
  SlidersHorizontal,
  X,
} from 'lucide-react';
import { useFactory } from '../store/FactoryContext';
import type { AgentCli, BlueprintKind, EnqueuePayload, PlanResponse, RiskTier } from '../types/factory';

export interface NewRunComposerProps {
  open: boolean;
  onClose: () => void;
  initialDraft?: { repo?: string; issue?: number; blueprint?: BlueprintKind; task?: string; riskTier?: RiskTier } | null;
  onEnqueued?: (runId: string) => void;
}

const steps: Record<BlueprintKind, string[]> = {
  bugfix: ['Hydrate', 'Reproduce', 'Implement', 'Verify', 'Holdout', 'Seal', 'Review', 'Commit'],
  feature: ['Hydrate', 'Implement', 'Verify', 'Holdout', 'Seal', 'Review', 'Commit'],
  security: ['Hydrate', 'Security regression', 'Patch', 'Verify', 'Holdout', 'Seal', 'Review', 'Commit'],
  gc: ['Hydrate', 'Scan drift', 'Fix', 'Verify', 'Seal', 'Review', 'Commit'],
  compact: ['Analyze findings', 'Generate rule', 'Verify', 'Seal', 'Review', 'Commit'],
};

const pillSelect =
  'h-7 rounded-md border border-line-subtle bg-input px-2 text-xs font-medium text-fg-secondary transition-colors hover:border-line hover:text-fg focus:border-line-strong';
const fieldInput =
  'h-8 w-full rounded-md border border-line-subtle bg-input px-2.5 text-xs text-fg placeholder:text-fg-faint transition-colors hover:border-line focus:border-line-strong';

export function NewRunComposer({ open, ...props }: NewRunComposerProps) {
  return open ? <ComposerDialog {...props} /> : null;
}

function ComposerDialog({ initialDraft, onClose, onEnqueued }: Omit<NewRunComposerProps, 'open'>) {
  const { status, config, runs, filters, plan, enqueue } = useFactory();
  const catalogNames = Array.from(
    (config?.toml ?? '').matchAll(/^\s*\[repos\.(?:"([^"\n]+)"|'([^'\n]+)'|([\w-]+))\][ \t]*(?:#.*)?$/gm),
    (entry) => entry[1] ?? entry[2] ?? entry[3],
  );
  const repoNames = [
    ...new Set(
      [
        ...(status?.repos.map((entry) => entry.name) ?? []),
        ...catalogNames,
        ...runs.map((entry) => entry.repo),
        initialDraft?.repo,
        filters.repo,
      ].filter((name): name is string => Boolean(name)),
    ),
  ].sort();
  if (!repoNames.length) repoNames.push('factory');

  const [selectedRepo, setSelectedRepo] = useState(initialDraft?.repo);
  const repo = selectedRepo ?? (initialDraft?.blueprint === 'compact' ? '' : filters.repo || repoNames[0]);
  const repoDefaults = status?.repos.find((entry) => entry.name === repo);
  const [blueprint, setBlueprint] = useState<BlueprintKind>(initialDraft?.blueprint ?? 'bugfix');
  const [riskOverride, setRiskOverride] = useState(initialDraft?.riskTier);
  const minimumRisk = repoDefaults?.risk_tier;
  const riskTier = minimumRisk && (!riskOverride || riskOverride < minimumRisk) ? minimumRisk : riskOverride ?? 't1';
  const [tags, setTags] = useState<string>();
  const [advancedOpen, setAdvancedOpen] = useState(Boolean(initialDraft?.issue));
  const [preview, setPreview] = useState<PlanResponse | null>(null);
  const [error, setError] = useState('');
  const [busy, setBusy] = useState<'plan' | 'enqueue' | null>(null);
  const dialog = useRef<HTMLDialogElement>(null);
  const form = useRef<HTMLFormElement>(null);
  const prompt = useRef<HTMLTextAreaElement>(null);

  useEffect(() => {
    const modal = dialog.current;
    modal?.showModal();
    prompt.current?.focus();
    return () => modal?.close();
  }, []);

  function clearFeedback() {
    setError('');
    setPreview(null);
  }

  async function submit(action: 'plan' | 'enqueue') {
    if (!form.current || busy) return;
    clearFeedback();
    const fields = new FormData(form.current);
    const task = String(fields.get('task') ?? '').trim();
    const issue = String(fields.get('issue') ?? '').trim();
    const builder = fields.get('builder') as AgentCli | '';
    const rawTags = tags ?? repoDefaults?.required_tags.join(', ') ?? '';
    const requiredTags = [
      ...new Set(
        rawTags
          .split(',')
          .map((tag) => tag.trim())
          .filter(Boolean),
      ),
    ];
    if (!repo) return setError('Choose a repository for this run.');
    if (!task && !issue) return setError('Enter a task or an issue/MR number.');
    if (requiredTags.length > 32 || requiredTags.some((tag) => !/^[a-zA-Z0-9:._+-]{1,64}$/.test(tag))) {
      return setError('Use up to 32 comma-separated tags, each with 1–64 letters, digits, or : . _ + - characters.');
    }
    const payload: EnqueuePayload = {
      repo,
      blueprint,
      risk_tier: riskTier,
      draft_pr: fields.has('draftPr'),
      required_tags: requiredTags,
      ...(task && { task }),
      ...(builder && { builder }),
      ...(issue && { issue: /^\d+$/.test(issue) && Number.isSafeInteger(Number(issue)) ? Number(issue) : issue }),
    };
    setBusy(action);
    try {
      if (action === 'plan') {
        setPreview(await plan(payload));
      } else {
        const run = await enqueue(payload);
        // The context selects the new run. A dismissed dialog must not close its replacement.
        if (dialog.current?.open) {
          onEnqueued?.(run.run_id);
          onClose();
        }
      }
    } catch (reason) {
      setError(reason instanceof Error ? reason.message : 'The coordinator could not complete this request.');
    } finally {
      setBusy(null);
    }
  }

  return (
    <dialog
      ref={dialog}
      aria-labelledby="new-run-title"
      className="surface-glass animate-pop-in fixed inset-0 m-auto max-h-[90dvh] w-[min(42rem,calc(100%-2rem))] max-w-none overflow-y-auto rounded-2xl border border-line p-0 text-fg shadow-[var(--shadow-pop)] backdrop:bg-[var(--bg-overlay)] backdrop:backdrop-blur-[3px]"
      onCancel={(event) => {
        event.preventDefault();
        onClose();
      }}
      onClick={(event) => {
        if (event.target === event.currentTarget) onClose();
      }}
      onKeyDown={(event) => {
        if ((event.metaKey || event.ctrlKey) && event.key === 'Enter' && !event.nativeEvent.isComposing) {
          event.preventDefault();
          form.current?.requestSubmit();
        }
      }}
    >
      <form
        ref={form}
        onChange={clearFeedback}
        onSubmit={(event) => {
          event.preventDefault();
          void submit('enqueue');
        }}
      >
        <header className="flex h-12 items-center justify-between border-b border-line-subtle pl-5 pr-3">
          <div className="flex items-center gap-2.5">
            <h2 id="new-run-title" className="text-[14px] font-semibold tracking-tight text-fg">
              New run
            </h2>
            <label className="inline-flex items-center gap-1.5 text-xs text-fg-muted">
              <GitBranch size={12} aria-hidden="true" />
              <span className="sr-only">Repository</span>
              <select
                className={pillSelect}
                value={repo}
                onChange={(event) => {
                  setSelectedRepo(event.target.value);
                  setRiskOverride(undefined);
                  setTags(undefined);
                }}
              >
                {!repo && <option value="">Choose repository</option>}
                {repoNames.map((name) => (
                  <option key={name}>{name}</option>
                ))}
              </select>
            </label>
          </div>
          <button
            type="button"
            aria-label="Close composer"
            onClick={onClose}
            className="grid size-7 place-items-center rounded-md text-fg-muted transition-colors hover:bg-hover hover:text-fg"
          >
            <X size={15} />
          </button>
        </header>

        <fieldset disabled={Boolean(busy)} className="min-w-0 space-y-4 p-5">
          {/* Prompt-first textarea (T3 Code composer style) */}
          <label className="block">
            <span className="sr-only">Task</span>
            <textarea
              name="task"
              ref={prompt}
              defaultValue={initialDraft?.task}
              rows={4}
              maxLength={32768}
              placeholder="Describe the change and how to verify it…"
              className="w-full resize-y rounded-xl border border-line-subtle bg-canvas/80 p-3.5 text-[14px] leading-relaxed text-fg placeholder:text-fg-faint transition-colors hover:border-line focus:border-line-strong"
            />
          </label>

          {/* Blueprint pill selector + step rail */}
          <fieldset className="space-y-2">
            <legend className="sr-only">Blueprint</legend>
            <div className="flex flex-wrap items-center gap-1">
              {(Object.keys(steps) as BlueprintKind[]).map((kind) => {
                const active = blueprint === kind;
                return (
                  <button
                    key={kind}
                    type="button"
                    aria-pressed={active}
                    className={`h-7 rounded-md px-2.5 text-xs font-medium capitalize transition-colors ${
                      active
                        ? 'bg-active text-fg shadow-[inset_0_0_0_1px_var(--border-default)]'
                        : 'text-fg-muted hover:bg-hover hover:text-fg-secondary'
                    }`}
                    onClick={() => {
                      setBlueprint(kind);
                      clearFeedback();
                    }}
                  >
                    {kind}
                  </button>
                );
              })}
            </div>
            <div
              aria-label="Blueprint steps"
              className="flex flex-wrap items-center gap-1 text-[11px] text-fg-faint"
            >
              {steps[blueprint].map((step, index) => (
                <Fragment key={step}>
                  {index > 0 && <ChevronRight size={10} aria-hidden="true" />}
                  <span>{step}</span>
                </Fragment>
              ))}
            </div>
          </fieldset>

          {/* Compact pill controls bar */}
          <div className="flex flex-wrap items-center gap-2">
            <label className="inline-flex items-center gap-1.5 text-xs text-fg-muted">
              <span>Risk</span>
              <select
                className={pillSelect}
                value={riskTier}
                onChange={(event) => setRiskOverride(event.target.value as RiskTier)}
              >
                {(['t0', 't1', 't2'] as const).map((tier) => (
                  <option key={tier} value={tier} disabled={Boolean(repoDefaults && tier < repoDefaults.risk_tier)}>
                    {tier.toUpperCase()}
                  </option>
                ))}
              </select>
            </label>
            <label className="inline-flex items-center gap-1.5 text-xs text-fg-muted">
              <span>Builder</span>
              <select name="builder" className={pillSelect}>
                <option value="">Auto route</option>
                <option value="codex">Codex</option>
                <option value="claude">Claude</option>
                <option value="antigravity">Antigravity</option>
              </select>
            </label>
            <label className="inline-flex h-7 cursor-pointer items-center gap-1.5 rounded-md border border-line-subtle bg-input px-2.5 text-xs text-fg-secondary transition-colors hover:border-line hover:text-fg">
              <input type="checkbox" name="draftPr" className="accent-fg" />
              <GitPullRequest size={12} aria-hidden="true" />
              Draft PR
            </label>
            <button
              type="button"
              onClick={() => setAdvancedOpen((v) => !v)}
              aria-expanded={advancedOpen}
              className="ml-auto inline-flex h-7 items-center gap-1 rounded-md px-2 text-xs text-fg-muted transition-colors hover:bg-hover hover:text-fg-secondary"
            >
              <SlidersHorizontal size={12} aria-hidden="true" />
              Options
              <ChevronDown
                size={12}
                className={`transition-transform ${advancedOpen ? 'rotate-180' : ''}`}
                aria-hidden="true"
              />
            </button>
          </div>

          {advancedOpen && (
            <div className="grid gap-3 rounded-lg border border-line-subtle bg-canvas/60 p-3 sm:grid-cols-2">
              <label className="grid gap-1 text-xs text-fg-muted">
                <span>Issue / MR #</span>
                <input
                  name="issue"
                  defaultValue={initialDraft?.issue ? String(initialDraft.issue) : undefined}
                  className={fieldInput}
                  placeholder="#123"
                  maxLength={256}
                />
              </label>
              <label className="grid gap-1 text-xs text-fg-muted">
                <span>Required worker tags</span>
                <input
                  name="tags"
                  className={fieldInput}
                  value={tags ?? repoDefaults?.required_tags.join(', ') ?? ''}
                  onChange={(event) => setTags(event.target.value)}
                  placeholder="rust, os:macos"
                />
              </label>
              <label className="flex items-center gap-2 text-xs text-fg-faint sm:col-span-2">
                <input type="checkbox" disabled />
                Allow config edit · local CLI only
              </label>
            </div>
          )}
        </fieldset>

        {error && (
          <p role="alert" className="mx-5 mb-4 rounded-md border border-[var(--status-block-border)] bg-[var(--status-block-bg)] px-3 py-2 text-xs text-block">
            {error}
          </p>
        )}
        {preview && (
          <section role="status" className="mx-5 mb-4 space-y-1 rounded-lg border border-line-subtle bg-elevated p-3 text-xs text-fg-secondary">
            <h3 className="font-semibold text-fg">Plan preview</h3>
            <p className="break-words text-fg-secondary">{preview.task}</p>
            <p className="metric text-fg-muted">
              {preview.repo} · {preview.blueprint} · {preview.risk_tier.toUpperCase()} · {preview.builder} ·{' '}
              {preview.max_attempts} attempts
              {preview.options.draft_pr && ' · Draft PR'}
            </p>
            {preview.required_tags.length > 0 && (
              <p className="break-words text-fg-muted">Required tags · {preview.required_tags.join(', ')}</p>
            )}
          </section>
        )}

        <footer className="flex flex-wrap items-center justify-end gap-2 border-t border-line-subtle px-5 py-3">
          <button
            type="button"
            disabled={Boolean(busy)}
            onClick={() => void submit('plan')}
            className="inline-flex h-8 items-center gap-1.5 rounded-md border border-line-subtle px-3 text-xs font-medium text-fg-secondary transition-colors hover:border-line hover:bg-hover hover:text-fg disabled:opacity-50"
          >
            <ListTree size={13} />
            {busy === 'plan' ? 'Previewing…' : 'Preview Plan'}
          </button>
          <button
            type="submit"
            disabled={Boolean(busy)}
            className="inline-flex h-8 items-center gap-1.5 rounded-md bg-accent px-3.5 text-xs font-semibold text-accent-fg transition-opacity hover:opacity-90 disabled:opacity-40"
          >
            <ArrowUp size={13} />
            {busy === 'enqueue' ? 'Enqueuing…' : 'Enqueue Run'}
            <span aria-hidden="true" className="ml-0.5 text-[11px] opacity-60">
              ⌘↵
            </span>
          </button>
        </footer>
      </form>
    </dialog>
  );
}
