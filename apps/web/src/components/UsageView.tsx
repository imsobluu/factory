import { useEffect, useState } from 'react';
import type { ReactNode } from 'react';
import { formatTokens, formatUsd } from '../lib/format';
import { useFactory } from '../store/FactoryContext';
import type { UsageGroup, UsageMetric, UsageReport, UsageTotals, UsageWindow } from '../types/factory';

const windows: UsageWindow[] = ['24h', '7d', '30d', '90d'];
const card = 'rounded-[var(--radius-lg)] border border-line-subtle bg-surface';
const choice = 'inline-flex items-center gap-2 rounded-md px-2.5 py-1.5 text-xs font-medium text-fg-secondary hover:text-fg aria-pressed:bg-elevated aria-pressed:text-fg disabled:opacity-45';
const fullNumber = new Intl.NumberFormat();
const hourly = new Intl.DateTimeFormat(undefined, { hour: '2-digit', minute: '2-digit', timeZone: 'UTC' });
const daily = new Intl.DateTimeFormat(undefined, { month: 'short', day: 'numeric', timeZone: 'UTC' });
const tokenLabels = ['Uncached input', 'Cached input', 'Output'];
const tokenColors = ['bg-fg-secondary', 'bg-pass', 'bg-running'];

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
    <div className={`${card} flex flex-col gap-2 p-4 sm:p-5`}>
      <dt className="text-xs font-medium text-fg-secondary">{label}</dt>
      <dd className="tnum text-[28px] leading-none font-semibold tracking-tight text-fg">{value}</dd>
      <dd className="tnum mt-1 text-xs text-fg-secondary">{children}</dd>
    </div>
  );
}

function UsageChart({ report, metric }: { report: UsageReport; metric: UsageMetric }) {
  const [selected, setSelected] = useState<number>();
  const [hovered, setHovered] = useState<number>();
  const { buckets, bucket_seconds } = report;
  const max = Math.max(0, ...buckets.map((row) => metricValue(row, metric))) || 1;
  const date = (start: number) => {
    const timestamp = start * 1000;
    return bucket_seconds === 3600 ? `${daily.format(timestamp)} ${hourly.format(timestamp)}` : daily.format(timestamp);
  };
  const active = buckets.find((bucket) => bucket.start_at === (hovered ?? selected));
  return (
    <section aria-label="Usage over time" className={`${card} p-4 sm:p-5`}>
      <div className="flex flex-wrap items-baseline justify-between gap-2">
        <h2 className="text-sm font-semibold text-fg">{metric === 'cost' ? 'Estimated cost over time' : 'Tokens over time'}</h2>
        <span className="text-xs text-fg-secondary">{bucket_seconds === 3600 ? 'Hourly' : 'Daily'} · UTC</span>
      </div>
      <div className="tnum mt-2 flex min-h-9 flex-wrap items-start gap-x-3 gap-y-1 text-xs text-fg-secondary" aria-live="polite">
        {active ? (
          <>
            <span className="text-fg">{date(active.start_at)}</span>
            <span>{displayValue(metricValue(active, metric), metric)}</span>
            {metric === 'tokens' && tokenSplit(active).map((value, i) =>
              <span key={tokenLabels[i]}>{fullNumber.format(value)} {tokenLabels[i].toLowerCase()}</span>,
            )}
          </>
        ) : <span>Hover or select a bar to inspect its usage.</span>}
      </div>
      <div className="overflow-x-auto pb-1">
        <div style={{ minWidth: buckets.length * 5 }}>
          <div className="flex h-40 items-stretch gap-px border-y border-line-subtle sm:h-48 sm:gap-0.5"
            style={{ backgroundImage: 'repeating-linear-gradient(to top, var(--border-subtle) 0 1px, transparent 1px 25%)' }}>
            {buckets.map((bucket) => {
              const values = metric === 'cost' ? [bucket.total_usd] : tokenSplit(bucket);
              const value = metricValue(bucket, metric);
              return (
                <button
                  key={bucket.start_at}
                  type="button"
                  aria-label={`${date(bucket.start_at)} UTC, ${displayValue(value, metric)}${metric === 'tokens' ? ' tokens' : ''}`}
                  aria-pressed={selected === bucket.start_at}
                  onClick={() => setSelected((previous) => previous === bucket.start_at ? undefined : bucket.start_at)}
                  onMouseEnter={() => setHovered(bucket.start_at)}
                  onMouseLeave={() => setHovered(undefined)}
                  onFocus={() => setHovered(bucket.start_at)}
                  onBlur={() => setHovered(undefined)}
                  className="flex min-w-0 flex-1 flex-col-reverse items-stretch rounded-t-sm hover:bg-elevated focus-visible:bg-elevated aria-pressed:bg-active"
                >
                  {values.map((segment, i) => (
                    <span key={i} aria-hidden="true" className={metric === 'cost' ? 'bg-running' : tokenColors[i]}
                      style={{ height: `${segment / max * 100}%` }} />
                  ))}
                  {value === 0 && <span aria-hidden="true" className="h-px bg-line" />}
                </button>
              );
            })}
          </div>
          <div className="mt-2 flex justify-between gap-4 text-xs text-fg-secondary">
            {buckets.length > 0 && <><span>{date(buckets[0].start_at)}</span><span>{date(buckets[buckets.length - 1].start_at)}</span></>}
          </div>
        </div>
      </div>
      {metric === 'tokens' && (
        <div className="mt-3 flex flex-wrap gap-4 text-xs text-fg-secondary">
          {tokenLabels.map((label, i) => (
            <span key={label} className="inline-flex items-center gap-1.5">
              <span aria-hidden="true" className={`size-2 rounded-sm ${tokenColors[i]}`} />{label}
            </span>
          ))}
        </div>
      )}
    </section>
  );
}

function Breakdown({ label, rows, metric }: { label: string; rows: UsageGroup[]; metric: UsageMetric }) {
  const sorted = [...rows].sort((a, b) => metricValue(b, metric) - metricValue(a, metric));
  return (
    <table className="w-full table-fixed text-left text-xs">
      <caption className="px-4 pb-2 pt-4 text-left text-sm font-semibold text-fg">{label}</caption>
      <thead className="border-b border-line-subtle text-fg-secondary">
        <tr>
          <th scope="col" className="w-1/2 px-4 py-2 font-medium">Name</th>
          <th scope="col" className="px-2 py-2 text-right font-medium">{metric === 'cost' ? 'Est. cost' : 'Tokens'}</th>
          <th scope="col" className="w-16 px-4 py-2 text-right font-medium">Turns</th>
        </tr>
      </thead>
      <tbody className="divide-y divide-line-subtle">
        {sorted.map((row) => (
          <tr key={JSON.stringify([row.provider, row.name])}>
            <th scope="row" className="break-words px-4 py-2 font-medium text-fg">
              {row.name ?? 'Unknown'}
              {row.provider && <span className="ml-1.5 text-fg-secondary">{row.provider}</span>}
            </th>
            <td className="tnum px-2 py-2 text-right text-fg">{displayValue(metricValue(row, metric), metric)}</td>
            <td className="tnum px-4 py-2 text-right text-fg-secondary">{fullNumber.format(row.turn_count)}</td>
          </tr>
        ))}
        {sorted.length === 0 && <tr><td colSpan={3} className="px-4 py-3 text-fg-secondary">No usage</td></tr>}
      </tbody>
    </table>
  );
}

export function UsageDashboard({ report, metric }: { report: UsageReport; metric: UsageMetric }) {
  const { totals, breakdowns } = report;
  return (
    <>
      <dl className="grid gap-3 lg:grid-cols-3">
        <SummaryCard label="Estimated API-Equivalent Cost" value={displayValue(totals.total_usd, 'cost')}>
          {fullNumber.format(totals.run_count)} runs · {fullNumber.format(totals.turn_count)} turns
        </SummaryCard>
        <SummaryCard label="Total Tokens" value={fullNumber.format(metricValue(totals, 'tokens'))}>
          <span className="flex flex-wrap gap-x-2 gap-y-1">
            {tokenSplit(totals).map((value, i) => (
              <span key={tokenLabels[i]}>{tokenLabels[i]} {fullNumber.format(value)}</span>
            ))}
          </span>
        </SummaryCard>
        <SummaryCard label="Cache Hit Rate" value={`${totals.cache_hit_rate_pct.toFixed(1)}%`}>
          Share of input tokens read from cache
        </SummaryCard>
      </dl>
      {totals.turn_count === 0 && <p className="text-sm text-fg-secondary">No turns were recorded in this window.</p>}
      {totals.turn_count > 0 && (
        <>
          <UsageChart key={report.window} report={report} metric={metric} />
          <div className="grid items-start gap-3 xl:grid-cols-2">
            <section className={card}>
              <Breakdown label="Provider" rows={breakdowns.provider} metric={metric} />
              <Breakdown label="Model" rows={breakdowns.model} metric={metric} />
            </section>
            <div className="grid gap-3">
              <section className={card}><Breakdown label="Repository" rows={breakdowns.repo} metric={metric} /></section>
              <section className={card}><Breakdown label="Worker" rows={breakdowns.worker} metric={metric} /></section>
            </div>
          </div>
        </>
      )}
    </>
  );
}

export function UsageView({ metric, onMetric }: { metric: UsageMetric; onMetric: (metric: UsageMetric) => void }) {
  const { loadUsage, usageRevision } = useFactory();
  const [window, setWindow] = useState<UsageWindow>('7d');
  const [result, setResult] = useState<{ window: UsageWindow; loader: typeof loadUsage; report?: UsageReport; error?: string }>();
  const current = result?.window === window && result.loader === loadUsage ? result : undefined;

  useEffect(() => {
    const controller = new AbortController();
    void loadUsage(window, controller.signal).then((report) => {
      if (!controller.signal.aborted) setResult({ window, loader: loadUsage, report });
    }, (error: unknown) => {
      if (!controller.signal.aborted) setResult({ window, loader: loadUsage, error: error instanceof Error ? error.message : String(error) });
    });
    return () => controller.abort();
  }, [loadUsage, usageRevision, window]);

  return (
    <div className="mx-auto grid max-w-6xl gap-4 px-4 py-6 sm:px-7 sm:py-8">
      <header className="flex flex-wrap items-end justify-between gap-4">
        <div>
          <h1 className="text-2xl font-semibold tracking-tight text-fg">Usage &amp; Spend</h1>
          <p className="mt-1 text-sm text-fg-secondary">Fleet totals include API-equivalent estimates for OAuth runs.</p>
        </div>
        <div className="flex flex-wrap gap-2">
          <div role="group" aria-label="Time window" className="inline-flex rounded-lg border border-line-subtle p-0.5">
            {windows.map((value) => (
              <button key={value} type="button" className={choice} aria-pressed={window === value} onClick={() => setWindow(value)}>{value}</button>
            ))}
          </div>
          <div role="group" aria-label="Metric" className="inline-flex rounded-lg border border-line-subtle p-0.5">
            <button type="button" className={choice} aria-keyshortcuts="C" aria-pressed={metric === 'cost'} onClick={() => onMetric('cost')}>Cost <kbd className="kbd" aria-hidden="true">C</kbd></button>
            <button type="button" className={choice} aria-keyshortcuts="T" aria-pressed={metric === 'tokens'} onClick={() => onMetric('tokens')}>Tokens <kbd className="kbd" aria-hidden="true">T</kbd></button>
            <button type="button" className={choice} disabled title="Usage limits are not available yet">Limits <kbd className="kbd" aria-hidden="true">L</kbd></button>
          </div>
        </div>
      </header>
      {!current && <p role="status" className="text-sm text-fg-secondary">Loading usage…</p>}
      {current?.error && <p role="alert" className="text-sm text-block">{current.error}</p>}
      {current?.report && <UsageDashboard report={current.report} metric={metric} />}
    </div>
  );
}
