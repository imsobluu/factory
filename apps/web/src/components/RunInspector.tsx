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

type InspectorDetail = RunDetail &
  Provenance & {
    diff_stat?: string;
    evidence?: EvidenceItem[];
    lease_acquired_at?: number | null;
    lease_expires_at?: number | null;
  };

const tabs = ['Diff & Files', 'Evidence', 'Metadata'] as const;
const sectionCard = 'rounded-lg border border-sidebar-border/80 bg-canvas/55 p-3';
const iconButton =
  'grid size-7 cursor-pointer place-items-center rounded-md text-fg-muted transition-colors hover:bg-hover hover:text-fg';
const parityTone = { pass: 'text-pass', fail: 'text-block', pending: 'text-fg-muted' };

export function treeParity(
  run: RunSummary,
  detail: InspectorDetail | null,
  proof: (ProofPacketBody & Provenance) | null,
) {
  const tree = proof?.verified_tree_sha ?? run.verified_tree_sha ?? proof?.tree_sha ?? detail?.tree_sha;
  const headTree = proof?.head_tree_sha ?? detail?.head_tree_sha;
  const head = proof?.commit_sha ?? proof?.head_sha ?? detail?.head_sha;
  if (run.status === 'fail_tree_mutated' || (tree && headTree && tree !== headTree)) {
    return { label: 'Mismatch', tone: parityTone.fail, tree, head, headTree };
  }
  const committed =
    headTree ||
    (head &&
      (run.status === 'pass' || detail?.events.some(({ phase }) => phase === 'committed' || phase === 'pr_opened')));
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
        {result === 'copied' ? <Check size={13} className="text-pass" aria-hidden /> : <Copy size={13} aria-hidden />}
      </button>
      <span role="status" className={result === 'failed' ? 'text-xs text-block' : 'sr-only'}>
        {result === 'copied' ? 'Copied' : result === 'failed' ? 'Copy failed' : ''}
      </span>
    </span>
  );
}

function parsePerFileStats(stat: string): Map<string, string> {
  const map = new Map<string, string>();
  for (const line of stat.split('\n')) {
    const entry = line.match(/^\s*(.*?)\s+\|\s+(\d+(?:\s+[+-]+)?|Bin\s+.*|Unmerged)\s*$/);
    if (entry) {
      map.set(entry[1], entry[2].trim());
    }
  }
  return map;
}

function DiffFiles({
  run,
  detail,
  proof,
}: {
  run: RunSummary;
  detail: InspectorDetail | null;
  proof: (ProofPacketBody & Provenance) | null;
}) {
  const stat = proof?.diff_stat || detail?.diff_stat || '';
  const lines = stat.split('\n');
  const summary = lines.find((line) => /^\s*\d+ files? changed\b/.test(line)) ?? '';
  const added = summary.match(/([\d,]+) insertions?\(\+\)/)?.[1];
  const removed = summary.match(/([\d,]+) deletions?\(-\)/)?.[1];
  const perFileStats = parsePerFileStats(stat);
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
      <section className={sectionCard} aria-label="Changed files">
        <div className="flex items-center justify-between gap-2">
          <h3 className="text-xs font-medium uppercase tracking-[0.06em] text-fg-muted">
            Changed files{files.length > 0 ? ` (${files.length})` : ''}
          </h3>
          {summary && (
            <span className="metric flex shrink-0 gap-2 text-xs" aria-label={summary.trim()}>
              <span className="text-pass">+{added ?? '0'}</span>
              <span className="text-block">−{removed ?? '0'}</span>
            </span>
          )}
        </div>
        {files.length > 0 && (
          <ul className="mt-2 divide-y divide-line-subtle">
            {files.map((file) => {
              const fileStat = perFileStats.get(file);
              const count = fileStat?.match(/^(\d+)/)?.[1];
              return (
                <li key={file} className="flex items-center gap-2 py-2">
                  <File size={13} className="shrink-0 text-fg-faint" aria-hidden />
                  <span className="min-w-0 flex-1 font-mono text-xs break-all text-fg-secondary">{file}</span>
                  {count && <span className="metric shrink-0 text-[11px] text-fg-faint">{count}</span>}
                </li>
              );
            })}
          </ul>
        )}
        {stat ? (
          <details className="mt-2 text-xs text-fg-muted">
            <summary className="cursor-pointer transition-colors hover:text-fg">Git diff stat</summary>
            <pre className="mt-2 overflow-x-auto rounded-md border border-line-subtle bg-canvas p-2.5 text-fg-secondary">
              {stat}
            </pre>
          </details>
        ) : (
          files.length === 0 && <p className="mt-2 text-xs text-fg-muted">No diff recorded.</p>
        )}
      </section>
      <section className={sectionCard} aria-label="Tree provenance">
        <div className="flex flex-wrap items-center justify-between gap-2">
          <h3 className="text-xs font-medium uppercase tracking-[0.06em] text-fg-muted">Tree parity</h3>
          <span className={`text-xs font-medium ${parity.tone}`}>{parity.label}</span>
        </div>
        <dl className="mt-2 divide-y divide-line-subtle text-xs">
          {shas.map(([label, value]) => (
            <div key={label} className="py-2">
              <dt className="text-[11px] text-fg-muted">{label}</dt>
              <dd className="mt-0.5 flex items-center justify-between gap-1">
                <code className="break-all text-fg-secondary">{value ?? '—'}</code>
                {value && <CopyButton key={value} value={value} label={`Copy ${label.toLowerCase()}`} />}
              </dd>
            </div>
          ))}
        </dl>
        <div className="space-y-2 border-t border-line-subtle pt-2.5 text-xs">
          <div className="flex items-center justify-between gap-2">
            <span className="shrink-0 text-fg-muted">Branch</span>
            <code className="ml-auto text-right break-all text-fg-secondary">{branch ?? '—'}</code>
            {branch && <CopyButton key={branch} label="Copy branch" value={branch} />}
          </div>
          {pr && (
            <a
              href={pr}
              target="_blank"
              rel="noopener noreferrer"
              className="inline-flex items-center gap-1.5 text-fg-secondary transition-colors hover:text-fg hover:underline"
            >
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
  const { evidence, authToken } = useFactory();
  const fetchEvidence = useEffectEvent((signal: AbortSignal) => evidence(runId, item.filename, signal));
  const dialog = useRef<HTMLDialogElement>(null);
  const title = useId();
  const [requested, setRequested] = useState(false);
  const [data, setData] = useState<ArtifactData | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [retry, setRetry] = useState(0);
  const media = (item.mime_type || item.media_type || '').toLowerCase();
  const image = rasterImages.has(media);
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
        const renderImage = rasterImages.has(blob.type);
        const preview = !renderImage && text ? await blob.slice(0, previewLimit).text() : null;
        if (signal.aborted) return;
        objectUrl = URL.createObjectURL(
          renderImage ? blob : new Blob([blob], { type: 'application/octet-stream' }),
        );
        setData({
          url: safeUrl(objectUrl, true),
          image: renderImage,
          text: preview,
          truncated: preview !== null && blob.size > previewLimit,
          bytes: blob.size,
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
  }, [shouldLoad, authToken, text, retry]);

  function openPreview() {
    setRequested(true);
    dialog.current?.showModal();
  }

  const size = formatBytes(item.size_bytes ?? data?.bytes);
  return (
    <li className="overflow-hidden rounded-lg border border-line-subtle bg-surface">
      <button
        type="button"
        onClick={openPreview}
        className="block w-full text-left transition-colors hover:bg-hover"
        aria-label={`Preview ${item.filename}`}
      >
        {image &&
          (data?.image && data.url ? (
            <img src={data.url} alt={item.caption || item.filename} className="h-36 w-full bg-canvas object-contain" />
          ) : (
            <span className="flex h-28 items-center justify-center gap-2 bg-canvas text-xs text-fg-muted">
              <Image size={16} aria-hidden /> {error || data ? 'Preview unavailable' : 'Loading image…'}
            </span>
          ))}
        <span className="flex items-start gap-2 p-3">
          {!image && <File size={15} className="mt-0.5 shrink-0 text-fg-faint" aria-hidden />}
          <span className="min-w-0">
            <span className="block text-[13px] font-medium break-all text-fg">{item.filename}</span>
            <span className="block text-xs text-fg-muted">
              {[item.caption, size, media].filter(Boolean).join(' · ')}
            </span>
          </span>
        </span>
      </button>
      <dialog
        ref={dialog}
        aria-labelledby={title}
        onClick={(event) => {
          if (event.target === event.currentTarget) dialog.current?.close();
        }}
        className="surface-glass fixed inset-0 m-auto max-h-[90dvh] w-[min(56rem,calc(100vw-2rem))] overflow-auto rounded-xl border border-line text-fg shadow-[var(--shadow-pop)] backdrop:bg-[var(--bg-overlay)] backdrop:backdrop-blur-[3px]"
      >
        <div className="flex items-center justify-between gap-3 border-b border-line-subtle px-4 py-3">
          <h3 id={title} className="min-w-0 text-sm font-medium break-all text-fg">
            {item.filename}
          </h3>
          <div className="flex shrink-0 items-center gap-1">
            {data?.url && (
              <a
                href={data.url}
                download={item.filename}
                aria-label="Download evidence"
                title="Download evidence"
                className={iconButton}
              >
                <Download size={15} aria-hidden />
              </a>
            )}
            <button
              type="button"
              onClick={() => dialog.current?.close()}
              aria-label="Close preview"
              className={iconButton}
            >
              <X size={15} aria-hidden />
            </button>
          </div>
        </div>
        <div className="space-y-3 p-4">
          {item.caption && <p className="text-sm text-fg-muted">{item.caption}</p>}
          {error ? (
            <div className="flex items-center gap-3 text-sm">
              <p role="alert" className="text-block">
                {error}
              </p>
              <button
                type="button"
                className="shrink-0 text-fg underline"
                onClick={() => setRetry((count) => count + 1)}
              >
                Retry
              </button>
            </div>
          ) : !data ? (
            <p role="status" className="text-sm text-fg-muted">
              Loading evidence…
            </p>
          ) : (
            <>
              {data.image && data.url ? (
                <img
                  src={data.url}
                  alt={item.caption || item.filename}
                  className="mx-auto max-h-[72dvh] max-w-full object-contain"
                />
              ) : data.text !== null ? (
                <pre className="overflow-auto rounded-md border border-line-subtle bg-canvas p-3 font-mono text-xs whitespace-pre-wrap break-words text-fg-secondary">
                  {data.text || 'Empty artifact.'}
                </pre>
              ) : (
                <p className="text-sm text-fg-muted">Download this artifact to inspect it.</p>
              )}
              {data.truncated && (
                <p className="text-xs text-fg-muted">Showing the first 256 KiB. Download for the complete artifact.</p>
              )}
              {item.sha256 && <p className="metric text-xs break-all text-fg-faint">SHA-256 {item.sha256}</p>}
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

function Metadata({
  run,
  detail,
  proof,
}: {
  run: RunSummary;
  detail: InspectorDetail | null;
  proof: ProofPacketBody | null;
}) {
  const { workers } = useFactory();
  const workerId = run.assigned_worker_id ?? run.worker_id;
  const worker = workers.find(({ worker_id }) => worker_id === workerId);
  const lease = worker?.active_run_id === run.run_id ? 'Active' : workerId && run.status === 'running' ? 'Assigned' : '—';
  const cost = proof?.cost;
  const budget = cost?.budget_usd ?? run.options.budget.max_budget_usd;
  const spend = cost?.total_usd ?? run.usage.cost_usd;
  const rows = [
    ['Run ID', run.run_id],
    ['Repository', run.repo],
    ['Blueprint', run.blueprint],
    ['Risk tier', run.risk_tier.toUpperCase()],
    ['Worker ID', workerId ?? '—'],
    ['Lease', lease],
    ['Lease acquired', formatTimestamp(detail?.lease_acquired_at)],
    ['Lease expires', formatTimestamp(detail?.lease_expires_at)],
    ['Worker heartbeat', formatTimestamp(worker?.last_heartbeat_at)],
    ['Created', formatTimestamp(run.created_at)],
    ['Updated', formatTimestamp(run.updated_at)],
    ['Input tokens', formatTokens(cost?.input_tokens ?? run.usage.input_tokens)],
    ['Output tokens', formatTokens(cost?.output_tokens ?? run.usage.output_tokens)],
    ['Total spend', formatUsd(spend)],
    ['Budget', budget == null ? '—' : formatUsd(budget)],
  ];
  return (
    <dl className={`${sectionCard} divide-y divide-line-subtle py-1`}>
      {rows.map(([label, value]) => (
        <div key={label} className="grid grid-cols-[auto_minmax(0,1fr)] gap-3 py-2 text-xs">
          <dt className="text-fg-muted">{label}</dt>
          <dd className="metric text-right break-all text-fg-secondary">{value}</dd>
        </div>
      ))}
      {budget != null && budget > 0 && (
        <div className="py-2.5">
          <progress
            aria-label={`${formatUsd(spend)} spent of ${formatUsd(budget)} budget`}
            max={budget}
            value={Math.min(spend, budget)}
            className="usage-meter block h-1.5 w-full"
          />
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
  for (const item of [
    ...(detail?.evidence ?? []),
    ...(detail?.proof_packet?.holdout.evidence ?? []),
    ...(proof?.holdout.evidence ?? []),
  ]) {
    evidenceItems.set(item.filename, item);
  }

  return (
    <ResizablePane
      pane="inspector"
      label="Run inspector"
      className="flex min-h-0 max-w-full shrink-0 flex-col bg-canvas py-2 pr-2.5 pl-1 text-fg"
    >
      <div
        data-thread-details-card=""
        className="flex min-h-0 flex-1 flex-col overflow-hidden rounded-xl border border-sidebar-border bg-elevated/65 shadow-xs"
      >
        <div className="flex h-10 shrink-0 items-center justify-between gap-2 px-3">
          <h2 className="flex items-center gap-2 text-xs font-semibold tracking-tight text-fg">
            <GitCompare size={13} className="text-fg-muted" aria-hidden />
            Run Details
          </h2>
          <button type="button" onClick={onClose} aria-label="Close inspector" title="Close inspector" className={iconButton}>
            <X size={14} aria-hidden />
          </button>
        </div>
        <div className="shrink-0 px-3 pb-2.5">
          <div
            role="group"
            aria-label="Inspector sections"
            className="grid grid-cols-3 gap-0.5 rounded-lg border border-sidebar-border/80 bg-canvas/70 p-0.5"
          >
            {tabs.map((value) => {
              const active = tab === value;
              return (
                <button
                  type="button"
                  key={value}
                  aria-pressed={active}
                  onClick={() => setTab(value)}
                  className={`cursor-pointer rounded-md px-2 py-1 text-[11.5px] font-medium whitespace-nowrap transition-colors ${
                    active ? 'bg-active text-fg shadow-xs' : 'text-fg-muted hover:text-fg-secondary'
                  }`}
                >
                  {value}
                </button>
              );
            })}
          </div>
        </div>
        <div className="sidebar-scroll-fade min-h-0 flex-1 space-y-3 overflow-y-auto px-3 pb-3">
          {!selectedRun ? (
            <p className="py-4 text-center text-xs text-fg-muted">Select a run to inspect its proof.</p>
          ) : (
            <>
              {tab === 'Diff & Files' && <DiffFiles run={selectedRun} detail={detail} proof={proof} />}
              {tab === 'Evidence' &&
                (evidenceItems.size ? (
                  <ul className="space-y-2.5">
                    {[...evidenceItems.values()].map((item) => (
                      <Artifact
                        key={JSON.stringify([selectedRun.run_id, item.filename, item.sha256, item.media_type, item.mime_type])}
                        runId={selectedRun.run_id}
                        item={item}
                      />
                    ))}
                  </ul>
                ) : (
                  <p className="py-4 text-center text-xs text-fg-muted">No evidence attached.</p>
                ))}
              {tab === 'Metadata' && <Metadata run={selectedRun} detail={detail} proof={proof} />}
            </>
          )}
        </div>
      </div>
    </ResizablePane>
  );
}
