import { Fragment, useEffect, useRef, useState } from 'react';
import { ArrowUp, ChevronRight, GitBranch, GitPullRequest, ListTree, Plus, X } from 'lucide-react';
import { useFactory } from '../store/FactoryContext';
import type { AgentCli, BlueprintKind, EnqueuePayload, PlanResponse, RiskTier } from '../types/factory';

export interface NewRunComposerProps {
  open: boolean;
  onClose: () => void;
  initialDraft?: { repo?: string; blueprint?: BlueprintKind; task?: string; riskTier?: RiskTier } | null;
  onEnqueued?: (runId: string) => void;
}

const steps: Record<BlueprintKind, string[]> = {
  bugfix: ['Hydrate', 'Reproduce', 'Implement', 'Verify', 'Holdout', 'Seal', 'Review', 'Commit'],
  feature: ['Hydrate', 'Implement', 'Verify', 'Holdout', 'Seal', 'Review', 'Commit'],
  security: ['Hydrate', 'Security regression', 'Patch', 'Verify', 'Holdout', 'Seal', 'Review', 'Commit'],
  gc: ['Hydrate', 'Scan drift', 'Fix', 'Verify', 'Seal', 'Review', 'Commit'],
  compact: ['Analyze findings', 'Generate rule', 'Verify', 'Seal', 'Review', 'Commit'],
};

const inputClass = 'w-full rounded-md border border-white/[0.12] bg-[#141518] px-2.5 py-1.5 text-sm text-zinc-100 placeholder:text-zinc-500';
const labelClass = 'grid gap-1.5 text-xs font-medium text-zinc-400';

export function NewRunComposer({ open, ...props }: NewRunComposerProps) {
  return open ? <ComposerDialog {...props} /> : null;
}

function ComposerDialog({ initialDraft, onClose, onEnqueued }: Omit<NewRunComposerProps, 'open'>) {
  const { status, config, runs, filters, plan, enqueue } = useFactory();
  const catalogNames = Array.from((config?.toml ?? '').matchAll(
    /^\s*\[repos\.(?:"([^"\n]+)"|'([^'\n]+)'|([\w-]+))\][ \t]*(?:#.*)?$/gm,
  ), (entry) => entry[1] ?? entry[2] ?? entry[3]);
  const repoNames = [...new Set([
    ...(status?.repos.map((entry) => entry.name) ?? []), ...catalogNames, ...runs.map((entry) => entry.repo),
    initialDraft?.repo, filters.repo,
  ].filter((name): name is string => Boolean(name)))].sort();
  if (!repoNames.length) repoNames.push('factory');

  const [selectedRepo, setSelectedRepo] = useState(initialDraft?.repo);
  const repo = selectedRepo ?? (initialDraft?.blueprint === 'compact' ? '' : filters.repo || repoNames[0]);
  const repoDefaults = status?.repos.find((entry) => entry.name === repo);
  const [blueprint, setBlueprint] = useState<BlueprintKind>(initialDraft?.blueprint ?? 'bugfix');
  const [riskOverride, setRiskOverride] = useState(initialDraft?.riskTier);
  const minimumRisk = repoDefaults?.risk_tier;
  const riskTier = minimumRisk && (!riskOverride || riskOverride < minimumRisk) ? minimumRisk : riskOverride ?? 't1';
  const [tags, setTags] = useState<string>();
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
    const requiredTags = [...new Set(String(fields.get('tags') ?? '').split(',').map(tag => tag.trim()).filter(Boolean))];
    if (!repo) return setError('Choose a repository for this run.');
    if (!task && !issue) return setError('Enter a task or an issue/MR number.');
    if (requiredTags.length > 32 || requiredTags.some(tag => !/^[a-zA-Z0-9:._+-]{1,64}$/.test(tag))) {
      return setError('Use up to 32 comma-separated tags, each with 1–64 letters, digits, or : . _ + - characters.');
    }
    const payload: EnqueuePayload = {
      repo, blueprint, risk_tier: riskTier, draft_pr: fields.has('draftPr'), required_tags: requiredTags,
      ...(task && { task }), ...(builder && { builder }),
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
    <dialog ref={dialog} aria-labelledby="new-run-title"
      className="fixed inset-0 m-auto max-h-[90dvh] w-[min(42rem,calc(100%-2rem))] max-w-none overflow-y-auto rounded-xl border border-white/[0.12] bg-[#111215] p-0 text-zinc-100 shadow-2xl backdrop:bg-black/70"
      onCancel={event => { event.preventDefault(); onClose(); }}
      onClick={event => { if (event.target === event.currentTarget) onClose(); }}
      onKeyDown={event => {
        if ((event.metaKey || event.ctrlKey) && event.key === 'Enter' && !event.nativeEvent.isComposing) {
          event.preventDefault();
          form.current?.requestSubmit();
        }
      }}>
      <form ref={form} onChange={clearFeedback} onSubmit={event => { event.preventDefault(); void submit('enqueue'); }}>
        <header className="flex items-center justify-between border-b border-white/[0.07] px-5 py-4">
          <h2 id="new-run-title" className="flex items-center gap-2 text-base font-semibold"><Plus size={17} />New run</h2>
          <button type="button" aria-label="Close composer" onClick={onClose} className="rounded p-1 text-zinc-400 hover:bg-white/5 hover:text-white"><X size={17} /></button>
        </header>
        <fieldset disabled={Boolean(busy)} className="min-w-0 space-y-4 p-5">
          <label className={labelClass}>
            <span className="flex items-center gap-1.5"><GitBranch size={13} />Repository</span>
            <select className={inputClass} value={repo} onChange={event => {
              setSelectedRepo(event.target.value); setRiskOverride(undefined); setTags(undefined);
            }}>
              {!repo && <option value="">Choose repository</option>}
              {repoNames.map(name => <option key={name}>{name}</option>)}
            </select>
          </label>
          <fieldset>
            <legend className="mb-2 text-xs font-medium text-zinc-400">Blueprint</legend>
            <div className="flex flex-wrap gap-1">
              {(Object.keys(steps) as BlueprintKind[]).map(kind => (
                <button key={kind} type="button" aria-pressed={blueprint === kind}
                  className={`rounded-md border px-3 py-1.5 text-xs font-medium ${blueprint === kind ? 'border-white/15 bg-white/10 text-zinc-100' : 'border-transparent text-zinc-400 hover:bg-white/5'}`}
                  onClick={() => { setBlueprint(kind); clearFeedback(); }}>{kind}</button>
              ))}
            </div>
            <div aria-label="Blueprint steps" className="mt-2 flex flex-wrap items-center gap-1 rounded-md bg-[#0a0a0c] px-2.5 py-2 text-[11px] text-zinc-400">
              {steps[blueprint].map((step, index) => <Fragment key={step}>{index > 0 && <ChevronRight size={11} aria-hidden="true" />}{step}</Fragment>)}
            </div>
          </fieldset>
          <label className={labelClass}>Task
            <textarea name="task" ref={prompt} defaultValue={initialDraft?.task} rows={4} maxLength={32768}
              placeholder="Describe the change and how to verify it…" className={`${inputClass} resize-y p-3 leading-relaxed`} />
          </label>
          <div className="grid grid-cols-2 gap-3 sm:grid-cols-3">
            <label className={labelClass}>Risk tier
              <select className={inputClass} value={riskTier} onChange={event => setRiskOverride(event.target.value as RiskTier)}>
                {(['t0', 't1', 't2'] as const).map(tier => <option key={tier} value={tier} disabled={Boolean(repoDefaults && tier < repoDefaults.risk_tier)}>{tier.toUpperCase()}</option>)}
              </select>
            </label>
            <label className={labelClass}>Builder CLI
              <select name="builder" className={inputClass}><option value="">Default</option><option>codex</option><option>claude</option><option value="antigravity">Antigravity</option></select>
            </label>
            <label className={labelClass}>Issue / MR #
              <input name="issue" className={inputClass} placeholder="#123" maxLength={256} />
            </label>
          </div>
          <label className={labelClass}>Required worker tags
            <input name="tags" className={inputClass} value={tags ?? repoDefaults?.required_tags.join(', ') ?? ''} onChange={event => setTags(event.target.value)} placeholder="rust, os:macos" />
          </label>
          <div className="flex flex-wrap items-center gap-x-5 gap-y-2 text-xs text-zinc-300">
            <label className="flex items-center gap-2"><input type="checkbox" name="draftPr" /><GitPullRequest size={13} />Draft PR</label>
            <label className="flex items-center gap-2 text-zinc-500"><input type="checkbox" disabled />Allow config edit · local CLI only</label>
          </div>
        </fieldset>
        {error && <p role="alert" className="mx-5 mb-4 rounded-md border border-rose-300/20 bg-rose-400/5 px-3 py-2 text-sm text-rose-200">{error}</p>}
        {preview && <section role="status" className="mx-5 mb-4 space-y-1 rounded-md border border-white/10 bg-[#141518] p-3 text-xs text-zinc-400">
          <h3 className="font-semibold text-zinc-100">Plan preview</h3>
          <p className="break-words text-zinc-300">{preview.task}</p>
          <p>{preview.repo} · {preview.blueprint} · {preview.risk_tier.toUpperCase()} · {preview.builder} · {preview.max_attempts} attempts{preview.options.draft_pr && ' · Draft PR'}</p>
          {preview.required_tags.length > 0 && <p className="break-words">Required tags · {preview.required_tags.join(', ')}</p>}
        </section>}
        <footer className="flex flex-wrap justify-end gap-2 border-t border-white/[0.07] px-5 py-3">
          <button type="button" disabled={Boolean(busy)} onClick={() => void submit('plan')}
            className="flex items-center gap-2 rounded-md border border-white/[0.12] px-3 py-2 text-xs font-medium text-zinc-300 hover:bg-white/5 disabled:opacity-50">
            <ListTree size={14} />{busy === 'plan' ? 'Previewing…' : 'Preview Plan'}
          </button>
          <button type="submit" disabled={Boolean(busy)}
            className="flex items-center gap-2 rounded-md bg-zinc-200 px-3 py-2 text-xs font-semibold text-zinc-900 hover:bg-white disabled:opacity-50">
            <ArrowUp size={14} />{busy === 'enqueue' ? 'Enqueuing…' : 'Enqueue Run'}<kbd aria-hidden="true" className="text-zinc-600">⌘↵</kbd>
          </button>
        </footer>
      </form>
    </dialog>
  );
}
