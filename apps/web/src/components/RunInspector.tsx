import { Check, Copy, Download, ExternalLink, File, GitCompare, Image, X } from 'lucide-react';
import { useEffect, useEffectEvent, useId, useRef, useState } from 'react';
import { formatBytes, formatTokens, formatUsd, parseTimestampMs } from '../lib/format';
import { safeUrl } from '../lib/safeUrl';
import { useFactory } from '../store/FactoryContext';
import type { EvidenceItem, ProofPacketBody, RunDetail, RunSummary } from '../types/factory';
import { ResizablePane } from './ResizablePane';

export interface RunInspectorProps {
  open: boolean;
  onClose: () => void;
}

type Provenance = {
  base_sha?: string | null;
  tree_sha?: string | null;
  head_sha?: string | null;
  head_tree_sha?: string | null;
  changed_files?: string[];
  pr_url?: string | null;
};

type InspectorDetail = RunDetail & Provenance & {
  diff_stat?: string;
  evidence?: EvidenceItem[];
  lease_acquired_at?: number | null;
  lease_expires_at?: number | null;
};

const tabs = ['Diff & Files', 'Evidence', 'Metadata'] as const;
const card = 'rounded-lg border border-white/[0.07] bg-[#111215] p-3';
const iconButton = 'rounded-md p-1.5 text-zinc-400 hover:bg-white/[0.06] hover:text-zinc-100';
const parityTone = { pass: 'text-emerald-300', fail: 'text-rose-300', pending: 'text-zinc-400' };

export function treeParity(run: RunSummary, detail: InspectorDetail | null, proof: (ProofPacketBody & Provenance) | null) {
  const tree = proof?.verified_tree_sha ?? run.verified_tree_sha ?? proof?.tree_sha ?? detail?.tree_sha;
  const headTree = proof?.head_tree_sha ?? detail?.head_tree_sha;
  const head = proof?.commit_sha ?? proof?.head_sha ?? detail?.head_sha;
  if (run.status === 'fail_tree_mutated' || (tree && headTree && tree !== headTree)) {
    return { label: 'Mismatch', tone: parityTone.fail, tree, head, headTree };
  }
  const committed = headTree || (head && (run.status === 'pass' ||
    detail?.events.some(({ phase }) => phase === 'committed' || phase === 'pr_opened')));
  if (tree && committed) return { label: 'Match', tone: parityTone.pass, tree, head, headTree };
  if (tree && run.status === 'pass' && run.options.execution.no_commit) {
    return { label: 'Worktree verified', tone: parityTone.pass, tree, head, headTree };
  }
  return { label: 'Pending confirmation', tone: parityTone.pending, tree, head, headTree };
}

export function CopyButton({ value, label }: { value: string; label: string }) {
  const [result, setResult] = useState<'copied' | 'failed' | null>(null);

  async function copy() {
    try {
      await navigator.clipboard.writeText(value);
      setResult('copied');
    } catch {
      setResult('failed');
    }
  }

  return (
    <span className="inline-flex shrink-0 items-center gap-1">
      <button type="button" onClick={copy} title={label} className={iconButton} aria-label={label}>
        {result === 'copied' ? <Check size={14} aria-hidden /> : <Copy size={14} aria-hidden />}
      </button>
      <span role="status" className={result === 'failed' ? 'text-xs text-rose-300' : 'sr-only'}>
        {result === 'copied' ? 'Copied' : result === 'failed' ? 'Copy failed' : ''}
      </span>
    </span>
  );
}

function DiffFiles({ run, detail, proof }: { run: RunSummary; detail: InspectorDetail | null; proof: (ProofPacketBody & Provenance) | null }) {
  const stat = proof?.diff_stat || detail?.diff_stat || '';
  const lines = stat.split('\n');
  const summary = lines.find((line) => /^\s*\d+ files? changed\b/.test(line)) ?? '';
  const added = summary.match(/([\d,]+) insertions?\(\+\)/)?.[1];
  const removed = summary.match(/([\d,]+) deletions?\(-\)/)?.[1];
  const statFiles = lines.flatMap((line) => {
    const entry = line.match(/^\s*(.*?)\s+\|\s+(?:\d+(?:\s+[+-]+)?|Bin\s+.*|Unmerged)\s*$/);
    const untracked = line.match(/^\s*\+ (.+) \(untracked\)$/);
    return entry ? [entry[1]] : untracked ? [untracked[1]] : [];
  });
  const files = [...new Set([...(proof?.changed_files ?? []), ...(detail?.changed_files ?? []), ...statFiles])];
  const parity = treeParity(run, detail, proof);
  const pr = safeUrl(proof?.pr_url ?? detail?.pr_url);
  const branch = proof?.branch ?? run.branch ?? run.options.execution.branch;
  const shas: [string, string | null | undefined][] = [
    ['Base commit', proof?.base_sha ?? detail?.base_sha],
    ['Sealed tree', parity.tree],
    ['HEAD commit', parity.head],
  ];
  if (parity.headTree) shas.push(['HEAD tree', parity.headTree]);

  return (
    <>
      <section className={card} aria-label="Changed files">
        <div className="flex items-center justify-between gap-2">
          <h3 className="text-sm font-medium text-zinc-100">Changed files</h3>
          {summary && (
            <span className="flex shrink-0 gap-2 font-mono text-xs" aria-label={summary.trim()}>
              <span className="text-emerald-300">+{added ?? '0'}</span>
              <span className="text-rose-300">−{removed ?? '0'}</span>
            </span>
          )}
        </div>
        {files.length > 0 && (
          <ul className="mt-2 divide-y divide-white/[0.07]">
            {files.map((file) => (
              <li key={file} className="flex items-start gap-2 py-2">
                <File size={14} className="mt-0.5 shrink-0 text-zinc-500" aria-hidden />
                <span className="font-mono text-xs break-all text-zinc-300">{file}</span>
              </li>
            ))}
          </ul>
        )}
        {stat ? (
          <details className="mt-2 text-xs text-zinc-400">
            <summary className="cursor-pointer hover:text-zinc-100">Git diff stat</summary>
            <pre className="mt-2 overflow-x-auto rounded-md bg-[#0a0a0c] p-2 text-zinc-300">{stat}</pre>
          </details>
        ) : files.length === 0 && <p className="mt-2 text-xs text-zinc-400">No diff recorded.</p>}
      </section>
      <section className={card} aria-label="Tree provenance">
        <div className="flex flex-wrap items-center justify-between gap-2">
          <h3 className="text-sm font-medium text-zinc-100">Tree parity</h3>
          <span className={`text-xs ${parity.tone}`}>{parity.label}</span>
        </div>
        <dl className="mt-2 divide-y divide-white/[0.07] text-xs">
          {shas.map(([label, value]) => (
            <div key={label} className="py-2">
              <dt className="text-zinc-400">{label}</dt>
              <dd className="flex items-center justify-between gap-1">
                <code className="break-all text-zinc-200">{value ?? '—'}</code>
                {value && <CopyButton key={value} value={value} label={`Copy ${label.toLowerCase()}`} />}
              </dd>
            </div>
          ))}
        </dl>
        <div className="space-y-2 border-t border-white/[0.07] pt-2 text-xs">
          <div className="flex items-center justify-between gap-2">
            <span className="shrink-0 text-zinc-400">Branch</span>
            <code className="ml-auto text-right break-all text-zinc-200">{branch ?? '—'}</code>
            {branch && <CopyButton key={branch} label="Copy branch" value={branch} />}
          </div>
          {pr && (
            <a href={pr} target="_blank" rel="noopener noreferrer" className="inline-flex items-center gap-1.5 text-zinc-200 hover:underline">
              Open PR / MR <ExternalLink size={12} aria-hidden />
            </a>
          )}
        </div>
      </section>
    </>
  );
}

const previewLimit = 256 * 1024;
const rasterImages = new Set(['image/png', 'image/jpeg', 'image/webp', 'image/gif', 'image/avif', 'image/bmp']);

type ArtifactData = {
  url: string | null;
  image: boolean;
  text: string | null;
  truncated: boolean;
  bytes: number;
};

function Artifact({ runId, item }: { runId: string; item: EvidenceItem }) {
  const { evidence, demoMode, authToken } = useFactory();
  const fetchEvidence = useEffectEvent((signal: AbortSignal) => evidence(runId, item.filename, signal));
  const dialog = useRef<HTMLDialogElement>(null);
  const title = useId();
  const [requested, setRequested] = useState(false);
  const [data, setData] = useState<ArtifactData | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [retry, setRetry] = useState(0);
  const media = (item.mime_type || item.media_type || '').toLowerCase();
  const image = rasterImages.has(media) || (demoMode && media === 'image/svg+xml');
  const text = media.startsWith('text/') || media === 'application/json' || /\.(?:txt|log|json)$/i.test(item.filename);
  const shouldLoad = image || requested;

  useEffect(() => {
    if (!shouldLoad) return;
    const controller = new AbortController();
    const { signal } = controller;
    let objectUrl: string | undefined;
    setData(null);
    setError(null);

    async function load() {
      try {
        const blob = await fetchEvidence(signal);
        const renderImage = rasterImages.has(blob.type) || (demoMode && blob.type === 'image/svg+xml');
        const preview = !renderImage && text ? await blob.slice(0, previewLimit).text() : null;
        if (signal.aborted) return;
        objectUrl = URL.createObjectURL(renderImage ? blob : new Blob([blob], { type: 'application/octet-stream' }));
        setData({
          url: safeUrl(objectUrl, true), image: renderImage, text: preview,
          truncated: preview !== null && blob.size > previewLimit, bytes: blob.size,
        });
      } catch (reason) {
        if (!signal.aborted) setError(reason instanceof Error ? reason.message : 'Unable to load evidence.');
      }
    }

    void load();
    return () => {
      controller.abort();
      if (objectUrl) URL.revokeObjectURL(objectUrl);
    };
  }, [shouldLoad, authToken, demoMode, text, retry]);

  function openPreview() {
    setRequested(true);
    dialog.current?.showModal();
  }

  const size = formatBytes(item.size_bytes ?? data?.bytes);
  return (
    <li className="overflow-hidden rounded-lg border border-white/[0.07] bg-[#111215]">
      <button type="button" onClick={openPreview} className="block w-full text-left hover:bg-white/[0.04]" aria-label={`Preview ${item.filename}`}>
        {image && (
          data?.image && data.url ? (
            <img src={data.url} alt={item.caption || item.filename} className="h-36 w-full bg-[#0a0a0c] object-contain" />
          ) : (
            <span className="flex h-28 items-center justify-center gap-2 bg-[#0a0a0c] text-xs text-zinc-400">
              <Image size={16} aria-hidden /> {error || data ? 'Preview unavailable' : 'Loading image…'}
            </span>
          )
        )}
        <span className="flex items-start gap-2 p-3">
          {!image && <File size={16} className="mt-0.5 shrink-0 text-zinc-500" aria-hidden />}
          <span className="min-w-0">
            <span className="block text-sm font-medium break-all text-zinc-200">{item.filename}</span>
            <span className="block text-xs text-zinc-400">{[item.caption, size, media].filter(Boolean).join(' · ')}</span>
          </span>
        </span>
      </button>
      <dialog
        ref={dialog}
        aria-labelledby={title}
        onClick={(event) => { if (event.target === event.currentTarget) dialog.current?.close(); }}
        className="fixed inset-0 m-auto max-h-[90dvh] w-[min(56rem,calc(100vw-2rem))] overflow-auto rounded-xl border border-white/[0.12] bg-[#111215] text-zinc-100 backdrop:bg-black/75"
      >
        <div className="flex items-center justify-between gap-3 border-b border-white/[0.07] px-4 py-3">
          <h3 id={title} className="min-w-0 text-sm font-medium break-all">{item.filename}</h3>
          <div className="flex shrink-0 items-center gap-1">
            {data?.url && (
              <a href={data.url} download={item.filename} aria-label="Download evidence" title="Download evidence" className={iconButton}>
                <Download size={16} aria-hidden />
              </a>
            )}
            <button type="button" onClick={() => dialog.current?.close()} aria-label="Close preview" className={iconButton}>
              <X size={16} aria-hidden />
            </button>
          </div>
        </div>
        <div className="space-y-3 p-4">
          {item.caption && <p className="text-sm text-zinc-400">{item.caption}</p>}
          {error ? (
            <div className="flex items-center gap-3 text-sm">
              <p role="alert" className="text-rose-300">{error}</p>
              <button type="button" className="shrink-0 text-zinc-200 underline" onClick={() => setRetry((count) => count + 1)}>Retry</button>
            </div>
          ) : !data ? <p role="status" className="text-sm text-zinc-400">Loading evidence…</p> : (
            <>
              {data.image && data.url ? (
                <img src={data.url} alt={item.caption || item.filename} className="mx-auto max-h-[72dvh] max-w-full object-contain" />
              ) : data.text !== null ? (
                <pre className="overflow-auto rounded-md bg-[#0a0a0c] p-3 font-mono text-xs whitespace-pre-wrap break-words">{data.text || 'Empty artifact.'}</pre>
              ) : <p className="text-sm text-zinc-400">Download this artifact to inspect it.</p>}
              {data.truncated && <p className="text-xs text-zinc-400">Showing the first 256 KiB. Download for the complete artifact.</p>}
              {item.sha256 && <p className="font-mono text-xs break-all text-zinc-400">SHA-256 {item.sha256}</p>}
            </>
          )}
        </div>
      </dialog>
    </li>
  );
}

function formatTimestamp(value: unknown) {
  const timestamp = parseTimestampMs(value);
  return timestamp === null ? '—' : new Date(timestamp).toLocaleString();
}

function Metadata({ run, detail, proof }: { run: RunSummary; detail: InspectorDetail | null; proof: ProofPacketBody | null }) {
  const { workers } = useFactory();
  const workerId = run.assigned_worker_id ?? run.worker_id;
  const worker = workers.find(({ worker_id }) => worker_id === workerId);
  const lease = worker?.active_run_id === run.run_id ? 'Active' : workerId && run.status === 'running' ? 'Assigned' : '—';
  const cost = proof?.cost;
  const budget = cost?.budget_usd ?? run.options.budget.max_budget_usd;
  const spend = cost?.total_usd ?? run.usage.cost_usd;
  const rows = [
    ['Run ID', run.run_id], ['Repository', run.repo], ['Blueprint', run.blueprint],
    ['Risk tier', run.risk_tier.toUpperCase()], ['Worker ID', workerId ?? '—'],
    ['Lease', lease], ['Lease acquired', formatTimestamp(detail?.lease_acquired_at)],
    ['Lease expires', formatTimestamp(detail?.lease_expires_at)],
    ['Worker heartbeat', formatTimestamp(worker?.last_heartbeat_at)],
    ['Created', formatTimestamp(run.created_at)], ['Updated', formatTimestamp(run.updated_at)],
    ['Input tokens', formatTokens(cost?.input_tokens ?? run.usage.input_tokens)],
    ['Output tokens', formatTokens(cost?.output_tokens ?? run.usage.output_tokens)],
    ['Total spend', formatUsd(spend)],
    ['Budget', budget == null ? '—' : formatUsd(budget)],
  ];
  return (
    <dl className={`${card} divide-y divide-white/[0.07] py-1`}>
      {rows.map(([label, value]) => (
        <div key={label} className="grid grid-cols-[auto_minmax(0,1fr)] gap-3 py-2.5 text-xs">
          <dt className="text-zinc-400">{label}</dt>
          <dd className="text-right font-mono break-all text-zinc-200">{value}</dd>
        </div>
      ))}
      {budget != null && budget > 0 && (
        <div className="py-2.5">
          <progress aria-label={`${formatUsd(spend)} spent of ${formatUsd(budget)} budget`}
            max={budget} value={Math.min(spend, budget)} className="block h-1.5 w-full accent-zinc-400" />
        </div>
      )}
    </dl>
  );
}

export function RunInspector({ open, onClose }: RunInspectorProps) {
  const { selectedRun, selectedDetail, selectedProof } = useFactory();
  const [tab, setTab] = useState<(typeof tabs)[number]>('Diff & Files');
  if (!open) return null;

  const detail: InspectorDetail | null = selectedDetail;
  const proof = selectedProof ?? detail?.proof_packet ?? selectedRun?.proof_packet ?? null;
  const evidenceItems = new Map<string, EvidenceItem>();
  for (const item of [...(detail?.evidence ?? []), ...(detail?.proof_packet?.holdout.evidence ?? []), ...(proof?.holdout.evidence ?? [])]) {
    evidenceItems.set(item.filename, item);
  }

  return (
    <ResizablePane pane="inspector" label="Run inspector" className="flex min-h-0 max-w-full shrink-0 flex-col bg-sidebar text-zinc-100">
      <div className="flex items-center justify-between gap-3 px-4 py-3">
        <h2 className="flex items-center gap-2 text-sm font-medium">
          <GitCompare size={16} className="text-zinc-400" aria-hidden /> Run inspector
        </h2>
        <button type="button" onClick={onClose} aria-label="Close inspector" title="Close inspector" className={iconButton}>
          <X size={16} aria-hidden />
        </button>
      </div>
      <div role="group" aria-label="Inspector sections" className="flex gap-4 border-b border-white/[0.07] px-4">
        {tabs.map((value) => (
          <button type="button" key={value} aria-pressed={tab === value} onClick={() => setTab(value)}
            className={`border-b px-0.5 py-2 text-xs font-medium whitespace-nowrap ${tab === value ? 'border-zinc-300 text-zinc-100' : 'border-transparent text-zinc-400 hover:text-zinc-100'}`}>
            {value}
          </button>
        ))}
      </div>
      <div className="min-h-0 flex-1 space-y-3 overflow-y-auto p-4">
        {!selectedRun ? <p className="text-sm text-zinc-400">Select a run to inspect its proof.</p> : (
          <>
            {tab === 'Diff & Files' && <DiffFiles run={selectedRun} detail={detail} proof={proof} />}
            {tab === 'Evidence' && (evidenceItems.size ? (
              <ul className="space-y-3">
                {[...evidenceItems.values()].map((item) => (
                  <Artifact key={JSON.stringify([selectedRun.run_id, item.filename, item.sha256, item.media_type, item.mime_type])}
                    runId={selectedRun.run_id} item={item} />
                ))}
              </ul>
            ) : <p className="text-sm text-zinc-400">No evidence attached.</p>)}
            {tab === 'Metadata' && <Metadata run={selectedRun} detail={detail} proof={proof} />}
          </>
        )}
      </div>
    </ResizablePane>
  );
}
