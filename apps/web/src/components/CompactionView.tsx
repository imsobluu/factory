import { useEffect, useRef } from 'react';
import { ArrowUpRight, FileCode2, GitBranch, ListFilter } from 'lucide-react';
import { formatPercent, formatUsd } from '../lib/format';
import { useFactory } from '../store/FactoryContext';
import type { RecurringFindingView, RiskTier } from '../types/factory';
import { WorkspacePageHeader } from './WorkspacePageHeader';

export interface CompactionViewProps {
  initialRepo?: string;
  sidebarCollapsed?: boolean;
  onEnqueueCompact: (draft: { repo?: string; blueprint: 'compact'; task: string; riskTier?: RiskTier }) => void;
}

function groupFindings(rows: (RecurringFindingView & { category?: string })[], repoFilter: string) {
  const groups = new Map<
    string,
    { key: string; repo: string; rule?: string; role?: string; message: string; locations: Set<string>; count: number }
  >();
  for (const row of rows) {
    const repo = row.repo || repoFilter;
    if (repoFilter && repo !== repoFilter) continue;
    const rule = row.rule || row.category;
    const message = row.message || row.title;
    const key = JSON.stringify([repo, row.role, rule || message.trim().toLowerCase()]);
    const group = groups.get(key) ?? {
      key,
      repo,
      rule,
      role: row.role,
      message,
      locations: new Set<string>(),
      count: 0,
    };
    group.count += row.count ?? row.occurrences;
    for (const file of row.locations?.length ? row.locations : [row.sample_file || row.file]) {
      if (file) group.locations.add(file);
    }
    groups.set(key, group);
  }
  return [...groups.values()].filter((group) => group.count > 1).sort((a, b) => b.count - a.count);
}

const selectClass =
  'h-7 rounded-lg border border-sidebar-border bg-input px-2.5 text-xs text-fg transition-colors hover:border-line focus:border-line-strong';

export function CompactionView({ initialRepo, sidebarCollapsed = false, onEnqueueCompact }: CompactionViewProps) {
  const { compactStats, compactFilters, setCompactFilters, status, runs, findings } = useFactory();
  const lastInitialRepo = useRef<string | undefined>(undefined);
  useEffect(() => {
    if (initialRepo !== undefined && initialRepo !== lastInitialRepo.current && initialRepo !== compactFilters.repo) {
      setCompactFilters({ ...compactFilters, repo: initialRepo });
    }
    lastInitialRepo.current = initialRepo;
  }, [initialRepo, compactFilters, setCompactFilters]);

  const { repo, days } = compactFilters;
  const stats = compactStats?.days === days && (compactStats.repo || '') === repo ? compactStats : null;
  const groups = groupFindings(stats?.top_recurring_findings ?? [], repo);
  const repos = [
    ...new Set(
      [
        repo,
        initialRepo,
        ...(status?.repos.map((entry) => entry.name) ?? []),
        ...runs.map((run) => run.repo),
        ...findings.map((item) => item.repo),
        ...groups.map((group) => group.repo),
      ].filter((name): name is string => Boolean(name)),
    ),
  ].sort();
  const metrics = [
    ['Total runs', stats?.total_runs],
    ['Pass rate', stats && formatPercent(stats.pass_rate)],
    ['Recurring BLOCKs', stats && groups.reduce((sum, group) => sum + group.count, 0)],
    ['Recorded spend', stats && formatUsd(stats.total_usd)],
  ];
  const rates = Object.entries(stats?.reviewer_block_rates ?? {});

  return (
    <div className="flex h-full min-h-0 flex-col bg-canvas text-fg">
      <WorkspacePageHeader
        title="Compaction"
        subtitle="Turn recurring review findings into deterministic repository checks."
        sidebarCollapsed={sidebarCollapsed}
        actions={
          <div className="flex items-center gap-2">
            <label className="inline-flex items-center gap-1.5 text-xs text-fg-muted">
              <span className="sr-only">Repository</span>
              <select
                className={selectClass}
                value={repo}
                onChange={(event) => setCompactFilters({ repo: event.target.value, days })}
              >
                <option value="">All repositories</option>
                {repos.map((name) => (
                  <option key={name}>{name}</option>
                ))}
              </select>
            </label>
            <div
              role="group"
              aria-label="Time window"
              className="inline-flex items-center gap-0.5 rounded-lg bg-input p-0.5"
            >
              {[7, 30, 90].map((value) => {
                const active = days === value;
                return (
                  <button
                    key={value}
                    type="button"
                    aria-pressed={active}
                    onClick={() => setCompactFilters({ repo, days: value })}
                    className={`inline-flex h-6 cursor-pointer items-center justify-center rounded-md px-2.5 text-xs font-medium transition-colors ${
                      active ? 'bg-active text-fg shadow-xs' : 'text-fg-muted hover:text-fg'
                    }`}
                  >
                    {value}d
                  </button>
                );
              })}
            </div>
          </div>
        }
      />

      <div className="sidebar-scroll-fade min-h-0 flex-1 overflow-y-auto">
        <div className="mx-auto w-full max-w-5xl space-y-6 px-5 py-6 sm:px-8">

      <dl className="tnum grid grid-cols-2 gap-x-6 gap-y-4 border-b border-line-subtle pb-5 sm:grid-cols-4">
        {metrics.map(([label, value]) => (
          <div key={label} className="flex min-w-0 flex-col gap-1">
            <dt className="text-xs text-fg-muted">{label}</dt>
            <dd className="metric text-2xl font-semibold tracking-tight text-fg">{value ?? '—'}</dd>
          </div>
        ))}
      </dl>

      <section className="overflow-hidden rounded-xl border border-sidebar-border bg-surface">
        <h2 className="flex items-center gap-2 border-b border-line-subtle px-4 py-2.5 text-xs font-medium uppercase tracking-[0.06em] text-fg-muted">
          <ListFilter size={13} aria-hidden="true" />
          Recurring BLOCK findings
        </h2>
        {groups.length === 0 && (
          <p className="p-5 text-sm text-fg-muted">
            {stats ? 'No repeated BLOCK findings in this window.' : 'Findings unavailable for this window.'}
          </p>
        )}
        <ul className="divide-y divide-line-subtle">
          {groups.map((group) => {
            const locations = [...group.locations];
            return (
              <li key={group.key} className="space-y-2 p-4">
                <div className="flex flex-wrap items-center gap-2 text-xs">
                  <span className="badge badge-block">{group.count}× BLOCK</span>
                  <span className="flex items-center gap-1 break-all text-fg-muted">
                    <GitBranch size={12} />
                    {group.repo || 'All repositories'}
                  </span>
                  {group.role && <span className="text-fg-muted">{group.role}</span>}
                </div>
                <h3 className="break-words text-[13.5px] font-medium text-fg">{group.rule || group.message}</h3>
                {group.rule && <p className="break-words text-[13px] text-fg-secondary">{group.message}</p>}
                {locations[0] && (
                  <p className="flex items-start gap-1.5 break-all font-mono text-xs text-fg-muted">
                    <FileCode2 size={13} className="shrink-0" />
                    {locations[0]}
                  </p>
                )}
                <button
                  type="button"
                  className="inline-flex h-7 items-center gap-1.5 rounded-lg border border-sidebar-border bg-input px-2.5 text-xs font-medium text-fg-secondary transition-colors hover:border-line hover:bg-hover hover:text-fg"
                  onClick={() =>
                    onEnqueueCompact({
                      repo: group.repo || undefined,
                      blueprint: 'compact',
                      riskTier: status?.repos.find((entry) => entry.name === group.repo)?.risk_tier,
                      task: [
                        'Add a deterministic linter or verification check for this recurring BLOCK finding.',
                        `Finding (${group.count} occurrences): ${group.message}`,
                        group.rule && `Rule: ${group.rule}`,
                        locations.length > 0 && `Observed at: ${locations.join(', ')}`,
                        'Cover the rule with a passing and a failing test.',
                      ]
                        .filter(Boolean)
                        .join('\n'),
                    })
                  }
                >
                  Promote to Linter (compact)
                  <ArrowUpRight size={13} />
                </button>
              </li>
            );
          })}
        </ul>
      </section>

      {stats && (
        <section className="overflow-hidden rounded-xl border border-sidebar-border bg-surface">
          <h2 className="border-b border-line-subtle px-4 py-2.5 text-xs font-medium uppercase tracking-[0.06em] text-fg-muted">
            Review outcomes
          </h2>
          <dl className="flex flex-wrap gap-x-8 gap-y-3 px-4 py-3.5 text-xs">
            <div>
              <dt className="text-[11px] text-fg-muted">Pass@1</dt>
              <dd className="metric mt-1 text-[13px] font-medium text-fg">{formatPercent(stats.pass_at_1)}</dd>
            </div>
            <div>
              <dt className="text-[11px] text-fg-muted">Average repairs</dt>
              <dd className="metric mt-1 text-[13px] font-medium text-fg">{stats.avg_repairs.toFixed(2)}</dd>
            </div>
            {rates.map(([role, rate]) => (
              <div key={role}>
                <dt className="text-[11px] capitalize text-fg-muted">{role} block rate</dt>
                <dd className="metric mt-1 text-[13px] font-medium text-fg">{formatPercent(rate)}</dd>
              </div>
            ))}
          </dl>
        </section>
      )}
        </div>
      </div>
    </div>
  );
}
