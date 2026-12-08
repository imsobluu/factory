import { Gauge, TrendingDown, TrendingUp } from 'lucide-react';
import { Fragment, useEffect, useId, useState } from 'react';
import type { CSSProperties } from 'react';
import { formatTokens, formatUsd } from '../lib/format';
import { useFactory } from '../store/FactoryContext';
import type {
  AccountTelemetry, LimitsReport, PlanUsageWindow, ProviderPlanLimits, RateLimit, UsageGroup, UsageMetric,
  UsageProvider, UsageReport, UsageTab, UsageTotals, UsageWindow,
} from '../types/factory';

const windows: UsageWindow[] = ['24h', '7d', '30d', '90d'];
export const usageTabs = [
  { id: 'cost', label: 'Cost', key: 'C' },
  { id: 'tokens', label: 'Tokens', key: 'T' },
  { id: 'limits', label: 'Limits', key: 'L' },
] as const;

// Adapted from pingdotgg/t3code (MIT) usageProviders.ts
const providers = [
  { id: 'codex', label: 'Codex', color: 'var(--text-primary)' },
  { id: 'claude', label: 'Claude', color: '#d97757' },
  { id: 'antigravity', label: 'Antigravity', color: '#8c7bd1' },
] as const;

const tokenSeries = [
  { label: 'Uncached input', color: 'var(--text-primary)' },
  { label: 'Cached input', color: '#4d9f8a' },
  { label: 'Output', color: '#8c7bd1' },
] as const;

const choice = 'inline-flex items-center gap-1.5 rounded-md px-2.5 py-1 text-xs font-medium text-fg-secondary transition-colors hover:text-fg aria-pressed:bg-elevated aria-pressed:text-fg';
const fullNumber = new Intl.NumberFormat();
const exactUsd = new Intl.NumberFormat(undefined, {
  style: 'currency', currency: 'USD', maximumFractionDigits: 14,
});
const shortDate = new Intl.DateTimeFormat(undefined, { month: 'short', day: 'numeric', timeZone: 'UTC' });

const VIEW_WIDTH = 960;
const VIEW_HEIGHT = 240;
const PLOT_TOP = 10;
const TICK_COUNT = 4;

interface Point {
  readonly x: number;
  readonly y: number;
}

interface CurveSegment {
  readonly from: Point;
  readonly c1: Point;
  readonly c2: Point;
  readonly to: Point;
}

// Monotone cubic interpolation adapted from pingdotgg/t3code (MIT) UsageProviderChart.tsx
function monotoneTangents(points: readonly Point[]): readonly number[] {
  const count = points.length;
  if (count < 2) return [0];
  const slopes: number[] = [];
  for (let i = 0; i < count - 1; i += 1) {
    const dx = points[i + 1].x - points[i].x;
    const dy = points[i + 1].y - points[i].y;
    slopes.push(dx === 0 ? 0 : dy / dx);
  }
  const tangents = Array.from({ length: count }, () => 0);
  tangents[0] = slopes[0] ?? 0;
  tangents[count - 1] = slopes[count - 2] ?? 0;
  for (let i = 1; i < count - 1; i += 1) {
    const prev = slopes[i - 1] ?? 0;
    const next = slopes[i] ?? 0;
    tangents[i] = prev * next <= 0 ? 0 : (prev + next) / 2;
  }
  for (let i = 0; i < count - 1; i += 1) {
    const slope = slopes[i] ?? 0;
    if (slope === 0) {
      tangents[i] = 0;
      tangents[i + 1] = 0;
      continue;
    }
    const a = tangents[i] / slope;
    const b = tangents[i + 1] / slope;
    const mag = a * a + b * b;
    if (mag > 9) {
      const scale = 3 / Math.sqrt(mag);
      tangents[i] = scale * a * slope;
      tangents[i + 1] = scale * b * slope;
    }
  }
  return tangents;
}

function smoothCurve(points: readonly Point[]): readonly CurveSegment[] {
  if (points.length < 2) return [];
  const tangents = monotoneTangents(points);
  const segments: CurveSegment[] = [];
  for (let i = 0; i < points.length - 1; i += 1) {
    const from = points[i];
    const to = points[i + 1];
    const dx = to.x - from.x;
    segments.push({
      from,
      c1: { x: from.x + dx / 3, y: from.y + (tangents[i] * dx) / 3 },
      c2: { x: to.x - dx / 3, y: to.y - (tangents[i + 1] * dx) / 3 },
      to,
    });
  }
  return segments;
}

function curvePath(segments: readonly CurveSegment[]): string {
  const first = segments[0];
  if (!first) return '';
  let path = `M${first.from.x.toFixed(2)},${first.from.y.toFixed(2)}`;
  for (const s of segments) {
    path += ` C${s.c1.x.toFixed(2)},${s.c1.y.toFixed(2)} ${s.c2.x.toFixed(2)},${s.c2.y.toFixed(2)} ${s.to.x.toFixed(2)},${s.to.y.toFixed(2)}`;
  }
  return path;
}

function areaPath(line: string): string {
  return line === '' ? '' : `${line} L${VIEW_WIDTH},${VIEW_HEIGHT} L0,${VIEW_HEIGHT} Z`;
}

function niceScale(peak: number, count: number, minStep: number): { max: number; ticks: readonly number[] } {
  if (peak <= 0) return { max: 0, ticks: [0] };
  const rawStep = peak / count;
  const magnitude = 10 ** Math.floor(Math.log10(rawStep));
  const normalized = rawStep / magnitude;
  const step = Math.max(
    (normalized > 5 ? 10 : normalized > 2 ? 5 : normalized > 1 ? 2 : 1) * magnitude,
    minStep,
  );
  const max = Math.ceil(peak / step) * step;
  const ticks: number[] = [];
  for (let value = 0; value <= max + step * 1e-6; value += step) ticks.push(value);
  return { max, ticks };
}

function valueToY(value: number, max: number): number {
  return max === 0 ? VIEW_HEIGHT : VIEW_HEIGHT - (value / max) * (VIEW_HEIGHT - PLOT_TOP);
}

function tokenSplit(row: UsageTotals) {
  return [Math.max(0, row.input_tokens - row.cached_input_tokens), row.cached_input_tokens, row.output_tokens];
}

function metricValue(row: UsageTotals, metric: UsageMetric) {
  return metric === 'cost' ? row.total_usd : row.input_tokens + row.output_tokens;
}

function displayValue(value: number, metric: UsageMetric) {
  if (metric === 'tokens') return formatTokens(value);
  return value > 0 && value < 0.0001 ? '<$0.0001' : formatUsd(value);
}

function Dot({ color }: { color: string }) {
  return <span aria-hidden="true" className="inline-block size-2 shrink-0 rounded-full" style={{ backgroundColor: color }} />;
}

// Adapted from pingdotgg/t3code (MIT) UsageShareBar.tsx
function ShareBar({
  label,
  segments,
  format,
}: {
  label: string;
  segments: readonly { label: string; value: number; color: string }[];
  format: (value: number) => string;
}) {
  const visible = segments.filter((segment) => segment.value > 0);
  const total = visible.reduce((sum, segment) => sum + segment.value, 0);
  if (total <= 0) return null;

  return (
    <div className="flex min-w-0 flex-col gap-2.5">
      <h3 className="text-sm font-medium text-fg">{label}</h3>
      <div aria-hidden="true" className="flex h-2 gap-0.5">
        {visible.map((segment) => (
          <div
            key={segment.label}
            title={`${segment.label} · ${format(segment.value)} · ${(100 * segment.value / total).toFixed(1)}%`}
            className="h-full min-w-1 rounded-xs first:rounded-l-full last:rounded-r-full"
            style={{ flex: `${segment.value} 1 0`, backgroundColor: segment.color }}
          />
        ))}
      </div>
      <ul aria-label={label} className="flex flex-wrap gap-x-4 gap-y-1 text-xs">
        {visible.map((segment) => (
          <li key={segment.label} className="flex items-center gap-1.5">
            <span aria-hidden="true" className="size-2 rounded-xs" style={{ backgroundColor: segment.color }} />
            <span className="text-fg-secondary">{segment.label} {format(segment.value)}</span>
          </li>
        ))}
      </ul>
    </div>
  );
}

function UsageChart({ report, metric, provider }: { report: UsageReport; metric: UsageMetric; provider: UsageProvider }) {
  const gradientPrefix = useId();
  const [pinned, setPinned] = useState<number>();
  const [hovered, setHovered] = useState<number>();
  const [focused, setFocused] = useState<number>();
  const { buckets, bucket_seconds } = report;
  const count = buckets.length;

  const series = metric === 'tokens'
    ? tokenSeries.map((item) => ({ id: item.label, label: item.label, color: item.color }))
    : [
        ...providers.map((p) => ({ id: p.id as string, label: p.label, color: p.color })),
        { id: 'other', label: 'Other', color: 'var(--text-secondary)' },
      ];

  const values = buckets.map((bucket) => {
    if (metric === 'tokens') return tokenSplit(bucket);
    const costs = providers.map(({ id }) => bucket.cost_by_provider?.[id] ?? (provider === id ? bucket.total_usd : 0));
    const remainder = bucket.total_usd - costs.reduce((sum, cost) => sum + cost, 0);
    return [...costs, remainder > bucket.total_usd * 1e-12 ? remainder : 0];
  });

  const activeSeriesIndices = series
    .map((_, index) => index)
    .filter((index) =>
      metric === 'tokens'
        ? true
        : index < providers.length
          ? !provider || providers[index].id === provider
          : values.some((row) => row[index] > 0),
    );

  const peak = values.reduce(
    (max, row) => activeSeriesIndices.reduce((inner, idx) => Math.max(inner, row[idx] ?? 0), max),
    0,
  );
  const scale = niceScale(peak, TICK_COUNT, metric === 'tokens' ? 1 : 0.01);
  const stepX = count < 2 ? 0 : VIEW_WIDTH / (count - 1);

  const seriesPaths = activeSeriesIndices
    .map((index) => {
      const total = values.reduce((sum, row) => sum + (row[index] ?? 0), 0);
      const pts: Point[] = count === 1
        ? [{ x: 0, y: valueToY(values[0][index] ?? 0, scale.max) }, { x: VIEW_WIDTH, y: valueToY(values[0][index] ?? 0, scale.max) }]
        : values.map((row, bucketIdx) => ({ x: bucketIdx * stepX, y: valueToY(row[index] ?? 0, scale.max) }));
      const line = curvePath(smoothCurve(pts));
      return { index, item: series[index], total, line, area: areaPath(line), pts };
    })
    .filter((entry) => entry.total > 0)
    .sort((a, b) => b.total - a.total);

  const active = buckets.findIndex(({ start_at }) => start_at === (hovered ?? focused ?? pinned));
  const exact = metric === 'cost' ? exactUsd : fullNumber;
  const timestamp = (start: number) => new Date(start * 1000).toUTCString();
  const yTicks = [...scale.ticks].reverse();

  return (
    <section aria-label="Usage over time" className="flex min-w-0 flex-col gap-3">
      <div className="flex flex-wrap items-baseline justify-between gap-2">
        <h2 className="text-sm font-medium text-fg">{metric === 'cost' ? 'Estimated cost over time' : 'Tokens over time'}</h2>
        <span className="text-xs text-fg-secondary">{bucket_seconds === 3600 ? 'Hourly' : 'Daily'} · UTC</span>
      </div>
      <div className="grid grid-cols-[auto_minmax(0,1fr)] gap-x-3">
        <div aria-hidden="true" className="tnum -my-1.5 flex flex-col justify-between text-right text-[11px] leading-3 text-fg-secondary">
          {yTicks.map((tick) => <span key={tick}>{displayValue(tick, metric)}</span>)}
        </div>
        <div className="relative h-56 sm:h-60">
          <svg
            viewBox={`0 0 ${VIEW_WIDTH} ${VIEW_HEIGHT}`}
            preserveAspectRatio="none"
            aria-hidden="true"
            className="absolute inset-0 h-full w-full overflow-visible"
          >
            <defs>
              {seriesPaths.map(({ index, item }) => (
                <linearGradient key={index} id={`${gradientPrefix}-${index}`} x1="0" y1="0" x2="0" y2="1">
                  <stop offset="0%" stopColor={item.color} stopOpacity="0.24" />
                  <stop offset="100%" stopColor={item.color} stopOpacity="0" />
                </linearGradient>
              ))}
            </defs>
            {scale.ticks.map((tick) => {
              const y = valueToY(tick, scale.max);
              return (
                <line
                  key={tick}
                  x1="0"
                  x2={VIEW_WIDTH}
                  y1={y}
                  y2={y}
                  stroke="var(--border-subtle)"
                  vectorEffect="non-scaling-stroke"
                />
              );
            })}
            {seriesPaths.map(({ index, item, line, area }) => (
              <g key={index}>
                {area && <path d={area} fill={`url(#${gradientPrefix}-${index})`} />}
                {line && (
                  <path
                    d={line}
                    fill="none"
                    stroke={item.color}
                    strokeWidth="1.75"
                    vectorEffect="non-scaling-stroke"
                  />
                )}
              </g>
            ))}
            {active >= 0 && count > 0 && (
              <line
                x1={count === 1 ? VIEW_WIDTH / 2 : active * stepX}
                x2={count === 1 ? VIEW_WIDTH / 2 : active * stepX}
                y1={PLOT_TOP}
                y2={VIEW_HEIGHT}
                stroke="var(--border-default)"
                strokeDasharray="3 3"
                vectorEffect="non-scaling-stroke"
              />
            )}
          </svg>
          <div className="absolute inset-0 flex">
            {buckets.map(({ start_at }, index) => (
              <button
                key={start_at}
                type="button"
                aria-pressed={pinned === start_at}
                aria-label={`${timestamp(start_at)}, ${exact.format(metricValue(buckets[index], metric))}${metric === 'tokens' ? ' tokens' : ''}`}
                className="min-w-0 flex-1 focus-visible:bg-fg/5 focus-visible:z-10"
                onPointerEnter={() => setHovered(start_at)}
                onPointerLeave={() => setHovered(undefined)}
                onFocus={() => setFocused(start_at)}
                onBlur={() => setFocused(undefined)}
                onClick={() => setPinned(pinned === start_at ? undefined : start_at)}
              />
            ))}
          </div>
          {active >= 0 && (
            <div
              role="status"
              className="pointer-events-none absolute top-2 z-10 min-w-44 max-w-full rounded-xl border border-line bg-elevated/95 px-3 py-2.5 text-xs shadow-[var(--shadow-pop)] backdrop-blur-md"
              style={{ left: `clamp(0px, calc(${(active + 0.5) / count * 100}% - 7rem), max(0px, calc(100% - 14rem)))` }}
            >
              <p className="mb-1.5 text-fg-secondary">{timestamp(buckets[active].start_at)}</p>
              {activeSeriesIndices.map((i) => (metric === 'tokens' || values[active][i] > 0) && (
                <div key={series[i].label} className="tnum flex items-center justify-between gap-4 py-0.5">
                  <span className="inline-flex items-center gap-1.5 text-fg-secondary">
                    <Dot color={series[i].color} />{series[i].label}
                  </span>
                  <span className="text-fg">{exact.format(values[active][i])}</span>
                </div>
              ))}
              <div className="tnum mt-1.5 flex items-center justify-between gap-4 border-t border-line-subtle pt-1.5 font-medium text-fg">
                <span className="text-fg-secondary">Total</span>
                <span>{exact.format(metricValue(buckets[active], metric))}{metric === 'tokens' ? ' tokens' : ''}</span>
              </div>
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
    <section className="flex min-w-0 flex-col gap-2">
      <h2 className="text-sm font-medium text-fg">{label}</h2>
      {sorted.length === 0 && <p className="py-2 text-xs text-fg-secondary">No usage recorded</p>}
      <ul className="divide-y divide-line-subtle border-t border-line-subtle">
        {sorted.map((row) => {
          const share = total ? 100 * metricValue(row, metric) / total : 0;
          const provider = providers.find(({ id }) => id === (row.provider ?? row.name));
          return (
            <li key={JSON.stringify([row.provider, row.name])} className="tnum grid gap-2 py-3 text-xs">
              <div className="flex items-start justify-between gap-3">
                <div className="flex min-w-0 items-center gap-2 font-medium text-fg">
                  {provider && <Dot color={provider.color} />}
                  <span className="break-all">{label === 'Provider' && provider ? provider.label : row.name ?? 'Unknown'}</span>
                </div>
                <span className="shrink-0 font-semibold text-fg">{displayValue(row.total_usd, 'cost')}</span>
              </div>
              <progress
                aria-label={`${row.name ?? 'Unknown'} share of ${metric}`}
                value={share}
                max={100}
                className="usage-meter h-1 w-full"
                style={{ '--usage-meter-fill': provider?.color } as CSSProperties}
              />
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
  const totalTokens = metricValue(totals, 'tokens');
  const [uncached, cached, output] = tokenSplit(totals);

  const rankedProviders = [...breakdowns.provider]
    .sort((a, b) => metricValue(b, metric) - metricValue(a, metric));

  const providerSegments = rankedProviders.map((row) => {
    const meta = providers.find(({ id }) => id === row.name);
    return {
      label: meta?.label ?? row.name ?? 'Unknown',
      value: metricValue(row, metric),
      color: meta?.color ?? 'var(--text-secondary)',
    };
  });

  const tokenSegments = [
    { label: tokenSeries[0].label, value: uncached, color: tokenSeries[0].color },
    { label: tokenSeries[1].label, value: cached, color: tokenSeries[1].color },
    { label: tokenSeries[2].label, value: output, color: tokenSeries[2].color },
  ];

  return (
    <div className="flex flex-col gap-8">
      {/* Top 2-column Hero (T3 Code layout): Hero figure + ranked providers | Smooth area chart */}
      <section className="grid gap-8 lg:grid-cols-[minmax(0,18rem)_minmax(0,1fr)]">
        <div className="flex flex-col gap-6">
          <div className="flex flex-col gap-1">
            <div className="tnum text-[34px] leading-none font-semibold tracking-tight text-fg sm:text-[38px]">
              {metric === 'cost' ? displayValue(totals.total_usd, 'cost') : formatTokens(totalTokens)}
            </div>
            <p className="tnum text-xs text-fg-secondary">
              {metric === 'cost' ? 'Estimated API-Equivalent Cost' : 'Total Tokens'} · {fullNumber.format(totals.run_count)} runs · {fullNumber.format(totals.turn_count)} turns
            </p>
          </div>
          {rankedProviders.length > 0 && (
            <ul aria-label="Provider summary" className="flex flex-col gap-3.5">
              {rankedProviders.map((row) => {
                const meta = providers.find(({ id }) => id === row.name);
                return (
                  <li key={row.name ?? 'unknown'} className="flex flex-col gap-0.5">
                    <div className="flex items-center justify-between gap-4 text-sm">
                      <span className="flex min-w-0 items-center gap-2 font-medium text-fg">
                        <Dot color={meta?.color ?? 'var(--text-secondary)'} />
                        <span className="truncate">{meta?.label ?? row.name ?? 'Unknown'}</span>
                      </span>
                      <span className="tnum shrink-0 font-medium text-fg">
                        {displayValue(metricValue(row, metric), metric)}
                      </span>
                    </div>
                    <p className="tnum pl-4 text-xs text-fg-secondary">
                      {metric === 'cost'
                        ? `${formatTokens(metricValue(row, 'tokens'))} tokens · ${row.cache_hit_rate_pct.toFixed(0)}% cached`
                        : `${displayValue(row.total_usd, 'cost')} · ${row.cache_hit_rate_pct.toFixed(0)}% cached`}
                    </p>
                  </li>
                );
              })}
            </ul>
          )}
        </div>
        {totals.turn_count === 0 ? (
          <div className="flex items-center justify-center rounded-lg border border-dashed border-line-subtle p-8 text-sm text-fg-secondary">
            No turns were recorded for this selection.
          </div>
        ) : (
          <UsageChart key={`${report.window}-${metric}-${provider}`} report={report} metric={metric} provider={provider} />
        )}
      </section>

      {/* Flat 5-column Totals strip */}
      <section className="flex flex-col gap-2.5 border-t border-line-subtle pt-6">
        <h2 className="text-sm font-medium text-fg">Totals</h2>
        <dl className="tnum grid grid-cols-2 gap-x-6 gap-y-4 md:grid-cols-5">
          <div className="flex flex-col gap-0.5">
            <dt className="text-xs text-fg-secondary">Processed tokens</dt>
            <dd className="text-lg font-medium text-fg">{formatTokens(totalTokens)}</dd>
          </div>
          <div className="flex flex-col gap-0.5">
            <dt className="text-xs text-fg-secondary">Cached input</dt>
            <dd className="text-lg font-medium text-fg">{formatTokens(cached)}</dd>
          </div>
          <div className="flex flex-col gap-0.5">
            <dt className="text-xs text-fg-secondary">Uncached input</dt>
            <dd className="text-lg font-medium text-fg">{formatTokens(uncached)}</dd>
          </div>
          <div className="flex flex-col gap-0.5">
            <dt className="text-xs text-fg-secondary">Output</dt>
            <dd className="text-lg font-medium text-fg">{formatTokens(output)}</dd>
          </div>
          <div className="flex flex-col gap-0.5">
            <dt className="text-xs text-fg-secondary">Cache Hit Rate</dt>
            <dd className="text-lg font-medium text-fg">{totals.cache_hit_rate_pct.toFixed(1)}%</dd>
          </div>
        </dl>
      </section>

      {totals.turn_count > 0 && (
        <>
          {/* Segmented Share Bars (T3 Code UsageShareBar) */}
          <section className="grid gap-x-12 gap-y-8 border-t border-line-subtle pt-6 lg:grid-cols-2">
            <ShareBar label="Token types" segments={tokenSegments} format={(value) => fullNumber.format(value)} />
            <ShareBar label="Providers" segments={providerSegments} format={(value) => displayValue(value, metric)} />
          </section>

          {/* Clean Borderless Breakdowns */}
          <section className="flex flex-col gap-4 border-t border-line-subtle pt-6">
            <h2 className="text-sm font-medium text-fg">Breakdown</h2>
            <div className="grid items-start gap-x-12 gap-y-8 lg:grid-cols-2">
              {([['Model', 'model'], ['Provider', 'provider'], ['Repository', 'repo'], ['Worker', 'worker']] as const)
                .map(([label, key]) => (
                  <Breakdown key={key} label={label} rows={breakdowns[key]} metric={metric} total={metricValue(totals, metric)} />
                ))}
            </div>
          </section>
        </>
      )}
    </div>
  );
}

function countdown(seconds: number) {
  if (seconds <= 0) return '0m 00s';
  const days = Math.floor(seconds / 86400);
  const hours = Math.floor((seconds % 86400) / 3600);
  const minutes = Math.floor((seconds % 3600) / 60);
  if (days > 0) return `${days}d ${hours}h`;
  return `${hours ? `${hours}h ` : ''}${minutes}m ${String(seconds % 60).padStart(2, '0')}s`;
}

// Pace & remaining-bar helpers adapted from pingdotgg/t3code (MIT) UsageLimits.tsx & usageLimits.ts.
type LimitPace = 'ahead' | 'on' | 'under';

function remainingPercent(win: PlanUsageWindow) {
  return Math.max(0, Math.min(100, Math.round(100 - win.used_percent)));
}

function paceRemainingPercent(win: PlanUsageWindow, nowSec: number): number | null {
  if (!win.window_duration_mins || win.window_duration_mins <= 0 || win.resets_at == null) return null;
  const totalSec = win.window_duration_mins * 60;
  const leftSec = win.resets_at - nowSec;
  if (leftSec <= 0 || leftSec >= totalSec) return null;
  return Math.max(0, Math.min(100, Math.round((leftSec / totalSec) * 100)));
}

function paceOf(win: PlanUsageWindow, nowSec: number): LimitPace | null {
  const timeLeft = paceRemainingPercent(win, nowSec);
  if (timeLeft === null) return null;
  const diff = remainingPercent(win) - timeLeft;
  if (diff <= -8) return 'ahead';
  if (diff >= 8) return 'under';
  return 'on';
}

function paceMarkStyles(timeLeft: number | null) {
  if (timeLeft === null) return null;
  const at = `clamp(3px, ${timeLeft}%, calc(100% - 3px))`;
  const [left, right] = [`calc(${at} - 3px)`, `calc(${at} + 3px)`];
  const [near, far] = ['-1px', 'calc(100% + 1px)'];
  return {
    tick: { left: at },
    gap: {
      clipPath: `polygon(${near} ${near}, ${left} ${near}, ${left} ${far}, ${right} ${far}, ${right} ${near}, ${far} ${near}, ${far} ${far}, ${near} ${far})`,
    },
  };
}

const PACE_META: Record<LimitPace, { label: string; Icon: typeof Gauge }> = {
  ahead: { label: 'Ahead of pace: spending faster than the window elapses', Icon: TrendingUp },
  on: { label: 'On pace with the window', Icon: Gauge },
  under: { label: 'Under pace: headroom left for the rest of the window', Icon: TrendingDown },
};

function PlanWindowBar({ color, win, nowSec }: { color: string; win: PlanUsageWindow; nowSec: number }) {
  const remaining = remainingPercent(win);
  const timeLeft = paceRemainingPercent(win, nowSec);
  const paceMark = paceMarkStyles(timeLeft);
  const resetSec = win.resets_at == null ? null : Math.max(0, win.resets_at - nowSec);
  const summary = [
    `${win.label}: ${remaining}% left`,
    timeLeft !== null ? `${timeLeft}% of window left` : null,
    resetSec !== null && resetSec > 0 ? `resets in ${countdown(resetSec)}` : null,
  ].filter(Boolean).join(' · ');

  return (
    <div
      role="img"
      aria-label={summary}
      title={summary}
      className="relative h-6 cursor-default rounded-full"
    >
      <div className="absolute inset-0" style={paceMark?.gap}>
        <div className="absolute inset-x-0 inset-y-1.5 rounded-full bg-elevated" />
        {remaining > 0 && (
          <div
            className="absolute inset-y-1.5 left-0 rounded-full transition-[width] duration-300"
            style={{ width: `${remaining}%`, backgroundColor: color }}
          />
        )}
      </div>
      {paceMark && (
        <span
          aria-hidden="true"
          className="absolute inset-y-1 w-0.5 -translate-x-1/2 rounded-full bg-fg"
          style={paceMark.tick}
        />
      )}
    </div>
  );
}

interface GroupedPlan {
  plan: ProviderPlanLimits;
  workers: string[];
}

function samePlanSnapshot(a: ProviderPlanLimits, b: ProviderPlanLimits): boolean {
  if (a.provider !== b.provider || a.plan_type !== b.plan_type) return false;
  if (a.windows.length !== b.windows.length) return false;
  for (let i = 0; i < a.windows.length; i++) {
    const wa = a.windows[i];
    const wb = b.windows[i];
    if (wa.id !== wb.id) return false;
    if (Math.abs(wa.used_percent - wb.used_percent) > 2) return false;
    // Untouched rolling windows (e.g. Antigravity 5-hour at 0% used) report reset_time ≈ now + 5h,
    // which drifts by probe time across workers even for the exact same account.
    const bothUntouched = wa.used_percent < 0.5 && wb.used_percent < 0.5;
    if (!bothUntouched) {
      if (wa.resets_at !== null && wb.resets_at !== null) {
        if (Math.abs(wa.resets_at - wb.resets_at) > 600) return false;
      } else if (wa.resets_at !== wb.resets_at) {
        return false;
      }
    }
  }
  return true;
}

function ConnectedPlans({ report, elapsed }: { report: LimitsReport; elapsed: number }) {
  const nowSec = report.sampled_at + elapsed;
  const byProvider = new Map<typeof providers[number]['id'], GroupedPlan[]>();
  for (const worker of report.workers) {
    for (const plan of worker.plan_limits ?? []) {
      const list = byProvider.get(plan.provider) ?? [];
      const existing = list.find((entry) => samePlanSnapshot(entry.plan, plan));
      if (existing) {
        if (!existing.workers.includes(worker.label)) existing.workers.push(worker.label);
        if (plan.checked_at > existing.plan.checked_at) existing.plan = plan;
      } else {
        list.push({ plan, workers: [worker.label] });
      }
      byProvider.set(plan.provider, list);
    }
  }

  const hasAny = [...byProvider.values()].some((list) => list.length > 0);
  if (!hasAny) return null;

  return (
    <section aria-label="Connected plan limits" className="flex flex-col gap-5">
      <div className="flex items-baseline justify-between gap-2">
        <h2 className="text-sm font-medium text-fg">Connected Plans</h2>
        <span className="text-xs text-fg-muted">Live CLI subscription quotas · vertical tick marks even pace</span>
      </div>
      <div className="divide-y divide-line-subtle border-y border-line-subtle">
        {providers.map(({ id, label, color }) => {
          const entries = byProvider.get(id) ?? [];
          if (entries.length === 0) return null;
          return entries.map(({ plan, workers }, idx) => {
            const workerSummary = workers.length > 1
              ? `${workers[0]} + ${workers.length - 1} more`
              : workers[0];
            return (
              <div key={`${id}-${idx}`} className="flex flex-col gap-2.5 py-4">
                <div className="flex flex-wrap items-center gap-2">
                  <span className="inline-flex items-center gap-2 text-sm font-medium text-fg">
                    <Dot color={color} />
                    {label}
                  </span>
                  {plan.plan_type && (
                    <span className="rounded-md border border-line-subtle bg-input px-1.5 py-0.5 text-[11px] font-medium capitalize text-fg-secondary">
                      {plan.plan_type}
                    </span>
                  )}
                  <span className="ml-auto text-xs text-fg-muted" title={workers.join(', ')}>
                    {workerSummary}
                  </span>
                </div>
                {plan.windows.length === 0 ? (
                  <p className="text-xs text-fg-muted">
                    {plan.error ?? 'Connected — no active quota window reported.'}
                  </p>
                ) : (
                  <div className="grid grid-cols-[minmax(0,11.5rem)_minmax(4rem,1fr)_6.5rem] items-center gap-x-4 gap-y-1">
                    {plan.windows.map((win) => {
                      const pace = paceOf(win, nowSec);
                      const PaceIcon = pace ? PACE_META[pace].Icon : null;
                      const resetSec = win.resets_at == null ? null : Math.max(0, win.resets_at - nowSec);
                      return (
                        <Fragment key={win.id}>
                          <span className="flex min-w-0 items-center gap-2 text-xs">
                            <span className="truncate text-fg-secondary" title={win.label}>{win.label}</span>
                            <span className="tnum ml-auto shrink-0 font-medium text-fg">
                              {remainingPercent(win)}% left
                            </span>
                          </span>
                          <PlanWindowBar color={color} win={win} nowSec={nowSec} />
                          <span className="tnum flex items-center gap-1.5 text-xs whitespace-nowrap text-fg-muted">
                            {pace && PaceIcon && (
                              <span role="img" aria-label={PACE_META[pace].label} title={PACE_META[pace].label} className="inline-flex text-fg-muted">
                                <PaceIcon size={13} aria-hidden="true" />
                              </span>
                            )}
                            <span className="ml-auto shrink-0">
                              {resetSec !== null && resetSec > 0 ? countdown(resetSec) : ''}
                            </span>
                          </span>
                        </Fragment>
                      );
                    })}
                  </div>
                )}
              </div>
            );
          });
        })}
      </div>
    </section>
  );
}

function Quota({ label, value, now }: { label: string; value: RateLimit; now: number }) {
  const reset = value.reset_at === null ? null : value.reset_at - now;
  return (
    <div className="tnum grid gap-1.5 text-xs">
      <div className="flex flex-wrap justify-between gap-x-2 text-fg-secondary">
        <span>{label}</span>
        <span>{fullNumber.format(value.remaining)}{value.limit !== null && ` / ${fullNumber.format(value.limit)}`} remaining</span>
      </div>
      {value.limit !== null && value.limit > 0 && (
        <progress className="usage-meter h-1.5 w-full" aria-label={`${label} remaining`} value={value.remaining} max={value.limit} />
      )}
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
    <section aria-label={`${label} accounts`} className="flex min-w-0 flex-col gap-2">
      <header className="flex flex-wrap items-center justify-between gap-2 pb-1">
        <h2 className="inline-flex items-center gap-2 text-sm font-medium text-fg"><Dot color={color} />{label}</h2>
        {accounts.length > 0 && (
          <p className="tnum text-xs text-fg-secondary">
            {counts.active} active · {counts.standby} standby · {counts.cooldown} cooling down
          </p>
        )}
      </header>
      <div className="border-t border-line-subtle">
        {accounts.length === 0 && <p className="py-3 text-xs text-fg-secondary">No accounts reported by online workers.</p>}
        <ul className="divide-y divide-line-subtle">
          {accounts.map(({ worker, account }) => {
            const status = accountStatus(account, elapsed);
            const reset = Math.max(0, account.cooldown_remaining_sec - elapsed);
            const badge = status === 'active'
              ? 'text-pass bg-pass/10'
              : status === 'cooldown'
                ? 'text-queued bg-queued/10'
                : 'bg-elevated text-fg-secondary';
            const rates = account.rate_limits;
            const quotas = ([['Requests', rates?.requests], ['Tokens', rates?.tokens]] as const)
              .filter(([, rate]) => rate && (rate.reset_at === null || rate.reset_at > now));
            return (
              <li key={JSON.stringify([worker.worker_id, account.account_id])} className="grid gap-2 py-3.5">
                <div className="flex flex-wrap items-start justify-between gap-2">
                  <div className="min-w-0">
                    <p className="break-all text-sm font-medium text-fg">{account.account_id}</p>
                    <p className="break-words text-xs text-fg-secondary" title={worker.worker_id}>
                      {worker.label} · {account.kind === 'oauth' ? 'OAuth' : 'Proxy API Key'}
                    </p>
                  </div>
                  <span className={`${badge} tnum rounded-full px-2 py-0.5 text-[11px] font-medium`}>
                    {status === 'active' ? 'Active' : status === 'standby' ? 'Standby' : `Cooldown · ${countdown(reset)}`}
                  </span>
                </div>
                <p className="text-xs text-fg-secondary">
                  {account.strategy === 'priority' ? `Priority ${account.priority}` : `Round robin · Position ${account.priority}`}
                </p>
                {account.last_quota_limit_at !== null && (
                  <p className="text-xs text-fg-secondary">
                    Last quota limit {new Date(account.last_quota_limit_at * 1000).toUTCString()}
                  </p>
                )}
                {quotas.map(([dimension, quota]) => quota && <Quota key={dimension} label={dimension} value={quota} now={now} />)}
                {rates && quotas.length > 0 && (
                  <p className="text-[11px] text-fg-secondary">
                    Observed {new Date(rates.observed_at * 1000).toUTCString()}
                  </p>
                )}
              </li>
            );
          })}
        </ul>
      </div>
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
    <div className="flex flex-col gap-8">
      <ConnectedPlans report={report} elapsed={elapsed} />
      <dl className="tnum grid grid-cols-2 gap-x-8 gap-y-4">
        <div className="flex flex-col gap-1">
          <dt className="text-xs text-fg-secondary">Estimated spend · Last 24 hours</dt>
          <dd className="text-3xl font-semibold tracking-tight text-fg">{displayValue(report.burn.cost_24h_usd, 'cost')}</dd>
          <dd className="text-xs text-fg-secondary">Recorded turn spend</dd>
        </div>
        <div className="flex flex-col gap-1">
          <dt className="text-xs text-fg-secondary">Estimated spend · Last 7 days</dt>
          <dd className="text-3xl font-semibold tracking-tight text-fg">{displayValue(report.burn.cost_7d_usd, 'cost')}</dd>
          <dd className="text-xs text-fg-secondary">{displayValue(report.burn.cost_7d_usd / 7, 'cost')} per day on average</dd>
        </div>
      </dl>
      <div className="grid items-start gap-x-10 gap-y-8 border-t border-line-subtle pt-6 lg:grid-cols-3">
        {providers.map((provider) => <ProviderLimits key={provider.id} provider={provider} report={report} elapsed={elapsed} />)}
      </div>
      <section className="flex flex-col gap-2 border-t border-line-subtle pt-6" aria-label="Active run budgets">
        <h2 className="text-sm font-medium text-fg">Active run budgets</h2>
        {report.active_runs.length === 0 && <p className="py-2 text-xs text-fg-secondary">No active runs.</p>}
        <ul className="divide-y divide-line-subtle border-t border-line-subtle">
          {report.active_runs.map((run) => (
            <li key={run.run_id} className="tnum grid gap-2 py-3.5 text-xs">
              <div className="flex flex-wrap justify-between gap-2">
                <span className="break-all text-fg" title={run.run_id}>{run.repo} · {run.run_id.slice(0, 8)}</span>
                <span className="font-medium text-fg">
                  {displayValue(run.spent_usd, 'cost')}
                  {run.cap_usd === null ? ' · No cap' : ` / ${displayValue(run.cap_usd, 'cost')}`}
                </span>
              </div>
              <span className="break-all text-fg-secondary">{run.worker_id}</span>
              {run.cap_usd !== null && run.cap_usd > 0 && (
                <progress
                  aria-label={`Recorded spend for ${run.run_id}`}
                  className="usage-meter h-1.5 w-full"
                  max={run.cap_usd}
                  value={run.spent_usd}
                />
              )}
            </li>
          ))}
        </ul>
      </section>
    </div>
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
    <div className="mx-auto flex max-w-6xl flex-col gap-6 px-4 py-6 sm:px-8 sm:py-8">
      <header className="flex flex-wrap items-center justify-between gap-4 border-b border-line-subtle pb-4">
        <div className="flex flex-wrap items-center gap-3">
          <h1 className="text-lg font-semibold tracking-tight text-fg">Usage &amp; Spend</h1>
          {!limits && (
            <div role="group" aria-label="Provider" className="flex flex-wrap items-center gap-1">
              <button type="button" className={`${choice} rounded-full`} aria-pressed={provider === ''} onClick={() => setProvider('')}>All</button>
              {providers.map(({ id, label, color }) => (
                <button key={id} type="button" className={`${choice} rounded-full`} aria-pressed={provider === id} onClick={() => setProvider(id)}>
                  <Dot color={color} />{label}
                </button>
              ))}
            </div>
          )}
        </div>
        <div className="flex flex-wrap items-center gap-2">
          {!limits && (
            <div role="group" aria-label="Time window" className="inline-flex rounded-lg border border-line-subtle bg-surface p-0.5">
              {windows.map((value) => (
                <button key={value} type="button" className={choice} aria-pressed={window === value} onClick={() => setWindow(value)}>{value}</button>
              ))}
            </div>
          )}
          <UsageTabs tab={tab} onTab={onTab} />
        </div>
      </header>
      {!current && <p role="status" className="text-sm text-fg-secondary">Loading {limits ? 'limits' : 'usage'}…</p>}
      {current?.error && <p role="alert" className="text-sm text-block">{current.error}</p>}
      {!limits && current?.usage && <UsageDashboard report={current.usage} metric={tab} provider={provider} />}
      {limits && current?.limits && <LimitsDashboard report={current.limits} receivedAt={current.receivedAt} />}
    </div>
  );
}
