import { Activity, CircleDollarSign, Gauge, Layers3, Monitor, Plus, Server, Target } from 'lucide-react';
import { formatPercent, formatRelativeTime, formatUsd, workerRollout } from '../lib/format';
import { useFactory } from '../store/FactoryContext';

export interface FleetViewProps {
  onOpenNewRun: () => void;
}

const dotColors = { online: 'bg-emerald-400', stale: 'bg-amber-400', offline: 'bg-zinc-500' };

export function FleetView({ onOpenNewRun }: FleetViewProps) {
  const { health, status, workers, globalStats, sseStatus } = useFactory();
  const targetVersion = status?.target_version;
  const metrics = [
    { label: 'Pass rate', value: globalStats && formatPercent(globalStats.pass_rate), icon: Gauge },
    { label: 'Pass@1', value: globalStats && formatPercent(globalStats.pass_at_1), icon: Target },
    { label: 'Active / queued', value: status && `${status.active_runs} / ${status.queued_runs}`, icon: Layers3 },
    { label: 'Online workers', value: status?.workers_online ?? (workers.length ? workers.filter(w => w.status === 'online').length : null), icon: Monitor },
    { label: '30d spend', value: globalStats && formatUsd(globalStats.total_usd), icon: CircleDollarSign },
  ];
  const coordinator = [
    ['Mode', health?.mode], ['Health', health && (health.ok ? 'Healthy' : 'Unhealthy')], ['Version', health?.version],
    ['Drain state', health && (health.drained ? 'Drained' : health.draining ? 'Draining' : health.drain_supported ? 'Accepting runs' : 'Unsupported')],
    ['Event stream (SSE)', sseStatus],
  ];

  return (
    <div className="mx-auto w-full max-w-5xl space-y-6 px-6 py-6 text-zinc-100">
      <header className="flex flex-wrap items-center justify-between gap-3">
        <h1 className="text-xl font-semibold tracking-tight">Fleet overview</h1>
        <button type="button" onClick={onOpenNewRun} className="flex items-center gap-1.5 rounded-md border border-white/[0.12] bg-[#141518] px-3 py-1.5 text-sm font-medium hover:bg-white/10">
          <Plus size={14} />New run
        </button>
      </header>
      <dl className="grid grid-cols-2 gap-2 sm:grid-cols-3 lg:grid-cols-5">
        {metrics.map(({ label, value, icon: Icon }) => <div key={label} className="rounded-lg border border-white/[0.07] bg-[#111215] p-4">
          <dt className="flex items-center gap-2 text-xs text-zinc-400"><Icon size={14} aria-hidden="true" />{label}</dt>
          <dd className="mt-3 text-2xl font-medium tabular-nums tracking-tight">{value ?? '—'}</dd>
        </div>)}
      </dl>
      <section className="rounded-lg border border-white/[0.07] bg-[#111215]">
        <h2 className="flex items-center gap-2 border-b border-white/[0.07] px-4 py-3 text-sm font-medium"><Server size={15} className="text-zinc-400" />Coordinator</h2>
        <dl className="grid grid-cols-2 gap-4 p-4 sm:grid-cols-3 lg:grid-cols-5">
          {coordinator.map(([label, value]) => <div key={label}>
            <dt className="text-xs text-zinc-400">{label}</dt>
            <dd className="mt-1.5 break-words text-sm capitalize">{value ?? '—'}</dd>
          </div>)}
        </dl>
      </section>
      <section>
        <div className="mb-3 flex flex-wrap items-center justify-between gap-2">
          <h2 className="text-sm font-semibold">Worker devices</h2>
          {targetVersion && <span className="text-xs text-zinc-400" title={targetVersion}>
            Rollout target <code>{targetVersion.slice(0, 7)}</code>
          </span>}
        </div>
        {workers.length === 0 && <p className="rounded-lg border border-dashed border-white/10 p-5 text-sm text-zinc-400">{status ? 'No worker devices reported.' : 'Worker data unavailable.'}</p>}
        <div className="grid gap-3 sm:grid-cols-2">
          {workers.map(worker => <article key={worker.worker_id} className="min-w-0 space-y-4 rounded-lg border border-white/[0.07] bg-[#111215] p-4">
            <header className="flex items-start justify-between gap-3">
              <div className="flex min-w-0 items-start gap-3">
                <Monitor size={18} className="mt-0.5 shrink-0 text-zinc-400" />
                <div className="min-w-0">
                  <h3 className="break-words text-sm font-semibold">{worker.label || worker.worker_id}</h3>
                  <p className="mt-1 break-all font-mono text-xs text-zinc-400">{worker.worker_id}</p>
                </div>
              </div>
              <span className="flex shrink-0 items-center gap-1.5 text-xs capitalize text-zinc-300">
                <span className={`size-1.5 rounded-full ${dotColors[worker.status]}`} />{worker.status}
              </span>
            </header>
            <WorkerBuild buildId={worker.build_id} targetVersion={targetVersion} />
            <dl className="grid grid-cols-2 gap-3 text-xs">
              <div><dt className="text-zinc-400">Platform</dt><dd className="mt-1">{worker.os} / {worker.arch}</dd></div>
              <div><dt className="text-zinc-400">Max concurrency</dt><dd className="mt-1 tabular-nums">{worker.max_concurrency}</dd></div>
              <div className="col-span-2"><dt className="text-zinc-400">Active lease</dt><dd className="mt-1 break-all font-mono">{worker.active_run_id ?? 'None'}</dd></div>
            </dl>
            {worker.tags.length > 0 && <ul aria-label="Capabilities" className="flex flex-wrap gap-1.5">
              {worker.tags.map(tag => <li key={tag} className="break-all rounded border border-white/[0.07] bg-[#141518] px-1.5 py-0.5 font-mono text-[11px] text-zinc-400">{tag}</li>)}
            </ul>}
            <p className="flex items-center gap-1.5 border-t border-white/[0.07] pt-3 text-xs text-zinc-400">
              <Activity size={13} />Last heartbeat · {formatRelativeTime(worker.last_heartbeat_at)}
            </p>
          </article>)}
        </div>
      </section>
    </div>
  );
}

function WorkerBuild({ buildId, targetVersion }: {
  buildId: string | null | undefined;
  targetVersion: string | null | undefined;
}) {
  const { label, badge } = workerRollout(buildId, targetVersion);
  return (
    <span className={`badge ${badge}`} title={buildId ?? undefined}>
      {buildId && <code>{buildId.slice(0, 7)}</code>}
      {label}
    </span>
  );
}
