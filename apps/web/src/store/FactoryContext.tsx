import {
  createContext, useCallback, useContext, useEffect, useMemo, useRef, useState,
} from 'react';
import type { ReactNode } from 'react';
import { ApiError, createFactoryClient, loadSessionToken, saveSessionToken } from '../api/client';
import type { FactoryClient, FactoryClientOptions } from '../api/client';
import { connectEvents } from '../api/sse';
import type { SseStatus } from '../api/sse';
import { createDemoStore } from '../demo/demoStore';
import { createRunCompletionTracker } from '../lib/desktop';
import type { RunNotification } from '../lib/desktop';
import { normalizeKey, statusMeta } from '../lib/format';
import type {
  ConfigCatalog, EnqueuePayload, Finding, Health, PlanResponse, ProofPacket,
  RunDetail, RunSummary, Stats, Status, LimitsReport, UsageProvider, UsageReport, UsageWindow, Worker,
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
  runs: RunSummary[];
  globalStats: Stats | null;
  compactStats: Stats | null;
  findings: Finding[];
  connectionError: string | null;
  authRequired: boolean;
}

const emptyDashboard: Dashboard = {
  health: null, status: null, config: null, workers: [], runs: [],
  globalStats: null, compactStats: null, findings: [], connectionError: null, authRequired: false,
};

const emptyDetail = { run: null, proof: null, error: null };
type Detail = { run: RunDetail | null; proof: ProofPacket | null; error: string | null };

interface FactoryState extends Dashboard {
  demoMode: boolean;
  configEditorClient: FactoryClient | null;
  setDemoMode: (value: boolean) => void;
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
  usageRevision: number;
  loadUsage: (window: UsageWindow, provider: UsageProvider, signal: AbortSignal) => Promise<UsageReport>;
  loadLimits: (signal: AbortSignal) => Promise<LimitsReport>;
  refreshLimits: () => Promise<void>;
  limitsRevision: number;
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
  persistAuthToken?: (token: string) => Promise<void>;
  onRunComplete?: (run: RunNotification) => Promise<void>;
}

export function FactoryProvider({ children, baseUrl, token, initialAuthToken, persistAuthToken, onRunComplete }: FactoryProviderProps) {
  const [authToken, setStoredToken] = useState(() => initialAuthToken ?? loadSessionToken());
  const [demoMode, setDemo] = useState(false);
  const demoRef = useRef<ReturnType<typeof createDemoStore> | null>(null);
  const client = useMemo(() => createFactoryClient({ baseUrl, token: token ?? authToken }), [baseUrl, token, authToken]);
  const completions = useMemo(
    () => !demoMode && onRunComplete ? createRunCompletionTracker(onRunComplete) : null,
    [client, demoMode, onRunComplete],
  );
  const demo = demoMode ? demoRef.current : null;
  const loadUsage = useCallback(async (window: UsageWindow, provider: UsageProvider, signal: AbortSignal) =>
    demo ? demo.usage(window, provider) : client.usage(window, signal, provider), [client, demo]);
  const loadLimits = useCallback(async (signal: AbortSignal) =>
    demo ? demo.limits() : client.limits(signal), [client, demo]);
  const refreshLimits = useCallback(async () => {
    if (!demo) await client.refreshLimits();
    setFleetRevision((n) => n + 1);
  }, [client, demo]);
  const [filters, setFilters] = useState<Filters>({ repo: '', status: '', search: '' });
  const [compactFilters, setCompactFilters] = useState<CompactFilters>({ repo: '', days: 30 });
  const [live, setLive] = useState({ client, data: emptyDashboard });
  const [connection, setConnection] = useState<{ client: FactoryClient; status: SseStatus }>(
    { client, status: 'connecting' },
  );
  const [revision, setRevision] = useState(0);
  const [fleetRevision, setFleetRevision] = useState(0);
  const [detailRevision, setDetailRevision] = useState(0);
  const [selection, setSelection] = useState<{ live: string | null; demo: string | null }>(() => ({
    live: new URLSearchParams(globalThis.location?.hash.slice(1)).get('run'), demo: null,
  }));
  const [detail, setDetail] = useState<{ client: FactoryClient; id: string; value: Detail }>();
  const [loadingDetail, setLoadingDetail] = useState(false);
  const scope = useRef<AbortController | null>(null);

  useEffect(() => {
    const controller = new AbortController();
    scope.current = controller;
    return () => controller.abort();
  }, [client, demoMode]);

  const refresh = useCallback(() => {
    setRevision((value) => value + 1);
    setDetailRevision((value) => value + 1);
  }, []);

  useEffect(() => {
    if (demoMode) return;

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
  }, [client, completions, demoMode, refresh]);

  const { repo } = filters;
  const { repo: compactRepo, days } = compactFilters;
  useEffect(() => {
    if (demoMode) return;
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
  }, [client, completions, demoMode, repo, compactRepo, days, revision]);

  useEffect(() => {
    if (demoMode) return;
    const controller = new AbortController();
    const { signal } = controller;
    void Promise.allSettled([client.status(false, signal), client.workers(signal)]).then(([status, workers]) => {
      if (signal.aborted) return;
      setLive((previous) => {
        const data = previous.client === client ? previous.data : emptyDashboard;
        return {
          client,
          data: {
            ...data,
            status: status.status === 'fulfilled' ? status.value : data.status,
            workers: workers.status === 'fulfilled' ? workers.value : data.workers,
          },
        };
      });
    });
    return () => controller.abort();
  }, [client, demoMode, revision, fleetRevision]);

  let dashboard = live.client === client ? live.data : emptyDashboard;
  if (demo) {
    const globalStats = demo.stats();
    dashboard = {
      ...emptyDashboard,
      health: demo.health, config: demo.config, status: demo.status(), workers: demo.workers(),
      runs: demo.runs(), globalStats, compactStats: demo.stats(compactFilters),
      findings: demo.findings({ ...compactFilters, severity: 'BLOCK' }).findings,
    };
  }
  const selectedRunId = selection[demoMode ? 'demo' : 'live'] ?? dashboard.runs[0]?.run_id ?? null;

  useEffect(() => {
    if (!selectedRunId || demoMode) return;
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
  }, [client, demoMode, selectedRunId, detailRevision]);

  const demoRun = demo && selectedRunId && dashboard.runs.some((run) => run.run_id === selectedRunId)
    ? demo.run(selectedRunId) : null;
  const selected = demo
    ? { run: demoRun, proof: demoRun ? demo.proof(demoRun.run_id) : null, error: selectedRunId && !demoRun ? 'Demo run not found' : null }
    : detail?.client === client && detail.id === selectedRunId ? detail.value : emptyDetail;
  const selectedRun = selected.run ?? dashboard.runs.find((run) => run.run_id === selectedRunId) ?? null;
  const search = filters.search.trim().toLowerCase();
  const filteredRuns = dashboard.runs.filter((run) => {
    const status = statusMeta(run.status);
    return (!repo || run.repo === repo) &&
      (!filters.status || filters.status === status.group || filters.status === status.key) &&
      (!search || [run.run_id, run.repo, run.branch, run.blueprint, run.task, run.issue, run.phase]
        .join(' ').toLowerCase().includes(search));
  });

  const selectRun = (id: string | null) =>
    setSelection((previous) => ({ ...previous, [demoMode ? 'demo' : 'live']: id }));

  return (
    <FactoryContext.Provider value={{
      ...dashboard,
      demoMode,
      configEditorClient: demoMode ? null : client,
      setDemoMode(value) {
        if (value) demoRef.current ??= createDemoStore();
        setDemo(value);
      },
      sseStatus: demoMode ? 'demo' : connection.client === client ? connection.status : 'connecting',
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
      selectedRunLoading: !demoMode && Boolean(selectedRunId &&
        (loadingDetail || detail?.client !== client || detail.id !== selectedRunId)),
      refresh,
      usageRevision: revision,
      loadUsage,
      loadLimits,
      refreshLimits,
      limitsRevision: revision + fleetRevision,
      async plan(payload) {
        return demo ? demo.plan(payload) : client.plan(payload, scope.current?.signal);
      },
      async enqueue(payload) {
        const signal = scope.current?.signal;
        const run = demo ? demo.enqueue(payload) : await client.enqueue(payload, signal);
        if (!signal?.aborted) {
          selectRun(run.run_id);
          refresh();
        }
        return run;
      },
      async cancel(id) {
        const signal = scope.current?.signal;
        if (demo) demo.cancel(id);
        else await client.cancel(id, signal);
        if (!signal?.aborted) refresh();
      },
      evidence: (id, filename, signal) => demo
        ? demo.evidence(id, filename)
        : client.evidence(id, filename, signal ?? scope.current?.signal),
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
