import type {
  AccountTelemetry, AgentCli, LimitsReport, ProviderInstanceStatus, ProviderPlanLimits,
} from '../types/factory';

// Worker IDs cannot contain "@", so the Coordinator is a distinct environment.
export const coordinatorScope = '@coordinator';

export interface AccountSource {
  key: string;
  label: string;
  identity?: string | null;
  worker?: string;
  kind?: AccountTelemetry['kind'];
  status?: AccountTelemetry['status'] | ProviderInstanceStatus;
  cooldown_remaining_sec?: number | null;
  rate_limits?: AccountTelemetry['rate_limits'];
}

interface AccountLimits {
  key: string;
  sources: AccountSource[];
  plan?: ProviderPlanLimits;
}

/** Share quota windows only for confirmed logins. Each worker still has its own activity and cooldown. */
export function accountLimits(report: LimitsReport, provider: AgentCli): AccountLimits[] {
  const groups = new Map<string, AccountLimits>();
  function add(source: AccountSource, plan?: ProviderPlanLimits | null) {
    const key = plan?.account_id ? `login:${plan.account_id}` : source.key;
    const group: AccountLimits = groups.get(key) ?? { key, sources: [] };
    group.sources.push(source);
    if (plan && (!group.plan || plan.checked_at > group.plan.checked_at)) group.plan = plan;
    groups.set(key, group);
  }

  const managed = (report.provider_instances ?? []).filter((instance) => instance.provider === provider);
  for (const instance of managed) {
    const duplicate = managed.some((other) => other.label === instance.label && other.id !== instance.id);
    add({
      key: `managed:${instance.id}`,
      label: duplicate ? `${instance.label} · ${instance.id}` : instance.label,
      identity: instance.display_identity,
      kind: instance.auth_kind,
      status: instance.status,
      cooldown_remaining_sec: instance.cooldown_remaining_sec,
      rate_limits: instance.rate_limits,
    }, instance.plan_limits);
  }

  for (const worker of report.workers) {
    const accounts = new Map(worker.accounts.filter((a) => a.provider === provider).map((a) => [a.account_id, a]));
    const plans = (worker.plan_limits ?? []).filter((plan) => plan.provider === provider);
    const singleAmbient = plans.filter((plan) => !plan.pool_account_id).length === 1;
    const duplicate = worker.label && report.workers.some((other) =>
      other.worker_id !== worker.worker_id && other.label === worker.label);
    const location = duplicate ? `${worker.label} · ${worker.worker_id}` : worker.label || worker.worker_id;
    for (const plan of plans) {
      // A default API key and the ambient CLI login can coexist. Only an OAuth
      // telemetry row can describe the login that supplied subscription windows.
      const id = plan.pool_account_id ?? 'default';
      const account = plan.pool_account_id || singleAmbient ? accounts.get(id) : undefined;
      const telemetry = account?.kind === 'oauth' ? account : undefined;
      if (telemetry) accounts.delete(id);
      add({
        ...telemetry,
        key: `plan:${worker.worker_id}:${plan.pool_account_id ?? ''}`,
        worker: location,
        label: plan.pool_account_id ?? plan.account_id ?? 'Local CLI',
      }, plan);
    }
    for (const account of accounts.values()) {
      add({
        ...account,
        key: `worker:${worker.worker_id}:${account.account_id}`,
        worker: location,
        label: account.account_id,
      });
    }
  }
  return [...groups.values()];
}
