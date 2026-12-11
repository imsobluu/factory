import {
  AlertCircle,
  Check,
  ChevronDown,
  ChevronRight,
  Eye,
  EyeOff,
  Info,
  Plus,
  RotateCw,
  Trash2,
} from 'lucide-react';
import { useEffect, useId, useState } from 'react';
import type { FormEvent } from 'react';
import { useFactory } from '../../store/FactoryContext';
import type {
  AgentCli,
  ConnectApiKeyPayload,
  ProviderInstanceStatus,
  ProviderInstanceSummary,
} from '../../types/factory';
import { ProviderIcon } from '../ProviderIcon';

interface ProviderMeta {
  readonly id: AgentCli;
  readonly name: string;
  readonly vendor: string;
  readonly labelPlaceholder: string;
  readonly keyPlaceholder: string;
  readonly baseUrlPlaceholder: string;
}

const PROVIDERS: readonly ProviderMeta[] = [
  {
    id: 'codex',
    name: 'Codex',
    vendor: 'OpenAI',
    labelPlaceholder: 'OpenAI Production',
    keyPlaceholder: 'Paste OpenAI API key',
    baseUrlPlaceholder: 'https://api.openai.com/v1',
  },
  {
    id: 'claude',
    name: 'Claude',
    vendor: 'Anthropic',
    labelPlaceholder: 'Anthropic Production',
    keyPlaceholder: 'Paste Anthropic API key',
    baseUrlPlaceholder: 'https://api.anthropic.com',
  },
  {
    id: 'antigravity',
    name: 'Antigravity',
    vendor: 'Google Gemini',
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

interface RowNotice {
  readonly ok: boolean;
  readonly message: string;
}

export interface ProvidersSettingsSectionProps {
  readonly initialProviders?: readonly ProviderInstanceSummary[];
}

export function ProvidersSettingsSection({ initialProviders }: ProvidersSettingsSectionProps = {}) {
  const { configEditorClient: client, authRequired } = useFactory();
  const [providers, setProviders] = useState<ProviderInstanceSummary[]>(() =>
    initialProviders ? [...initialProviders] : [],
  );
  const [loading, setLoading] = useState(false);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [reloadTick, setReloadTick] = useState(0);

  const [openDrawer, setOpenDrawer] = useState<AgentCli | null>(null);
  const [cardSuccess, setCardSuccess] = useState<Partial<Record<AgentCli, string>>>({});
  const [testingId, setTestingId] = useState<string | null>(null);
  const [togglingId, setTogglingId] = useState<string | null>(null);
  const [deletingId, setDeletingId] = useState<string | null>(null);
  const [confirmDeleteId, setConfirmDeleteId] = useState<string | null>(null);
  const [rowNotices, setRowNotices] = useState<Record<string, RowNotice>>({});

  useEffect(() => {
    if (!client) return;
    const controller = new AbortController();
    setLoading(true);
    setLoadError(null);
    void client
      .providers(controller.signal)
      .then((res) => {
        if (controller.signal.aborted) return;
        setProviders(Array.isArray(res.providers) ? res.providers : []);
        setLoading(false);
      })
      .catch((reason) => {
        if (controller.signal.aborted) return;
        setLoadError(errorMessage(reason));
        setLoading(false);
      });
    return () => controller.abort();
  }, [client, reloadTick]);

  function upsertInstance(updated: ProviderInstanceSummary) {
    setProviders((prev) => {
      const idx = prev.findIndex((item) => item.id === updated.id);
      if (idx === -1) return [...prev, updated];
      const next = [...prev];
      next[idx] = updated;
      return next;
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
      setProviders((prev) => prev.filter((item) => item.id !== inst.id));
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

      {PROVIDERS.map((meta) => {
        const instances = providers.filter((item) => item.provider === meta.id);
        const connectedCount = instances.filter((item) => item.status === 'connected').length;
        const isDrawerOpen = openDrawer === meta.id;
        const successBanner = cardSuccess[meta.id];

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

              <button
                type="button"
                aria-expanded={isDrawerOpen}
                onClick={() => {
                  setOpenDrawer((current) => (current === meta.id ? null : meta.id));
                  setCardSuccess((prev) => ({ ...prev, [meta.id]: undefined }));
                }}
                className="inline-flex h-8 shrink-0 cursor-pointer items-center gap-1.5 rounded-lg border border-sidebar-border bg-input px-3 text-xs font-medium text-fg-secondary transition-colors hover:border-line hover:bg-hover hover:text-fg"
              >
                <Plus size={13} aria-hidden="true" />
                Connect API Key
              </button>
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
                    : `No ${meta.name} accounts connected yet. Connect an API key to share across fleet workers.`}
                </p>
              ) : (
                <ul className="divide-y divide-sidebar-border/70">
                  {instances.map((inst) => {
                    const statusInfo = formatProviderStatus(inst.status, inst.cooldown_remaining_sec);
                    const identity = inst.display_identity || inst.account_fingerprint;
                    const isTesting = testingId === inst.id;
                    const isToggling = togglingId === inst.id;
                    const isDeleting = deletingId === inst.id;
                    const isConfirmingDelete = confirmDeleteId === inst.id;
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
                              <span className="truncate text-[13px] font-medium text-fg">{inst.label}</span>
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

                          <div className="flex shrink-0 flex-wrap items-center gap-1.5">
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
                      </li>
                    );
                  })}
                </ul>
              )}
            </div>
          </section>
        );
      })}

      <div className="flex items-start gap-2.5 rounded-xl border border-sidebar-border bg-input/60 px-4 py-3 text-xs text-fg-muted">
        <Info size={14} className="mt-0.5 shrink-0 text-fg-secondary" aria-hidden="true" />
        <p>ChatGPT / Claude / Google OAuth sign-in coming in Milestone 1B.</p>
      </div>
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
