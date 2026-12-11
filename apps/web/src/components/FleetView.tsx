import { Activity, CircleDollarSign, Gauge, Layers3, Monitor, Server, SquarePen, Target } from 'lucide-react';
import { formatPercent, formatRelativeTime, formatUsd, workerRollout } from '../lib/format';
import { useFactory } from '../store/FactoryContext';
import type { Worker } from '../types/factory';
import { WorkspacePageHeader } from './WorkspacePageHeader';

export interface FleetViewProps {
  onOpenNewRun: () => void;
  sidebarCollapsed?: boolean;
}

const dotClasses = { online: 'dot-pass', stale: 'dot-queued', offline: 'dot-muted' } as const;

export function FleetView({ onOpenNewRun, sidebarCollapsed = false }: FleetViewProps) {
  const { health, status, workers, globalStats, sseStatus } = useFactory();
  const targetVersion = status?.target_version;
  const metrics = [
    { label: 'Pass rate', value: globalStats && formatPercent(globalStats.pass_rate), icon: Gauge },
    { label: 'Pass@1', value: globalStats && formatPercent(globalStats.pass_at_1), icon: Target },
    { label: 'Active / queued', value: status && `${status.active_runs} / ${status.queued_runs}`, icon: Layers3 },
    {
      label: 'Online workers',
      value: status?.workers_online ?? (workers.length ? workers.filter((w) => w.status === 'online').length : null),
      icon: Monitor,
    },
    { label: '30d spend', value: globalStats && formatUsd(globalStats.total_usd), icon: CircleDollarSign },
  ];
  const coordinator = [
    ['Mode', health?.mode],
    ['Health', health && (health.ok ? 'Healthy' : 'Unhealthy')],
    ['Version', health?.version],
    [
      'Drain state',
      health &&
        (health.drained
          ? 'Drained'
          : health.draining
            ? 'Draining'
            : health.drain_supported
              ? 'Accepting runs'
              : 'Unsupported'),
    ],
    ['Event stream (SSE)', sseStatus],
  ];

  return (
    <div className="flex h-full min-h-0 flex-col bg-canvas text-fg">
      <WorkspacePageHeader
        title="Fleet"
        subtitle="Coordinator health, worker capacity, and live rollout status."
        sidebarCollapsed={sidebarCollapsed}
        actions={
          <button
            type="button"
            onClick={onOpenNewRun}
            className="inline-flex h-7 cursor-pointer items-center gap-1.5 rounded-lg bg-accent px-2.5 text-xs font-medium text-accent-fg transition-opacity hover:opacity-90"
          >
            <SquarePen size={12} />
            New run
          </button>
        }
      />

      <div className="sidebar-scroll-fade min-h-0 flex-1 overflow-y-auto">
        <div className="mx-auto w-full max-w-5xl space-y-6 px-6 py-5">

      {/* Flat hairline 5-column KPI strip (T3 Code Totals style) */}
      <dl className="grid grid-cols-2 divide-y divide-line-subtle overflow-hidden rounded-xl border border-line-subtle bg-surface sm:grid-cols-3 lg:grid-cols-5 lg:divide-x lg:divide-y-0">
        {metrics.map(({ label, value, icon: Icon }) => (
          <div key={label} className="px-4 py-3.5">
            <dt className="flex items-center gap-1.5 text-[11.5px] text-fg-muted">
              <Icon size={13} aria-hidden="true" />
              {label}
            </dt>
            <dd className="metric mt-2 text-2xl font-medium tracking-tight text-fg">{value ?? '—'}</dd>
          </div>
        ))}
      </dl>

      <section className="overflow-hidden rounded-xl border border-line-subtle bg-surface">
        <h2 className="flex items-center gap-2 border-b border-line-subtle px-4 py-2.5 text-xs font-medium uppercase tracking-[0.06em] text-fg-muted">
          <Server size={13} aria-hidden="true" />
          Coordinator
        </h2>
        <dl className="grid grid-cols-2 gap-4 px-4 py-3.5 sm:grid-cols-3 lg:grid-cols-5">
          {coordinator.map(([label, value]) => (
            <div key={label}>
              <dt className="text-[11px] text-fg-muted">{label}</dt>
              <dd className="mt-1 break-words text-[13px] font-medium capitalize text-fg-secondary">{value ?? '—'}</dd>
            </div>
          ))}
        </dl>
      </section>

      <section className="space-y-3">
        <div className="flex flex-wrap items-center justify-between gap-2">
          <h2 className="text-xs font-medium uppercase tracking-[0.06em] text-fg-muted">Worker devices</h2>
          {targetVersion && (
            <span className="metric text-xs text-fg-muted" title={targetVersion}>
              Rollout target <code className="text-fg-secondary">{targetVersion.slice(0, 7)}</code>
            </span>
          )}
        </div>
        {workers.length === 0 && (
          <p className="rounded-xl border border-dashed border-line p-5 text-sm text-fg-muted">
            {status ? 'No worker devices reported.' : 'Worker data unavailable.'}
          </p>
        )}
        <div className="grid gap-3 sm:grid-cols-2">
          {workers.map((worker) => (
            <article
              key={worker.worker_id}
              className="min-w-0 space-y-4 rounded-xl border border-line-subtle bg-surface p-4"
            >
              <header className="flex items-start justify-between gap-3">
                <div className="flex min-w-0 items-start gap-2.5">
                  <Monitor size={16} className="mt-0.5 shrink-0 text-fg-muted" />
                  <div className="min-w-0">
                    <h3 className="break-words text-[13.5px] font-semibold text-fg">
                      {worker.label || worker.worker_id}
                    </h3>
                    <p className="metric mt-0.5 break-all text-[11.5px] text-fg-muted">{worker.worker_id}</p>
                  </div>
                </div>
                <span className="flex shrink-0 items-center gap-1.5 text-xs capitalize text-fg-secondary">
                  <span className={`dot ${dotClasses[worker.status]}`} />
                  {worker.status}
                </span>
              </header>
              <div className="flex flex-wrap gap-1.5">
                <WorkerBuild buildId={worker.build_id} targetVersion={targetVersion} />
                {worker.host_group && (
                  <span className="badge h-auto min-h-5 max-w-full whitespace-normal break-all py-0.5">
                    Host group {worker.host_group}
                  </span>
                )}
              </div>
              {worker.resource_pressure && (
                <p className="break-words text-xs text-queued">
                  New runs paused · {worker.resource_pressure.resource} pressure
                  {worker.resource_pressure.worker_id !== worker.worker_id &&
                    ` from ${worker.resource_pressure.worker_id}`}
                </p>
              )}
              <dl className="grid grid-cols-2 gap-3 text-xs">
                <div>
                  <dt className="text-[11px] text-fg-muted">Platform</dt>
                  <dd className="mt-0.5 text-fg-secondary">
                    {worker.os} / {worker.arch}
                  </dd>
                </div>
                <div>
                  <dt className="text-[11px] text-fg-muted">Max concurrency</dt>
                  <dd className="metric mt-0.5 text-fg-secondary">{worker.max_concurrency}</dd>
                </div>
                <div className="col-span-2">
                  <dt className="text-[11px] text-fg-muted">Active lease</dt>
                  <dd className="metric mt-0.5 break-all text-fg-secondary">{worker.active_run_id ?? 'None'}</dd>
                </div>
              </dl>
              <WorkerResourceUsage status={worker.status} resources={worker.resources} />
              {worker.tags.length > 0 && (
                <ul aria-label="Capabilities" className="flex flex-wrap gap-1">
                  {worker.tags.map((tag) => (
                    <li
                      key={tag}
                      className="break-all rounded border border-line-subtle bg-input px-1.5 py-0.5 font-mono text-[10.5px] text-fg-muted"
                    >
                      {tag}
                    </li>
                  ))}
                </ul>
              )}
              <p className="flex items-center gap-1.5 border-t border-line-subtle pt-3 text-[11.5px] text-fg-muted">
                <Activity size={12} />
                Last heartbeat · {formatRelativeTime(worker.last_heartbeat_at)}
              </p>
            </article>
          ))}
        </div>
      </section>
        </div>
      </div>
    </div>
  );
}

export function WorkerResourceUsage({ status, resources }: Pick<Worker, 'status' | 'resources'>) {
  if (status !== 'online' || !resources) return null;
  const gib = (bytes: number) => (bytes / 1024 ** 3).toFixed(1);
  const cpu = resources.cpu_usage_pct;
  const ram = (100 * resources.mem_used_bytes) / resources.mem_total_bytes;
  const diskUsedBytes = Math.max(0, resources.disk_total_bytes - resources.disk_free_bytes);
  const diskUsedPct = (100 * diskUsedBytes) / resources.disk_total_bytes;
  const diskFreePct = (100 * resources.disk_free_bytes) / resources.disk_total_bytes;
  const metrics = [
    { label: 'CPU', percent: cpu, detail: `${resources.cpu_cores} cores` },
    {
      label: 'RAM',
      percent: ram,
      detail: `${gib(resources.mem_used_bytes)} / ${gib(resources.mem_total_bytes)} GiB`,
      warning: ram > 85 ? 'High usage' : null,
    },
    {
      label: 'Disk used',
      percent: diskUsedPct,
      detail: `${gib(diskUsedBytes)} / ${gib(resources.disk_total_bytes)} GiB`,
      warning: diskFreePct < 10 ? 'Low space' : null,
    },
  ];
  return (
    <ul aria-label="Host resources" className="space-y-2">
      {metrics.map(({ label, percent, detail, warning }) => (
        <li key={label}>
          <div className="flex flex-wrap items-baseline justify-between gap-x-2 text-xs">
            <span className="text-fg-muted">{label}</span>
            <span className={`metric ${warning ? 'text-queued' : 'text-fg-secondary'}`}>
              {percent != null && `${percent.toFixed(1)}% · `}
              {detail}
              {warning && ` · ${warning}`}
            </span>
          </div>
          {percent != null && (
            <meter
              aria-label={label}
              min={0}
              max={100}
              value={percent}
              className={`mt-1 block h-1.5 w-full appearance-none overflow-hidden rounded-full bg-elevated [&::-webkit-meter-bar]:border-0 [&::-webkit-meter-bar]:bg-transparent [&::-webkit-meter-optimum-value]:bg-current [&::-moz-meter-bar]:bg-current ${
                warning ? 'text-queued' : 'text-running'
              }`}
            />
          )}
        </li>
      ))}
    </ul>
  );
}

function WorkerBuild({
  buildId,
  targetVersion,
}: {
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
