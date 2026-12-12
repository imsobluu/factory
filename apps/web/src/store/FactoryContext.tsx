import {
  createContext, useCallback, useContext, useEffect, useMemo, useRef, useState,
} from 'react';
import type { ReactNode, SetStateAction } from 'react';
import { ApiError, createFactoryClient, loadSessionToken, saveSessionToken } from '../api/client';
import type { FactoryClient, FactoryClientOptions } from '../api/client';
import { connectEvents, createUsageUpdates } from '../api/sse';
import type { SseStatus } from '../api/sse';
import { createRunCompletionTracker } from '../lib/desktop';
import type { RunNotification } from '../lib/desktop';
import { normalizeKey, statusMeta } from '../lib/format';
import type {
  ConfigCatalog, EnqueuePayload, Finding, Health, IssueDetail, IssueListSort, IssueListState,
  IssuesResponse, LimitsReport, PlanResponse, ProofPacket, ProviderInstanceSummary,
  ProviderModelCatalog, RunDetail, RunSummary, Stats, Status, UsageProviderFilter, UsageReport,
  UsageWindow, Worker,
} from '../types/factory';

interface Filters {
  repo: string;
  status: string;
  search: string;
}

interface CompactFilters {
  repo: string;
  days: number;
}

interface Dashboard {
  health: Health | null;
  status: Status | null;
  config: ConfigCatalog | null;
  workers: Worker[];
  providers: ProviderInstanceSummary[];
  providerModels: ProviderModelCatalog[];
  runs: RunSummary[];
  globalStats: Stats | null;
  compactStats: Stats | null;
  findings: Finding[];
  connectionError: string | null;
  authRequired: boolean;
}

const emptyDashboard: Dashboard = {
  health: null, status: null, config: null, workers: [], providers: [], providerModels: [], runs: [],
  globalStats: null, compactStats: null, findings: [], connectionError: null, authRequired: false,
};

const emptyDetail = { run: null, proof: null, error: null };
type Detail = { run: RunDetail | null; proof: ProofPacket | null; error: string | null };

interface FactoryState extends Dashboard {
  configEditorClient: FactoryClient | null;
  sseStatus: SseStatus;
  authToken: string;
  runtimeToken: boolean;
  setAuthToken: (token: string) => Promise<void>;
  filters: Filters;
  setFilters: (filters: Filters) => void;
  compactFilters: CompactFilters;
  setCompactFilters: (filters: CompactFilters) => void;
  filteredRuns: RunSummary[];
  selectedRunId: string | null;
  selectRun: (id: string | null) => void;
  selectedRun: RunSummary | null;
  selectedProof: ProofPacket | null;
  selectedDetail: RunDetail | null;
  selectedRunError: string | null;
  selectedRunLoading: boolean;
  refresh: () => void;
  refreshProviders: () => void;
  refreshProviderModels: () => void;
  syncProviders: (providers: SetStateAction<ProviderInstanceSummary[]>) => void;
  triggerUpdate: () => Promise<{ ok: boolean; triggered: boolean; throttled?: boolean }>;
  usageRevision: number;
  usageUpdates: ReturnType<typeof createUsageUpdates>;
  refreshUsageRates: FactoryClient['refreshUsageRates'];
  saveUsagePricing: FactoryClient['saveUsagePricing'];
  loadUsage: (window: UsageWindow, provider: UsageProviderFilter, signal: AbortSignal, account?: string, environments?: readonly string[]) => Promise<UsageReport>;
  loadLimits: (signal: AbortSignal) => Promise<LimitsReport>;
  refreshLimits: () => Promise<void>;
  limitsRevision: number;
  loadIssues: (
    filters: { state?: IssueListState; sort?: IssueListSort; repo?: string; refresh?: boolean },
    signal: AbortSignal,
  ) => Promise<IssuesResponse>;
  loadIssueDetail: (repo: string, number: number, signal: AbortSignal) => Promise<IssueDetail>;
  plan: (payload: EnqueuePayload) => Promise<PlanResponse>;
  enqueue: (payload: EnqueuePayload) => Promise<RunSummary>;
  cancel: (id: string) => Promise<void>;
  evidence: (id: string, filename: string, signal?: AbortSignal) => Promise<Blob>;
}

const FactoryContext = createContext<FactoryState | null>(null);

function errorMessage(reason: unknown) {
  return reason instanceof Error ? reason.message : String(reason);
}

function isUnauthorized(reason: unknown) {
  return reason instanceof ApiError && reason.status === 401;
}

interface FactoryProviderProps extends FactoryClientOptions {
  children: ReactNode;
  initialAuthToken?: string;
  initialProviders?: readonly ProviderInstanceSummary[];
  initialProviderModels?: readonly ProviderModelCatalog[];
  initialRuns?: readonly RunSummary[];
  persistAuthToken?: (token: string) => Promise<void>;
  onRunComplete?: (run: RunNotification) => Promise<void>;
}

export function FactoryProvider({
  children, baseUrl, token, initialAuthToken, initialProviders, initialProviderModels, initialRuns,
  persistAuthToken, onRunComplete,
}: FactoryProviderProps) {
  const [authToken, setStoredToken] = useState(() => initialAuthToken ?? loadSessionToken());
  const client = useMemo(() => createFactoryClient({ baseUrl, token: token ?? authToken }), [baseUrl, token, authToken]);
  const usageUpdates = useMemo(createUsageUpdates, [client]);
  const completions = useMemo(
    () => onRunComplete ? createRunCompletionTracker(onRunComplete) : null,
    [client, onRunComplete],
  );
  const loadUsage = useCallback(async (window: UsageWindow, provider: UsageProviderFilter, signal: AbortSignal, account?: string, environments?: readonly string[]) =>
    client.usage(window, signal, provider, account, environments), [client]);
  const loadLimits = useCallback(async (signal: AbortSignal) =>
    client.limits(signal), [client]);
  const refreshLimits = useCallback(async () => {
    await client.refreshLimits(AbortSignal.timeout(40_000));
    setFleetRevision((n) => n + 1);
  }, [client]);
  const triggerUpdate = useCallback(async () => {
    const res = await client.triggerUpdate();
    setRevision((n) => n + 1);
    return res;
  }, [client]);
  const loadIssues = useCallback(
    async (
      filters: { state?: IssueListState; sort?: IssueListSort; repo?: string; refresh?: boolean },
      signal: AbortSignal,
    ) => client.issues(filters, signal),
    [client],
  );
  const loadIssueDetail = useCallback(
    async (repo: string, number: number, signal: AbortSignal) => client.issueDetail(repo, number, signal),
    [client],
  );
  const [filters, setFilters] = useState<Filters>({ repo: '', status: '', search: '' });
  const [compactFilters, setCompactFilters] = useState<CompactFilters>({ repo: '', days: 30 });
  const [live, setLive] = useState(() => ({
    client,
    data: initialProviders || initialProviderModels || initialRuns
      ? {
          ...emptyDashboard,
          ...(initialProviders ? { providers: [...initialProviders] } : {}),
          ...(initialProviderModels ? { providerModels: [...initialProviderModels] } : {}),
          ...(initialRuns ? { runs: [...initialRuns] } : {}),
        }
      : emptyDashboard,
  }));
  const [connection, setConnection] = useState<{ client: FactoryClient; status: SseStatus }>(
    { client, status: 'connecting' },
  );
  const [revision, setRevision] = useState(0);
  const [fleetRevision, setFleetRevision] = useState(0);
  const [detailRevision, setDetailRevision] = useState(0);
  const [selection, setSelection] = useState<string | null>(() =>
    new URLSearchParams(globalThis.location?.hash.slice(1)).get('run'),
  );
  const [detail, setDetail] = useState<{ client: FactoryClient; id: string; value: Detail }>();
  const [loadingDetail, setLoadingDetail] = useState(false);
  const scope = useRef<AbortController | null>(null);

  useEffect(() => {
    const controller = new AbortController();
    scope.current = controller;
    return () => controller.abort();
  }, [client]);

  const refresh = useCallback(() => {
    setRevision((value) => value + 1);
    setDetailRevision((value) => value + 1);
  }, []);

  const refreshProviders = useCallback(() => {
    setFleetRevision((value) => value + 1);
  }, []);

  const refreshProviderModels = useCallback(() => {
    setFleetRevision((value) => value + 1);
  }, []);

  const providerRevision = useRef(0);
  const syncProviders = useCallback((nextProviders: SetStateAction<ProviderInstanceSummary[]>) => {
    providerRevision.current += 1;
    setLive((previous) => {
      const data = previous.client === client ? previous.data : emptyDashboard;
      return {
        client,
        data: {
          ...data,
          providers: typeof nextProviders === 'function' ? nextProviders(data.providers) : nextProviders,
        },
      };
    });
  }, [client]);

  useEffect(() => {
    let timer: ReturnType<typeof setTimeout> | undefined;
    let fullRefresh = false;
    let syncAfterOpening = false;
    function schedule(all: boolean) {
      fullRefresh ||= all;
      clearTimeout(timer);
      timer = setTimeout(() => {
        if (fullRefresh) refresh();
        else setFleetRevision((value) => value + 1);
        fullRefresh = false;
        timer = undefined;
      }, 350);
    }

    const disconnect = connectEvents(client, (event) => {
      completions?.event(event);
      const { type, data } = event;
      const kind = normalizeKey(type === 'message' ? data.type : type);
      if (usageUpdates.handle(kind)) return;
      schedule(!kind.includes('worker') && !kind.includes('heartbeat'));
    }, (status) => {
      setConnection({ client, status });
      if (status === 'live' && syncAfterOpening) {
        syncAfterOpening = false;
        schedule(true);
      }
      if (status === 'reconnecting') syncAfterOpening = true;
    });
    const poll = setInterval(refresh, 15_000);
    return () => {
      disconnect();
      clearInterval(poll);
      clearTimeout(timer);
    };
  }, [client, completions, refresh, usageUpdates]);

  const { repo } = filters;
  const { repo: compactRepo, days } = compactFilters;
  useEffect(() => {
    const controller = new AbortController();
    const { signal } = controller;
    const scopedStats = Boolean(compactRepo) || days !== 30;
    const runsRequest = client.runs({ limit: 100, repo }, signal);
    if (completions) {
      const allRuns = repo ? client.runs({ limit: 100 }, signal) : runsRequest;
      void allRuns.then((runs) => {
        if (!signal.aborted) completions.observe(runs);
      }).catch(() => {});
    }

    void Promise.allSettled([
      client.health(signal), client.config(signal), runsRequest,
      client.stats({ days: 30 }, signal),
      scopedStats ? client.stats({ repo: compactRepo, days }, signal) : Promise.resolve(null),
      client.findings({ repo: compactRepo, days, severity: 'BLOCK', limit: 50 }, signal),
    ]).then(([health, config, runs, global, compact, findings]) => {
      if (signal.aborted) return;
      setLive((previous) => {
        const data = previous.client === client ? previous.data : emptyDashboard;
        const globalStats = global.status === 'fulfilled' ? global.value : data.globalStats;
        const authRequired = runs.status === 'rejected' && isUnauthorized(runs.reason);
        return {
          client,
          data: {
            ...data,
            health: health.status === 'fulfilled' ? health.value : data.health,
            config: config.status === 'fulfilled' ? config.value : data.config,
            runs: runs.status === 'fulfilled' ? runs.value : data.runs,
            globalStats,
            compactStats: (compact.status === 'fulfilled' ? compact.value : null) ?? globalStats,
            findings: findings.status === 'fulfilled' ? findings.value.findings : data.findings,
            authRequired,
            connectionError: runs.status === 'rejected' ? errorMessage(runs.reason) : null,
          },
        };
      });
    });
    return () => controller.abort();
  }, [client, completions, repo, compactRepo, days, revision]);

  useEffect(() => {
    const controller = new AbortController();
    const { signal } = controller;
    const started = providerRevision.current;
    void Promise.allSettled([
      client.status(false, signal),
      client.workers(signal),
      client.providers(signal),
      client.getProviderModels(signal),
    ]).then(([status, workers, providersRes, providerModelsRes]) => {
      if (signal.aborted) return;
      setLive((previous) => {
        const data = previous.client === client ? previous.data : emptyDashboard;
        const nextProviders =
          started === providerRevision.current && providersRes.status === 'fulfilled' && Array.isArray(providersRes.value.providers)
            ? providersRes.value.providers
            : data.providers;
        const nextProviderModels =
          providerModelsRes.status === 'fulfilled' && Array.isArray(providerModelsRes.value)
            ? providerModelsRes.value
            : data.providerModels;
        return {
          client,
          data: {
            ...data,
            status: status.status === 'fulfilled' ? status.value : data.status,
            workers: workers.status === 'fulfilled' ? workers.value : data.workers,
            providers: nextProviders,
            providerModels: nextProviderModels,
          },
        };
      });
    });
    return () => controller.abort();
  }, [client, revision, fleetRevision]);

  const dashboard = live.client === client ? live.data : emptyDashboard;
  const selectedRunId = selection ?? dashboard.runs[0]?.run_id ?? null;

  useEffect(() => {
    if (!selectedRunId) return;
    if (globalThis.location && globalThis.history) {
      const hash = `#run=${encodeURIComponent(selectedRunId)}`;
      if (globalThis.location.hash !== hash) globalThis.history.replaceState(null, '', hash);
    }
    const controller = new AbortController();
    const { signal } = controller;
    setLoadingDetail(true);
    void Promise.allSettled([client.run(selectedRunId, signal), client.proof(selectedRunId, signal)])
      .then(([run, proof]) => {
        if (signal.aborted) return;
        setDetail({
          client, id: selectedRunId,
          value: {
            run: run.status === 'fulfilled' ? run.value : null,
            proof: proof.status === 'fulfilled' ? proof.value : null,
            error: run.status === 'rejected' ? errorMessage(run.reason) : null,
          },
        });
        setLoadingDetail(false);
      });
    return () => controller.abort();
  }, [client, selectedRunId, detailRevision]);

  const selected = detail?.client === client && detail.id === selectedRunId ? detail.value : emptyDetail;
  const selectedRun = selected.run ?? dashboard.runs.find((run) => run.run_id === selectedRunId) ?? null;
  const search = filters.search.trim().toLowerCase();
  const filteredRuns = dashboard.runs.filter((run) => {
    const status = statusMeta(run.status);
    return (!repo || run.repo === repo) &&
      (!filters.status || filters.status === status.group || filters.status === status.key) &&
      (!search || [run.run_id, run.repo, run.branch, run.blueprint, run.task, run.issue, run.phase]
        .join(' ').toLowerCase().includes(search));
  });

  const selectRun = (id: string | null) => setSelection(id);

  return (
    <FactoryContext.Provider value={{
      ...dashboard,
      configEditorClient: client,
      sseStatus: connection.client === client ? connection.status : 'connecting',
      authToken: token ?? authToken,
      runtimeToken: token !== undefined,
      async setAuthToken(value) {
        const clean = value.trim();
        if (persistAuthToken) await persistAuthToken(clean);
        else saveSessionToken(clean);
        setStoredToken(clean);
      },
      filters, setFilters, compactFilters, setCompactFilters, filteredRuns,
      selectedRunId, selectRun, selectedRun, selectedDetail: selected.run,
      selectedProof: selected.proof ?? (selectedRun?.proof_packet ? { ...selectedRun.proof_packet, finalized: true } : null),
      selectedRunError: selected.error,
      selectedRunLoading: Boolean(selectedRunId &&
        (loadingDetail || detail?.client !== client || detail.id !== selectedRunId)),
      refresh,
      refreshProviders,
      refreshProviderModels,
      syncProviders,
      triggerUpdate,
      usageRevision: revision,
      usageUpdates,
      refreshUsageRates: client.refreshUsageRates,
      saveUsagePricing: client.saveUsagePricing,
      loadUsage,
      loadLimits,
      refreshLimits,
      limitsRevision: revision + fleetRevision,
      loadIssues,
      loadIssueDetail,
      async plan(payload) {
        return client.plan(payload, scope.current?.signal);
      },
      async enqueue(payload) {
        const signal = scope.current?.signal;
        const run = await client.enqueue(payload, signal);
        if (!signal?.aborted) {
          selectRun(run.run_id);
          refresh();
        }
        return run;
      },
      async cancel(id) {
        const signal = scope.current?.signal;
        await client.cancel(id, signal);
        if (!signal?.aborted) refresh();
      },
      evidence: (id, filename, signal) =>
        client.evidence(id, filename, signal ?? scope.current?.signal),
    }}>
      {children}
    </FactoryContext.Provider>
  );
}

export function useFactory() {
  const state = useContext(FactoryContext);
  if (!state) throw new Error('useFactory requires FactoryProvider');
  return state;
}
