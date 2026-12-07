import { ArrowUpRight, Check, ChevronRight, Circle, ExternalLink, GitBranch, ListTree, LoaderCircle, Minus, Plus, Terminal, X } from 'lucide-react';
import { useState } from 'react';
import { formatClockTime, formatDurationMs, formatTokens, formatUsd, normalizeKey, riskMeta, statusMeta } from '../lib/format';
import { safeUrl } from '../lib/safeUrl';
import { useFactory } from '../store/FactoryContext';
import type { Event, FindingSeverity, ProofPacketBody, RunDetail, RunSummary, Turn } from '../types/factory';
import { CopyButton, treeParity } from './RunInspector';

export interface RunThreadViewProps {
  onOpenNewRun: () => void;
  onJumpToCompaction: (repo?: string) => void;
}

const card = 'rounded-xl border border-white/[0.07] bg-[#111215]';
const pill = 'inline-flex items-center gap-1.5 rounded-md border border-white/[0.07] bg-white/[0.035] px-2 py-0.5 text-xs font-medium';
const passTone = 'text-emerald-300';
const failTone = 'text-rose-300';
const muted = 'text-zinc-400';
const filters = ['All', 'BLOCK', 'NIT'] as const;
const tabTone = (active: boolean) => active
  ? 'border-zinc-300 text-zinc-100'
  : 'border-transparent text-zinc-400 hover:text-zinc-100';

const prefixes = {
  bugfix: [['hydrate', 'Hydrate'], ['repro', 'Repro'], ['build', 'Implement']],
  feature: [['hydrate', 'Hydrate'], ['build', 'Implement']],
  security: [['hydrate', 'Hydrate'], ['repro', 'Security Repro'], ['build', 'Patch']],
  gc: [['hydrate', 'Hydrate'], ['drift', 'Drift Scan'], ['build', 'Minimal Fix']],
  compact: [['analyze', 'Analyze Findings'], ['build', 'Generate Rule']],
} as const;
const stagesByPhase = {
  hydrating: 'hydrate', reproducing: 'repro', building: 'build', verifying: 'verify', repairing: 'verify',
  holdout: 'holdout', sealing: 'seal', reviewing: 'review', review_fixing: 'review',
  committed: 'commit', pr_opened: 'commit',
} as const;
const indicator = {
  Passed: { Icon: Check, tone: passTone },
  Failed: { Icon: X, tone: failTone },
  Active: { Icon: LoaderCircle, tone: 'text-sky-300' },
  Skipped: { Icon: Minus, tone: 'text-zinc-400' },
  Pending: { Icon: Circle, tone: 'text-zinc-500' },
} as const;

function stageForPhase(phase: string) {
  return stagesByPhase[normalizeKey(phase) as keyof typeof stagesByPhase];
}

function BlueprintStrip({ run, events, proof }: { run: RunSummary; events: Event[]; proof: ProofPacketBody | null }) {
  const stages: ReadonlyArray<readonly [string, string]> = [
    ...prefixes[run.blueprint], ['verify', 'Verify'],
    ...(run.blueprint === 'gc' || run.blueprint === 'compact' ? [] : [['holdout', 'Holdout']] as const),
    ['seal', 'Seal'], ['review', 'Review'], ['commit', 'Commit'],
  ];
  const lastEvent = events.filter(({ phase }) => stageForPhase(phase)).at(-1);
  const latestStage = lastEvent?.message === 'inspect drift in the minimal fix turn' ? 'drift' : stageForPhase(lastEvent?.phase ?? '');
  const current = run.phase === 'building' && latestStage === 'drift' ? 'drift' : stageForPhase(run.phase) ?? latestStage;
  const progress = run.status === 'queued' ? -1 : stages.findIndex(([stage]) => stage === current);
  const options = run.options.execution;
  const verifyRecorded = proof?.verify && proof.verify.mode !== 'pending';
  const holdoutRecorded = proof?.holdout && normalizeKey(proof.holdout.status) !== 'pending';
  const reviewRecorded = Boolean(proof?.review.results.length);
  const skipHydration = options.no_hydrate || (
    events.some(({ phase }) => phase === 'hydrating') &&
    events.filter(({ phase }) => phase === 'hydrating').every(({ message }) => message.startsWith('hydration skipped'))
  );
  const skipped = {
    hydrate: skipHydration, holdout: options.skip_holdout || proof?.holdout.skipped,
    review: options.no_gate, commit: options.no_commit,
  };
  const recorded: Record<string, boolean | undefined> = {
    repro: proof?.repro.base_failed ?? undefined,
    verify: verifyRecorded ? proof.verify.ok : undefined,
    holdout: holdoutRecorded ? proof.holdout.ok && !proof.holdout.infra_error : undefined,
    review: reviewRecorded ? proof?.review.ok : undefined,
    seal: run.status === 'fail_tree_mutated' ? false : Boolean(proof?.verified_tree_sha ?? run.verified_tree_sha) || undefined,
    commit: Boolean(proof?.commit_sha || events.some(({ phase }) => phase === 'committed' || phase === 'pr_opened')) || undefined,
  };
  const failure = run.status === 'fail_repro' ? 'repro' : run.status === 'block' ? 'review'
    : run.status === 'fail_verify' && !holdoutRecorded && current !== 'commit' ? 'verify'
    : ['fail_verify', 'infra_error', 'error', 'budget_exceeded', 'fail_branch_drift'].includes(run.status) ? current : undefined;

  return (
    <section aria-label="Blueprint stages" className={`${card} overflow-x-auto`}>
      <ol className="flex w-max min-w-full items-center gap-2 px-3 py-2.5">
        {stages.map(([stage, label], index) => {
          const result = recorded[stage];
          const state = skipped[stage as keyof typeof skipped] ? 'Skipped'
            : run.status === 'running' && stage === current ? 'Active'
            : result === false || stage === failure ? 'Failed'
            : result === true || index < progress || (run.status === 'pass' && stage !== 'commit') ? 'Passed' : 'Pending';
          const { Icon, tone } = indicator[state];
          return (
            <li key={stage} className="flex shrink-0 items-center gap-2">
              {index > 0 && <ChevronRight size={12} className="text-zinc-600" aria-hidden />}
              <span title={`${label} · ${state}`} className="inline-flex items-center gap-1.5 rounded-md px-1 py-0.5 text-xs text-zinc-300">
                <Icon size={13} className={tone} aria-hidden />
                {label}<span className="sr-only"> {state}</span>
              </span>
            </li>
          );
        })}
      </ol>
    </section>
  );
}

function Verification({ run, detail, proof }: { run: RunSummary; detail: RunDetail | null; proof: ProofPacketBody | null }) {
  const { verify, holdout, repro } = proof ?? {};
  const checked = verify && verify.mode !== 'pending';
  const stackOk = checked && verify.mode !== 'preflight'
    ? verify.steps.length ? verify.steps.every((step) => step.ok) : verify.ok
    : null;
  const holdoutStatus = holdout?.skipped || run.options.execution.skip_holdout ? 'Skipped'
    : !holdout || normalizeKey(holdout.status) === 'pending' ? 'Pending'
    : holdout.infra_error ? 'Infra error' : holdout.ok ? 'Pass' : 'Fail';
  const parity = treeParity(run, detail, proof);
  const checks = [
    ['Stack checks', stackOk == null ? 'Pending' : stackOk ? 'Pass' : 'Fail', stackOk == null ? muted : stackOk ? passTone : failTone],
    ['Anti-tamper', checked ? (verify.tamper_ok ? 'Intact' : 'Failed') : 'Pending', checked ? (verify.tamper_ok ? passTone : failTone) : muted],
    ['gitleaks', checked ? (verify.secrets_ok ? 'Clean' : 'Failed') : 'Pending', checked ? (verify.secrets_ok ? passTone : failTone) : muted],
    ['Holdout', holdoutStatus, holdoutStatus === 'Pass' ? passTone : holdoutStatus === 'Fail' || holdoutStatus === 'Infra error' ? failTone : muted],
    ['Sealed tree parity', parity.label, parity.tone],
  ];

  return (
    <section className={`${card} space-y-3 p-4`} aria-label="Verification and holdout">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <h2 className="text-sm font-medium text-zinc-100">Verification &amp; Holdout</h2>
        {checked && <span className="font-mono text-xs text-zinc-400">{verify.mode}</span>}
      </div>
      <dl className="grid gap-2 sm:grid-cols-2 lg:grid-cols-3">
        {checks.map(([label, value, tone]) => (
          <div key={label} className="flex items-center justify-between gap-2 rounded-md border border-white/[0.07] bg-[#141518] px-2.5 py-2 text-xs">
            <dt className="text-zinc-400">{label}</dt>
            <dd className={`text-right font-medium ${tone}`}>{value}</dd>
          </div>
        ))}
      </dl>
      {!!verify?.steps.length && (
        <details className="rounded-md border border-white/[0.07] px-3 py-2 text-xs text-zinc-400">
          <summary className="cursor-pointer hover:text-zinc-100">Verification steps ({verify.steps.length})</summary>
          <ul className="mt-2 divide-y divide-white/[0.07]">
            {verify.steps.map((step, index) => (
              <li key={index} className="flex flex-wrap items-center gap-x-3 gap-y-1 py-2">
                <span className={step.ok ? passTone : failTone}>{step.ok ? 'Pass' : 'Fail'}</span>
                <code className="min-w-0 break-all text-zinc-200">{step.name}</code>
                <span className="ml-auto">{formatDurationMs(step.duration_ms)}{step.exit_code == null ? '' : ` · exit ${step.exit_code}`}</span>
              </li>
            ))}
          </ul>
        </details>
      )}
      {(holdout?.symptom_summary || (holdout?.duration_ms ?? 0) > 0) && (
        <div className="space-y-2 rounded-md border border-white/[0.07] bg-[#141518] p-3 text-xs">
          <p className="font-medium text-zinc-300">
            {holdout?.symptom_summary ? 'Holdout symptom' : 'Holdout duration'}
            {!!holdout?.duration_ms && <span className="ml-2 font-normal text-zinc-400">{formatDurationMs(holdout.duration_ms)}</span>}
          </p>
          {holdout?.symptom_summary && <pre className="whitespace-pre-wrap break-words text-zinc-300">{holdout.symptom_summary}</pre>}
        </div>
      )}
      {(repro?.required ?? (run.blueprint === 'bugfix' || run.blueprint === 'security')) && (
        <details className="rounded-md border border-white/[0.07] px-3 py-2 text-xs text-zinc-400">
          <summary className="cursor-pointer hover:text-zinc-100">
            Repro gate <span className="ml-2">{repro?.base_failed === false || repro?.patched_passed === false
              ? 'Failed' : repro?.base_failed && repro.patched_passed ? 'Verified' : 'Pending'}</span>
          </summary>
          <div className="mt-2 space-y-2">
            <p>Base {repro?.base_failed === true ? 'failed as expected' : repro?.base_failed === false ? 'passed without reproducing' : 'pending'}</p>
            <p>Patched tree {repro?.patched_passed === true ? 'passed' : repro?.patched_passed === false ? 'failed' : 'pending'}</p>
            {repro?.test_command && (
              <div className="flex items-center gap-2 rounded bg-[#0a0a0c] px-2">
                <code className="min-w-0 flex-1 break-all text-zinc-200">{repro.test_command}</code>
                <CopyButton value={repro.test_command} label="Copy test command" />
              </div>
            )}
            {repro?.excerpt && <pre className="whitespace-pre-wrap break-words text-zinc-300">{repro.excerpt}</pre>}
          </div>
        </details>
      )}
    </section>
  );
}

function Timeline({ events, turns }: { events: Event[]; turns: Turn[] }) {
  const [mode, setMode] = useState<'Events' | 'Agent Turns'>('Events');
  return (
    <div className="space-y-3">
      <div role="group" aria-label="Timeline view" className="flex flex-wrap gap-2">
        {(['Events', 'Agent Turns'] as const).map((value, index) => (
          <button key={value} type="button" onClick={() => setMode(value)} aria-pressed={mode === value}
            className={`${pill} ${mode === value ? 'bg-white/[0.09]' : 'hover:bg-white/[0.06]'}`}>
            {value} <span className="text-zinc-400">{index === 0 ? events.length : turns.length}</span>
          </button>
        ))}
      </div>
      {mode === 'Events' ? (events.length ? (
        <ol className="space-y-2">
          {events.map((event) => (
            <li key={event.sequence}>
              <details className={card}>
                <summary className="flex cursor-pointer list-none items-center gap-3 px-3 py-2.5 text-sm">
                  <ListTree size={15} className="shrink-0 text-zinc-500" aria-hidden />
                  <span className="shrink-0 text-xs capitalize text-zinc-300">{event.phase.replace(/_/g, ' ')}</span>
                  <span className="min-w-0 flex-1 truncate text-zinc-400">{event.message}</span>
                  <time className="shrink-0 font-mono text-xs text-zinc-400">{formatClockTime(event.created_at)}</time>
                </summary>
                <div className="space-y-1 border-t border-white/[0.07] px-3 py-2.5 text-sm">
                  {event.kind && <p className="font-mono text-xs text-zinc-400">{event.kind}</p>}
                  <p className="whitespace-pre-wrap break-words text-zinc-200">{event.message}</p>
                </div>
              </details>
            </li>
          ))}
        </ol>
      ) : <p className="text-sm text-zinc-400">No run events yet.</p>) : <AgentTurnRows turns={turns} />}
    </div>
  );
}

export function AgentTurnRows({ turns }: { turns: Turn[] }) {
  if (!turns.length) return <p className="text-sm text-zinc-400">No agent turns yet.</p>;
  return (
    <ol className="space-y-2">
      {turns.map((turn) => {
        const verdict = turn.status ?? turn.verdict;
        return (
          <li key={turn.turn_id}>
            <details className={card}>
              <summary className="flex cursor-pointer list-none flex-wrap items-center gap-x-3 gap-y-1 px-3 py-2.5 text-sm">
                <Terminal size={15} className="shrink-0 text-zinc-500" aria-hidden />
                <span className="capitalize text-zinc-200">{turn.role.replace(/[:_]/g, ' ')}</span>
                <span className={pill}>Model <code className="break-all">{turn.model || 'unknown'}</code></span>
                <span className={pill}>Effort <code className="break-all">{turn.effort || 'unknown'}</code></span>
                {verdict && <span className={pill}>{statusMeta(verdict).label}</span>}
              </summary>
              <div className="flex flex-wrap gap-x-4 gap-y-1 border-t border-white/[0.07] px-3 py-2.5 font-mono text-xs text-zinc-300">
                <span>{turn.cli}</span>
                <span>{formatTokens(turn.usage?.input_tokens ?? turn.input_tokens)} in · {formatTokens(turn.usage?.output_tokens ?? turn.output_tokens)} out</span>
                <span>{formatUsd(turn.usage?.cost_usd ?? turn.cost_usd)}</span>
                {turn.duration_ms != null && <span>{formatDurationMs(turn.duration_ms)}</span>}
              </div>
            </details>
          </li>
        );
      })}
    </ol>
  );
}

function reviewerRole(role: string) {
  return role.replace(/^review[:_]/, '');
}

function ReviewFindings({ detail, proof, onCompaction }: { detail: RunDetail | null; proof: ProofPacketBody | null; onCompaction: () => void }) {
  const [filter, setFilter] = useState<(typeof filters)[number]>('All');
  const reviewers = proof?.review.results ?? [];
  const turns = detail?.turns ?? [];
  const roleTurn = (role: string, cli?: string) =>
    turns.filter((turn) => reviewerRole(turn.role) === role && (!cli || turn.cli === cli)).at(-1);
  type FindingView = { severity: FindingSeverity; role: string; model?: string; file: string; line: number; title: string; suggestion?: string; rule?: string };
  const merged = new Map<string, FindingView>();
  const add = (finding: FindingView) => {
    const key = JSON.stringify([finding.role, finding.severity, finding.file, finding.line, finding.title]);
    merged.set(key, finding);
  };
  for (const reviewer of reviewers) {
    const model = reviewer.model || roleTurn(reviewer.role, reviewer.cli)?.model;
    for (const finding of reviewer.review?.findings ?? reviewer.findings ?? []) {
      add({ ...finding, role: reviewer.role, model, suggestion: finding.detail });
    }
  }
  for (const finding of detail?.findings ?? []) {
    const turn = turns.find((turn) => turn.turn_id === finding.turn_id);
    const role = reviewerRole(finding.role || turn?.role || 'reviewer');
    const model = turn?.model || reviewers.find((reviewer) => reviewer.role === role)?.model;
    add({ ...finding, role, model, title: finding.message || finding.title, suggestion: finding.suggestion || finding.detail || finding.description });
  }
  const findings = [...merged.entries()];
  const blocks = findings.filter(([, finding]) => finding.severity === 'BLOCK').length;
  const visible = findings.filter(([, finding]) => filter === 'All' || finding.severity === filter);

  return (
    <div className="space-y-3">
      {reviewers.length > 0 && (
        <section aria-label="Reviewer verdicts" className="grid gap-2 sm:grid-cols-2">
          {reviewers.map((reviewer, index) => {
            const model = reviewer.model || roleTurn(reviewer.role, reviewer.cli)?.model;
            const verdict = reviewer.review?.verdict ?? reviewer.verdict;
            const summary = reviewer.review?.summary ?? reviewer.summary;
            return (
              <div key={index} className={`${card} min-w-0 space-y-2 p-3`}>
                <div className="flex items-center justify-between gap-2">
                  <span className="text-sm font-medium capitalize text-zinc-200">{reviewer.label || reviewer.role}</span>
                  <span className={`text-xs ${verdict === 'PASS' ? passTone : verdict === 'BLOCK' || reviewer.error ? failTone : muted}`}>
                    {verdict ?? (reviewer.error ? 'ERROR' : 'PENDING')}
                  </span>
                </div>
                <p className="font-mono text-xs break-all text-zinc-400">
                  {[reviewer.cli, model, reviewer.duration_ms == null ? '' : formatDurationMs(reviewer.duration_ms)].filter(Boolean).join(' · ')}
                </p>
                {summary && <p className="text-sm break-words text-zinc-300">{summary}</p>}
                {reviewer.error && <p className="text-sm break-words text-rose-300">{reviewer.error}</p>}
              </div>
            );
          })}
        </section>
      )}
      <div className="flex flex-wrap items-center justify-between gap-2">
        <div role="group" aria-label="Finding severity" className="flex flex-wrap gap-2">
          {filters.map((value, index) => (
            <button key={value} type="button" onClick={() => setFilter(value)} aria-pressed={filter === value}
              className={`${pill} ${filter === value ? 'bg-white/[0.09]' : 'hover:bg-white/[0.06]'}`}>
              {value} <span className="text-zinc-400">{[findings.length, blocks, findings.length - blocks][index]}</span>
            </button>
          ))}
        </div>
        {blocks > 0 && (
          <button type="button" onClick={onCompaction} className="inline-flex items-center gap-1 text-xs text-zinc-300 hover:text-zinc-100 hover:underline">
            View in Compaction <ArrowUpRight size={13} aria-hidden />
          </button>
        )}
      </div>
      {visible.length ? (
        <ul className="space-y-2">
          {visible.map(([key, finding]) => (
            <li key={key} className={`${card} space-y-2 p-3`}>
              <div className="flex flex-wrap items-center gap-2">
                <span className={`${pill} ${finding.severity === 'BLOCK' ? 'text-rose-300' : 'text-amber-200'}`}>{finding.severity}</span>
                <code className="min-w-0 text-xs break-all text-zinc-200">{finding.file || 'General'}{finding.line > 0 ? `:${finding.line}` : ''}</code>
                <span className={`${pill} capitalize`}>{finding.role}</span>
                {finding.model && <span className={`${pill} max-w-full font-mono break-all`}>{finding.model}</span>}
                {finding.rule && <span className={pill}>{finding.rule}</span>}
              </div>
              <p className="text-sm whitespace-pre-wrap break-words text-zinc-200">{finding.title}</p>
              {finding.suggestion && <p className="text-sm whitespace-pre-wrap break-words text-zinc-400">{finding.suggestion}</p>}
            </li>
          ))}
        </ul>
      ) : <p className="text-sm text-zinc-400">{filter === 'All' ? 'No review findings.' : `No ${filter} findings.`}</p>}
    </div>
  );
}

function SelectedThread({ run, onJumpToCompaction }: { run: RunSummary } & Pick<RunThreadViewProps, 'onJumpToCompaction'>) {
  const { selectedDetail: detail, selectedProof, selectedRunLoading, selectedRunError, cancel } = useFactory();
  const proof = selectedProof ?? detail?.proof_packet ?? run.proof_packet;
  const status = statusMeta(run.status);
  const risk = riskMeta(run.risk_tier);
  const statusTone = status.key === 'pass' ? passTone : status.key === 'running' ? 'text-sky-300'
    : status.key === 'queued' ? 'text-amber-200' : status.cls === 'badge-neutral' ? muted : failTone;
  const branch = proof?.branch ?? run.branch ?? run.options.execution.branch;
  const pr = safeUrl(proof?.pr_url);
  const routing = proof?.builder_routing;
  const command = status.key === 'pass' && /^[a-z0-9][a-z0-9_-]*$/i.test(run.run_id) ? `factory land ${run.run_id}` : null;
  const events = [...(detail?.events ?? [])].sort((a, b) => a.sequence - b.sequence);
  const [tab, setTab] = useState<'Timeline' | 'Review Findings'>('Timeline');
  const [cancelState, setCancelState] = useState<'idle' | 'pending' | 'sent'>('idle');
  const [cancelError, setCancelError] = useState<string | null>(null);

  async function cancelRun() {
    setCancelState('pending');
    setCancelError(null);
    try {
      await cancel(run.run_id);
      setCancelState('sent');
    } catch (reason) {
      setCancelError(reason instanceof Error ? reason.message : 'Unable to cancel this run.');
      setCancelState('idle');
    }
  }

  return (
    <div className="mx-auto max-w-4xl space-y-5 px-6 py-6">
      <header className="space-y-3">
        <div className="flex flex-wrap items-center gap-2">
          <span className="text-sm font-medium text-zinc-300">{run.repo}</span>
          <span className={`${pill} capitalize`}>{run.blueprint}</span>
          <span className={pill} title={risk.title}>{risk.label}</span>
          <span className={`${pill} ${statusTone}`}>
            <span className="size-1.5 rounded-full bg-current" aria-hidden />{status.label}
          </span>
          {proof && <CopyButton value={JSON.stringify(proof, null, 2)} label="Copy Proof Packet JSON" />}
          {status.isActive && (
            <button type="button" disabled={cancelState !== 'idle'} onClick={cancelRun}
              className="ml-auto rounded-md border border-white/[0.07] px-2.5 py-1 text-xs text-zinc-300 hover:bg-white/[0.06] enabled:hover:text-rose-300 disabled:opacity-60">
              {cancelState === 'pending' ? 'Cancelling…' : cancelState === 'sent' ? 'Cancellation requested' : 'Cancel Run'}
            </button>
          )}
        </div>
        <h1 className="text-lg font-medium leading-relaxed whitespace-pre-wrap break-words text-zinc-100">
          {run.task || (run.issue != null ? `Issue ${run.issue}` : run.run_id)}
        </h1>
        <div className="flex flex-wrap items-center gap-x-4 gap-y-2 text-xs text-zinc-400">
          {run.task && run.issue != null && <span>Issue {typeof run.issue === 'number' ? '#' : ''}{run.issue}</span>}
          {branch && <span className="inline-flex min-w-0 items-center gap-1.5 font-mono break-all"><GitBranch size={14} className="shrink-0" aria-hidden />{branch}</span>}
          {pr && (
            <a href={pr} target="_blank" rel="noopener noreferrer" className="inline-flex items-center gap-1.5 text-zinc-200 hover:underline">
              Open PR / MR <ExternalLink size={12} aria-hidden />
            </a>
          )}
        </div>
        {routing ? (
          <div className="flex flex-wrap gap-x-4 gap-y-1 text-xs break-all text-zinc-400">
            <span>Builder {routing.cli}</span>
            {routing.rule && <span>Route {routing.rule}</span>}
            {routing.model && <span>Model {routing.model}</span>}
            {routing.effort && <span>Effort {routing.effort}</span>}
            {routing.repair_effort && <span>Repair effort {routing.repair_effort}</span>}
            {routing.fallback_from && <span>{routing.fallback_from} unavailable on worker</span>}
          </div>
        ) : run.status === 'queued' && run.options.builder_route?.name && (
          <p className="text-xs break-all text-zinc-400">Planned builder {run.builder} · Route {run.options.builder_route.name}</p>
        )}
        {command && (
          <div className="inline-flex max-w-full items-center gap-2 rounded-md border border-white/[0.07] bg-[#111215] pl-2.5 text-xs text-zinc-300">
            <Terminal size={13} className="shrink-0 text-zinc-500" aria-hidden />
            <code className="min-w-0 break-all">{command}</code>
            <CopyButton value={command} label="Copy factory land command" />
          </div>
        )}
        {cancelError && <p role="alert" className="text-sm text-rose-300">{cancelError}</p>}
      </header>
      <BlueprintStrip run={run} events={events} proof={proof} />
      <Verification run={run} detail={detail} proof={proof} />
      <div role="group" aria-label="Run thread sections" className="flex gap-5 border-b border-white/[0.07]">
        {(['Timeline', 'Review Findings'] as const).map((value) => (
          <button key={value} type="button" aria-pressed={tab === value} onClick={() => setTab(value)}
            className={`border-b px-0.5 pb-2.5 text-sm font-medium ${tabTone(tab === value)}`}>
            {value}
          </button>
        ))}
      </div>
      {selectedRunError && <p role="alert" className="text-sm text-rose-300">{selectedRunError}</p>}
      {selectedRunLoading && !detail && <p role="status" className="text-sm text-zinc-400">Loading run details…</p>}
      {tab === 'Timeline' ? <Timeline events={events} turns={detail?.turns ?? []} />
        : <ReviewFindings detail={detail} proof={proof} onCompaction={() => onJumpToCompaction(run.repo)} />}
    </div>
  );
}

export function RunThreadView({ onOpenNewRun, onJumpToCompaction }: RunThreadViewProps) {
  const { selectedRun, selectedRunError, selectedRunLoading } = useFactory();
  return (
    <section aria-label="Run thread" className="min-h-0 min-w-0 flex-1 overflow-y-auto bg-[#0a0a0c] text-zinc-100">
      {selectedRun ? (
        <SelectedThread key={selectedRun.run_id} run={selectedRun} onJumpToCompaction={onJumpToCompaction} />
      ) : (
        <div className="grid min-h-full place-items-center px-6 py-12">
          <div className="flex flex-col items-center gap-3 text-center">
            <span className="rounded-xl border border-white/[0.07] bg-[#111215] p-3 text-zinc-400">
              <ListTree size={22} aria-hidden />
            </span>
            <h1 className="text-lg font-medium">{selectedRunLoading ? 'Loading run…' : 'Select a run'}</h1>
            {selectedRunError && <p role="alert" className="text-sm text-rose-300">{selectedRunError}</p>}
            <button type="button" onClick={onOpenNewRun}
              className="mt-1 inline-flex items-center gap-2 rounded-lg border border-white/[0.12] bg-[#141518] px-3 py-2 text-sm font-medium hover:bg-white/[0.09]">
              <Plus size={15} aria-hidden /> New Run
              <kbd className="rounded border border-white/[0.07] px-1.5 py-0.5 font-sans text-xs text-zinc-400">⌘K</kbd>
            </button>
          </div>
        </div>
      )}
    </section>
  );
}
