import { Check, ChevronDown, Ellipsis, ExternalLink, Gauge, Layers, Monitor, RefreshCw, TrendingDown, TrendingUp, Users, X } from 'lucide-react';
import { Fragment, useEffect, useMemo, useRef, useState } from 'react';
import { createPortal } from 'react-dom';
import type { ReactNode } from 'react';
import { formatTokens, formatUsd } from '../lib/format';
import { accountLimits, compactName, managedUsage, type AccountLimits } from '../lib/usageAccounts';
import { quotaPools, windowTimeLeft, type QuotaSegment } from '../lib/usagePools';
import { useFactory } from '../store/FactoryContext';
import type {
  AgentCli, LimitsReport, ManagedLimits, UsageAccount,
  UsageGroup, UsageMetric, UsageProvider, UsageProviderFilter, UsageReport, UsageTab, UsageTotals, UsageWindow,
} from '../types/factory';
import { usagePreferences, saveUsagePreferences } from '../lib/usagePreferences';
import { providerAccent } from '../lib/providerAppearance';
import { ProviderAccountIcon } from './ProviderAccountIcon';
import { ProviderIcon } from './ProviderIcon';
import { SidebarTooltip } from './sidebar/SidebarTooltip';
import { WorkspacePageHeader } from './WorkspacePageHeader';

const windows = [
  { id: '24h', label: 'Past 24h' },
  { id: '7d', label: '7 days' },
  { id: '30d', label: '30 days' },
  { id: '90d', label: '90 days' },
] as const;
export const usageTabs = [
  { id: 'cost', label: 'Cost', key: 'C' },
  { id: 'tokens', label: 'Tokens', key: 'T' },
  { id: 'limits', label: 'Limits', key: 'L' },
] as const;

// Adapted from pingdotgg/t3code (MIT) usageProviders.ts
const providers = [
  { id: 'codex', label: 'Codex', color: 'var(--text-primary)' },
  { id: 'claude', label: 'Claude Code', color: '#d97757' },
  { id: 'antigravity', label: 'Antigravity', color: '#8c7bd1' },
] as const;

const ink = (percent: number) =>
  `color-mix(in oklab, var(--text-primary) ${percent}%, var(--bg-canvas))`;

const tokenSeries = [
  { label: 'Input', color: ink(60) },
  { label: 'Cache read', color: ink(30) },
  { label: 'Cache write', color: ink(72) },
  { label: 'Output', color: ink(100) },
] as const;

const speedSeries = [
  { label: 'Standard', color: ink(34) },
  { label: 'Fast', color: ink(66) },
  { label: 'Ultrafast', color: ink(100) },
] as const;

const segmentedGroup = 'inline-flex items-center gap-0.5 rounded-lg bg-input p-0.5';
const choice = 'inline-flex h-6 min-w-0 items-center justify-center rounded-md px-2.5 text-xs font-medium text-fg-secondary transition-colors hover:bg-hover hover:text-fg aria-pressed:bg-active aria-pressed:text-fg aria-pressed:shadow-xs';
const fullNumber = new Intl.NumberFormat();
const exactUsd = new Intl.NumberFormat(undefined, {
  style: 'currency', currency: 'USD', maximumFractionDigits: 14,
});
const shortDate = new Intl.DateTimeFormat(undefined, { month: 'short', day: 'numeric', timeZone: 'UTC' });
const shortHour = new Intl.DateTimeFormat(undefined, { hour: 'numeric', minute: '2-digit', timeZone: 'UTC' });

const VIEW_WIDTH = 960;
const VIEW_HEIGHT = 260;
const PLOT_TOP = 8;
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
  const cacheRead = row.cached_input_tokens;
  const cacheWrite = Math.min(row.cache_write_tokens ?? 0, Math.max(0, row.input_tokens - cacheRead));
  const uncachedInput = Math.max(0, row.input_tokens - cacheRead - cacheWrite);
  return [uncachedInput, cacheRead, cacheWrite, row.output_tokens] as const;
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
  const [hovered, setHovered] = useState<string | null>(null);
  const visible = segments.filter((segment) => segment.value > 0);
  const total = visible.reduce((sum, segment) => sum + segment.value, 0);
  if (total <= 0) return null;

  return (
    <div className="flex min-w-0 flex-col gap-2.5">
      <h3 className="text-sm font-medium text-fg">{label}</h3>
      <div aria-hidden="true" className="relative flex h-2 gap-0.5">
        {visible.map((segment) => {
          const pct = (100 * segment.value) / total;
          return (
            <div
              key={segment.label}
              onMouseEnter={() => setHovered(segment.label)}
              onMouseLeave={() => setHovered((cur) => (cur === segment.label ? null : cur))}
              className="relative h-full min-w-1 rounded-xs first:rounded-l-full last:rounded-r-full"
              style={{ flex: `${segment.value} 1 0`, backgroundColor: segment.color }}
            >
              {hovered === segment.label && (
                <div
                  role="tooltip"
                  className="animate-pop-in pointer-events-none absolute bottom-full left-1/2 z-40 mb-2 w-max -translate-x-1/2 rounded-lg border border-line bg-surface px-2.5 py-1.5 text-[11.5px] whitespace-nowrap text-fg shadow-[var(--shadow-pop)]"
                >
                  {segment.label} · <span className="tnum">{format(segment.value)}</span> · <span className="tnum">{pct.toFixed(1)}%</span>
                </div>
              )}
            </div>
          );
        })}
      </div>
      <ul aria-label={label} className="flex flex-wrap gap-x-4 gap-y-1 text-xs">
        {visible.map((segment) => (
          <li key={segment.label} className="flex items-center gap-1.5">
            <span aria-hidden="true" className="size-2 rounded-xs" style={{ backgroundColor: segment.color }} />
            <span className="text-fg-secondary">{segment.label}</span>{' '}
            <span className="tnum text-fg">{format(segment.value)}</span>
          </li>
        ))}
      </ul>
    </div>
  );
}

function bucketProviderValue(
  bucket: UsageReport['buckets'][number],
  providerId: typeof providers[number]['id'],
  metric: UsageMetric,
  selectedProvider: UsageProvider,
  fallbackSingleProvider: string | null,
): number {
  if (metric === 'cost') {
    return bucket.cost_by_provider?.[providerId] ?? (selectedProvider === providerId ? bucket.total_usd : 0);
  }
  if (bucket.tokens_by_provider && Object.keys(bucket.tokens_by_provider).length > 0) {
    return bucket.tokens_by_provider[providerId] ?? 0;
  }
  const bucketTokens = bucket.input_tokens + bucket.output_tokens;
  if (bucketTokens <= 0) return 0;
  if (selectedProvider === providerId || fallbackSingleProvider === providerId) return bucketTokens;
  if (bucket.cost_by_provider && bucket.total_usd > 0) {
    const share = (bucket.cost_by_provider[providerId] ?? 0) / bucket.total_usd;
    return Math.round(bucketTokens * share);
  }
  return 0;
}

function UsageChart({ report, metric, provider, model }: {
  report: UsageReport;
  metric: UsageMetric;
  provider: UsageProvider;
  model?: UsageGroup;
}) {
  const [pinned, setPinned] = useState<number>();
  const [hovered, setHovered] = useState<number>();
  const [focused, setFocused] = useState<number>();
  const { bucket_seconds } = report;
  // Use the same time axis as the dashboard, including periods when only
  // other models were active. Never borrow the provider total for a gap.
  const buckets = useMemo(() => {
    if (!model) return report.buckets;
    const byTime = new Map(model.buckets?.map((entry) => [entry.start_at, entry]));
    return report.buckets.map(({ start_at }) => byTime.get(start_at) ?? {
      start_at, input_tokens: 0, output_tokens: 0, cached_input_tokens: 0, total_usd: 0,
      run_count: 0, turn_count: 0, cache_hit_rate_pct: 0,
    });
  }, [model, report.buckets]);
  const count = buckets.length;
  const hourly = bucket_seconds === 3600;

  const providersWithData = new Set(
    report.breakdowns.provider
      .filter((row) => metricValue(row, metric) > 0 && row.name)
      .map((row) => row.name as string),
  );
  const fallbackSingleProvider = providersWithData.size === 1 ? ([...providersWithData][0] ?? null) : null;

  const activeProviders = providers.filter(({ id }) =>
    provider ? id === provider : providersWithData.size === 0 ? true : providersWithData.has(id),
  );

  const values = buckets.map((bucket) =>
    activeProviders.map(({ id }) => bucketProviderValue(bucket, id, metric, provider, fallbackSingleProvider)),
  );

  const peak = values.reduce(
    (max, row) => row.reduce((inner, val) => Math.max(inner, val), max),
    0,
  );
  const scale = niceScale(peak, TICK_COUNT, metric === 'tokens' ? 1 : 0.01);
  const stepX = count < 2 ? 0 : VIEW_WIDTH / (count - 1);

  const seriesPaths = activeProviders
    .map((item, index) => {
      const total = values.reduce((sum, row) => sum + (row[index] ?? 0), 0);
      const pts: Point[] = count === 1
        ? [{ x: 0, y: valueToY(values[0]?.[index] ?? 0, scale.max) }, { x: VIEW_WIDTH, y: valueToY(values[0]?.[index] ?? 0, scale.max) }]
        : values.map((row, bucketIdx) => ({ x: bucketIdx * stepX, y: valueToY(row[index] ?? 0, scale.max) }));
      const line = curvePath(smoothCurve(pts));
      return { item, total, line, area: areaPath(line) };
    })
    .filter((entry) => entry.total > 0)
    .sort((a, b) => b.total - a.total);

  const active = buckets.findIndex(({ start_at }) => start_at === (hovered ?? focused ?? pinned));
  const exact = metric === 'cost' ? exactUsd : fullNumber;
  const timestamp = (start: number) => new Date(start * 1000).toUTCString();
  const formatAxisPeriod = (start: number) => (hourly ? shortHour : shortDate).format(start * 1000);
  const heading = `${hourly ? 'Hourly' : 'Daily'} ${metric === 'tokens' ? 'processed tokens' : 'cost'} by provider`;

  return (
    <section aria-label={heading} className="flex min-w-0 flex-col gap-3">
      {!model && <h2 className="text-sm font-medium text-fg">{heading}</h2>}
      <div className="flex flex-col gap-1">
        <div className="flex gap-2">
          <div aria-hidden="true" className="relative h-56 w-14 shrink-0">
            {scale.max > 0 && scale.ticks.map((tick) => (
              <span
                key={tick}
                className="tnum absolute right-0 -translate-y-1/2 text-[10px] text-fg-secondary"
                style={{ top: `${(valueToY(tick, scale.max) / VIEW_HEIGHT) * 100}%` }}
              >
                {tick === 0 ? '0' : displayValue(tick, metric)}
              </span>
            ))}
          </div>
          <div className="relative h-56 min-w-0 flex-1">
            {report.totals.turn_count === 0 && (
              <p className="absolute inset-0 grid place-items-center text-sm text-fg-secondary">No activity in this window.</p>
            )}
            <svg
              viewBox={`0 0 ${VIEW_WIDTH} ${VIEW_HEIGHT}`}
              preserveAspectRatio="none"
              aria-hidden="true"
              className="h-full w-full"
            >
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
                    strokeWidth="1"
                    vectorEffect="non-scaling-stroke"
                  />
                );
              })}
              {seriesPaths.map(({ item, area }) => area && (
                <path key={`${item.id}-area`} d={area} fill={item.color} fillOpacity="0.12" />
              ))}
              {seriesPaths.map(({ item, line }) => line && (
                <path
                  key={`${item.id}-line`}
                  d={line}
                  fill="none"
                  stroke={item.color}
                  strokeWidth="2"
                  vectorEffect="non-scaling-stroke"
                />
              ))}
              {active >= 0 && count > 0 && (
                <line
                  x1={count === 1 ? VIEW_WIDTH / 2 : active * stepX}
                  x2={count === 1 ? VIEW_WIDTH / 2 : active * stepX}
                  y1={PLOT_TOP}
                  y2={VIEW_HEIGHT}
                  stroke="currentColor"
                  strokeWidth="1"
                  className="text-fg-secondary"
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
                  className="min-w-0 flex-1 focus-visible:z-10 focus-visible:bg-fg/5"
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
                className="animate-pop-in pointer-events-none absolute top-2 z-10 min-w-40 max-w-full rounded-lg border border-line bg-surface px-2.5 py-2 text-xs shadow-[var(--shadow-pop)]"
                style={{ left: `clamp(0px, calc(${(active + 0.5) / count * 100}% - 5rem), max(0px, calc(100% - 11rem)))` }}
              >
                <div className="mb-1 text-fg-secondary">{formatAxisPeriod(buckets[active].start_at)}</div>
                {activeProviders.map((item, idx) => (
                  <div key={item.id} className="tnum flex items-center justify-between gap-3 py-0.5">
                    <span className="flex items-center gap-1.5 text-fg-secondary">
                      <ProviderIcon provider={item.id} className="size-3" />
                      {item.label}
                    </span>
                    <span className="text-fg">{displayValue(values[active]?.[idx] ?? 0, metric)}</span>
                  </div>
                ))}
                <div className="tnum mt-1 flex items-center justify-between gap-3 border-t border-line-subtle pt-1">
                  <span className="text-fg-secondary">Total</span>
                  <span className="text-fg">{displayValue(metricValue(buckets[active], metric), metric)}</span>
                </div>
              </div>
            )}
          </div>
        </div>
        <div aria-hidden="true" className="flex justify-between pl-16 text-[10px] text-fg-secondary uppercase">
          {count > 0 && <>
            <span>{formatAxisPeriod(buckets[0].start_at)}</span>
            <span>{formatAxisPeriod(buckets[Math.floor(count / 2)].start_at)}</span>
            <span>{formatAxisPeriod(buckets[count - 1].start_at)}</span>
          </>}
        </div>
      </div>
    </section>
  );
}

type BreakdownTab = 'model' | 'account' | 'time' | 'repo' | 'worker';

function accountLabel(account: UsageAccount, accounts: UsageAccount[]) {
  const name = (item: UsageAccount) => compactName(item.name ?? 'Account');
  const label = name(account);
  const matches = accounts.filter((item) => item.provider === account.provider && name(item) === label)
    .sort((a, b) => a.account_id.localeCompare(b.account_id));
  const index = matches.findIndex((a) => a.account_id === account.account_id);
  return matches.length > 1 && index >= 0 ? `${label} · ${index + 1}` : label;
}

export function UsageAccountFilter({ accounts, selected, onChange }: {
  accounts: UsageAccount[];
  selected?: UsageAccount;
  onChange: (account?: UsageAccount) => void;
}) {
  // Keep the filter clearable even if a new time window has no matching turns.
  const options = selected && !accounts.some((a) => a.account_id === selected.account_id)
    ? [selected, ...accounts] : accounts;
  if (!options.length) return null;
  return (
    <div role="group" aria-label="Filter by account">
      <div role="separator" className="my-1 h-px bg-line-subtle" />
      {[undefined, ...options].map((item) => {
        const checked = selected?.account_id === item?.account_id;
        const name = item ? accountLabel(item, options) : 'All accounts';
        return (
          <button
            key={item?.account_id ?? 'all'}
            role="menuitemradio"
            type="button"
            aria-checked={checked}
            onClick={() => onChange(item)}
            className="flex h-7 w-full items-center gap-2 rounded-md px-2 text-left text-[13px] text-fg-secondary hover:bg-hover hover:text-fg aria-checked:text-fg"
          >
            <span className="grid w-3.5 shrink-0 place-items-center">{checked && <Check size={13} />}</span>
            {item && <>
              <ProviderAccountIcon provider={item.provider} name={name} accent={item.accent_color} className="size-3.5" />
              <span className="sr-only">{providers.find((p) => p.id === item.provider)?.label} · </span>
            </>}
            <span className="min-w-0 truncate" title={name}>{name}</span>
          </button>
        );
      })}
    </div>
  );
}

function BreakdownTable({
  label,
  rows,
  metric,
  total,
  onSelectRow,
}: {
  label: string;
  rows: UsageGroup[];
  metric: UsageMetric;
  total: number;
  onSelectRow?: (row: UsageGroup) => void;
}) {
  const sorted = [...rows].sort((a, b) => metricValue(b, metric) - metricValue(a, metric));
  const peak = sorted.reduce((max, row) => Math.max(max, metricValue(row, metric)), 0);
  return (
    <table className="w-full text-sm">
      <thead>
        <tr className="border-b border-line text-right text-xs text-fg-secondary">
          <th className="py-2 pr-3 pl-2 text-left font-normal">#</th>
          <th className="w-full py-2 text-left font-normal">{label}</th>
          <th className="py-2 pl-6 font-normal">Cost</th>
          <th className="hidden py-2 pl-6 font-normal sm:table-cell">Share</th>
          <th className="py-2 pr-2 pl-6 font-normal">Tokens</th>
        </tr>
      </thead>
      <tbody>
        {sorted.length === 0 ? (
          <tr>
            <td colSpan={5} className="py-6 text-center text-fg-secondary">
              No activity in this window.
            </td>
          </tr>
        ) : (
          sorted.map((row, index) => {
            const value = metricValue(row, metric);
            const hasBar = value > 0 && peak > 0;
            const share = total > 0 ? (100 * value) / total : 0;
            const provider = providers.find(({ id }) => id === (row.provider ?? row.name));
            const rowLabel = (
              <>
                {provider && <ProviderAccountIcon provider={provider.id} name={row.name ?? provider.label} accent={row.accent_color} className="size-3.5" />}
                <span className="break-all">
                  {row.account_id && provider && <span className="sr-only">{provider.label} · </span>}
                  {row.name ?? 'Unknown'}
                </span>
              </>
            );
            return (
              <tr
                key={row.account_id ?? JSON.stringify([row.provider, row.name, index])}
                onClick={onSelectRow ? () => onSelectRow(row) : undefined}
                className={`tnum border-b border-line-subtle text-right whitespace-nowrap text-fg-secondary transition-colors hover:bg-hover ${
                  onSelectRow ? 'cursor-pointer' : ''
                }`}
              >
                <td className="py-2.5 pr-3 pl-2 text-left text-xs">{index + 1}</td>
                <td className="py-2.5 text-left whitespace-normal">
                  {onSelectRow ? (
                    <button
                      type="button"
                      onClick={(event) => {
                        event.stopPropagation();
                        onSelectRow(row);
                      }}
                      className={`flex items-center gap-2 text-left text-fg outline-none focus-visible:underline ${hasBar ? '' : 'py-1'}`}
                    >
                      {rowLabel}
                    </button>
                  ) : (
                    <div className="flex items-center gap-2 text-fg">{rowLabel}</div>
                  )}
                  {hasBar && (
                    <div aria-hidden="true" className="mt-1.5 h-0.5 max-w-48">
                      <div
                        className="h-full rounded-full"
                        style={{
                          width: `max(0.5rem, ${(value / peak) * 100}%)`,
                          backgroundColor: providerAccent(row.accent_color) ?? provider?.color ?? 'var(--text-primary)',
                        }}
                      />
                    </div>
                  )}
                </td>
                <td className="py-2.5 pl-6 text-fg">{displayValue(row.total_usd, 'cost')}</td>
                <td className="hidden py-2.5 pl-6 sm:table-cell">{share.toFixed(1)}%</td>
                <td className="py-2.5 pr-2 pl-6">{formatTokens(metricValue(row, 'tokens'))}</td>
              </tr>
            );
          })
        )}
      </tbody>
    </table>
  );
}

function TimeBreakdownTable({
  report,
  metric,
  provider,
}: {
  report: UsageReport;
  metric: UsageMetric;
  provider: UsageProvider;
}) {
  const hourly = report.bucket_seconds === 3600;
  const activeProviders = providers.filter(({ id }) =>
    provider
      ? id === provider
      : report.breakdowns.provider.some((row) => row.name === id && metricValue(row, metric) > 0),
  );
  const fallbackSingleProvider = activeProviders.length === 1 ? activeProviders[0].id : null;
  const rows = [...report.buckets].reverse().filter((bucket) => bucket.turn_count > 0);
  const formatPeriod = (start: number) => (hourly ? shortHour : shortDate).format(start * 1000);

  return (
    <div className="overflow-x-auto" role="region" aria-label="Usage breakdown by time" tabIndex={0}>
      <table className="w-full text-sm whitespace-nowrap">
        <colgroup>
          <col className="w-2/5" />
        </colgroup>
        <thead>
          <tr className="border-b border-line text-left text-xs text-fg-secondary">
            <th className="py-2 pl-2 font-normal">{hourly ? 'Hour' : 'Day'}</th>
            {activeProviders.map((item) => (
              <th key={item.id} className="py-2 pl-4 text-right font-normal">{item.label}</th>
            ))}
            <th className="py-2 pl-4 text-right font-normal">Total</th>
            <th className="py-2 pr-2 pl-4 text-right font-normal">{metric === 'tokens' ? 'Cost' : 'Tokens'}</th>
          </tr>
        </thead>
        <tbody>
          {rows.length === 0 ? (
            <tr>
              <td colSpan={activeProviders.length + 3} className="py-6 text-center text-fg-secondary">
                No activity in this window.
              </td>
            </tr>
          ) : (
            rows.map((bucket) => (
              <tr key={bucket.start_at} className="tnum border-b border-line-subtle transition-colors hover:bg-hover">
                <td className="py-2 pl-2 text-fg">{formatPeriod(bucket.start_at)}</td>
                {activeProviders.map((item) => (
                  <td key={item.id} className="py-2 pl-4 text-right text-fg-secondary">
                    {displayValue(bucketProviderValue(bucket, item.id, metric, provider, fallbackSingleProvider), metric)}
                  </td>
                ))}
                <td className="py-2 pl-4 text-right text-fg">{displayValue(metricValue(bucket, metric), metric)}</td>
                <td className="py-2 pr-2 pl-4 text-right text-fg-secondary">
                  {metric === 'tokens' ? displayValue(bucket.total_usd, 'cost') : formatTokens(metricValue(bucket, 'tokens'))}
                </td>
              </tr>
            ))
          )}
        </tbody>
      </table>
    </div>
  );
}

function estimateCacheSavingsUsd(totals: UsageTotals): number {
  if (typeof totals.cache_savings_usd === 'number' && Number.isFinite(totals.cache_savings_usd)) {
    return totals.cache_savings_usd;
  }
  const [uncached, cached, cacheWrite, output] = tokenSplit(totals);
  if (cached <= 0 || totals.total_usd <= 0) return 0;
  // Standard API pricing: cached input ~0.1x input, cache write ~1.25x input, output ~4x input.
  const denom = uncached + 0.1 * cached + 1.25 * cacheWrite + 4 * output;
  return denom > 0 ? totals.total_usd * ((0.9 * cached) / denom) : 0;
}

function costTypeSegments(totals: UsageTotals) {
  const [uncached, cached, cacheWrite, output] = tokenSplit(totals);
  const wInput = uncached;
  const wCache = 0.1 * cached;
  const wWrite = 1.25 * cacheWrite;
  const wOutput = 4 * output;
  const denom = wInput + wCache + wWrite + wOutput;
  if (denom <= 0 || totals.total_usd <= 0) return [];
  return [
    { label: tokenSeries[0].label, value: (totals.total_usd * wInput) / denom, color: tokenSeries[0].color },
    { label: tokenSeries[1].label, value: (totals.total_usd * wCache) / denom, color: tokenSeries[1].color },
    { label: tokenSeries[2].label, value: (totals.total_usd * wWrite) / denom, color: tokenSeries[2].color },
    { label: tokenSeries[3].label, value: (totals.total_usd * wOutput) / denom, color: tokenSeries[3].color },
  ];
}

function tokenTypeSegments(totals: UsageTotals) {
  const [uncached, cached, cacheWrite, output] = tokenSplit(totals);
  return [
    { label: tokenSeries[0].label, value: uncached, color: tokenSeries[0].color },
    { label: tokenSeries[1].label, value: cached, color: tokenSeries[1].color },
    { label: tokenSeries[2].label, value: cacheWrite, color: tokenSeries[2].color },
    { label: tokenSeries[3].label, value: output, color: tokenSeries[3].color },
  ];
}

function speedCostSegments(totals: UsageTotals) {
  const fast = totals.fast_usd ?? 0;
  const ultrafast = totals.ultrafast_usd ?? 0;
  const standard = Math.max(0, totals.total_usd - fast - ultrafast);
  return [
    { label: speedSeries[0].label, value: standard, color: speedSeries[0].color },
    { label: speedSeries[1].label, value: fast, color: speedSeries[1].color },
    { label: speedSeries[2].label, value: ultrafast, color: speedSeries[2].color },
  ];
}

// Adapted from pingdotgg/t3code (MIT) UsageModelDialog.tsx
export function ModelDetailDialog({ row, report, metric, onClose }: {
  row: UsageGroup;
  report: UsageReport;
  metric: UsageMetric;
  onClose: () => void;
}) {
  const dialog = useRef<HTMLDialogElement>(null);
  useEffect(() => {
    const node = dialog.current!;
    node.showModal();
    return () => node.close();
  }, []);
  const totalCost = report.totals.total_usd;

  const meta = providers.find(({ id }) => id === row.provider);
  const totalTokens = metricValue(row, 'tokens');
  const costShare = totalCost > 0 ? (100 * row.total_usd) / totalCost : 0;
  const perMillion = totalTokens > 0 && row.total_usd > 0 ? (row.total_usd / totalTokens) * 1_000_000 : null;
  const stats = [
    { label: 'Cost', value: displayValue(row.total_usd, 'cost') },
    { label: 'Tokens', value: formatTokens(totalTokens) },
    perMillion === null ? null : { label: 'Per 1M tokens', value: formatUsd(perMillion) },
    row.input_tokens > 0 ? { label: 'Cache hit', value: `${row.cache_hit_rate_pct.toFixed(1)}%` } : null,
  ].filter((item): item is { label: string; value: string } => item !== null);

  return (
    <dialog
      ref={dialog}
      aria-label={row.name ?? 'Unknown model'}
      onCancel={onClose}
      className="m-auto max-h-[calc(100dvh-2rem)] w-[calc(100vw-2rem)] max-w-3xl overflow-y-auto rounded-xl border border-line bg-surface p-0 text-fg shadow-[var(--shadow-pop)] backdrop:bg-black/45 backdrop:backdrop-blur-xs"
      onMouseDown={(event) => {
        if (event.target === event.currentTarget) onClose();
      }}
    >
      <div className="animate-pop-in flex flex-col gap-6 p-4 sm:p-6">
        <div className="flex items-start justify-between gap-4">
          <div className="flex min-w-0 flex-col gap-1">
            <div className="flex items-center gap-2 text-base font-semibold text-fg">
              {meta && <ProviderIcon provider={meta.id} className="size-5" />}
              <span className="truncate">{row.name ?? 'Unknown'}</span>
            </div>
            <p className="tnum text-xs text-fg-secondary">
              {meta?.label ?? row.provider ?? 'Unknown provider'}
              {totalCost > 0 ? ` · ${costShare.toFixed(1)}% of cost` : ''}
            </p>
          </div>
          <button
            type="button"
            aria-label="Close model details"
            onClick={onClose}
            className="inline-flex size-7 shrink-0 items-center justify-center rounded-md text-fg-secondary transition-colors hover:bg-hover hover:text-fg"
          >
            <X size={15} aria-hidden="true" />
          </button>
        </div>

        <dl className="tnum grid grid-cols-2 gap-x-6 gap-y-4 sm:grid-cols-4">
          {stats.map((stat) => (
            <div key={stat.label} className="flex min-w-0 flex-col gap-0.5">
              <dt className="text-xs text-fg-secondary">{stat.label}</dt>
              <dd className="text-2xl font-semibold text-fg">{stat.value}</dd>
            </div>
          ))}
        </dl>

        {row.provider && row.buckets?.length ? (
          <UsageChart report={report} metric={row.total_usd > 0 ? metric : 'tokens'} provider={row.provider} model={row} />
        ) : null}
        <div className="grid gap-x-10 gap-y-8 sm:grid-cols-2">
          {row.total_usd > 0 && (
            <ShareBar label="Cost by type" segments={costTypeSegments(row)} format={(v) => formatUsd(v)} />
          )}
          <ShareBar label="Tokens by type" segments={tokenTypeSegments(row)} format={(v) => formatTokens(v)} />
          {((row.fast_usd ?? 0) + (row.ultrafast_usd ?? 0) > 0) && (
            <ShareBar label="Cost by speed" segments={speedCostSegments(row)} format={formatUsd} />
          )}
        </div>
      </div>
    </dialog>
  );
}

export function UsageDashboard({ report, metric, provider = '', onSelectAccount }: {
  report: UsageReport;
  metric: UsageMetric;
  provider?: UsageProvider;
  onSelectAccount?: (account: UsageAccount) => void;
}) {
  const [breakdownTab, setBreakdownTab] = useState<BreakdownTab>('model');
  const [selected, setSelectedModel] = useState<Pick<UsageGroup, 'name' | 'provider'> | null>(null);
  const selectedModel = selected && report.breakdowns.model.find(
    (row) => row.name === selected.name && row.provider === selected.provider,
  );
  const { totals, breakdowns } = report;
  const accounts = report.accounts ?? breakdowns.account ?? [];
  const totalTokens = metricValue(totals, 'tokens');
  const totalMetric = metricValue(totals, metric);
  const [uncached, cached, cacheWrite, output] = tokenSplit(totals);
  const uncachedTotal = uncached + cacheWrite;
  const hourly = report.bucket_seconds === 3600;

  const rankedProviders = [...breakdowns.provider]
    .filter((row) => metricValue(row, metric) > 0)
    .sort((a, b) => metricValue(b, metric) - metricValue(a, metric));

  const tokenSegments = tokenTypeSegments(totals);
  const costSegments = costTypeSegments(totals);

  const runWord = totals.run_count === 1 ? 'run' : 'runs';
  const turnWord = totals.turn_count === 1 ? 'turn' : 'turns';

  return (
    <div className="flex flex-col gap-6">
      {/* Top 2-column Hero (T3 Code layout) */}
      <section className="grid gap-6 lg:grid-cols-[minmax(0,18rem)_minmax(0,1fr)]">
        <div className="flex min-w-0 flex-col gap-5">
          <div className="flex flex-col gap-1">
            <p className="tnum text-4xl font-semibold text-fg">
              {metric === 'cost' ? displayValue(totals.total_usd, 'cost') : formatTokens(totalTokens)}
            </p>
            <p className="tnum text-xs text-fg-secondary">
              {fullNumber.format(totals.run_count)} {runWord} · {fullNumber.format(totals.turn_count)} {turnWord}
              {metric === 'cost' ? ' · API estimate' : ''}
            </p>
          </div>
          {rankedProviders.map((row) => {
            const meta = providers.find(({ id }) => id === row.name);
            const rowVal = metricValue(row, metric);
            const share = totalMetric > 0 ? (100 * rowVal) / totalMetric : 0;
            const rowRuns = `${fullNumber.format(row.run_count)} ${row.run_count === 1 ? 'run' : 'runs'}`;
            return (
              <div key={row.name ?? 'unknown'} className="flex flex-col gap-1">
                <dl className="flex items-baseline justify-between gap-4">
                  <dt className="flex min-w-0 items-center gap-2 text-sm text-fg">
                    <Dot color={meta?.color ?? 'var(--text-secondary)'} />
                    {meta && <ProviderIcon provider={meta.id} className="size-4" />}
                    <span className="flex min-w-0 items-baseline gap-1.5">
                      <span className="truncate">{meta?.label ?? row.name ?? 'Unknown'}</span>
                      <span className="tnum shrink-0 whitespace-nowrap text-[11px] text-fg-secondary">{rowRuns}</span>
                    </span>
                  </dt>
                  <dd className="tnum shrink-0 text-sm font-medium text-fg">
                    {displayValue(rowVal, metric)}
                  </dd>
                </dl>
                <p className="tnum text-xs text-fg-secondary">
                  {metric === 'cost'
                    ? `${share.toFixed(1)}% of cost · ${formatTokens(metricValue(row, 'tokens'))} tokens`
                    : `${share.toFixed(1)}% of tokens · ${displayValue(row.total_usd, 'cost')}`}
                </p>
              </div>
            );
          })}
        </div>
        <UsageChart
          key={`${report.window}-${metric}-${provider}-${rankedProviders.map((r) => r.name).join(',')}`}
          report={report}
          metric={metric}
          provider={provider}
        />
      </section>

      {/* Flat 5-column Totals strip */}
      <section className="flex flex-col gap-2">
        <h2 className="text-sm font-medium text-fg">Totals</h2>
        <dl className="tnum grid grid-cols-2 gap-x-6 gap-y-4 py-1 md:grid-cols-5">
          <div className="flex min-w-0 flex-col gap-0.5">
            <dt className="text-xs text-fg-secondary">Processed tokens</dt>
            <dd className="text-base font-medium text-fg">{formatTokens(totalTokens)}</dd>
          </div>
          <div className="flex min-w-0 flex-col gap-0.5">
            <dt className="text-xs text-fg-secondary">Cached input</dt>
            <dd className="text-base font-medium text-fg">{formatTokens(cached)}</dd>
          </div>
          <div className="flex min-w-0 flex-col gap-0.5">
            <dt className="text-xs text-fg-secondary">Uncached input</dt>
            <dd className="text-base font-medium text-fg">{formatTokens(uncachedTotal)}</dd>
          </div>
          <div className="flex min-w-0 flex-col gap-0.5">
            <dt className="text-xs text-fg-secondary">Output</dt>
            <dd className="text-base font-medium text-fg">{formatTokens(output)}</dd>
          </div>
          <div className="flex min-w-0 flex-col gap-0.5">
            <dt className="text-xs text-fg-secondary">Cache savings</dt>
            <dd className="text-base font-medium text-fg">{formatUsd(estimateCacheSavingsUsd(totals))}</dd>
          </div>
        </dl>
      </section>

      {totalTokens > 0 && (
        <section className="grid gap-x-12 gap-y-8 lg:grid-cols-2">
          {metric === 'tokens' ? (
            <ShareBar label="Tokens by type" segments={tokenSegments} format={(value) => formatTokens(value)} />
          ) : (
            <>
              <ShareBar label="Cost by type" segments={costSegments} format={(value) => formatUsd(value)} />
              {((totals.fast_usd ?? 0) + (totals.ultrafast_usd ?? 0) > 0) && (
                <ShareBar label="Cost by speed" segments={speedCostSegments(totals)} format={(value) => formatUsd(value)} />
              )}
            </>
          )}
        </section>
      )}

      {/* Breakdown table with T3 Code segmented switcher */}
      <section className="flex flex-col gap-3">
        <div className="flex flex-wrap items-center justify-between gap-3">
          <h2 className="text-sm font-medium text-fg">Breakdown</h2>
          <div className="flex items-center gap-1">
            <CompactChoice<BreakdownTab>
              label="More breakdowns"
              value={breakdownTab}
              options={[
                { id: 'account', label: 'Account' },
                { id: 'repo', label: 'Repo' },
                { id: 'worker', label: 'Worker' },
              ]}
              onSelect={setBreakdownTab}
            />
            <div role="group" aria-label="Usage breakdown" className={segmentedGroup}>
              {([
                { id: 'model', label: 'Model' },
                { id: 'time', label: hourly ? 'Hour' : 'Day' },
              ] as const).map((option) => (
                <button
                  key={option.id}
                  type="button"
                  className={choice}
                  aria-pressed={breakdownTab === option.id}
                  onClick={() => setBreakdownTab(option.id)}
                >
                  {option.label}
                </button>
              ))}
            </div>
          </div>
        </div>
        {breakdownTab === 'time' ? (
          <TimeBreakdownTable report={report} metric={metric} provider={provider} />
        ) : (
          <BreakdownTable
            label={{ model: 'Model', account: 'Account', repo: 'Repository', worker: 'Worker' }[breakdownTab]}
            rows={breakdownTab === 'account'
              ? (breakdowns.account ?? []).map((row) => ({ ...row, name: accountLabel(row, accounts) }))
              : breakdowns[breakdownTab]}
            metric={metric}
            total={totalMetric}
            onSelectRow={breakdownTab === 'model' ? setSelectedModel
              : breakdownTab === 'account' && onSelectAccount ? (row) => {
                const account = accounts.find((a) => a.account_id === row.account_id);
                if (account) onSelectAccount(account);
              } : undefined}
          />
        )}
      </section>

      {selectedModel && (
        <ModelDetailDialog
          row={selectedModel}
          report={report}
          metric={metric}
          onClose={() => setSelectedModel(null)}
        />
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

function PaceBadge({ pace }: { pace: LimitPace }) {
  const [open, setOpen] = useState(false);
  const { label, Icon } = PACE_META[pace];
  return (
    <span
      className="relative inline-flex shrink-0"
      onMouseEnter={() => setOpen(true)}
      onMouseLeave={() => setOpen(false)}
      onFocus={() => setOpen(true)}
      onBlur={() => setOpen(false)}
    >
      <span
        role="img"
        tabIndex={0}
        aria-label={label}
        className="inline-flex cursor-default text-fg-secondary outline-none hover:text-fg focus-visible:text-fg"
      >
        <Icon size={13} aria-hidden="true" />
      </span>
      {open && (
        <span
          role="tooltip"
          className="animate-pop-in pointer-events-none absolute left-1/2 top-full z-40 mt-1.5 w-max max-w-60 -translate-x-1/2 rounded-lg border border-line bg-surface px-2.5 py-1.5 text-[11.5px] leading-snug text-fg shadow-[var(--shadow-pop)]"
        >
          {label}
        </span>
      )}
    </span>
  );
}

function PopoverRow({ label, children }: { label: string; children: ReactNode }) {
  return (
    <div className="grid grid-cols-[4.5rem_minmax(0,1fr)] gap-x-3">
      <span className="text-fg-secondary">{label}</span>
      <span className="tnum min-w-0 text-fg">{children}</span>
    </div>
  );
}

function resetTime(seconds: number) {
  if (seconds < 60) return 'Resets momentarily';
  if (seconds >= 86400) return countdown(seconds);
  const hours = Math.floor(seconds / 3600);
  return `${hours ? `${hours}h ` : ''}${Math.floor(seconds % 3600 / 60)}m`;
}

function AccountBadge({ name }: { name: string }) {
  const parts = name.split(/[ ._-]+/).filter(Boolean);
  const initials = (parts.length > 1 ? parts[0][0] + parts[1][0] : name.slice(0, 2)).toUpperCase();
  let hash = 0;
  for (const char of name) hash = (hash * 31 + char.charCodeAt(0)) | 0;
  const hue = Math.abs(hash) % 360;
  return (
    <span
      className="inline-flex size-4 shrink-0 items-center justify-center rounded-full text-[10px] font-semibold"
      style={{ backgroundColor: `oklch(0.85 0.08 ${hue})`, color: `oklch(0.35 0.1 ${hue})` }}
    >
      {initials}
    </span>
  );
}

function PlanWindowBar({
  provider, segment, nowSec, index, count,
}: {
  provider: typeof providers[number];
  segment: QuotaSegment;
  nowSec: number;
  index: number;
  count: number;
}) {
  const { account, win, refill } = segment;
  const { color } = provider;
  const [anchor, setAnchor] = useState<HTMLButtonElement | null>(null);
  const [pinned, setPinned] = useState(false);
  const close = () => { setPinned(false); setAnchor(null); };
  useEffect(() => {
    if (!anchor) return;
    const dismiss = (event: Event) => {
      if (!anchor.contains(event.target as Node)) close();
    };
    const escape = (event: KeyboardEvent) => {
      if (event.key === 'Escape') close();
    };
    window.addEventListener('pointerdown', dismiss);
    window.addEventListener('keydown', escape);
    window.addEventListener('scroll', close, true);
    window.addEventListener('resize', close);
    return () => {
      window.removeEventListener('pointerdown', dismiss);
      window.removeEventListener('keydown', escape);
      window.removeEventListener('scroll', close, true);
      window.removeEventListener('resize', close);
    };
  }, [anchor]);
  const name = account.name;
  const remaining = Math.round(100 - win.used_percent);
  const timeLeft = windowTimeLeft(win, nowSec);
  const paceMark = paceMarkStyles(timeLeft);
  const reset = win.resets_at == null ? null : win.resets_at - nowSec;
  const refillPill = reset == null ? null : reset < 60 ? resetTime(reset) : `↻ ${resetTime(reset)}`;
  const summary = [
    provider.label, name, `${win.label}: ${remaining}% left`,
    reset != null && (reset < 60 ? 'Resets momentarily' : `resets in ${resetTime(reset)}`),
    timeLeft != null && `${Math.round(timeLeft)}% of window left`,
  ].filter(Boolean).join(' · ');
  const trigger = {
    'aria-label': summary,
    'aria-expanded': !!anchor,
    onPointerEnter: (event: React.PointerEvent<HTMLButtonElement>) => {
      if (event.pointerType === 'mouse') setAnchor(event.currentTarget);
    },
    onPointerLeave: () => { if (!pinned) setAnchor(null); },
    onFocus: (event: React.FocusEvent<HTMLButtonElement>) => setAnchor(event.currentTarget),
    onBlur: close,
    onClick: (event: React.MouseEvent<HTMLButtonElement>) => {
      if (pinned) close();
      else { setPinned(true); setAnchor(event.currentTarget); }
    },
  };
  const rect = anchor?.getBoundingClientRect();
  const flipUp = rect && window.innerHeight - rect.bottom < 240 && rect.top > window.innerHeight - rect.bottom;

  return (
    <>
      <button
        type="button"
        {...trigger}
        style={{ gridColumn: index, gridRow: 1 }}
        className="relative h-5 min-w-0 cursor-pointer rounded-md bg-elevated text-left outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-[var(--focus-ring)] aria-expanded:ring-1 aria-expanded:ring-inset aria-expanded:ring-line @2xl/pool:h-8"
      >
        <span aria-hidden="true" className="absolute inset-0 overflow-hidden rounded-md">
          <span className="absolute inset-0" style={paceMark?.gap}>
            <span
              className="absolute inset-y-0 left-0 rounded-md opacity-35 transition-[width] duration-300"
              style={{ width: `${remaining}%`, backgroundColor: color }}
            />
            {remaining < 100 && reset != null && refill > 0 && (
              <span
                className="absolute inset-y-0 right-0 opacity-20"
                style={{
                  width: `${Math.min(100 - remaining, refill)}%`,
                  backgroundImage: `repeating-linear-gradient(135deg, transparent 0 1px, ${color} 1px 2px, transparent 2px 50%)`,
                  backgroundSize: '7px 7px',
                }}
              />
            )}
          </span>
        </span>
        {paceMark && (
          // Leave the center clear for account names and percentages on shared bars.
          <span
            aria-hidden="true"
            className={`absolute inset-y-0.5 w-0.5 -translate-x-1/2 rounded-full bg-fg ${
              count > 1 ? '@2xl/pool:[mask-image:linear-gradient(black_16%,transparent_25%_75%,black_84%)]' : ''
            }`}
            style={paceMark.tick}
          />
        )}
        <span aria-hidden="true" className="tnum absolute inset-0 flex items-center justify-center text-[10px] font-semibold text-fg/80 @2xl/pool:hidden">
          <span className={timeLeft !== null && Math.abs(50 - timeLeft) <= 6 ? 'rounded-sm bg-canvas/85 px-1' : undefined}>{index}</span>
        </span>
        <span className="relative hidden h-full min-w-0 items-center gap-1.5 overflow-hidden rounded-md px-2 text-xs @2xl/pool:flex">
          {count > 1 && (
            <>
              {count >= 4
                ? <AccountBadge name={name} />
                : <span className="min-w-0 truncate font-medium text-fg">{name}</span>}
              <span className="tnum shrink-0 font-semibold text-fg">{remaining}%</span>
            </>
          )}
          {refillPill && (
            <span className="tnum ml-auto min-w-0 truncate rounded-sm bg-canvas/85 px-1.5 py-0.5 text-[11px] text-fg">
              {refillPill}
            </span>
          )}
        </span>
      </button>
      <button
        type="button"
        {...trigger}
        style={{ gridColumn: '1 / -1', gridRow: index + 1 }}
        className="flex min-w-0 items-center gap-1.5 rounded-md px-1 py-1 text-xs hover:bg-hover @2xl/pool:hidden"
      >
        <span className="relative inline-flex size-4 shrink-0 items-center justify-center rounded-sm text-[10px] font-semibold">
          <span className="absolute inset-0 rounded-sm opacity-35" style={{ backgroundColor: color }} />{index}
        </span>
        <span className="min-w-0 truncate font-medium text-fg">{name}</span>
        <span className="tnum shrink-0 font-semibold text-fg">{remaining}%</span>
        <span className="tnum ml-auto shrink-0 text-[11px] text-fg-secondary">{refillPill}</span>
      </button>
      {rect && createPortal(
        <div
          role="tooltip"
          style={{
            left: `clamp(0.75rem, calc(${rect.left + rect.width / 2}px - 9rem), 100vw - 18.75rem)`,
            ...(flipUp ? { bottom: window.innerHeight - rect.top + 6 } : { top: rect.bottom + 6 }),
          }}
          className="pointer-events-none fixed z-50 flex w-72 max-w-[calc(100vw-1.5rem)] flex-col gap-2.5 rounded-lg border border-line bg-surface p-3 text-xs shadow-[var(--shadow-pop)]"
        >
          <div className="flex min-w-0 items-center gap-2 text-sm font-medium text-fg">
            <ProviderIcon provider={provider.id} className="size-4" />
            <span className="truncate">{provider.label} · {name}</span>
          </div>
          <div className="flex flex-col gap-1 border-t border-line-subtle pt-2.5">
            {account.plan?.plan_type && <PopoverRow label="Plan"><span className="capitalize">{account.plan.plan_type}</span></PopoverRow>}
            <PopoverRow label="Status"><span className="capitalize">{account.instance.status}</span></PopoverRow>
          </div>
          <div className="flex flex-col gap-1 border-t border-line-subtle pt-2.5">
            <PopoverRow label="Left">{remaining}%</PopoverRow>
            {win.resets_at != null && (
              <PopoverRow label="Resets">
                {new Date(win.resets_at * 1000).toLocaleString(undefined, { weekday: 'short', month: 'short', day: 'numeric', hour: 'numeric', minute: '2-digit' })}
              </PopoverRow>
            )}
            {timeLeft !== null && <PopoverRow label="Even pace">{Math.round(timeLeft)}% left by now</PopoverRow>}
            {reset != null && refill > 0 && <PopoverRow label="Restores">+{Math.round(refill)}%</PopoverRow>}
          </div>
        </div>, document.body,
      )}
    </>
  );
}

function AccountStatus({ source, elapsed, nowSec }: { source: ManagedLimits; elapsed: number; nowSec: number }) {
  const status = source.enabled ? source.status : 'disabled';
  const rates = source.auth_kind === 'api_key' ? source.rate_limits : null;
  const cooldown = (source.cooldown_remaining_sec ?? 0) - elapsed;
  const cooling = status === 'cooldown' && cooldown > 0;
  const statusLabel = status === 'cooldown'
    ? (cooling ? `Cooldown · ${countdown(cooldown)}` : 'Cooldown ended')
    : status;
  const tone = cooling || status === 'expired' ? 'text-queued'
    : status === 'error' ? 'text-block'
      : status === 'connected' ? 'text-pass' : 'text-fg-secondary';
  return (
    <>
      <span className="badge badge-neutral">{source.auth_kind === 'oauth' ? 'OAuth' : 'API key'}</span>
      {statusLabel && <span className={`tnum first-letter:uppercase ${tone}`}>{statusLabel}</span>}
      {rates && nowSec - rates.observed_at <= 600 && (['requests', 'tokens'] as const).map((dimension) => {
        const limit = rates[dimension];
        if (!limit || (limit.reset_at != null && limit.reset_at <= nowSec)) return null;
        return (
          <span key={dimension} className="tnum" title={`Observed ${new Date(rates.observed_at * 1000).toLocaleString()}`}>
            <span className="text-fg">{fullNumber.format(limit.remaining)}</span>
            {limit.limit != null && ` of ${fullNumber.format(limit.limit)}`} {dimension} left
            {limit.reset_at != null && ` · resets in ${countdown(limit.reset_at - nowSec)}`}
          </span>
        );
      })}
    </>
  );
}

function externalCodexUsage({ instance, plan }: AccountLimits) {
  return instance.provider === 'codex' && instance.status === 'connected' && !plan?.windows.length
    ? plan?.error : undefined;
}

function ConnectedPlans({ report, elapsed, hiddenProviders, selectedAccounts }: {
  report: LimitsReport;
  elapsed: number;
  hiddenProviders: ReadonlySet<AgentCli>;
  selectedAccounts: ReadonlySet<string> | null;
}) {
  const nowSec = report.sampled_at + elapsed;
  const groups = providers.filter((p) => !hiddenProviders.has(p.id)).map((provider) => {
    const entries = accountLimits(report, provider.id)
      .filter(({ key }) => selectedAccounts === null || selectedAccounts.has(key));
    // Show shared guidance once, next to the affected accounts, even when details are collapsed.
    const notices = new Map<string, string[]>();
    for (const entry of entries) {
      const error = externalCodexUsage(entry);
      if (error) notices.set(error, [...(notices.get(error) ?? []), entry.name]);
    }
    return { provider, entries, notices, pools: quotaPools(provider.id, entries, nowSec) };
  });
  const hasWindows = groups.some(({ pools }) => pools.length > 0);
  const hasAccounts = groups.some(({ entries }) => entries.length > 0);
  const visible = groups.filter(({ pools, notices }) => pools.length || notices.size);
  return (
    <section aria-label="Connected plan limits" className="flex flex-col gap-8">
      {!visible.length && (
        <p role="status" className="text-sm text-fg-secondary">
          {!report.provider_instances?.length ? 'Connect a provider in Settings → Providers to see limits.'
            : !hasAccounts ? 'No accounts match these filters.'
              : 'No active subscription limits for these accounts.'}
        </p>
      )}
      {visible.map(({ provider, pools, notices }) => (
        <section key={provider.id} className="flex min-w-0 flex-col gap-3">
          <h2 className="flex items-center gap-2 text-sm font-medium text-fg">
            <span className="grid size-5 place-items-center"><ProviderIcon provider={provider.id} className="size-4" /></span>
            {provider.label}
            {notices.size > 0 && (
              <a
                href="https://chatgpt.com/#settings/Usage"
                target="_blank"
                rel="noopener noreferrer"
                className="inline-flex items-center gap-1 text-xs font-normal text-fg-secondary hover:text-fg hover:underline"
              >
                View in ChatGPT <ExternalLink size={12} aria-hidden="true" />
              </a>
            )}
          </h2>
          {Array.from(notices, ([error, names]) => (
            <p key={error} className="break-words text-xs text-fg-secondary">
              <span className="font-medium text-fg">{names.join(', ')}</span>
              {' · '}{error}
            </p>
          ))}
          {pools.map(({ key, label, remaining, reset, pace, columns }) => (
            <div
              key={key}
              className="grid items-center gap-x-6 gap-y-3 rounded-lg border border-line-subtle p-4 md:grid-cols-[11rem_minmax(0,1fr)]"
            >
              <div className="flex min-w-0 flex-col gap-1">
                <span className="text-sm font-medium text-fg">{label}</span>
                <span className="flex items-baseline gap-2">
                  <span className="tnum text-3xl font-semibold text-fg">{remaining}%</span>
                  <span className="inline-flex items-center gap-2 text-sm text-fg-secondary">
                    <span>left</span>
                    {pace && <PaceBadge pace={pace} />}
                  </span>
                </span>
                {columns.length > 1 && reset && reset.percent > 0 && (
                  <span className="tnum text-xs text-fg-secondary">
                    <span className="font-medium text-fg">↻ +{reset.percent}%</span>
                    {reset.at - nowSec < 60 ? ' momentarily' : ` in ${resetTime(reset.at - nowSec)}`}
                  </span>
                )}
              </div>
              <div className={columns.length > 4 ? 'min-w-0' : '@container/pool min-w-0'}>
                <div className="grid gap-1" style={{ gridTemplateColumns: `repeat(${columns.length}, minmax(0, 1fr))` }}>
                  {columns.map((segment, i) => segment && (
                    <PlanWindowBar key={segment.account.key} provider={provider} segment={segment} nowSec={nowSec} index={i + 1} count={columns.length} />
                  ))}
                </div>
              </div>
            </div>
          ))}
        </section>
      ))}
      {hasAccounts && (
        <details open={!hasWindows} className="min-w-0 text-xs text-fg-secondary">
          <summary className="w-fit cursor-pointer font-medium hover:text-fg">Account details</summary>
          <div className="mt-3 divide-y divide-line-subtle">
            {groups.map(({ provider, entries }) => entries.map((entry) => {
              const { key, name, instance, plan } = entry;
              const active = plan?.windows.some((w) => w.resets_at == null || w.resets_at > nowSec);
              const showQuota = instance.enabled && instance.status !== 'disabled' && instance.auth_kind === 'oauth';
              const message = !showQuota || externalCodexUsage(entry) ? null
                : instance.status === 'expired' ? 'Reconnect in Settings → Providers.'
                  : plan?.error || (active ? null : plan ? 'No active quota window reported.' : 'No quota data yet.');
              return (
                <div key={key} className="flex min-w-0 flex-col gap-1.5 py-2.5">
                  <div className="flex flex-wrap items-center gap-2">
                    <ProviderIcon provider={provider.id} className="size-3.5" />
                    <span className="font-medium text-fg">{provider.label}</span>
                    {plan?.plan_type && <span className="capitalize">{plan.plan_type}</span>}
                    {message && <span>{message}</span>}
                  </div>
                  <div className="flex min-w-0 flex-wrap items-center gap-2 pl-5">
                    <span className="break-all text-fg">{name}</span>
                    {instance.display_identity && instance.display_identity !== name && (
                      <span className="break-all">{instance.display_identity}</span>
                    )}
                    <AccountStatus source={instance} elapsed={elapsed} nowSec={nowSec} />
                  </div>
                </div>
              );
            }))}
          </div>
        </details>
      )}
    </section>
  );
}

export function LimitsDashboard({
  report,
  receivedAt = Date.now(),
  selectedAccounts = null,
  hiddenProviders = new Set<AgentCli>(),
}: {
  report: LimitsReport;
  receivedAt?: number;
  selectedAccounts?: ReadonlySet<string> | null;
  hiddenProviders?: ReadonlySet<AgentCli>;
}) {
  const [clock, setClock] = useState(Date.now);
  useEffect(() => {
    const timer = setInterval(() => setClock(Date.now()), 1000);
    return () => clearInterval(timer);
  }, []);
  const elapsed = Math.max(0, Math.floor((clock - receivedAt) / 1000));
  return <ConnectedPlans report={report} elapsed={elapsed} hiddenProviders={hiddenProviders} selectedAccounts={selectedAccounts} />;
}

export function UsageTabs({ tab, onTab }: { tab: UsageTab; onTab: (tab: UsageTab) => void }) {
  return (
    <div role="group" aria-label="Usage views" className={segmentedGroup}>
      {usageTabs.map(({ id, label, key }) => (
        <button
          key={id}
          type="button"
          className={choice}
          title={`${label} (${key})`}
          aria-keyshortcuts={key}
          aria-pressed={tab === id}
          onClick={() => onTab(id)}
        >
          {label}
        </button>
      ))}
    </div>
  );
}

function CompactChoice<T extends string>({ label, value, options, onSelect }: {
  label: string;
  value: T;
  options: readonly { id: T; label: string }[];
  onSelect: (value: T) => void;
}) {
  const selected = options.find((option) => option.id === value);
  return (
    <label className="relative flex h-7 shrink-0 items-center gap-1 rounded-md px-1.5 text-xs font-medium text-fg-secondary hover:bg-hover hover:text-fg focus-within:ring-1 focus-within:ring-line">
      {selected ? <>{selected.label}<ChevronDown size={13} /></> : <Ellipsis size={15} />}
      <select
        aria-label={label}
        value={selected?.id ?? ''}
        onChange={(event) => onSelect(event.target.value as T)}
        className="absolute inset-0 w-full cursor-pointer opacity-0"
      >
        {!selected && <option value="" hidden>{label}</option>}
        {options.map((item) => <option key={item.id} value={item.id}>{item.label}</option>)}
      </select>
    </label>
  );
}

function BreadcrumbMultiMenu<T extends string>({
  ariaLabel,
  allLabel,
  label,
  leading,
  compactIcon,
  allSelected,
  options,
  isSelected,
  onToggleAll,
  onToggleItem,
  extra,
}: {
  ariaLabel: string;
  allLabel: string;
  label: string;
  leading?: ReactNode;
  compactIcon: ReactNode;
  allSelected: boolean;
  options: { value: T; label: string; icon?: ReactNode }[];
  isSelected: (value: T) => boolean;
  onToggleAll: (checked: boolean) => void;
  onToggleItem: (value: T, checked: boolean) => void;
  extra?: (close: () => void) => ReactNode;
}) {
  const [open, setOpen] = useState(false);
  const rootRef = useRef<HTMLDivElement>(null);
  const triggerRef = useRef<HTMLButtonElement>(null);

  useEffect(() => {
    if (!open) return;
    const onPointerDown = (event: MouseEvent) => {
      if (rootRef.current && !rootRef.current.contains(event.target as Node)) setOpen(false);
    };
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === 'Escape') {
        setOpen(false);
        triggerRef.current?.focus();
      }
    };
    window.addEventListener('mousedown', onPointerDown);
    window.addEventListener('keydown', onKeyDown);
    return () => {
      window.removeEventListener('mousedown', onPointerDown);
      window.removeEventListener('keydown', onKeyDown);
    };
  }, [open]);

  return (
    <div
      ref={rootRef}
      className="min-w-0 @xl/usage-header:relative"
      onBlur={(event) => {
        if (event.relatedTarget && !event.currentTarget.contains(event.relatedTarget)) setOpen(false);
      }}
    >
      <button
        ref={triggerRef}
        type="button"
        aria-label={ariaLabel}
        aria-haspopup="menu"
        aria-expanded={open}
        onClick={() => setOpen((v) => !v)}
        title={label}
        className={`flex h-7 min-w-0 max-w-full items-center gap-1 rounded-md text-sm font-medium transition-colors ${
          open ? 'bg-hover text-fg' : 'text-fg-secondary hover:bg-hover hover:text-fg'
        }`}
      >
        <span className="grid size-7 shrink-0 place-items-center @xl/usage-header:hidden">{leading ?? compactIcon}</span>
        <span className="hidden min-w-0 items-center gap-1 @xl/usage-header:flex">
          {leading}
          <span className="min-w-0 max-w-44 truncate">{label}</span>
          <ChevronDown size={13} className="shrink-0 text-fg-faint" aria-hidden="true" />
        </span>
      </button>
      {open && (
        <div
          role="menu"
          aria-label={ariaLabel}
          className="dropdown-glass animate-pop-in absolute inset-x-0 top-full z-40 mx-auto mt-1 @xl/usage-header:right-auto @xl/usage-header:mx-0 max-h-[min(26rem,75vh)] w-60 max-w-[calc(100vw-2rem)] overflow-y-auto rounded-lg p-1 shadow-lg"
        >
          <button
            type="button"
            role="menuitemcheckbox"
            aria-checked={allSelected}
            onClick={() => onToggleAll(!allSelected)}
            className={`flex h-7 w-full items-center gap-2 rounded-md px-2 text-left text-[13px] transition-colors ${
              allSelected ? 'text-fg' : 'text-fg-secondary hover:text-fg'
            } hover:bg-hover`}
          >
            <span className="grid w-3.5 shrink-0 place-items-center">
              {allSelected && <Check size={13} className="text-fg" aria-hidden="true" />}
            </span>
            <span className="min-w-0 flex-1 truncate">{allLabel}</span>
          </button>
          <div role="separator" className="my-1 h-px bg-line-subtle" />
          {options.map((opt) => {
            const checked = isSelected(opt.value);
            return (
              <Fragment key={opt.value}>
                <button
                  type="button"
                  role="menuitemcheckbox"
                  aria-checked={checked}
                  onClick={() => onToggleItem(opt.value, !checked)}
                  className={`flex h-7 w-full items-center gap-2 rounded-md px-2 text-left text-[13px] transition-colors ${
                    checked ? 'text-fg' : 'text-fg-secondary hover:text-fg'
                  } hover:bg-hover`}
                >
                  <span className="grid w-3.5 shrink-0 place-items-center">
                    {checked && <Check size={13} className="text-fg" aria-hidden="true" />}
                  </span>
                  {opt.icon && <span className="grid shrink-0 place-items-center">{opt.icon}</span>}
                  <span className="min-w-0 flex-1 truncate">{opt.label}</span>
                </button>
              </Fragment>
            );
          })}
          {extra?.(() => { setOpen(false); triggerRef.current?.focus(); })}
        </div>
      )}
    </div>
  );
}

export function UsageView({
  tab,
  onTab,
  sidebarCollapsed = false,
}: {
  tab: UsageTab;
  onTab: (tab: UsageTab) => void;
  sidebarCollapsed?: boolean;
}) {
  const { loadUsage, loadLimits, refreshLimits, refresh, usageRevision, limitsRevision, workers, providers: managed } = useFactory();
  const [preferences] = useState(usagePreferences);
  const [window, setWindow] = useState<UsageWindow>(preferences.window);
  const [refreshing, setRefreshing] = useState(false);
  const [delayed, setDelayed] = useState(false);
  const [refreshError, setRefreshError] = useState(false);
  const [hiddenProviders, setHiddenProviders] = useState<ReadonlySet<AgentCli>>(preferences.hidden);
  const [selectedEnvs, setSelectedEnvs] = useState<ReadonlySet<string> | null>(null);
  const [selectedAccounts, setSelectedAccounts] = useState<ReadonlySet<string> | null>(null);
  const [account, setAccount] = useState<UsageAccount>();
  const limits = tab === 'limits';
  useEffect(() => saveUsagePreferences(tab, window, hiddenProviders), [tab, window, hiddenProviders]);
  useEffect(() => {
    if (limits) return;
    function onKey(event: KeyboardEvent) {
      if (event.defaultPrevented || !(event.metaKey || event.ctrlKey) || !event.shiftKey || event.altKey
        || (event.target instanceof Element && event.target.closest('input,textarea,select,[contenteditable=true],[role=dialog]'))) return;
      const option = windows.find((_, i) => event.code === `Digit${i + 1}`);
      if (!option) return;
      event.preventDefault();
      setWindow(option.id);
    }
    globalThis.addEventListener('keydown', onKey);
    return () => globalThis.removeEventListener('keydown', onKey);
  }, [limits]);
  const visibleProviders = useMemo(() => providers.filter((p) => !hiddenProviders.has(p.id)), [hiddenProviders]);
  const singleProvider: UsageProvider = visibleProviders.length === 1 ? visibleProviders[0].id : '';
  const providerFilter = useMemo<UsageProviderFilter>(
    () => limits || visibleProviders.length === providers.length ? '' : singleProvider || visibleProviders.map((p) => p.id),
    [limits, singleProvider, visibleProviders],
  );
  const accountId = !limits && account && managed.some((instance) =>
    account.account_id === `${instance.provider}:coord:${instance.id}`) ? account.account_id : undefined;
  const environments = useMemo(() => limits || selectedEnvs === null ? undefined : [...selectedEnvs].sort(), [limits, selectedEnvs]);
  const changeProviders = (hidden: ReadonlySet<AgentCli>) => {
    setAccount(undefined);
    setHiddenProviders(hidden);
  };
  const revision = limits ? limitsRevision : usageRevision;
  const loader = limits ? loadLimits : loadUsage;
  const key = limits ? 'limits' : JSON.stringify([window, providerFilter, accountId, environments]);
  const [result, setResult] = useState<{ key: string; loader: typeof loader; usage?: UsageReport; limits?: LimitsReport; receivedAt?: number; error?: string }>();
  const current = result?.key === key && result.loader === loader ? result : undefined;

  useEffect(() => {
    const controller = new AbortController();
    const { signal } = controller;
    const delay = setTimeout(() => setDelayed(true), 650);
    const request = limits
      ? loadLimits(signal).then((report) => ({ limits: report, receivedAt: Date.now() }))
      : loadUsage(window, providerFilter, signal, accountId, environments).then((report) => ({ usage: report }));
    void request.then((data) => {
      if (!signal.aborted) setResult({ key, loader, ...data });
    }, (error: unknown) => {
      if (!signal.aborted) setResult({ key, loader, error: error instanceof Error ? error.message : String(error) });
    }).finally(() => {
      clearTimeout(delay);
      if (!signal.aborted) setDelayed(false);
    });
    return () => { clearTimeout(delay); controller.abort(); };
  }, [accountId, environments, key, limits, loadLimits, loader, loadUsage, providerFilter, revision, window]);

  const usage = current?.usage && managedUsage(current.usage, managed);
  const accounts = usage?.accounts ?? [];
  const activeAccount = accountId ? accounts.find((item) => item.account_id === accountId) ?? account : undefined;
  const selected = limits ? selectedAccounts : selectedEnvs;
  const setSelected = limits ? setSelectedAccounts : setSelectedEnvs;
  const options = limits
    ? providers.flatMap(({ id }) => current?.limits ? accountLimits(current.limits, id).map(({ key, name, instance }) => ({
      value: key, label: name, icon: <ProviderAccountIcon provider={id} name={name} accent={instance.accent_color} className="size-3.5" />,
    })) : [])
    : workers.map((worker) => {
      const name = worker.label || worker.worker_id;
      const duplicate = workers.some((w) => w !== worker && (w.label || w.worker_id) === name);
      return {
        value: worker.worker_id,
        label: duplicate ? `${name} · ${worker.worker_id}` : name,
        icon: <span className={`dot ${worker.status === 'online' ? 'dot-pass' : 'dot-muted'}`} />,
      };
    }).sort((a, b) => a.label.localeCompare(b.label));
  const noun = limits ? 'accounts' : 'environments';
  const activeOptions = options.filter(({ value }) => selected?.has(value));
  const selectedLabel = selected === null ? `All ${noun}`
    : activeOptions.length === 0 ? `No ${noun}`
      : activeOptions.length === 1 ? activeOptions[0].label : `${activeOptions.length} ${noun}`;
  const canRefresh = !limits || current?.limits?.managed_only === true;
  const refreshLabel = limits ? 'Refresh limits' : 'Refresh usage';
  const legacyLimits = current?.limits && !current.limits.managed_only;
  const updateMessage = 'Update the coordinator to refresh limits from connected accounts.';

  const allProvidersSelected = hiddenProviders.size === 0;
  const selectedProviderMeta = activeAccount ? providers.find((p) => p.id === activeAccount.provider)
    : visibleProviders.length === 1 ? visibleProviders[0] : undefined;
  const selectedProviderLabel = allProvidersSelected
    ? 'All providers'
    : visibleProviders.length === 0
      ? 'No providers'
      : visibleProviders.length === 1
        ? visibleProviders[0].label
        : `${visibleProviders.length} providers`;

  return (
    <div className="@container/usage-header flex min-h-0 min-w-0 flex-1 flex-col overflow-hidden bg-canvas">
      <WorkspacePageHeader
        sidebarCollapsed={sidebarCollapsed}
        className="relative"
        actions={
          <div className="flex shrink-0 items-center gap-1 @4xl/usage-header:gap-2">
            <div className="hidden items-center gap-2 @4xl/usage-header:flex">
              {!limits && (
                <div role="group" aria-label="Time window" className={segmentedGroup}>
                  {windows.map(({ id, label }, i) => (
                    <button key={id} type="button" className={choice}
                      title={`${label} (Ctrl/⌘+Shift+${i + 1})`}
                      aria-keyshortcuts={`Control+Shift+${i + 1} Meta+Shift+${i + 1}`}
                      onClick={() => setWindow(id)} aria-pressed={window === id}>{label}</button>
                  ))}
                </div>
              )}
              <UsageTabs tab={tab} onTab={onTab} />
            </div>
            <div className="flex items-center gap-1 @4xl/usage-header:hidden">
              {!limits && (
                <CompactChoice<UsageWindow>
                  label="Usage period"
                  value={window}
                  options={windows}
                  onSelect={setWindow}
                />
              )}
              <CompactChoice<UsageTab> label="Usage view" value={tab} options={usageTabs} onSelect={onTab} />
            </div>
            <SidebarTooltip label={legacyLimits ? updateMessage : refreshLabel} side="bottom">
              <button
                type="button"
                aria-label={refreshLabel}
                aria-busy={refreshing}
                disabled={!canRefresh}
                onClick={() => {
                  if (!canRefresh || refreshing) return;
                  setRefreshing(true);
                  if (limits) {
                    setRefreshError(false);
                    void refreshLimits().catch(() => setRefreshError(true)).finally(() => setRefreshing(false));
                  } else {
                    refresh();
                    globalThis.setTimeout(() => setRefreshing(false), 700);
                  }
                }}
                className={`grid size-7 shrink-0 place-items-center rounded-[var(--control-radius)] text-fg-secondary transition-colors hover:bg-hover hover:text-fg ${refreshing ? 'pointer-events-none opacity-50' : !canRefresh ? 'opacity-50' : ''}`}
              >
                <RefreshCw className={`size-3.5 ${refreshing ? 'animate-spin' : ''}`} aria-hidden="true" />
              </button>
            </SidebarTooltip>
          </div>
        }
      >
        <nav aria-label="Usage breadcrumb" className="flex min-w-0 items-center gap-2 text-sm sm:gap-3">
          <h1 data-tauri-drag-region className="shrink-0 font-medium text-fg-secondary @max-[22rem]/usage-header:sr-only">Usage</h1>
          <span aria-hidden="true" className="select-none text-fg-faint @max-[22rem]/usage-header:hidden">/</span>
          <BreadcrumbMultiMenu
            ariaLabel={limits ? 'Filter by account' : 'Filter by environment'}
            compactIcon={limits ? <Users size={15} /> : <Monitor size={15} />}
            allLabel={`All ${noun}`}
            label={selectedLabel}
            allSelected={selected === null}
            isSelected={(id) => selected === null || selected.has(id)}
            onToggleAll={(checked) => setSelected(checked ? null : new Set())}
            onToggleItem={(id, checked) => {
              const next = new Set((selected === null ? options : activeOptions).map(({ value }) => value));
              if (checked) next.add(id);
              else next.delete(id);
              setSelected(next.size === options.length ? null : next);
            }}
            options={options}
          />
          <span aria-hidden="true" className="select-none text-fg-faint">/</span>
          <BreadcrumbMultiMenu
            ariaLabel="Filter by provider"
            compactIcon={<Layers size={15} />}
            allLabel="All providers"
            label={activeAccount ? accountLabel(activeAccount, accounts) : selectedProviderLabel}
            leading={selectedProviderMeta && <ProviderAccountIcon provider={selectedProviderMeta.id} name={activeAccount?.name ?? selectedProviderMeta.label} accent={activeAccount?.accent_color} className="size-3.5" />}
            extra={!limits ? (close) => (
              <UsageAccountFilter
                accounts={accounts}
                selected={activeAccount}
                onChange={(next) => { setAccount(next); close(); }}
              />
            ) : undefined}
            allSelected={allProvidersSelected && !activeAccount}
            isSelected={(id) => !hiddenProviders.has(id)}
            onToggleAll={(checked) => changeProviders(checked ? new Set() : new Set(providers.map((p) => p.id)))}
            onToggleItem={(id, checked) => {
              const next = new Set(hiddenProviders);
              if (checked) next.delete(id);
              else next.add(id);
              changeProviders(next);
            }}
            options={providers.map(({ id, label }) => ({
              value: id,
              label,
              icon: <ProviderIcon provider={id} className="size-3.5" />,
            }))}
          />
        </nav>
        {!limits && current?.usage?.start_at != null && (
          <span className="hidden min-w-0 truncate text-xs text-fg-secondary @7xl/usage-header:block">
            {shortDate.format(current.usage.start_at * 1000)}
            {window === '24h' && ` ${shortHour.format(current.usage.start_at * 1000)}`}
            {' to '}
            {shortDate.format(current.usage.end_at * 1000)}
            {window === '24h' && ` ${shortHour.format(current.usage.end_at * 1000)} UTC`}
          </span>
        )}
      </WorkspacePageHeader>
      <div className="min-h-0 flex-1 overflow-y-auto">
        <div aria-busy={!current || delayed || refreshing}
          className={`mx-auto flex w-full max-w-5xl flex-col gap-6 px-5 pt-6 pb-12 transition-opacity sm:px-6 ${current && (delayed || refreshing) ? 'opacity-60' : ''}`}>
          {!current && <p role="status" className="text-sm text-fg-secondary">Loading {limits ? 'limits' : 'usage'}…</p>}
          {current?.error && <p role="alert" className="text-sm text-block">{current.error}</p>}
          {!limits && usage && (selectedEnvs?.size === 0
            ? <p className="text-sm text-fg-secondary">Select an environment to see usage.</p>
            : usage.report
              ? <UsageDashboard report={usage.report} metric={tab} provider={singleProvider} onSelectAccount={setAccount} />
              : <p role="status" className="text-sm text-fg-secondary">
                Update the coordinator to see usage for connected accounts.{accounts.length > 0 && ' You can also select a single account in the provider menu.'}
              </p>
          )}
          {legacyLimits && <p role="status" className="text-sm text-fg-secondary">{updateMessage}</p>}
          {limits && refreshError && <p role="alert" className="text-sm text-block">Couldn’t refresh limits. Try again.</p>}
          {limits && current?.limits && (
            <LimitsDashboard
              report={current.limits}
              receivedAt={current.receivedAt}
              selectedAccounts={selectedAccounts}
              hiddenProviders={hiddenProviders}
            />
          )}
        </div>
      </div>
    </div>
  );
}
