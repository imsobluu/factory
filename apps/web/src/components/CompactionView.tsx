import { useEffect, useRef } from 'react';
import { ArrowUpRight, FileCode2, GitBranch, ListFilter } from 'lucide-react';
import { formatPercent, formatUsd } from '../lib/format';
import { useFactory } from '../store/FactoryContext';
import type { RecurringFindingView, RiskTier } from '../types/factory';

export interface CompactionViewProps {
  initialRepo?: string;
  onEnqueueCompact: (draft: { repo?: string; blueprint: 'compact'; task: string; riskTier?: RiskTier }) => void;
}

function groupFindings(rows: (RecurringFindingView & { category?: string })[], repoFilter: string) {
  const groups = new Map<string, { key: string; repo: string; rule?: string; role?: string; message: string; locations: Set<string>; count: number }>();
  for (const row of rows) {
    const repo = row.repo || repoFilter;
    if (repoFilter && repo !== repoFilter) continue;
    const rule = row.rule || row.category;
    const message = row.message || row.title;
    const key = JSON.stringify([repo, row.role, rule || message.trim().toLowerCase()]);
    const group = groups.get(key) ?? { key, repo, rule, role: row.role, message, locations: new Set<string>(), count: 0 };
    group.count += row.count ?? row.occurrences;
    for (const file of row.locations?.length ? row.locations : [row.sample_file || row.file]) {
      if (file) group.locations.add(file);
    }
    groups.set(key, group);
  }
  return [...groups.values()].filter(group => group.count > 1).sort((a, b) => b.count - a.count);
}

const selectClass = 'rounded-md border border-white/[0.12] bg-[#141518] px-2.5 py-1.5 text-xs text-zinc-200';

export function CompactionView({ initialRepo, onEnqueueCompact }: CompactionViewProps) {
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
  const repos = [...new Set([repo, initialRepo, ...(status?.repos.map(entry => entry.name) ?? []),
    ...runs.map(run => run.repo), ...findings.map(item => item.repo), ...groups.map(group => group.repo),
  ].filter((name): name is string => Boolean(name)))].sort();
  const metrics = [
    ['Total runs', stats?.total_runs], ['Pass rate', stats && formatPercent(stats.pass_rate)],
    ['Recurring BLOCKs', stats && groups.reduce((sum, group) => sum + group.count, 0)],
    ['Recorded spend', stats && formatUsd(stats.total_usd)],
  ];
  const rates = Object.entries(stats?.reviewer_block_rates ?? {});

  return (
    <div className="mx-auto w-full max-w-5xl space-y-6 px-6 py-6 text-zinc-100">
      <header className="flex flex-wrap items-end justify-between gap-4">
        <div>
          <h1 className="text-xl font-semibold tracking-tight">Inverse-pyramid compaction</h1>
          <p className="mt-1 text-sm text-zinc-400">Turn recurring review findings into repository checks.</p>
        </div>
        <div className="flex flex-wrap items-end gap-2">
          <label className="grid gap-1.5 text-xs text-zinc-400">Repository
            <select className={selectClass} value={repo} onChange={event => setCompactFilters({ repo: event.target.value, days })}>
              <option value="">All repositories</option>{repos.map(name => <option key={name}>{name}</option>)}
            </select>
          </label>
          <label className="grid gap-1.5 text-xs text-zinc-400">Time window
            <select className={selectClass} value={days} onChange={event => setCompactFilters({ repo, days: Number(event.target.value) })}>
              {[7, 30, 90].map(value => <option key={value} value={value}>{value} days</option>)}
            </select>
          </label>
        </div>
      </header>
      <dl className="grid grid-cols-2 gap-2 sm:grid-cols-4">
        {metrics.map(([label, value]) => <div key={label} className="rounded-lg border border-white/[0.07] bg-[#111215] p-4">
          <dt className="text-xs text-zinc-400">{label}</dt><dd className="mt-3 text-2xl font-medium tabular-nums">{value ?? '—'}</dd>
        </div>)}
      </dl>
      <section className="overflow-hidden rounded-lg border border-white/[0.07] bg-[#111215]">
        <h2 className="flex items-center gap-2 border-b border-white/[0.07] px-4 py-3 text-sm font-semibold"><ListFilter size={15} className="text-zinc-400" />Recurring BLOCK findings</h2>
        {groups.length === 0 && <p className="p-5 text-sm text-zinc-400">{stats ? 'No repeated BLOCK findings in this window.' : 'Findings unavailable for this window.'}</p>}
        <ul className="divide-y divide-white/[0.07]">
          {groups.map(group => {
            const locations = [...group.locations];
            return <li key={group.key} className="space-y-2 p-4">
              <div className="flex flex-wrap items-center gap-2 text-xs">
                <span className="rounded border border-rose-300/15 bg-rose-400/5 px-1.5 py-0.5 font-medium text-rose-200">{group.count}× BLOCK</span>
                <span className="flex items-center gap-1 break-all text-zinc-400"><GitBranch size={12} />{group.repo || 'All repositories'}</span>
                {group.role && <span className="text-zinc-400">{group.role}</span>}
              </div>
              <h3 className="break-words text-sm font-medium">{group.rule || group.message}</h3>
              {group.rule && <p className="break-words text-sm text-zinc-400">{group.message}</p>}
              {locations[0] && <p className="flex items-start gap-1.5 break-all font-mono text-xs text-zinc-400"><FileCode2 size={13} className="shrink-0" />{locations[0]}</p>}
              <button type="button" className="inline-flex items-center gap-1.5 rounded-md border border-white/[0.12] bg-[#141518] px-2.5 py-1.5 text-xs font-medium text-zinc-200 hover:bg-white/10"
                onClick={() => onEnqueueCompact({
                  repo: group.repo || undefined, blueprint: 'compact',
                  riskTier: status?.repos.find(entry => entry.name === group.repo)?.risk_tier,
                  task: [
                    'Add a deterministic linter or verification check for this recurring BLOCK finding.',
                    `Finding (${group.count} occurrences): ${group.message}`,
                    group.rule && `Rule: ${group.rule}`,
                    locations.length > 0 && `Observed at: ${locations.join(', ')}`,
                    'Cover the rule with a passing and a failing test.',
                  ].filter(Boolean).join('\n'),
                })}>Promote to Linter (compact)<ArrowUpRight size={13} /></button>
            </li>;
          })}
        </ul>
      </section>
      {stats && <section className="rounded-lg border border-white/[0.07] bg-[#111215] p-4">
        <h2 className="mb-3 text-sm font-medium">Review outcomes</h2>
        <dl className="flex flex-wrap gap-x-6 gap-y-3 text-xs">
          <div><dt className="text-zinc-400">Pass@1</dt><dd className="mt-1">{formatPercent(stats.pass_at_1)}</dd></div>
          <div><dt className="text-zinc-400">Average repairs</dt><dd className="mt-1">{stats.avg_repairs.toFixed(2)}</dd></div>
          {rates.map(([role, rate]) => <div key={role}><dt className="capitalize text-zinc-400">{role} block rate</dt><dd className="mt-1">{formatPercent(rate)}</dd></div>)}
        </dl>
      </section>}
    </div>
  );
}
