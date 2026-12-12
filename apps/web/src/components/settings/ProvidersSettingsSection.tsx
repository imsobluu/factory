import {
  AlertCircle,
  Check,
  ChevronDown,
  ChevronRight,
  Copy,
  ExternalLink,
  Eye,
  EyeOff,
  KeyRound,
  LogIn,
  Plus,
  RefreshCw,
  RotateCw,
  Smartphone,
  Trash2,
  X,
} from 'lucide-react';
import { useCallback, useEffect, useEffectEvent, useId, useRef, useState } from 'react';
import type { FormEvent } from 'react';
import { ApiError, type FactoryClient } from '../../api/client';
import { useFactory } from '../../store/FactoryContext';
import type {
  AgentCli,
  ConnectApiKeyPayload,
  ProviderAuthFlowSnapshot,
  ProviderAuthFlowStatus,
  ProviderAuthMethod,
  ProviderInstanceStatus,
  ProviderInstanceSummary,
  StartProviderAuthRequest,
} from '../../types/factory';
import { providerName } from '../../lib/providerAppearance';
import { ProviderIcon } from '../ProviderIcon';
import { ProviderAccountIcon } from '../ProviderAccountIcon';
import { ProviderAppearance } from './ProviderAppearance';
import { UsageProfiles, useUsageProfiles } from './UsageProfiles';

interface ProviderMeta {
  readonly id: AgentCli;
  readonly name: string;
  readonly vendor: string;
  readonly signInLabel: string;
  readonly defaultOAuthMethod: ProviderAuthMethod;
  readonly supportsDeviceCode: boolean;
  readonly labelPlaceholder: string;
  readonly keyPlaceholder: string;
  readonly baseUrlPlaceholder: string;
}

const PROVIDERS: readonly ProviderMeta[] = [
  {
    id: 'codex',
    name: 'Codex',
    vendor: 'OpenAI',
    signInLabel: 'Sign in with ChatGPT',
    defaultOAuthMethod: 'oauth_pkce',
    supportsDeviceCode: true,
    labelPlaceholder: 'OpenAI Production',
    keyPlaceholder: 'Paste OpenAI API key',
    baseUrlPlaceholder: 'https://api.openai.com/v1',
  },
  {
    id: 'claude',
    name: 'Claude',
    vendor: 'Anthropic',
    signInLabel: 'Sign in with Claude',
    defaultOAuthMethod: 'oauth_code_paste',
    supportsDeviceCode: false,
    labelPlaceholder: 'Anthropic Production',
    keyPlaceholder: 'Paste Anthropic API key',
    baseUrlPlaceholder: 'https://api.anthropic.com',
  },
  {
    id: 'antigravity',
    name: 'Antigravity',
    vendor: 'Google Gemini',
    signInLabel: 'Sign in with Google',
    defaultOAuthMethod: 'oauth_pkce',
    supportsDeviceCode: false,
    labelPlaceholder: 'Gemini Production',
    keyPlaceholder: 'Paste Google Gemini API key',
    baseUrlPlaceholder: 'https://generativelanguage.googleapis.com',
  },
];

function errorMessage(reason: unknown): string {
  return reason instanceof Error ? reason.message : String(reason);
}

function validateCustomBaseUrl(raw: string): string | null {
  const trimmed = raw.trim();
  if (!trimmed) return null;
  try {
    const parsed = new URL(trimmed);
    if ((parsed.protocol !== 'http:' && parsed.protocol !== 'https:') || parsed.username || parsed.password) {
      return 'Custom Base URL must be an http(s) URL without embedded credentials.';
    }
    return null;
  } catch {
    return 'Enter a valid absolute http(s) URL.';
  }
}

/**
 * Strictly validate an OAuth authorization or verification URL before rendering `<a href>`
 * or invoking `window.open`. Allows only `https://`, `http://localhost`, and `http://127.0.0.1`
 * without embedded credentials.
 */
export function safeOAuthUrl(raw: unknown): string | null {
  if (typeof raw !== 'string') return null;
  const trimmed = raw.trim();
  if (!trimmed || /[\u0000-\u001f\u007f\\]/.test(trimmed)) return null;
  try {
    const parsed = new URL(trimmed);
    if (parsed.username || parsed.password) return null;
    if (parsed.protocol === 'https:') return parsed.href;
    if (
      parsed.protocol === 'http:' &&
      (parsed.hostname === 'localhost' || parsed.hostname === '127.0.0.1')
    ) {
      return parsed.href;
    }
    return null;
  } catch {
    return null;
  }
}

function isLoopbackHost(hostname: string): boolean {
  const lower = hostname.trim().toLowerCase();
  return lower === 'localhost' || lower === '127.0.0.1' || lower === '[::1]' || lower === '::1';
}

/**
 * Determine whether the UI is communicating with a local loopback Coordinator
 * (`localhost`, `127.0.0.1`, or `[::1]`) vs a remote Coordinator.
 * Defaults to `true` during SSR when `coordinatorBaseUrl` is unset for deterministic rendering.
 */
export function isLocalCoordinatorUrl(coordinatorBaseUrl?: string | null): boolean {
  const trimmed = coordinatorBaseUrl?.trim() ?? '';
  if (trimmed) {
    try {
      const parsed = new URL(trimmed);
      return isLoopbackHost(parsed.hostname);
    } catch {
      return false;
    }
  }
  if (typeof window === 'undefined') return true;
  const host = window.location?.hostname;
  if (!host) return true;
  return isLoopbackHost(host);
}

function browserCallbackBaseUrl(coordinatorBaseUrl?: string | null): string | undefined {
  const trimmed = coordinatorBaseUrl?.trim() ?? '';
  if (trimmed) {
    try {
      const parsed = new URL(trimmed);
      if (parsed.protocol === 'http:' || parsed.protocol === 'https:') {
        return parsed.origin;
      }
    } catch {
      // Fall through to window.location.origin.
    }
  }
  if (typeof window === 'undefined') return undefined;
  const origin = window.location?.origin;
  if (typeof origin !== 'string' || !/^https?:\/\//i.test(origin)) return undefined;
  return origin;
}

export type ProviderHealthSeverity = 'error' | 'expired' | null;

export function providerHealthSeverity(
  providers: readonly ProviderInstanceSummary[],
): ProviderHealthSeverity {
  let hasExpired = false;
  for (const item of providers) {
    if (item.status === 'error') return 'error';
    if (item.status === 'expired') hasExpired = true;
  }
  return hasExpired ? 'expired' : null;
}

export function formatProviderStatus(
  status: ProviderInstanceStatus,
  cooldownRemainingSec?: number | null,
): { label: string; dotCls: string; textCls: string } {
  switch (status) {
    case 'connected':
      return { label: 'Connected', dotCls: 'dot-pass', textCls: 'text-pass' };
    case 'cooldown': {
      const mins =
        typeof cooldownRemainingSec === 'number' && Number.isFinite(cooldownRemainingSec) && cooldownRemainingSec > 0
          ? Math.max(1, Math.ceil(cooldownRemainingSec / 60))
          : null;
      return {
        label: mins !== null ? `Cooldown ${mins}m` : 'Cooldown',
        dotCls: 'dot-queued',
        textCls: 'text-queued',
      };
    }
    case 'expired':
      return { label: 'Expired', dotCls: 'dot-queued', textCls: 'text-queued' };
    case 'error':
      return { label: 'Error', dotCls: 'dot-block', textCls: 'text-block' };
    case 'disabled':
      return { label: 'Disabled', dotCls: 'dot-muted', textCls: 'text-fg-muted' };
  }
}

export function formatAuthFlowStatus(status: ProviderAuthFlowStatus): {
  label: string;
  dotCls: string;
  badgeCls: string;
  pending: boolean;
} {
  switch (status) {
    case 'pending_browser':
      return {
        label: 'Waiting for browser sign-in',
        dotCls: 'dot-running',
        badgeCls: 'badge-running',
        pending: true,
      };
    case 'pending_device_code':
      return {
        label: 'Waiting for device approval',
        dotCls: 'dot-running',
        badgeCls: 'badge-running',
        pending: true,
      };
    case 'pending_code_paste':
      return {
        label: 'Paste authorization code',
        dotCls: 'dot-queued',
        badgeCls: 'badge-queued',
        pending: true,
      };
    case 'completed':
      return {
        label: 'Connected',
        dotCls: 'dot-pass',
        badgeCls: 'badge-pass',
        pending: false,
      };
    case 'expired':
      return {
        label: 'Expired',
        dotCls: 'dot-queued',
        badgeCls: 'badge-queued',
        pending: false,
      };
    case 'failed':
      return {
        label: 'Failed',
        dotCls: 'dot-block',
        badgeCls: 'badge-block',
        pending: false,
      };
  }
}

interface RowNotice {
  readonly ok: boolean;
  readonly message: string;
}

interface ActiveFlowEntry {
  readonly flow: ProviderAuthFlowSnapshot;
  readonly reconnectInstanceId?: string;
  readonly reconnectLabel?: string;
}

export interface ProvidersSettingsSectionProps {
  readonly initialProviders?: readonly ProviderInstanceSummary[];
  readonly initialActiveFlows?: Partial<Record<AgentCli, ProviderAuthFlowSnapshot>>;
}

export function ProvidersSettingsSection({
  initialProviders,
  initialActiveFlows,
}: ProvidersSettingsSectionProps = {}) {
  const {
    configEditorClient: client,
    authRequired,
    providers: contextProviders,
    syncProviders,
    refreshProviders,
  } = useFactory();
  const [seed, setSeed] = useState(initialProviders);
  const providers = seed ?? contextProviders;
  const usageProfiles = useUsageProfiles(providers);
  const [loading, setLoading] = useState(false);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [reloadTick, setReloadTick] = useState(0);

  const [openDrawer, setOpenDrawer] = useState<AgentCli | null>(null);
  const [activeFlows, setActiveFlows] = useState<Partial<Record<AgentCli, ActiveFlowEntry>>>(() => {
    if (!initialActiveFlows) return {};
    const entries: Partial<Record<AgentCli, ActiveFlowEntry>> = {};
    for (const key of ['codex', 'claude', 'antigravity'] as const) {
      const flow = initialActiveFlows[key];
      if (flow) entries[key] = { flow };
    }
    return entries;
  });
  const [startingFlowKey, setStartingFlowKey] = useState<string | null>(null);
  const [cardError, setCardError] = useState<Partial<Record<AgentCli, string>>>({});
  const [cardSuccess, setCardSuccess] = useState<Partial<Record<AgentCli, string>>>({});
  const [testingId, setTestingId] = useState<string | null>(null);
  const [togglingId, setTogglingId] = useState<string | null>(null);
  const [deletingId, setDeletingId] = useState<string | null>(null);
  const [confirmDeleteId, setConfirmDeleteId] = useState<string | null>(null);
  const [rowNotices, setRowNotices] = useState<Record<string, RowNotice>>({});
  const isLocalCoordinator = isLocalCoordinatorUrl(client?.baseUrl);

  useEffect(() => {
    if (!client) return;
    const controller = new AbortController();
    setLoading(true);
    setLoadError(null);
    void client
      .providers(controller.signal)
      .then((res) => {
        if (controller.signal.aborted) return;
        const list = Array.isArray(res.providers) ? res.providers : [];
        setSeed(undefined);
        syncProviders(list);
        setLoading(false);
      })
      .catch((reason) => {
        if (controller.signal.aborted) return;
        setLoadError(errorMessage(reason));
        setLoading(false);
      });
    return () => controller.abort();
  }, [client, reloadTick, syncProviders]);

  const upsertInstance = useCallback(
    (updated: ProviderInstanceSummary) => {
      syncProviders((prev) => prev.some((item) => item.id === updated.id)
        ? prev.map((item) => item.id === updated.id ? updated : item)
        : [...prev, updated]);
    },
    [syncProviders],
  );

  const handleFlowUpdate = useCallback(
    (provider: AgentCli, nextFlow: ProviderAuthFlowSnapshot, reconnectLabel?: string) => {
      if (nextFlow.status === 'completed') {
        setActiveFlows((prev) => {
          const { [provider]: _removed, ...rest } = prev;
          return rest;
        });
        setCardError((prev) => ({ ...prev, [provider]: undefined }));
        if (nextFlow.instance) {
          upsertInstance(nextFlow.instance);
        }
        setReloadTick((n) => n + 1);
        refreshProviders();
        const label = nextFlow.instance ? providerName(nextFlow.instance) : reconnectLabel || provider;
        setCardSuccess((prev) => ({
          ...prev,
          [provider]: reconnectLabel
            ? `Reconnected "${label}" via OAuth.`
            : `Connected "${label}" via OAuth.`,
        }));
        return;
      }

      setActiveFlows((prev) => ({
        ...prev,
        [provider]: {
          ...prev[provider],
          flow: nextFlow,
        },
      }));
    },
    [refreshProviders, upsertInstance],
  );

  async function handleStartOAuth(
    meta: ProviderMeta,
    method: ProviderAuthMethod,
    reconnect?: ProviderInstanceSummary,
  ) {
    if (!client || startingFlowKey) return;
    const flowKey = reconnect ? `reconnect:${reconnect.id}:${method}` : `${meta.id}:${method}`;
    setStartingFlowKey(flowKey);
    setCardError((prev) => ({ ...prev, [meta.id]: undefined }));
    setCardSuccess((prev) => ({ ...prev, [meta.id]: undefined }));
    if (openDrawer === meta.id) setOpenDrawer(null);

    const callbackBase = method === 'oauth_pkce' ? browserCallbackBaseUrl(client.baseUrl) : undefined;
    const payload: StartProviderAuthRequest = {
      provider: meta.id,
      method,
      ...(reconnect ? { reconnect_instance_id: reconnect.id, label: reconnect.label } : {}),
      ...(callbackBase ? { callback_base_url: callbackBase } : {}),
    };

    try {
      const flow = await client.startProviderAuth(payload);
      if (flow.status === 'completed') {
        handleFlowUpdate(meta.id, flow, reconnect?.label);
        return;
      }
      setActiveFlows((prev) => ({
        ...prev,
        [meta.id]: {
          flow,
          reconnectInstanceId: reconnect?.id,
          reconnectLabel: reconnect && providerName(reconnect),
        },
      }));
      if (flow.status === 'pending_browser' || flow.status === 'pending_code_paste') {
        const safeUrl = safeOAuthUrl(flow.auth_url);
        if (safeUrl && typeof window !== 'undefined') {
          window.open(safeUrl, '_blank', 'noopener,noreferrer');
        }
      }
    } catch (reason) {
      setCardError((prev) => ({ ...prev, [meta.id]: errorMessage(reason) }));
    } finally {
      setStartingFlowKey(null);
    }
  }

  function handleDismissFlow(provider: AgentCli) {
    setActiveFlows((prev) => {
      const { [provider]: _removed, ...rest } = prev;
      return rest;
    });
  }

  async function handleTest(inst: ProviderInstanceSummary) {
    if (!client || testingId) return;
    setTestingId(inst.id);
    setRowNotices((prev) => {
      const { [inst.id]: _ignored, ...rest } = prev;
      return rest;
    });
    try {
      const res = await client.testProvider(inst.id);
      if (res.provider) upsertInstance(res.provider);
      setRowNotices((prev) => ({
        ...prev,
        [inst.id]: {
          ok: res.ok,
          message: res.message || (res.ok ? 'Credentials verified.' : 'Verification failed.'),
        },
      }));
    } catch (reason) {
      setRowNotices((prev) => ({
        ...prev,
        [inst.id]: { ok: false, message: errorMessage(reason) },
      }));
    } finally {
      setTestingId(null);
    }
  }

  async function handleToggleEnabled(inst: ProviderInstanceSummary) {
    if (!client || togglingId) return;
    setTogglingId(inst.id);
    try {
      const res = await client.updateProvider(inst.id, { enabled: !inst.enabled });
      if (res.provider) upsertInstance(res.provider);
    } catch (reason) {
      setRowNotices((prev) => ({
        ...prev,
        [inst.id]: { ok: false, message: errorMessage(reason) },
      }));
    } finally {
      setTogglingId(null);
    }
  }

  async function handleDelete(inst: ProviderInstanceSummary) {
    if (!client || deletingId) return;
    setDeletingId(inst.id);
    try {
      await client.deleteProvider(inst.id);
      syncProviders((prev) => prev.filter((item) => item.id !== inst.id));
      setConfirmDeleteId(null);
      setRowNotices((prev) => {
        const { [inst.id]: _ignored, ...rest } = prev;
        return rest;
      });
    } catch (reason) {
      setRowNotices((prev) => ({
        ...prev,
        [inst.id]: { ok: false, message: errorMessage(reason) },
      }));
    } finally {
      setDeletingId(null);
    }
  }

  return (
    <div data-testid="settings-providers-section" className="space-y-4">
      {loadError && (
        <div
          role="alert"
          className="flex flex-wrap items-center justify-between gap-3 rounded-xl border border-[var(--status-block-border)] bg-[var(--status-block-bg)] px-4 py-3 text-xs text-block"
        >
          <span className="flex items-center gap-2">
            <AlertCircle size={14} className="shrink-0" aria-hidden="true" />
            <span>
              {authRequired
                ? 'Coordinator authentication is required to manage provider accounts.'
                : `Unable to load connected providers: ${loadError}`}
            </span>
          </span>
          <button
            type="button"
            onClick={() => setReloadTick((n) => n + 1)}
            className="inline-flex h-7 shrink-0 cursor-pointer items-center gap-1.5 rounded-lg border border-[var(--status-block-border)] bg-surface px-2.5 text-[11.5px] font-medium text-fg transition-colors hover:bg-hover"
          >
            <RotateCw size={11} aria-hidden="true" />
            Retry
          </button>
        </div>
      )}

      {!loadError && usageProfiles.loadError && (
        <p role="status" className="flex flex-wrap items-center gap-2 text-xs text-fg-muted">
          {usageProfiles.loadError}
          <button type="button" className="font-medium text-fg hover:underline" onClick={usageProfiles.retry}>Retry</button>
        </p>
      )}
      {PROVIDERS.map((meta) => {
        const instances = providers.filter((item) => item.provider === meta.id);
        const connectedCount = instances.filter((item) => item.status === 'connected').length;
        const isDrawerOpen = openDrawer === meta.id;
        const activeFlowEntry = activeFlows[meta.id];
        const successBanner = cardSuccess[meta.id];
        const errorBanner = cardError[meta.id];
        const primaryOAuthMethod: ProviderAuthMethod =
          meta.id === 'codex' && !isLocalCoordinator ? 'oauth_device_code' : meta.defaultOAuthMethod;
        const secondaryOAuthMethod: ProviderAuthMethod | null = meta.supportsDeviceCode
          ? isLocalCoordinator
            ? 'oauth_device_code'
            : 'oauth_pkce'
          : null;
        const secondaryLabel =
          secondaryOAuthMethod === 'oauth_pkce' ? 'Browser sign-in (paste URL)' : 'Device code';
        const reconnectMethods = secondaryOAuthMethod === 'oauth_device_code'
          ? [primaryOAuthMethod, secondaryOAuthMethod]
          : [primaryOAuthMethod];
        const startingPrimary = startingFlowKey === `${meta.id}:${primaryOAuthMethod}`;
        const startingSecondary =
          secondaryOAuthMethod !== null && startingFlowKey === `${meta.id}:${secondaryOAuthMethod}`;
        const isStartingAny = Boolean(startingFlowKey);

        return (
          <section
            key={meta.id}
            data-testid={`provider-card-${meta.id}`}
            className="rounded-xl border border-sidebar-border bg-surface p-5"
          >
            <div className="flex flex-wrap items-center justify-between gap-3">
              <div className="flex min-w-0 items-center gap-3">
                <div className="grid size-8 shrink-0 place-items-center rounded-lg border border-sidebar-border bg-input">
                  <ProviderIcon provider={meta.id} className="size-4" />
                </div>
                <div className="min-w-0">
                  <div className="flex flex-wrap items-center gap-2">
                    <h2 className="text-sm font-semibold tracking-tight text-fg">{meta.name}</h2>
                    <span className="text-xs text-fg-muted">{meta.vendor}</span>
                    <span
                      className={`badge ${connectedCount > 0 ? 'badge-pass' : 'badge-neutral'}`}
                      aria-label={`${connectedCount} connected ${meta.name} accounts`}
                    >
                      {instances.length > connectedCount
                        ? `${connectedCount} / ${instances.length} connected`
                        : `${connectedCount} connected`}
                    </span>
                  </div>
                </div>
              </div>

              <div className="flex flex-wrap items-center gap-1.5">
                <button
                  type="button"
                  data-oauth-method={primaryOAuthMethod}
                  disabled={isStartingAny}
                  onClick={() => void handleStartOAuth(meta, primaryOAuthMethod)}
                  className="inline-flex h-8 shrink-0 cursor-pointer items-center gap-1.5 rounded-lg bg-accent px-3 text-xs font-medium text-accent-fg transition-opacity hover:opacity-90 disabled:cursor-not-allowed disabled:opacity-45"
                >
                  {startingPrimary ? (
                    <RotateCw size={12} aria-hidden="true" className="animate-spin [animation-duration:700ms]" />
                  ) : (
                    <LogIn size={12} aria-hidden="true" />
                  )}
                  {startingPrimary ? 'Starting…' : meta.signInLabel}
                </button>

                {secondaryOAuthMethod !== null && (
                  <button
                    type="button"
                    data-oauth-method={secondaryOAuthMethod}
                    disabled={isStartingAny}
                    onClick={() => void handleStartOAuth(meta, secondaryOAuthMethod)}
                    className="inline-flex h-8 shrink-0 cursor-pointer items-center gap-1.5 rounded-lg border border-sidebar-border bg-input px-2.5 text-xs font-medium text-fg-secondary transition-colors hover:border-line hover:bg-hover hover:text-fg disabled:cursor-not-allowed disabled:opacity-45"
                  >
                    {startingSecondary ? (
                      <RotateCw size={12} aria-hidden="true" className="animate-spin [animation-duration:700ms]" />
                    ) : secondaryOAuthMethod === 'oauth_pkce' ? (
                      <ExternalLink size={12} aria-hidden="true" />
                    ) : (
                      <Smartphone size={12} aria-hidden="true" />
                    )}
                    {startingSecondary ? 'Starting…' : secondaryLabel}
                  </button>
                )}

                <button
                  type="button"
                  aria-expanded={isDrawerOpen}
                  onClick={() => {
                    setOpenDrawer((current) => (current === meta.id ? null : meta.id));
                    setCardSuccess((prev) => ({ ...prev, [meta.id]: undefined }));
                    setCardError((prev) => ({ ...prev, [meta.id]: undefined }));
                  }}
                  className="inline-flex h-8 shrink-0 cursor-pointer items-center gap-1.5 rounded-lg border border-sidebar-border bg-input px-2.5 text-xs font-medium text-fg-secondary transition-colors hover:border-line hover:bg-hover hover:text-fg"
                >
                  {isDrawerOpen ? (
                    <KeyRound size={12} aria-hidden="true" />
                  ) : (
                    <Plus size={13} aria-hidden="true" />
                  )}
                  Connect API Key
                </button>
              </div>
            </div>

            {successBanner && (
              <div
                role="status"
                className="mt-3 flex items-center gap-1.5 rounded-lg border border-[var(--status-pass-border)] bg-[var(--status-pass-bg)] px-3 py-2 text-xs text-pass"
              >
                <Check size={13} className="shrink-0" aria-hidden="true" />
                <span>{successBanner}</span>
              </div>
            )}

            {errorBanner && (
              <div
                role="alert"
                className="mt-3 flex items-start justify-between gap-2 rounded-lg border border-[var(--status-block-border)] bg-[var(--status-block-bg)] px-3 py-2 text-xs text-block"
              >
                <span className="flex items-start gap-1.5">
                  <AlertCircle size={13} className="mt-0.5 shrink-0" aria-hidden="true" />
                  <span className="break-words">{errorBanner}</span>
                </span>
                <button
                  type="button"
                  aria-label="Dismiss error"
                  onClick={() => setCardError((prev) => ({ ...prev, [meta.id]: undefined }))}
                  className="shrink-0 cursor-pointer rounded p-0.5 text-block/80 hover:text-block"
                >
                  <X size={12} aria-hidden="true" />
                </button>
              </div>
            )}

            {activeFlowEntry && (
              <ProviderAuthFlowPanel
                key={activeFlowEntry.flow.flow_id}
                meta={meta}
                flow={activeFlowEntry.flow}
                reconnectLabel={activeFlowEntry.reconnectLabel}
                client={client}
                onFlowUpdate={(next) => handleFlowUpdate(meta.id, next, activeFlowEntry.reconnectLabel)}
                onCancel={() => handleDismissFlow(meta.id)}
              />
            )}

            {isDrawerOpen && (
              <ConnectApiKeyForm
                meta={meta}
                onCancel={() => setOpenDrawer(null)}
                onSubmit={async (payload) => {
                  if (!client) throw new Error('Coordinator client is unavailable.');
                  const res = await client.connectProviderApiKey(payload);
                  upsertInstance(res.provider);
                  setOpenDrawer(null);
                  setCardSuccess((prev) => ({
                    ...prev,
                    [meta.id]: `Connected "${res.provider.label}" and verified credentials.`,
                  }));
                }}
              />
            )}

            <div className="mt-4 border-t border-sidebar-border/70 pt-3">
              {instances.length === 0 ? (
                <p className="text-xs text-fg-muted">
                  {loading
                    ? `Loading ${meta.name} accounts…`
                    : `No ${meta.name} accounts connected yet. Sign in with OAuth or connect an API key to share across fleet workers.`}
                </p>
              ) : (
                <ul className="divide-y divide-sidebar-border/70">
                  {instances.map((inst) => {
                    const statusInfo = formatProviderStatus(inst.status, inst.cooldown_remaining_sec);
                    const name = providerName(inst);
                    const identity = inst.display_identity || inst.account_fingerprint;
                    const isTesting = testingId === inst.id;
                    const isToggling = togglingId === inst.id;
                    const isDeleting = deletingId === inst.id;
                    const isConfirmingDelete = confirmDeleteId === inst.id;
                    const needsReconnect =
                      inst.auth_kind === 'oauth' &&
                      (inst.status === 'expired' || inst.status === 'error');
                    const notice = rowNotices[inst.id];

                    return (
                      <li
                        key={inst.id}
                        data-testid={`provider-instance-${inst.id}`}
                        className="py-3 first:pt-0 last:pb-0"
                      >
                        <div className="flex flex-wrap items-start justify-between gap-3">
                          <div className="min-w-0 flex-1 space-y-1">
                            <div className="flex flex-wrap items-center gap-2">
                              <span className="grid size-5 shrink-0 place-items-center">
                                <ProviderAccountIcon provider={inst.provider} name={name} accent={inst.accent_color} />
                              </span>
                              <span className="truncate text-[13px] font-medium text-fg">{name}</span>
                              <span className="badge badge-neutral">
                                {inst.auth_kind === 'oauth' ? 'OAuth' : 'API Key'}
                              </span>
                              <span className={`inline-flex items-center gap-1.5 text-xs ${statusInfo.textCls}`}>
                                <span className={`dot ${statusInfo.dotCls}`} aria-hidden="true" />
                                {statusInfo.label}
                              </span>
                            </div>

                            {identity && (
                              <p className="metric truncate text-[11.5px] text-fg-muted">{identity}</p>
                            )}

                            {inst.last_error && (
                              <p className="break-words text-[11.5px] text-block">{inst.last_error}</p>
                            )}

                            {notice && (
                              <p
                                role={notice.ok ? 'status' : 'alert'}
                                className={`flex items-center gap-1 text-[11.5px] ${
                                  notice.ok ? 'text-pass' : 'text-block'
                                }`}
                              >
                                {notice.ok ? (
                                  <Check size={12} className="shrink-0" aria-hidden="true" />
                                ) : (
                                  <AlertCircle size={12} className="shrink-0" aria-hidden="true" />
                                )}
                                <span>{notice.message}</span>
                              </p>
                            )}
                          </div>

                          <div className="flex min-w-0 flex-wrap items-center gap-1.5">
                            {inst.auth_kind === 'oauth' && reconnectMethods.map((method) => {
                              const isReconnecting = startingFlowKey === `reconnect:${inst.id}:${method}`;
                              const label = method === 'oauth_device_code' ? 'Reconnect with device code' : 'Reconnect';
                              return (
                                <button
                                  key={method}
                                  type="button"
                                  data-oauth-method={method}
                                  aria-label={`${label} · ${name}`}
                                  disabled={isStartingAny || isDeleting}
                                  onClick={() => void handleStartOAuth(meta, method, inst)}
                                  className={`inline-flex h-7 cursor-pointer items-center gap-1.5 rounded-lg border px-2.5 text-xs font-medium transition-colors disabled:cursor-not-allowed disabled:opacity-45 ${
                                    needsReconnect
                                      ? inst.status === 'error'
                                        ? 'border-[var(--status-block-border)] bg-[var(--status-block-bg)] text-block hover:brightness-110'
                                        : 'border-[var(--status-queued-border)] bg-[var(--status-queued-bg)] text-queued hover:brightness-110'
                                      : 'border-sidebar-border bg-input text-fg-secondary hover:border-line hover:bg-hover hover:text-fg'
                                  }`}
                                >
                                  <RefreshCw
                                    size={11}
                                    aria-hidden="true"
                                    className={isReconnecting ? 'animate-spin [animation-duration:700ms]' : ''}
                                  />
                                  {isReconnecting ? 'Reconnecting…' : label}
                                </button>
                              );
                            })}

                            <button
                              type="button"
                              disabled={isTesting || isDeleting}
                              onClick={() => void handleTest(inst)}
                              className="inline-flex h-7 cursor-pointer items-center gap-1.5 rounded-lg border border-sidebar-border bg-input px-2.5 text-xs font-medium text-fg-secondary transition-colors hover:border-line hover:bg-hover hover:text-fg disabled:cursor-not-allowed disabled:opacity-45"
                            >
                              <RotateCw
                                size={11}
                                aria-hidden="true"
                                className={isTesting ? 'animate-spin [animation-duration:700ms]' : ''}
                              />
                              {isTesting ? 'Testing…' : 'Test'}
                            </button>

                            <button
                              type="button"
                              role="switch"
                              aria-checked={inst.enabled}
                              disabled={isToggling || isDeleting}
                              onClick={() => void handleToggleEnabled(inst)}
                              className="inline-flex h-7 cursor-pointer items-center rounded-lg border border-sidebar-border px-2.5 text-xs font-medium text-fg-secondary transition-colors hover:border-line hover:bg-hover hover:text-fg disabled:cursor-not-allowed disabled:opacity-45"
                            >
                              {isToggling ? 'Saving…' : inst.enabled ? 'Disable' : 'Enable'}
                            </button>

                            {isConfirmingDelete ? (
                              <div className="inline-flex items-center gap-1">
                                <button
                                  type="button"
                                  disabled={isDeleting}
                                  onClick={() => void handleDelete(inst)}
                                  className="inline-flex h-7 cursor-pointer items-center rounded-lg border border-[var(--status-block-border)] bg-[var(--status-block-bg)] px-2.5 text-xs font-medium text-block transition-opacity hover:opacity-90 disabled:cursor-not-allowed disabled:opacity-45"
                                >
                                  {isDeleting ? 'Removing…' : 'Confirm'}
                                </button>
                                <button
                                  type="button"
                                  disabled={isDeleting}
                                  onClick={() => setConfirmDeleteId(null)}
                                  className="inline-flex h-7 cursor-pointer items-center rounded-lg border border-sidebar-border px-2 text-xs text-fg-muted transition-colors hover:bg-hover hover:text-fg"
                                >
                                  Cancel
                                </button>
                              </div>
                            ) : (
                              <button
                                type="button"
                                disabled={isDeleting}
                                onClick={() => setConfirmDeleteId(inst.id)}
                                className="inline-flex h-7 cursor-pointer items-center gap-1 rounded-lg border border-sidebar-border px-2.5 text-xs font-medium text-fg-muted transition-colors hover:border-[var(--status-block-border)] hover:bg-[var(--status-block-bg)] hover:text-block disabled:cursor-not-allowed disabled:opacity-45"
                              >
                                <Trash2 size={11} aria-hidden="true" />
                                Remove
                              </button>
                            )}
                          </div>
                        </div>
                        <ProviderAppearance
                          instance={inst}
                          placeholder={meta.name}
                          client={client}
                          disabled={isDeleting}
                          onSaved={(updated) => syncProviders((prev) => prev.map((item) =>
                            item.id === updated.id
                              ? { ...item, display_name: updated.display_name, accent_color: updated.accent_color }
                              : item))}
                        />
                      </li>
                    );
                  })}
                </ul>
              )}
            </div>
            <UsageProfiles provider={meta.id} instances={instances} {...usageProfiles} />
          </section>
        );
      })}
    </div>
  );
}

export interface ProviderAuthFlowPanelProps {
  readonly meta: Pick<ProviderMeta, 'id' | 'name' | 'vendor'>;
  readonly flow: ProviderAuthFlowSnapshot;
  readonly reconnectLabel?: string;
  readonly client: FactoryClient | null;
  readonly onFlowUpdate: (next: ProviderAuthFlowSnapshot) => void;
  readonly onCancel: () => void;
}

export function ProviderAuthFlowPanel({
  meta,
  flow,
  reconnectLabel,
  client,
  onFlowUpdate,
  onCancel,
}: ProviderAuthFlowPanelProps) {
  const inputId = useId();
  const pasteInputRef = useRef<HTMLInputElement | null>(null);
  const lastFocusedFlowKeyRef = useRef<string | null>(null);
  const sawPendingWithoutUrlRef = useRef<Set<string>>(new Set());
  const autoOpenedFlowUrlRef = useRef<Set<string>>(new Set());
  const [codeOrUrl, setCodeOrUrl] = useState('');
  const [submitting, setSubmitting] = useState(false);
  const [submitError, setSubmitError] = useState<string | null>(null);
  const [pollError, setPollError] = useState<string | null>(null);
  const [copiedCode, setCopiedCode] = useState(false);
  const copyTimerRef = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);

  const flowStatus = formatAuthFlowStatus(flow.status);
  const safeAuthHref = safeOAuthUrl(flow.auth_url);
  const safeVerificationHref = safeOAuthUrl(flow.verification_uri) ?? safeAuthHref;
  const isPreparingWorkerLink = flow.status === 'pending_browser' && !safeAuthHref;
  const isPollingStatus = flow.status === 'pending_browser' || flow.status === 'pending_device_code';
  const showPasteInput = flow.status === 'pending_code_paste' || flow.status === 'pending_browser';
  const pollIntervalSec =
    typeof flow.poll_interval_sec === 'number' && Number.isFinite(flow.poll_interval_sec) && flow.poll_interval_sec > 0
      ? Math.max(1, Math.round(flow.poll_interval_sec))
      : 3;
  const pollIntervalMs = isPreparingWorkerLink ? 1500 : pollIntervalSec * 1000;

  useEffect(() => () => clearTimeout(copyTimerRef.current), []);

  useEffect(() => {
    if (flow.status !== 'pending_code_paste') return;
    const focusKey = `${flow.flow_id}:${flow.status}`;
    if (lastFocusedFlowKeyRef.current === focusKey) return;
    lastFocusedFlowKeyRef.current = focusKey;
    pasteInputRef.current?.focus();
  }, [flow.flow_id, flow.status]);

  useEffect(() => {
    if (!safeAuthHref) {
      if (flow.status === 'pending_browser') {
        sawPendingWithoutUrlRef.current.add(flow.flow_id);
      }
      return;
    }
    if (
      (flow.status === 'pending_browser' || flow.status === 'pending_code_paste') &&
      sawPendingWithoutUrlRef.current.has(flow.flow_id)
    ) {
      const openKey = `${flow.flow_id}:${safeAuthHref}`;
      if (!autoOpenedFlowUrlRef.current.has(openKey)) {
        autoOpenedFlowUrlRef.current.add(openKey);
        if (typeof window !== 'undefined' && typeof window.open === 'function') {
          window.open(safeAuthHref, '_blank', 'noopener,noreferrer');
        }
      }
    }
  }, [flow.flow_id, flow.status, safeAuthHref]);

  // Fleet heartbeats rerender the parent with a fresh callback. They must
  // neither restart the poll interval nor abort an exchange in progress.
  const reportPoll = useEffectEvent((next: ProviderAuthFlowSnapshot) => {
    setPollError(null);
    onFlowUpdate(next);
  });
  const reportPollError = useEffectEvent((reason: unknown) => {
    const status = reason instanceof ApiError ? reason.status : 0;
    if (status === 404 || status === 410 || Date.now() >= flow.expires_at * 1000) {
      onFlowUpdate({ ...flow, status: 'expired', error: 'This sign-in is no longer available. Start a new sign-in.' });
    } else if (status >= 400 && status < 500 && status !== 408 && status !== 429) {
      const error = status === 401 || status === 403
        ? 'Check your coordinator access, then start a new sign-in.'
        : 'The coordinator rejected this sign-in. Start a new sign-in.';
      onFlowUpdate({ ...flow, status: 'failed', error });
    } else {
      setPollError('Unable to check sign-in with the coordinator. Retrying automatically…');
    }
  });

  useEffect(() => {
    if (!client || !isPollingStatus) return;
    let active = true;
    let inFlight: AbortController | null = null;

    const tick = () => {
      if (!active || inFlight) return;
      const controller = new AbortController();
      inFlight = controller;
      // A successful device approval can involve two 20-second upstream calls.
      const timeout = setTimeout(() => controller.abort(), 45_000);
      void client
        .pollProviderAuth(flow.flow_id, controller.signal)
        .then((next) => {
          if (!active || controller.signal.aborted) return;
          reportPoll(next);
        })
        .catch((reason) => {
          if (active) reportPollError(reason);
        })
        .finally(() => {
          clearTimeout(timeout);
          if (inFlight === controller) inFlight = null;
        });
    };

    const timer = setInterval(tick, pollIntervalMs);
    return () => {
      active = false;
      clearInterval(timer);
      inFlight?.abort();
    };
  }, [client, flow.flow_id, isPollingStatus, pollIntervalMs]);

  async function handleCompleteSubmit(event: FormEvent) {
    event.preventDefault();
    const trimmed = codeOrUrl.trim();
    if (!client || !trimmed || submitting) return;
    setSubmitting(true);
    setSubmitError(null);
    try {
      const next = await client.completeProviderAuth(flow.flow_id, trimmed);
      setCodeOrUrl('');
      onFlowUpdate(next);
    } catch (reason) {
      setSubmitError(errorMessage(reason));
    } finally {
      setSubmitting(false);
    }
  }

  function handleCopyUserCode() {
    if (!flow.user_code) return;
    try {
      void navigator.clipboard?.writeText(flow.user_code);
      setCopiedCode(true);
      clearTimeout(copyTimerRef.current);
      copyTimerRef.current = setTimeout(() => setCopiedCode(false), 2000);
    } catch {
      // Ignore clipboard errors in restricted contexts.
    }
  }

  return (
    <div
      data-testid={`provider-auth-flow-${meta.id}`}
      data-flow-status={flow.status}
      className="mt-4 space-y-3 rounded-lg border border-sidebar-border bg-input/70 p-4"
    >
      <div className="flex flex-wrap items-center justify-between gap-2">
        <div className="flex flex-wrap items-center gap-2">
          <span className={`badge ${flowStatus.badgeCls}`}>
            {flowStatus.pending ? (
              <RotateCw size={10} aria-hidden="true" className="animate-spin [animation-duration:900ms]" />
            ) : (
              <span className={`dot ${flowStatus.dotCls}`} aria-hidden="true" />
            )}
            {flowStatus.label}
          </span>
          {reconnectLabel && (
            <span className="text-[11.5px] text-fg-muted">
              Reconnecting <span className="font-medium text-fg-secondary">{reconnectLabel}</span>
            </span>
          )}
        </div>

        <button
          type="button"
          onClick={onCancel}
          className="inline-flex h-7 shrink-0 cursor-pointer items-center gap-1 rounded-lg border border-sidebar-border px-2.5 text-xs font-medium text-fg-muted transition-colors hover:border-line hover:bg-hover hover:text-fg"
        >
          <X size={11} aria-hidden="true" />
          {flowStatus.pending ? 'Cancel flow' : 'Dismiss'}
        </button>
      </div>

      {flowStatus.pending && flow.instructions && (
        <p className="text-xs leading-relaxed text-fg-secondary">{flow.instructions}</p>
      )}
      {isPollingStatus && pollError && (
        <p role="status" className="text-xs text-queued">{pollError}</p>
      )}

      {flow.status === 'pending_device_code' && (
        <div className="space-y-2.5">
          {flow.user_code && (
            <div className="flex flex-wrap items-center justify-between gap-3 rounded-lg border border-sidebar-border bg-surface px-3.5 py-2.5">
              <div className="space-y-0.5">
                <span className="block text-[11px] font-medium text-fg-muted">One-time device code</span>
                <code
                  data-testid="device-user-code"
                  className="metric select-all text-base font-semibold tracking-[0.18em] text-fg"
                >
                  {flow.user_code}
                </code>
              </div>
              <button
                type="button"
                onClick={handleCopyUserCode}
                className="inline-flex h-7 shrink-0 cursor-pointer items-center gap-1.5 rounded-lg border border-sidebar-border bg-input px-2.5 text-xs font-medium text-fg-secondary transition-colors hover:border-line hover:bg-hover hover:text-fg"
              >
                {copiedCode ? (
                  <>
                    <Check size={12} className="text-pass" aria-hidden="true" />
                    Copied
                  </>
                ) : (
                  <>
                    <Copy size={12} aria-hidden="true" />
                    Copy
                  </>
                )}
              </button>
            </div>
          )}

          <div className="flex flex-wrap items-center justify-between gap-2">
            {safeVerificationHref && (
              <a
                href={safeVerificationHref}
                target="_blank"
                rel="noopener noreferrer"
                className="inline-flex h-8 shrink-0 items-center gap-1.5 rounded-lg bg-accent px-3 text-xs font-medium text-accent-fg transition-opacity hover:opacity-90"
              >
                <ExternalLink size={12} aria-hidden="true" />
                Open verification page
              </a>
            )}
            <span className="text-[11.5px] text-fg-muted">
              Checking authorization every {pollIntervalSec}s…
            </span>
          </div>
        </div>
      )}

      {isPreparingWorkerLink && (
        <div
          data-testid="oauth-worker-preparing"
          role="status"
          className="flex items-center gap-2 rounded-lg border border-sidebar-border bg-surface px-3 py-2 text-xs text-fg-secondary"
        >
          <RotateCw size={12} aria-hidden="true" className="shrink-0 animate-spin [animation-duration:900ms]" />
          <span>Preparing sign-in link via connected worker…</span>
        </div>
      )}

      {(flow.status === 'pending_browser' || flow.status === 'pending_code_paste') && !isPreparingWorkerLink && (
        <div className="flex flex-wrap items-center justify-between gap-2">
          {safeAuthHref && (
            <a
              data-testid="oauth-open-browser-link"
              href={safeAuthHref}
              target="_blank"
              rel="noopener noreferrer"
              className="inline-flex h-8 shrink-0 items-center gap-1.5 rounded-lg bg-accent px-3 text-xs font-medium text-accent-fg transition-opacity hover:opacity-90"
            >
              <ExternalLink size={12} aria-hidden="true" />
              Open browser
            </a>
          )}
          {flow.status === 'pending_browser' && (
            <span className="text-[11.5px] text-fg-muted">
              Listening for callback (polling every {pollIntervalSec}s)…
            </span>
          )}
        </div>
      )}

      {flow.status === 'pending_code_paste' && (
        <div
          data-testid="oauth-paste-steps"
          className="rounded-lg border border-[var(--status-queued-border)] bg-[var(--status-queued-bg)] px-3.5 py-2.5 text-xs text-fg-secondary"
        >
          <p className="mb-1.5 font-medium text-fg">Complete sign-in in 3 steps</p>
          <ol className="space-y-1 text-[11.5px] leading-relaxed">
            {meta.id === 'codex' ? (
              <>
                <li className="flex items-start gap-2">
                  <span className="metric shrink-0 font-semibold text-queued">1.</span>
                  <span>Sign in in the opened ChatGPT tab</span>
                </li>
                <li className="flex items-start gap-2">
                  <span className="metric shrink-0 font-semibold text-queued">2.</span>
                  <span>
                    Copy the{' '}
                    <code className="metric rounded bg-surface px-1 py-0.5 text-[11px] text-fg">
                      http://127.0.0.1:.../auth/callback?...
                    </code>{' '}
                    URL from your browser&apos;s address bar (seeing &ldquo;Unable to connect&rdquo; is expected on a remote Coordinator)
                  </span>
                </li>
                <li className="flex items-start gap-2">
                  <span className="metric shrink-0 font-semibold text-queued">3.</span>
                  <span>Paste that full URL below and click Complete sign-in</span>
                </li>
              </>
            ) : meta.id === 'claude' ? (
              <>
                <li className="flex items-start gap-2">
                  <span className="metric shrink-0 font-semibold text-queued">1.</span>
                  <span>Sign in in the opened Claude tab and authorize Factory</span>
                </li>
                <li className="flex items-start gap-2">
                  <span className="metric shrink-0 font-semibold text-queued">2.</span>
                  <span>Copy the one-time authorization code shown on claude.ai</span>
                </li>
                <li className="flex items-start gap-2">
                  <span className="metric shrink-0 font-semibold text-queued">3.</span>
                  <span>Paste that code below and click Complete sign-in</span>
                </li>
              </>
            ) : (
              <>
                <li className="flex items-start gap-2">
                  <span className="metric shrink-0 font-semibold text-queued">1.</span>
                  <span>Sign in with Google in the opened browser tab</span>
                </li>
                <li className="flex items-start gap-2">
                  <span className="metric shrink-0 font-semibold text-queued">2.</span>
                  <span>Copy the authorization code or redirected callback URL from your browser&apos;s address bar</span>
                </li>
                <li className="flex items-start gap-2">
                  <span className="metric shrink-0 font-semibold text-queued">3.</span>
                  <span>Paste it below and click Complete sign-in</span>
                </li>
              </>
            )}
          </ol>
        </div>
      )}

      {showPasteInput && (
        <form onSubmit={(event) => void handleCompleteSubmit(event)} className="space-y-2 border-t border-sidebar-border/70 pt-3">
          <label htmlFor={inputId} className="block text-xs font-medium text-fg-secondary">
            {flow.status === 'pending_code_paste'
              ? meta.id === 'codex'
                ? 'Paste redirected callback URL from browser address bar'
                : meta.id === 'claude'
                  ? 'Paste one-time code from claude.ai'
                  : 'Paste authorization code or landing URL'
              : 'Fallback: Paste authorization code or callback URL'}
          </label>
          <div className="flex flex-wrap gap-2">
            <input
              ref={pasteInputRef}
              id={inputId}
              type="text"
              value={codeOrUrl}
              disabled={submitting}
              onChange={(event) => {
                setCodeOrUrl(event.target.value);
                if (submitError) setSubmitError(null);
              }}
              placeholder={
                flow.status === 'pending_code_paste'
                  ? meta.id === 'codex'
                    ? 'http://127.0.0.1:.../auth/callback?code=...&state=...&client_id=oaiapp_...'
                    : meta.id === 'claude'
                      ? 'Paste one-time authorization code'
                      : 'Paste authorization code or https://antigravity.google/oauth-callback?...'
                  : 'Paste callback URL or authorization code'
              }
              autoComplete="off"
              spellCheck={false}
              className="metric h-8 min-w-[200px] flex-1 rounded-lg border border-sidebar-border bg-surface px-2.5 text-[12.5px] transition-colors hover:border-line focus:border-line-strong"
            />
            <button
              type="submit"
              disabled={submitting || !codeOrUrl.trim()}
              className="h-8 shrink-0 cursor-pointer rounded-lg bg-accent px-3 text-xs font-medium text-accent-fg transition-opacity hover:opacity-90 disabled:cursor-not-allowed disabled:opacity-35"
            >
              {submitting ? 'Completing…' : 'Complete sign-in'}
            </button>
          </div>
          {submitError && (
            <p role="alert" className="flex items-start gap-1.5 text-[11.5px] text-block">
              <AlertCircle size={12} className="mt-0.5 shrink-0" aria-hidden="true" />
              <span className="break-words">{submitError}</span>
            </p>
          )}
        </form>
      )}

      {(flow.status === 'failed' || flow.status === 'expired') && (
        <div
          role="alert"
          className="flex items-start gap-1.5 rounded-lg border border-[var(--status-block-border)] bg-[var(--status-block-bg)] px-3 py-2 text-xs text-block"
        >
          <AlertCircle size={13} className="mt-0.5 shrink-0" aria-hidden="true" />
          <span className="break-words">
            {flow.error ||
              (flow.status === 'expired'
                ? 'This authorization flow expired before completion. Start a new sign-in to try again.'
                : 'OAuth sign-in failed. Start a new sign-in to try again.')}
          </span>
        </div>
      )}
    </div>
  );
}

interface ConnectApiKeyFormProps {
  readonly meta: ProviderMeta;
  readonly onCancel: () => void;
  readonly onSubmit: (payload: ConnectApiKeyPayload) => Promise<void>;
}

function ConnectApiKeyForm({ meta, onCancel, onSubmit }: ConnectApiKeyFormProps) {
  const formId = useId();
  const [label, setLabel] = useState('');
  const [apiKey, setApiKey] = useState('');
  const [showKey, setShowKey] = useState(false);
  const [showAdvanced, setShowAdvanced] = useState(false);
  const [baseUrl, setBaseUrl] = useState('');
  const [submitting, setSubmitting] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const baseUrlError = showAdvanced ? validateCustomBaseUrl(baseUrl) : null;
  const canSubmit = !submitting && label.trim().length > 0 && apiKey.trim().length > 0 && !baseUrlError;

  async function handleSubmit(event: FormEvent) {
    event.preventDefault();
    if (!canSubmit) return;
    setSubmitting(true);
    setError(null);
    const trimmedBaseUrl = showAdvanced ? baseUrl.trim() : '';
    const payload: ConnectApiKeyPayload = {
      provider: meta.id,
      label: label.trim(),
      api_key: apiKey.trim(),
      validate: true,
      ...(trimmedBaseUrl ? { base_url: trimmedBaseUrl } : {}),
    };
    try {
      await onSubmit(payload);
      setApiKey('');
      setLabel('');
      setBaseUrl('');
    } catch (reason) {
      setError(errorMessage(reason));
    } finally {
      setSubmitting(false);
    }
  }

  return (
    <form
      data-testid={`connect-api-key-form-${meta.id}`}
      onSubmit={(event) => void handleSubmit(event)}
      className="mt-4 space-y-3 rounded-lg border border-sidebar-border bg-input/70 p-4"
    >
      <div className="space-y-1.5">
        <label htmlFor={`${formId}-label`} className="block text-xs font-medium text-fg-secondary">
          Label
        </label>
        <input
          id={`${formId}-label`}
          type="text"
          value={label}
          disabled={submitting}
          onChange={(event) => setLabel(event.target.value)}
          placeholder={meta.labelPlaceholder}
          autoComplete="off"
          className="h-8 w-full rounded-lg border border-sidebar-border bg-surface px-2.5 text-[12.5px] transition-colors hover:border-line focus:border-line-strong"
        />
      </div>

      <div className="space-y-1.5">
        <label htmlFor={`${formId}-key`} className="block text-xs font-medium text-fg-secondary">
          API Key
        </label>
        <div className="relative">
          <input
            id={`${formId}-key`}
            type={showKey ? 'text' : 'password'}
            value={apiKey}
            disabled={submitting}
            onChange={(event) => setApiKey(event.target.value)}
            placeholder={meta.keyPlaceholder}
            autoComplete="off"
            spellCheck={false}
            className="metric h-8 w-full rounded-lg border border-sidebar-border bg-surface pl-2.5 pr-8 text-[12.5px] transition-colors hover:border-line focus:border-line-strong"
          />
          <button
            type="button"
            onClick={() => setShowKey((value) => !value)}
            aria-label={showKey ? 'Hide API key' : 'Show API key'}
            aria-pressed={showKey}
            className="absolute right-1 top-1/2 grid size-6 -translate-y-1/2 cursor-pointer place-items-center rounded text-fg-muted hover:text-fg"
          >
            {showKey ? <EyeOff size={13} /> : <Eye size={13} />}
          </button>
        </div>
      </div>

      <div>
        <button
          type="button"
          aria-expanded={showAdvanced}
          onClick={() => setShowAdvanced((value) => !value)}
          className="inline-flex cursor-pointer items-center gap-1 text-xs text-fg-muted transition-colors hover:text-fg-secondary"
        >
          {showAdvanced ? (
            <ChevronDown size={13} aria-hidden="true" />
          ) : (
            <ChevronRight size={13} aria-hidden="true" />
          )}
          Custom Base URL (optional)
        </button>

        {showAdvanced && (
          <div className="mt-2 space-y-1">
            <label htmlFor={`${formId}-base-url`} className="sr-only">
              Custom Base URL
            </label>
            <input
              id={`${formId}-base-url`}
              type="url"
              inputMode="url"
              value={baseUrl}
              disabled={submitting}
              onChange={(event) => setBaseUrl(event.target.value)}
              placeholder={meta.baseUrlPlaceholder}
              autoComplete="off"
              spellCheck={false}
              aria-invalid={Boolean(baseUrlError) || undefined}
              className={`metric h-8 w-full rounded-lg border bg-surface px-2.5 text-[12.5px] transition-colors ${
                baseUrlError
                  ? 'border-[var(--status-block-border)]'
                  : 'border-sidebar-border hover:border-line focus:border-line-strong'
              }`}
            />
            {baseUrlError && <p className="text-[11.5px] text-block">{baseUrlError}</p>}
          </div>
        )}
      </div>

      {error && (
        <div
          role="alert"
          className="flex items-start gap-1.5 rounded-lg border border-[var(--status-block-border)] bg-[var(--status-block-bg)] px-3 py-2 text-xs text-block"
        >
          <AlertCircle size={13} className="mt-0.5 shrink-0" aria-hidden="true" />
          <span className="break-words">{error}</span>
        </div>
      )}

      <div className="flex items-center justify-end gap-2 pt-1">
        <button
          type="button"
          disabled={submitting}
          onClick={() => {
            setApiKey('');
            onCancel();
          }}
          className="h-8 shrink-0 cursor-pointer rounded-lg border border-sidebar-border px-3 text-xs font-medium text-fg-secondary transition-colors hover:border-line hover:bg-hover hover:text-fg disabled:cursor-not-allowed disabled:opacity-35"
        >
          Cancel
        </button>
        <button
          type="submit"
          disabled={!canSubmit}
          className="h-8 shrink-0 cursor-pointer rounded-lg bg-accent px-3 text-xs font-medium text-accent-fg transition-opacity hover:opacity-90 disabled:cursor-not-allowed disabled:opacity-35"
        >
          {submitting ? 'Verifying…' : 'Save & Verify'}
        </button>
      </div>
    </form>
  );
}
