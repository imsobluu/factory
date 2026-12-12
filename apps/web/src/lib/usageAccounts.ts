import { providerName } from './providerAppearance';
import type {
  AgentCli, LimitsReport, ManagedLimits, ProviderInstanceSummary, ProviderPlanLimits,
  UsageAccount, UsageReport,
} from '../types/factory';

export interface AccountLimits {
  key: string;
  instance: ManagedLimits;
  name: string;
  plan?: ProviderPlanLimits;
}

// Keep generated connection names (often "Provider (email)") and opaque
// fingerprints out of quota bars, breadcrumbs and usage tables.
export function compactName(label: string) {
  if (/^acct_[a-z0-9_]+$/i.test(label)) return 'Account';
  return label.replace(/([^\s@()]+)@([^\s@()]+)/g, (_, local, domain) =>
    (local[0] + domain[0]).toUpperCase());
}

// Distinguish matching labels before applying filters so toggling an account
// or changing provider priority never renumbers the other connections.
export function accountLimits(report: LimitsReport, provider: AgentCli): AccountLimits[] {
  const instances = (report.provider_instances ?? []).filter((item) => item.provider === provider);
  const labels = new Map<string, string[]>();
  for (const instance of instances) {
    const name = compactName(providerName(instance));
    const ids = labels.get(name) ?? [];
    ids.push(instance.id);
    labels.set(name, ids);
  }
  for (const ids of labels.values()) ids.sort();
  return instances.map((instance) => {
    const name = compactName(providerName(instance));
    const ids = labels.get(name);
    const plan = instance.plan_limits;
    return {
      key: instance.id,
      name: ids && ids.length > 1 ? `${name} · ${ids.indexOf(instance.id) + 1}` : name,
      instance,
      plan: instance.enabled && instance.status !== 'disabled' && instance.auth_kind === 'oauth'
        && plan?.provider === provider && plan.instance_id === instance.id ? plan : undefined,
    };
  });
}

// Older coordinators can include unrelated turns in every chart and total.
// Keep the account filter available, but only show a report if every turn
// belongs to a current Settings connection.
export function managedUsage(report: UsageReport, instances: ProviderInstanceSummary[]) {
  const rows = report.breakdowns.account ?? [];
  const options = report.accounts ?? rows;
  if (report.managed_only) return { accounts: options, report };

  const ids = new Set(instances.map((instance) => `${instance.provider}:coord:${instance.id}`));
  const connected = (account: UsageAccount) =>
    account.account_id.startsWith(`${account.provider}:coord:`) && ids.has(account.account_id);
  const accounts = options.filter(connected);
  const total = report.totals;
  const complete = rows.every(connected)
    && rows.reduce((sum, row) => sum + row.turn_count, 0) === total.turn_count
    && (total.turn_count > 0 || !(total.total_usd || total.input_tokens || total.output_tokens));
  return { accounts, report: complete ? { ...report, accounts } : undefined };
}
