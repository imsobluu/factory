import { useEffect, useState } from 'react';
import type { CSSProperties, ReactNode } from 'react';
import { formatTokens, formatUsd } from '../lib/format';
import { useFactory } from '../store/FactoryContext';
import type {
  AccountTelemetry, LimitsReport, RateLimit, UsageGroup, UsageMetric, UsageProvider,
  UsageReport, UsageTab, UsageTotals, UsageWindow,
} from '../types/factory';

const windows: UsageWindow[] = ['24h', '7d', '30d', '90d'];
export const usageTabs = [
  { id: 'cost', label: 'Cost', key: 'C' },
  { id: 'tokens', label: 'Tokens', key: 'T' },
  { id: 'limits', label: 'Limits', key: 'L' },
] as const;
const providers = [
  { id: 'codex', label: 'Codex', color: 'var(--status-running)' },
  { id: 'claude', label: 'Claude', color: 'var(--status-queued)' },
  { id: 'antigravity', label: 'Antigravity', color: '#b5a4ee' },
] as const;
const tokenSeries = [
  { label: 'Uncached input', color: 'var(--status-running)' },
  { label: 'Cached input', color: 'var(--status-pass)' },
  { label: 'Output', color: '#b5a4ee' },
];
const card = 'rounded-[var(--radius-lg)] border border-line-subtle bg-surface';
const choice = 'inline-flex items-center gap-2 rounded-md px-2.5 py-1.5 text-xs font-medium text-fg-secondary hover:text-fg aria-pressed:bg-active aria-pressed:text-fg';
const fullNumber = new Intl.NumberFormat();
const exactUsd = new Intl.NumberFormat(undefined, {
  style: 'currency', currency: 'USD', maximumFractionDigits: 14,
});
const shortDate = new Intl.DateTimeFormat(undefined, { month: 'short', day: 'numeric', timeZone: 'UTC' });

function tokenSplit(row: UsageTotals) {
  return [row.input_tokens - row.cached_input_tokens, row.cached_input_tokens, row.output_tokens];
}

function metricValue(row: UsageTotals, metric: UsageMetric) {
  return metric === 'cost' ? row.total_usd : row.input_tokens + row.output_tokens;
}

function displayValue(value: number, metric: UsageMetric) {
  if (metric === 'tokens') return formatTokens(value);
  return value > 0 && value < 0.0001 ? '<$0.0001' : formatUsd(value);
}

function SummaryCard({ label, value, children }: { label: string; value: string; children: ReactNode }) {
  return (
    <div className={`${card} grid content-start gap-2.5 p-4 sm:p-5`}>
      <dt className="text-xs font-medium text-fg-secondary">{label}</dt>
      <dd className="tnum text-[28px] leading-none font-semibold tracking-tight text-fg">{value}</dd>
      <dd className="tnum text-xs leading-relaxed text-fg-secondary">{children}</dd>
    </div>
  );
}

function Dot({ color }: { color: string }) {
  return <span aria-hidden="true" className="inline-block size-2 shrink-0 rounded-full" style={{ backgroundColor: color }} />;
}

function UsageChart({ report, metric, provider }: { report: UsageReport; metric: UsageMetric; provider: UsageProvider }) {
  const [pinned, setPinned] = useState<number>();
  const [hovered, setHovered] = useState<number>();
  const [focused, setFocused] = useState<number>();
  const { buckets, bucket_seconds } = report;
  const peak = Math.max(0, ...buckets.map((row) => metricValue(row, metric)));
  const unit = 10 ** Math.floor(Math.log10(peak / 4 || 1));
  const step = Math.max(metric === 'tokens' ? 1 : 0.0001, Math.ceil(peak / (4 * unit)) * unit);
  const top = step * 4;
  const values = buckets.map((bucket) => {
    if (metric === 'tokens') return tokenSplit(bucket);
    const costs = providers.map(({ id }) => bucket.cost_by_provider?.[id] ?? (provider === id ? bucket.total_usd : 0));
    const remainder = bucket.total_usd - costs.reduce((sum, cost) => sum + cost, 0);
    return [...costs, remainder > bucket.total_usd * 1e-12 ? remainder : 0];
  });
  const series = metric === 'tokens' ? tokenSeries : [...providers, { label: 'Other', color: 'var(--text-secondary)' }];
  const active = buckets.findIndex(({ start_at }) => start_at === (hovered ?? focused ?? pinned));
  const count = buckets.length;
  const ticks = [4, 3, 2, 1, 0];
  const exact = metric === 'cost' ? exactUsd : fullNumber;
  const timestamp = (start: number) => new Date(start * 1000).toUTCString();

  return (
    <section aria-label="Usage over time" className={`${card} p-4 sm:p-5`}>
      <div className="flex flex-wrap items-baseline justify-between gap-2">
        <h2 className="text-sm font-semibold text-fg">{metric === 'cost' ? 'Estimated cost over time' : 'Tokens over time'}</h2>
        <span className="text-xs text-fg-secondary">{bucket_seconds === 3600 ? 'Hourly' : 'Daily'} · UTC</span>
      </div>
      <div className="mt-4 flex flex-wrap gap-x-4 gap-y-2 text-xs text-fg-secondary">
        {series.map(({ label, color }, index) =>
          (metric === 'tokens' || (index < providers.length ? !provider || providers[index].id === provider : values.some((v) => v[index] > 0))) &&
          <span key={label} className="inline-flex items-center gap-1.5"><Dot color={color} />{label}</span>,
        )}
      </div>
      <div className="mt-6 grid grid-cols-[auto_minmax(0,1fr)] gap-x-3">
        <div aria-hidden="true" className="tnum -my-1.5 flex flex-col justify-between text-right text-[11px] leading-3 text-fg-secondary">
          {ticks.map((tick) => <span key={tick}>{displayValue(tick * step, metric)}</span>)}
        </div>
        <div className="relative h-52 sm:h-64">
          <svg viewBox={`0 0 ${count} 100`} preserveAspectRatio="none" aria-hidden="true"
            className="absolute inset-0 h-full w-full overflow-visible">
            {ticks.map((tick) => (
              <line key={tick} x1="0" x2={count} y1={100 - tick * 25} y2={100 - tick * 25}
                stroke="var(--border-default)" vectorEffect="non-scaling-stroke" />
            ))}
            {values.map((segments, index) => {
              let y = 100;
              return <g key={buckets[index].start_at}>
                {segments.map((segment, i) => {
                  const height = segment / top * 100;
                  y -= height;
                  return height > 0 && <rect key={i} x={index + 0.16} y={y} width="0.68" height={height}
                    fill={series[i].color} opacity={active < 0 || active === index ? 0.95 : 0.65} />;
                })}
              </g>;
            })}
          </svg>
          <div className="absolute inset-0 flex">
            {buckets.map(({ start_at }, index) => (
              <button key={start_at} type="button" aria-pressed={pinned === start_at}
                aria-label={`${timestamp(start_at)}, ${exact.format(metricValue(buckets[index], metric))}${metric === 'tokens' ? ' tokens' : ''}`}
                className="min-w-0 flex-1 rounded-sm hover:bg-fg/5 focus-visible:z-10 aria-pressed:bg-fg/5"
                onPointerEnter={() => setHovered(start_at)} onPointerLeave={() => setHovered(undefined)}
                onFocus={() => setFocused(start_at)} onBlur={() => setFocused(undefined)}
                onClick={() => setPinned(pinned === start_at ? undefined : start_at)}
              />
            ))}
          </div>
          {active >= 0 && (
            <div role="status" className="pointer-events-none absolute top-2 z-10 w-64 max-w-full rounded-lg border border-line bg-elevated p-3 text-xs shadow-[var(--shadow-pop)]"
              style={{ left: `clamp(0px, calc(${(active + 0.5) / count * 100}% - 8rem), max(0px, calc(100% - 16rem)))` }}>
              <p className="text-fg-secondary">{timestamp(buckets[active].start_at)}</p>
              <p className="tnum my-2 font-semibold text-fg">{exact.format(metricValue(buckets[active], metric))}{metric === 'tokens' ? ' tokens' : ''}</p>
              {series.map(({ label, color }, i) => (metric === 'tokens' || values[active][i] > 0) && (
                <div key={label} className="tnum flex justify-between gap-2 text-fg-secondary">
                  <span className="inline-flex items-center gap-1.5"><Dot color={color} />{label}</span>
                  <span>{exact.format(values[active][i])}</span>
                </div>
              ))}
            </div>
          )}
        </div>
        <div className="col-start-2 mt-2 flex justify-between gap-3 text-[11px] text-fg-secondary">
          {count > 0 && <>
            <span>{shortDate.format(buckets[0].start_at * 1000)}</span>
            <span>{shortDate.format(buckets[count - 1].start_at * 1000)}</span>
          </>}
        </div>
      </div>
    </section>
  );
}

function Breakdown({ label, rows, metric, total }: { label: string; rows: UsageGroup[]; metric: UsageMetric; total: number }) {
  const sorted = [...rows].sort((a, b) => metricValue(b, metric) - metricValue(a, metric));
  return (
    <section className={card}>
      <h2 className="border-b border-line-subtle px-4 py-3 text-sm font-semibold text-fg">{label}</h2>
      {sorted.length === 0 && <p className="px-4 py-3 text-xs text-fg-secondary">No usage recorded</p>}
      <ul className="divide-y divide-line-subtle">
        {sorted.map((row) => {
          const share = total ? 100 * metricValue(row, metric) / total : 0;
          const provider = providers.find(({ id }) => id === (row.provider ?? row.name));
          return (
            <li key={JSON.stringify([row.provider, row.name])} className="tnum grid gap-2 px-4 py-3 text-xs">
              <div className="flex items-start justify-between gap-3">
                <div className="flex min-w-0 items-center gap-2 font-medium text-fg">
                  {provider && <Dot color={provider.color} />}
                  <span className="break-all">{label === 'Provider' && provider ? provider.label : row.name ?? 'Unknown'}</span>
                </div>
                <span className="shrink-0 font-semibold text-fg">{displayValue(row.total_usd, 'cost')}</span>
              </div>
              <progress aria-label={`${row.name ?? 'Unknown'} share of ${metric}`} value={share} max={100}
                className="usage-meter h-1 w-full" style={{ '--usage-meter-fill': provider?.color } as CSSProperties} />
              <div className="flex flex-wrap gap-x-3 gap-y-1 text-fg-secondary">
                <span className="text-fg">{share.toFixed(1)}% share</span>
                <span>{row.cache_hit_rate_pct.toFixed(1)}% cache hit</span>
                <span>{fullNumber.format(metricValue(row, 'tokens'))} tokens</span>
                <span>{fullNumber.format(row.turn_count)} turns</span>
              </div>
            </li>
          );
        })}
      </ul>
    </section>
  );
}

export function UsageDashboard({ report, metric, provider = '' }: { report: UsageReport; metric: UsageMetric; provider?: UsageProvider }) {
  const { totals, breakdowns } = report;
  return (
    <>
      <dl className="grid gap-3 lg:grid-cols-3">
        <SummaryCard label="Estimated API-Equivalent Cost" value={displayValue(totals.total_usd, 'cost')}>
          {fullNumber.format(totals.run_count)} runs · {fullNumber.format(totals.turn_count)} turns
        </SummaryCard>
        <SummaryCard label="Total Tokens" value={fullNumber.format(metricValue(totals, 'tokens'))}>
          <span className="flex flex-wrap gap-x-3 gap-y-1">
            {tokenSplit(totals).map((value, i) => (
              <span key={tokenSeries[i].label} className="inline-flex items-center gap-1.5">
                <Dot color={tokenSeries[i].color} />{tokenSeries[i].label} {fullNumber.format(value)}
              </span>
            ))}
          </span>
        </SummaryCard>
        <SummaryCard label="Cache Hit Rate" value={`${totals.cache_hit_rate_pct.toFixed(1)}%`}>
          {fullNumber.format(totals.cached_input_tokens)} of {fullNumber.format(totals.input_tokens)} input tokens cached
        </SummaryCard>
      </dl>
      {totals.turn_count === 0 ? (
        <p className={`${card} p-5 text-sm text-fg-secondary`}>No turns were recorded for this selection.</p>
      ) : (
        <>
          <UsageChart key={`${report.window}-${metric}-${provider}`} report={report} metric={metric} provider={provider} />
          <div className="grid items-start gap-3 lg:grid-cols-2">
            {([['Model', 'model'], ['Provider', 'provider'], ['Repository', 'repo'], ['Worker', 'worker']] as const)
              .map(([label, key]) => <Breakdown key={key} label={label} rows={breakdowns[key]} metric={metric} total={metricValue(totals, metric)} />)}
          </div>
        </>
      )}
    </>
  );
}

function countdown(seconds: number) {
  const hours = Math.floor(seconds / 3600);
  const minutes = Math.floor(seconds % 3600 / 60);
  return `${hours ? `${hours}h ` : ''}${minutes}m ${String(seconds % 60).padStart(2, '0')}s`;
}

function Quota({ label, value, now }: { label: string; value: RateLimit; now: number }) {
  const reset = value.reset_at === null ? null : value.reset_at - now;
  return (
    <div className="tnum grid gap-1.5 text-xs">
      <div className="flex flex-wrap justify-between gap-x-2 text-fg-secondary">
        <span>{label}</span>
        <span>{fullNumber.format(value.remaining)}{value.limit !== null && ` / ${fullNumber.format(value.limit)}`} remaining</span>
      </div>
      {value.limit !== null && value.limit > 0 && <progress className="usage-meter h-1.5 w-full" aria-label={`${label} remaining`} value={value.remaining} max={value.limit} />}
      {reset !== null && <span className="text-fg-secondary">Resets in {countdown(reset)}</span>}
    </div>
  );
}

function accountStatus(account: AccountTelemetry, elapsed: number) {
  return account.status === 'cooldown' && account.cooldown_remaining_sec <= elapsed ? 'standby' : account.status;
}

function ProviderLimits({ provider, report, elapsed }: { provider: typeof providers[number]; report: LimitsReport; elapsed: number }) {
  const { id, label, color } = provider;
  const accounts = report.workers.flatMap((worker) => worker.accounts
    .filter((account) => account.provider === id).map((account) => ({ worker, account })));
  const counts: Record<AccountTelemetry['status'], number> = { active: 0, standby: 0, cooldown: 0 };
  for (const { account } of accounts) counts[accountStatus(account, elapsed)]++;
  const now = report.sampled_at + elapsed;
  return (
    <section aria-label={`${label} accounts`} className={card}>
      <header className="flex flex-wrap items-center justify-between gap-2 border-b border-line-subtle px-4 py-3">
        <h2 className="inline-flex items-center gap-2 text-sm font-semibold"><Dot color={color} />{label}</h2>
        {accounts.length > 0 && <p className="tnum text-xs text-fg-secondary">
          {counts.active} active · {counts.standby} standby · {counts.cooldown} cooling down
        </p>}
      </header>
      {accounts.length === 0 && <p className="p-4 text-xs text-fg-secondary">No accounts reported by online workers.</p>}
      <ul className="divide-y divide-line-subtle">
        {accounts.map(({ worker, account }) => {
          const status = accountStatus(account, elapsed);
          const reset = Math.max(0, account.cooldown_remaining_sec - elapsed);
          const badge = status === 'active' ? 'text-pass bg-pass/10' : status === 'cooldown' ? 'text-queued bg-queued/10' : 'bg-elevated text-fg-secondary';
          const rates = account.rate_limits;
          const quotas = ([['Requests', rates?.requests], ['Tokens', rates?.tokens]] as const)
            .filter(([, rate]) => rate && (rate.reset_at === null || rate.reset_at > now));
          return (
            <li key={JSON.stringify([worker.worker_id, account.account_id])} className="grid gap-2 p-4">
              <div className="flex flex-wrap items-start justify-between gap-2">
                <div className="min-w-0">
                  <p className="break-all text-sm font-medium">{account.account_id}</p>
                  <p className="break-words text-xs text-fg-secondary" title={worker.worker_id}>{worker.label} · {account.kind === 'oauth' ? 'OAuth' : 'Proxy API Key'}</p>
                </div>
                <span className={`${badge} tnum rounded-full px-2 py-1 text-[11px] font-medium`}>
                  {status === 'active' ? 'Active' : status === 'standby' ? 'Standby' : `Cooldown · ${countdown(reset)}`}
                </span>
              </div>
              <p className="text-xs text-fg-secondary">{account.strategy === 'priority' ? `Priority ${account.priority}` : `Round robin · Position ${account.priority}`}</p>
              {account.last_quota_limit_at !== null && <p className="text-xs text-fg-secondary">
                Last quota limit {new Date(account.last_quota_limit_at * 1000).toUTCString()}
              </p>}
              {quotas.map(([dimension, quota]) => quota && <Quota key={dimension} label={dimension} value={quota} now={now} />)}
              {rates && quotas.length > 0 && <p className="text-[11px] text-fg-secondary">
                Observed {new Date(rates.observed_at * 1000).toUTCString()}
              </p>}
            </li>
          );
        })}
      </ul>
    </section>
  );
}

export function LimitsDashboard({ report, receivedAt = Date.now() }: { report: LimitsReport; receivedAt?: number }) {
  const [clock, setClock] = useState(Date.now);
  useEffect(() => {
    const timer = setInterval(() => setClock(Date.now()), 1000);
    return () => clearInterval(timer);
  }, []);
  const elapsed = Math.max(0, Math.floor((clock - receivedAt) / 1000));
  return (
    <>
      <dl className="grid gap-3 sm:grid-cols-2">
        <SummaryCard label="Estimated spend · Last 24 hours" value={displayValue(report.burn.cost_24h_usd, 'cost')}>
          Recorded turn spend
        </SummaryCard>
        <SummaryCard label="Estimated spend · Last 7 days" value={displayValue(report.burn.cost_7d_usd, 'cost')}>
          {displayValue(report.burn.cost_7d_usd / 7, 'cost')} per day on average
        </SummaryCard>
      </dl>
      <div className="grid items-start gap-3 lg:grid-cols-3">
        {providers.map((provider) => <ProviderLimits key={provider.id} provider={provider} report={report} elapsed={elapsed} />)}
      </div>
      <section className={card} aria-label="Active run budgets">
        <h2 className="border-b border-line-subtle px-4 py-3 text-sm font-semibold">Active run budgets</h2>
        {report.active_runs.length === 0 && <p className="p-4 text-xs text-fg-secondary">No active runs.</p>}
        <ul className="divide-y divide-line-subtle">
          {report.active_runs.map((run) => (
            <li key={run.run_id} className="tnum grid gap-2 p-4 text-xs">
              <div className="flex flex-wrap justify-between gap-2">
                <span className="break-all text-fg" title={run.run_id}>{run.repo} · {run.run_id.slice(0, 8)}</span>
                <span className="font-medium">{displayValue(run.spent_usd, 'cost')}{run.cap_usd === null
                  ? ' · No cap'
                  : ` / ${displayValue(run.cap_usd, 'cost')}`}</span>
              </div>
              <span className="break-all text-fg-secondary">{run.worker_id}</span>
              {run.cap_usd !== null && run.cap_usd > 0 && <progress aria-label={`Recorded spend for ${run.run_id}`}
                className="usage-meter h-1.5 w-full" max={run.cap_usd} value={run.spent_usd} />}
            </li>
          ))}
        </ul>
      </section>
    </>
  );
}

export function UsageTabs({ tab, onTab }: { tab: UsageTab; onTab: (tab: UsageTab) => void }) {
  return (
    <div role="group" aria-label="Usage views" className="inline-flex rounded-lg border border-line-subtle bg-surface p-0.5">
      {usageTabs.map(({ id, label, key }) => (
        <button key={id} type="button" className={choice} aria-keyshortcuts={key} aria-pressed={tab === id} onClick={() => onTab(id)}>
          {label} <kbd className="kbd" aria-hidden="true">{key}</kbd>
        </button>
      ))}
    </div>
  );
}

export function UsageView({ tab, onTab }: { tab: UsageTab; onTab: (tab: UsageTab) => void }) {
  const { loadUsage, loadLimits, usageRevision, limitsRevision } = useFactory();
  const [window, setWindow] = useState<UsageWindow>('7d');
  const [provider, setProvider] = useState<UsageProvider>('');
  const limits = tab === 'limits';
  const revision = limits ? limitsRevision : usageRevision;
  const loader = limits ? loadLimits : loadUsage;
  const key = limits ? 'limits' : `${window}/${provider}`;
  const [result, setResult] = useState<{ key: string; loader: typeof loader; usage?: UsageReport; limits?: LimitsReport; receivedAt?: number; error?: string }>();
  const current = result?.key === key && result.loader === loader ? result : undefined;

  useEffect(() => {
    const controller = new AbortController();
    const { signal } = controller;
    const request = limits
      ? loadLimits(signal).then((report) => ({ limits: report, receivedAt: Date.now() }))
      : loadUsage(window, provider, signal).then((report) => ({ usage: report }));
    void request.then((data) => {
      if (!signal.aborted) setResult({ key, loader, ...data });
    }, (error: unknown) => {
      if (!signal.aborted) setResult({ key, loader, error: error instanceof Error ? error.message : String(error) });
    });
    return () => controller.abort();
  }, [key, limits, loadLimits, loader, loadUsage, provider, revision, window]);

  return (
    <div className="mx-auto grid max-w-6xl gap-4 px-4 py-6 sm:px-7 sm:py-8">
      <header className="flex flex-wrap items-end justify-between gap-4">
        <div>
          <h1 className="text-2xl font-semibold tracking-tight text-fg">Usage &amp; Spend</h1>
          <p className="mt-1 text-sm text-fg-secondary">Fleet totals include API-equivalent estimates for OAuth runs.</p>
        </div>
        <UsageTabs tab={tab} onTab={onTab} />
      </header>
      {!limits && (
        <div className="flex flex-wrap items-center justify-between gap-3">
          <div role="group" aria-label="Provider" className="flex flex-wrap gap-1.5">
            <button type="button" className={`${choice} rounded-full border border-line-subtle`} aria-pressed={provider === ''} onClick={() => setProvider('')}>All</button>
            {providers.map(({ id, label, color }) => (
              <button key={id} type="button" className={`${choice} rounded-full border border-line-subtle`} aria-pressed={provider === id} onClick={() => setProvider(id)}><Dot color={color} />{label}</button>
            ))}
          </div>
          <div role="group" aria-label="Time window" className="inline-flex rounded-lg border border-line-subtle bg-surface p-0.5">
            {windows.map((value) => (
              <button key={value} type="button" className={choice} aria-pressed={window === value} onClick={() => setWindow(value)}>{value}</button>
            ))}
          </div>
        </div>
      )}
      {!current && <p role="status" className="text-sm text-fg-secondary">Loading {limits ? 'limits' : 'usage'}…</p>}
      {current?.error && <p role="alert" className="text-sm text-block">{current.error}</p>}
      {!limits && current?.usage && <UsageDashboard report={current.usage} metric={tab} provider={provider} />}
      {limits && current?.limits && <LimitsDashboard report={current.limits} receivedAt={current.receivedAt} />}
    </div>
  );
}
