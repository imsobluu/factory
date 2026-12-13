import type {
  CancelResponse, CompleteProviderAuthRequest, ConfigCatalog, ConfigDiagnostic, ConfigValidation,
  ConnectApiKeyPayload, EditableConfig, EnqueuePayload, FindingsQuery, FindingsResponse, Health,
  IssueDetail, IssueListSort, IssueListState, IssuesResponse, LimitsReport, PlanResponse,
  ProofPacket, ProviderAuthFlowSnapshot, ProviderInstanceSummary, ProviderModelCatalog,
  ProviderModelsResponse, ProviderTestResponse, ResetResult, RunDetail,
  RunsQuery, RunSummary, StartProviderAuthRequest, Stats, StatsQuery, Status, UpdateProviderPayload,
  UsagePricing, UsagePricingSettings, UsageProfile, UsageProfileUpdate, UsageProviderFilter, UsageReport, UsageWindow, Worker,
} from '../types/factory';

type RunPayload<T extends RunSummary> = Omit<T, 'issue'> & { issue: unknown };

function issueReference(issue: unknown): RunSummary['issue'] {
  if (typeof issue === 'string' || typeof issue === 'number') return issue;
  if (!issue || typeof issue !== 'object') return null;

  const number = 'number' in issue ? issue.number : null;
  if (typeof number === 'number' && Number.isSafeInteger(number) && number > 0) return number;
  const external = 'external_id' in issue ? issue.external_id : null;
  const digits = typeof number === 'string' ? number
    : typeof external === 'string' ? /^(?:github|gitlab)-issue:([1-9]\d*)$/.exec(external)?.[1] : null;
  return digits && /^[1-9]\d*$/.test(digits) && Number.isSafeInteger(Number(digits)) ? Number(digits) : null;
}

function decodeRun<T extends { issue: unknown }>(run: T) {
  const { issue, ...fields } = run;
  return { ...fields, issue: issueReference(issue) };
}

const tokenKey = 'factory_server_token';

export function loadSessionToken(): string {
  try {
    return globalThis.sessionStorage.getItem(tokenKey) ?? '';
  } catch {
    return '';
  }
}

export function saveSessionToken(token: string): void {
  try {
    if (token) globalThis.sessionStorage.setItem(tokenKey, token);
    else globalThis.sessionStorage.removeItem(tokenKey);
  } catch {
    // Restricted browser contexts can still keep the token in memory.
  }
}

export interface FactoryClientOptions {
  baseUrl?: string;
  token?: string;
}

export class ApiError extends Error {
  constructor(public readonly status: number, message: string, public readonly errors?: ConfigDiagnostic[]) {
    super(message);
    this.name = 'ApiError';
  }
}

function query(path: string, values: object) {
  const params = new URLSearchParams();
  for (const [key, value] of Object.entries(values)) {
    if (value !== undefined && value !== '') params.set(key, String(value));
  }
  return params.size ? `${path}?${params}` : path;
}

// Send local calendar boundaries so the server can bin days correctly even
// when a daylight saving transition changes the offset within the window.
export function usageDayStarts(window: UsageWindow | 'all', today = new Date()) {
  const days = { '7d': 7, '30d': 30, '90d': 90, '24h': 0, all: 0 }[window];
  if (!days) return undefined;
  return Array.from({ length: days }, (_, i) =>
    new Date(today.getFullYear(), today.getMonth(), today.getDate() + i + 1 - days).getTime() / 1000);
}

function runPath(id: string) {
  if (!id || id === '.' || id === '..') throw new TypeError('Invalid run ID');
  return `/runs/${encodeURIComponent(id)}`;
}

function providerPath(id: string) {
  if (!id || id === '.' || id === '..') throw new TypeError('Invalid provider ID');
  return `/providers/${encodeURIComponent(id)}`;
}

function authFlowPath(flowId: string) {
  if (!flowId || flowId === '.' || flowId === '..') throw new TypeError('Invalid auth flow ID');
  return `/providers/auth/${encodeURIComponent(flowId)}`;
}

export function createFactoryClient({ baseUrl = '', token }: FactoryClientOptions = {}) {
  const endpoint = baseUrl ? new URL(baseUrl) : null;
  if (endpoint && ((endpoint.protocol !== 'http:' && endpoint.protocol !== 'https:') ||
      endpoint.username || endpoint.password || endpoint.search || endpoint.hash)) {
    throw new TypeError('Factory base URL must be an absolute HTTP(S) URL');
  }
  const base = endpoint?.href.replace(/\/+$/, '') ?? '';

  async function request(path: string, init: RequestInit = {}, accept = 'application/json') {
    const headers = new Headers(init.headers);
    headers.set('Accept', accept);
    if (init.body) headers.set('Content-Type', 'application/json');
    const auth = token ?? loadSessionToken();
    if (auth) headers.set('Authorization', `Bearer ${auth}`);

    const response = await fetch(`${base}/api/v1${path}`, { ...init, headers, redirect: 'error' });
    if (response.ok) return response;

    const fallback = `${response.status} ${response.statusText}`.trim();
    const text = await response.text();
    let detail = text.slice(0, 220) || fallback;
    let diagnostics: ConfigDiagnostic[] | undefined;
    try {
      const error: unknown = JSON.parse(text);
      detail = fallback;
      if (error && typeof error === 'object') {
        if ('error' in error && typeof error.error === 'string') detail = error.error;
        else if ('message' in error && typeof error.message === 'string') detail = error.message;
        if ('errors' in error && Array.isArray(error.errors)) diagnostics = error.errors;
      }
    } catch {
      // Axum can return plain text for request extraction errors.
    }
    throw new ApiError(response.status, detail, diagnostics);
  }

  async function json<T>(path: string, init?: RequestInit): Promise<T> {
    return (await request(path, init)).json();
  }

  async function editableConfig(path: string, init?: RequestInit): Promise<EditableConfig> {
    const response = await request(path, init);
    const config: Omit<EditableConfig, 'etag'> = await response.json();
    return { ...config, etag: response.headers.get('etag') };
  }

  return {
    baseUrl: base,
    health: (signal?: AbortSignal) => json<Health>('/health', { signal }),
    triggerUpdate: (signal?: AbortSignal) =>
      json<{ ok: boolean; triggered: boolean; throttled?: boolean }>('/system/update', { method: 'POST', signal }),
    status: (details = false, signal?: AbortSignal) =>
      json<Status>(details ? '/status?details=true' : '/status', { signal }),
    async config(signal?: AbortSignal): Promise<ConfigCatalog> {
      const response = await request('/config', { signal }, 'application/toml');
      return { toml: await response.text(), etag: response.headers.get('etag') };
    },
    editableConfig: (signal?: AbortSignal) => editableConfig('/config/raw', { signal, cache: 'no-store' }),
    validateConfig: (toml: string, signal?: AbortSignal) =>
      json<ConfigValidation>('/config/validate', { method: 'POST', body: JSON.stringify({ toml }), signal }),
    saveConfig: (toml: string, etag: string, signal?: AbortSignal) =>
      editableConfig('/config', { method: 'PUT', headers: { 'If-Match': etag }, body: JSON.stringify({ toml }), signal }),
    workers: (signal?: AbortSignal) => json<Worker[]>('/workers', { signal }),
    runs: (filters: RunsQuery = {}, signal?: AbortSignal) =>
      json<RunPayload<RunSummary>[]>(query('/runs', filters), { signal }).then(rows => rows.map(decodeRun)),
    enqueue: (payload: EnqueuePayload, signal?: AbortSignal) =>
      json<RunPayload<RunSummary>>('/runs', { method: 'POST', body: JSON.stringify(payload), signal }).then(decodeRun),
    plan: (payload: EnqueuePayload, signal?: AbortSignal) =>
      json<PlanResponse>('/runs/plan', { method: 'POST', body: JSON.stringify(payload), signal }),
    run: (id: string, signal?: AbortSignal) => json<RunPayload<RunDetail>>(runPath(id), { signal }).then(decodeRun),
    proof: (id: string, signal?: AbortSignal) => json<ProofPacket>(`${runPath(id)}/proof`, { signal }),
    async evidence(id: string, filename: string, signal?: AbortSignal): Promise<Blob> {
      if (!filename || filename.startsWith('.') || filename.includes('..') ||
          /[/\\\0:]/.test(filename) || new TextEncoder().encode(filename).length > 255) {
        throw new TypeError('Invalid evidence filename');
      }
      const response = await request(
        `${runPath(id)}/evidence/${encodeURIComponent(filename)}`, { signal }, '*/*',
      );
      return response.blob();
    },
    cancel: (id: string, signal?: AbortSignal) =>
      json<CancelResponse>(`${runPath(id)}/cancel`, { method: 'POST', signal }),
    stats: (filters: StatsQuery = {}, signal?: AbortSignal) =>
      json<Stats>(query('/stats', filters), { signal }),
    usage: (window: UsageWindow | 'all', signal?: AbortSignal, provider: UsageProviderFilter = '', account?: string, environments?: readonly string[]) =>
      json<UsageReport>(query('/usage', {
        window,
        ...(typeof provider === 'string' ? { provider } : { providers: provider.join(',') || 'none' }),
        account,
        environments: environments && (environments.join(',') || '@none'),
        day_starts: usageDayStarts(window)?.join(','),
      }), { signal }),
    refreshUsageRates: (signal?: AbortSignal) =>
      json<UsagePricing>('/usage/rates/refresh', { method: 'POST', signal }),
    saveUsagePricing: (settings: UsagePricingSettings, signal?: AbortSignal) =>
      json<UsagePricing>('/usage/pricing', { method: 'PUT', body: JSON.stringify(settings), signal }),
    limits: (signal?: AbortSignal) => json<LimitsReport>('/limits', { signal }),
    refreshLimits: (signal?: AbortSignal) =>
      json<{ ok: boolean; queued: number }>('/limits/refresh', { method: 'POST', signal }),
    issues: (
      filters: { state?: IssueListState; sort?: IssueListSort; repo?: string; refresh?: boolean } = {},
      signal?: AbortSignal,
    ) => json<IssuesResponse>(query('/issues', filters), { signal }),
    issueDetail: (repo: string, number: number, signal?: AbortSignal) =>
      json<IssueDetail>(`/issues/${encodeURIComponent(repo)}/${number}`, { signal }),
    findings: (filters: FindingsQuery = {}, signal?: AbortSignal) =>
      json<FindingsResponse>(query('/findings', filters), { signal }),
    providers: (signal?: AbortSignal) =>
      json<{ providers: ProviderInstanceSummary[] }>('/providers', { signal }),
    usageProfiles: (signal?: AbortSignal) =>
      json<{ profiles: UsageProfile[] }>('/usage/sync/profiles', { signal, cache: 'no-store' }),
    updateUsageProfile: (payload: UsageProfileUpdate, signal?: AbortSignal) =>
      json<{ profiles: UsageProfile[] }>('/usage/sync/profiles', {
        method: 'PUT', body: JSON.stringify(payload), signal,
      }),
    async getProviderModels(signal?: AbortSignal): Promise<ProviderModelCatalog[]> {
      try {
        const response = await request('/providers/models', { signal });
        const text = await response.text();
        if (!text.trim()) return [];
        const parsed = JSON.parse(text) as Partial<ProviderModelsResponse> | null;
        return Array.isArray(parsed?.providers) ? parsed.providers : [];
      } catch (err) {
        if (err instanceof ApiError && err.status === 404) {
          return [];
        }
        throw err;
      }
    },
    connectProviderApiKey: (payload: ConnectApiKeyPayload, signal?: AbortSignal) =>
      json<{ provider: ProviderInstanceSummary }>('/providers', {
        method: 'POST',
        body: JSON.stringify(payload),
        signal,
      }),
    updateProvider: (id: string, payload: UpdateProviderPayload, signal?: AbortSignal) =>
      json<{ provider: ProviderInstanceSummary }>(providerPath(id), {
        method: 'PATCH',
        body: JSON.stringify(payload),
        signal,
      }),
    consumeResetCredit: (id: string, account_fingerprint: string, credit_id: string, request_id: string, signal?: AbortSignal) =>
      json<{ code: ResetResult }>(`${providerPath(id)}/reset-credits/consume`, {
        method: 'POST',
        body: JSON.stringify({ account_fingerprint, credit_id, request_id }), signal,
      }),
    testProvider: (id: string, signal?: AbortSignal) =>
      json<ProviderTestResponse>(`${providerPath(id)}/test`, { method: 'POST', signal }),
    deleteProvider: (id: string, signal?: AbortSignal) =>
      json<{ deleted: boolean }>(providerPath(id), { method: 'DELETE', signal }),
    async startProviderAuth(
      payload: StartProviderAuthRequest,
      signal?: AbortSignal,
    ): Promise<ProviderAuthFlowSnapshot> {
      const res = await json<{ flow: ProviderAuthFlowSnapshot }>('/providers/auth/start', {
        method: 'POST',
        body: JSON.stringify(payload),
        signal,
      });
      return res.flow;
    },
    async pollProviderAuth(flowId: string, signal?: AbortSignal): Promise<ProviderAuthFlowSnapshot> {
      const res = await json<{ flow: ProviderAuthFlowSnapshot }>(authFlowPath(flowId), { signal, cache: 'no-store' });
      return res.flow;
    },
    async completeProviderAuth(
      flowId: string,
      codeOrUrl: string,
      signal?: AbortSignal,
    ): Promise<ProviderAuthFlowSnapshot> {
      const body: CompleteProviderAuthRequest = { code_or_url: codeOrUrl };
      const res = await json<{ flow: ProviderAuthFlowSnapshot }>(`${authFlowPath(flowId)}/complete`, {
        method: 'POST',
        body: JSON.stringify(body),
        signal,
      });
      return res.flow;
    },
    events: (signal: AbortSignal) => request('/events/stream', { signal }, 'text/event-stream'),
  };
}

export type FactoryClient = ReturnType<typeof createFactoryClient>;
