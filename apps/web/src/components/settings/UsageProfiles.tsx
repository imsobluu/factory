import { useEffect, useRef, useState } from 'react';
import { ApiError, type FactoryClient } from '../../api/client';
import { providerName } from '../../lib/providerAppearance';
import { useFactory } from '../../store/FactoryContext';
import type { AgentCli, ProviderInstanceSummary, UsageProfile, UsageProfileUpdate } from '../../types/factory';

export function useUsageProfiles(providers: readonly ProviderInstanceSummary[]) {
  const { configEditorClient: client, usageUpdates } = useFactory();
  const [snapshot, setSnapshot] = useState<{ client: FactoryClient; profiles: UsageProfile[] }>();
  const [loadError, setLoadError] = useState('');
  const [revision, setRevision] = useState(0);
  const [pending, setPending] = useState<UsageProfileUpdate>();
  const [failed, setFailed] = useState<{ update: UsageProfileUpdate; message: string }>();
  const scope = useRef<AbortController | null>(null);
  // The dashboard polls provider status. Only connection and naming changes
  // affect the profile picker, so skip requests for routine health updates.
  const connections = JSON.stringify(providers.map((p) => [p.id, providerName(p), p.account_fingerprint]));
  useEffect(() => {
    const controller = new AbortController();
    scope.current = controller;
    setFailed(undefined);
    setPending(undefined);
    const unsubscribe = usageUpdates.subscribe(() => setRevision((n) => n + 1));
    return () => { unsubscribe(); controller.abort(); };
  }, [client, usageUpdates]);

  useEffect(() => {
    if (!client || pending) return;
    const controller = new AbortController();
    const { signal } = controller;
    void client.usageProfiles(signal).then(({ profiles }) => {
      if (signal.aborted) return;
      setLoadError('');
      setSnapshot({ client, profiles: Array.isArray(profiles) ? profiles : [] });
    }).catch((error) => {
      if (signal.aborted) return;
      setSnapshot(undefined);
      setLoadError(error instanceof ApiError && error.status === 404
        ? 'Update the coordinator to map T3 Code usage.'
        : 'Could not load T3 Code usage profiles.');
    });
    return () => controller.abort();
  }, [client, connections, revision, pending]);

  async function save(update: UsageProfileUpdate) {
    const signal = scope.current?.signal;
    if (!client || pending || !signal || signal.aborted) return;
    setFailed(undefined);
    setPending(update);
    try {
      const { profiles } = await client.updateUsageProfile(update, signal);
      if (!signal.aborted) setSnapshot({ client, profiles });
    } catch (error) {
      if (!signal.aborted) setFailed({ update, message: error instanceof ApiError
        ? error.message : 'Could not save this mapping. Try again.' });
    } finally {
      if (!signal.aborted) setPending(undefined);
    }
  }

  return {
    profiles: snapshot && snapshot.client === client ? snapshot.profiles : [],
    pending, failed, save, loadError,
    retry: () => setRevision((n) => n + 1),
  };
}

export function profileChange({ source, profile_id }: UsageProfile, value: string): UsageProfileUpdate {
  // Prefix manual entries so connections named “auto” or “unmapped” still work.
  if (value === 'auto' || value === 'unmapped') return { source, profile_id, mode: value, instance_id: null };
  return { source, profile_id, mode: 'manual', instance_id: value.slice('account:'.length) };
}

const explanations = {
  identity: 'Matched by account identity.',
  name: 'Name match only. Choose an account to confirm.',
  ambiguous: 'Multiple accounts match. Choose one to assign usage.',
  conflict: 'Another profile uses this account. Choose a different account.',
  shared: 'Automatic matching is off for shared profiles.',
  unavailable: 'The selected account is unavailable.',
  unmatched: 'No matching account identity.',
  unmapped: 'Usage stays under T3 Code.',
  manual: 'Manually assigned.',
};

type Props = Pick<ReturnType<typeof useUsageProfiles>, 'profiles' | 'save' | 'pending' | 'failed'> & {
  provider: AgentCli;
  instances: readonly ProviderInstanceSummary[];
};

export function UsageProfiles({ provider, instances, profiles, pending, failed, save }: Props) {
  const rows = profiles.filter((p) => p.provider === provider);
  if (!rows.length) return null;
  const accounts = instances.filter((p) => p.provider === provider);
  const multipleSources = new Set(profiles.map((p) => p.source)).size > 1;
  const label = (account: ProviderInstanceSummary) => {
    const name = providerName(account);
    if (!accounts.some((other) => other !== account && providerName(other) === name)) return name;
    return name + ' · ' + (account.display_identity || account.id);
  };

  function row(profile: UsageProfile) {
    const same = (p: Pick<UsageProfile, 'source' | 'profile_id'>) =>
      profile.source === p.source && profile.profile_id === p.profile_id;
    const current = accounts.find((p) => p.id === profile.instance_id);
    const manual = profile.mode === 'manual';
    const auto = profile.mode === 'auto';
    const bySession = auto && profile.session_matching;
    const suggestion = auto && profile.active && !profile.shared && !bySession && profile.reason === 'name'
      ? accounts.find((p) => p.id === profile.suggested_instance_id) : undefined;
    const canSuggest = suggestion && !rows.some((p) =>
      p.source === profile.source && !same(p) && p.instance_id === suggestion.id);
    const selected = manual ? 'account:' + (current?.id ?? '') : profile.mode;
    const saving = pending && same(pending);
    const duplicate = rows.some((p) => !same(p) && p.source === profile.source && p.name === profile.name);
    const name = profile.name + (duplicate ? ' · ' + profile.profile_id.slice(0, 8) : '')
      + (multipleSources ? ' · Source ' + profile.source.slice(0, 8) : '');
    const status = !profile.active ? 'Inactive · Last seen ' + new Date(profile.last_seen_at * 1000).toLocaleDateString()
      : bySession ? 'Factory matches each session by account ID. Unknown sessions stay unassigned.'
      : canSuggest ? 'Name match only.' : explanations[profile.reason];
    const automatic = auto && current ? 'Automatic · ' + label(current) : bySession ? 'Automatic · By session' : 'Automatic';
    return (
      <li key={profile.source + profile.profile_id} className="min-w-0 py-2 last:pb-0">
        <div className="grid min-w-0 items-center gap-2 @sm:grid-cols-[minmax(0,1fr)_minmax(0,48%)]">
          <div className="min-w-0">
            <p className="break-words text-[13px] font-medium text-fg">{name}</p>
            <p role="status" className="text-xs text-fg-muted">
              {saving ? 'Saving…' : status}
            </p>
            {canSuggest && <button
              type="button"
              className="mt-1 max-w-full truncate text-left text-xs font-medium text-fg-secondary hover:underline disabled:opacity-60"
              disabled={Boolean(pending)}
              onClick={() => void save(profileChange(profile, 'account:' + suggestion.id))}
            >
              Use {label(suggestion)}
            </button>}
          </div>
          <select
            aria-label={'Factory account for ' + name}
            className="h-9 min-w-0 w-full cursor-pointer rounded-lg border border-line bg-input px-2 text-xs text-fg hover:border-line-strong disabled:opacity-60 @sm:h-8"
            disabled={Boolean(pending)}
            value={selected}
            onChange={(event) => void save(profileChange(profile, event.target.value))}
          >
            <option value="auto">{automatic}</option>
            <option value="unmapped">Unassigned</option>
            {manual && !current && <option disabled value="account:">Unavailable account</option>}
            <optgroup label="Assign to account">
              {accounts.map((account) => {
                const owner = rows.find((p) => !same(p) && p.source === profile.source && p.instance_id === account.id);
                const taken = owner?.mode === 'manual';
                const hint = taken ? ' · Assigned to ' + owner.name : owner ? ' · Changes automatic export destination'
                  : account.id === profile.suggested_instance_id ? ' · Suggested' : '';
                return <option key={account.id} value={'account:' + account.id} disabled={!profile.active || taken}>
                  {label(account) + hint}
                </option>;
              })}
            </optgroup>
          </select>
        </div>
        {profile.shared && <p className="mt-1 text-xs text-queued">
          Multiple accounts share this profile. Manual and unassigned overrides affect every session.
        </p>}
        {!profile.configured && <p className="mt-1 text-xs text-fg-muted">Legacy profile outside the current T3 Code configuration.</p>}
        {failed && same(failed.update) && <p role="alert" className="mt-1 text-xs text-block">{failed.message}</p>}
      </li>
    );
  }

  const primary = rows.filter((p) => (p.active && p.configured) || p.mode === 'manual');
  const others = rows.filter((p) => !primary.includes(p));
  return (
    <div className="@container mt-4 border-t border-sidebar-border/70 pt-3">
      <h3 className="text-[13px] font-medium text-fg">T3 Code usage</h3>
      <p className="mt-1 text-xs text-fg-muted">
        Automatic matching requires a unique account identity. Manual assignments apply to the profile’s entire usage history.
      </p>
      <ul className="mt-1 divide-y divide-sidebar-border/70">{primary.map(row)}</ul>
      {others.length > 0 && (
        <details className="mt-3 text-xs text-fg-muted">
          <summary className="cursor-pointer hover:text-fg">Legacy and inactive profiles ({others.length})</summary>
          <ul className="mt-1 divide-y divide-sidebar-border/70">{others.map(row)}</ul>
        </details>
      )}
    </div>
  );
}
