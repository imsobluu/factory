'use strict';

/* ============================================================================
 * Factory — Operator & Proof-Packet Console (Zero-Dependency ES2022)
 * Strict DOM construction (no unsafe innerHTML) + exact /api/v1/* contract.
 * ============================================================================ */

const BLUEPRINT_DAGS = {
  bugfix: 'Hydrate -> Repro (FAIL on base_sha) -> Implement -> Verify -> Holdout -> Seal -> Review -> Commit',
  feature: 'Hydrate -> Implement (Feature Map) -> Verify -> Holdout -> Seal -> Review -> Commit',
  security: 'Hydrate -> ExploitPoC (FAIL on base_sha) -> Patch -> Verify -> Holdout -> Seal -> Review -> Commit',
  gc: 'Hydrate -> DriftScan -> MinimalFix -> Verify -> Seal -> Review -> Commit',
  compact: 'AnalyzeRecurringFindings -> GenerateLinterRule -> Verify -> Seal -> Review -> Commit',
};

const KNOWN_REPOS_META = {
  factory: { risk: 't2', tags: ['rust'], host: 'github' },
  'example-desktop': { risk: 't1', tags: ['os:macos', 'rust'], host: 'github' },
  'example-web': { risk: 't2', tags: ['node'], host: 'github' },
  'example-service': { risk: 't2', tags: ['rust'], host: 'gitlab' },
};

const RISK_DESCRIPTIONS = {
  t0: 'T0 — Low-risk maintenance / GC / docs (never auto-merges by default)',
  t1: 'T1 — Standard feature or bugfix (Proof-Packet review + explicit factory land)',
  t2: 'T2 — Security-critical, auth, finance, migrations, or factory policy (mandatory deep review + factory land)',
};

const IMAGE_EXTENSIONS = new Set(['png', 'jpg', 'jpeg', 'webp', 'gif', 'avif', 'bmp', 'svg']);

const state = {
  demoMode: false,
  authToken: loadSessionToken(),
  activeTab: 'proof', // 'proof' | 'compaction'
  selectedRunId: null,
  selectedRunRecord: null,
  selectedProof: null,
  selectedRunLoading: false,
  selectedRunError: null,
  findingsFilter: 'all', // 'all' | 'block' | 'nit'
  timelineSubtab: 'events', // 'events' | 'turns'

  health: null,
  status: null,
  workers: [],
  runs: [],
  globalStats: null,
  compactStats: null,
  findings: [],
  connectionError: null,

  filters: {
    repo: '',
    status: '',
    search: '',
  },
  compactFilters: {
    repo: '',
    days: 30,
  },

  enqueue: {
    blueprint: 'bugfix',
    riskTier: 't1',
  },

  sseStatus: 'connecting', // 'live' | 'connecting' | 'reconnecting' | 'disconnected' | 'demo'
  sseSource: null,
  sseAbort: null,
  sseReconnectTimer: null,
  sseAttempt: 0,
  refreshDebounceTimer: null,
  activeBlobUrls: [],
  demoStore: null,
};

/* ============================================================================
 * Safe DOM Helpers (Zero innerHTML)
 * ============================================================================ */

function el(tag, attrs, ...children) {
  const node = document.createElement(tag);
  if (attrs && typeof attrs === 'object') {
    for (const [k, v] of Object.entries(attrs)) {
      if (v === undefined || v === null || v === false) continue;
      if (k === 'className') {
        node.className = String(v);
      } else if (k === 'text') {
        node.textContent = String(v);
      } else if (k === 'dataset' && typeof v === 'object') {
        for (const [dk, dv] of Object.entries(v)) {
          if (dv !== undefined && dv !== null) node.dataset[dk] = String(dv);
        }
      } else if (k === 'style' && typeof v === 'object') {
        for (const [sk, sv] of Object.entries(v)) {
          if (sv !== undefined && sv !== null) node.style[sk] = String(sv);
        }
      } else if (k.startsWith('on') && typeof v === 'function') {
        node.addEventListener(k.slice(2).toLowerCase(), v);
      } else if (k === 'href' || k === 'src') {
        const safe = safeUrl(v, k === 'src');
        if (safe) node.setAttribute(k, safe);
      } else if (v === true) {
        node.setAttribute(k, '');
      } else {
        node.setAttribute(k, String(v));
      }
    }
  }
  for (const child of children.flat()) {
    if (child === undefined || child === null || child === false) continue;
    if (child instanceof Node) {
      node.appendChild(child);
    } else {
      node.appendChild(document.createTextNode(String(child)));
    }
  }
  return node;
}

function clearEl(node) {
  while (node.firstChild) node.removeChild(node.firstChild);
}

function safeUrl(raw, allowBlobOrDataImage = false) {
  if (typeof raw !== 'string') return null;
  const trimmed = raw.trim();
  if (!trimmed) return null;
  if (trimmed.startsWith('/')) return trimmed;
  if (allowBlobOrDataImage && trimmed.startsWith('blob:')) return trimmed;
  if (allowBlobOrDataImage && trimmed.startsWith('data:image/')) return trimmed;
  try {
    const u = new URL(trimmed, window.location.origin);
    if (u.protocol === 'https:' || u.protocol === 'http:') {
      return u.href;
    }
  } catch {
    return null;
  }
  return null;
}

function loadSessionToken() {
  try {
    return window.sessionStorage.getItem('factory_server_token') || '';
  } catch {
    return '';
  }
}

function saveSessionToken(token) {
  try {
    if (token) {
      window.sessionStorage.setItem('factory_server_token', token);
    } else {
      window.sessionStorage.removeItem('factory_server_token');
    }
  } catch {
    // Ignore storage unavailability in restricted contexts.
  }
}

/* ============================================================================
 * Formatting & Enum Normalization
 * ============================================================================ */

function normalizeKey(val) {
  if (val === undefined || val === null) return '';
  return String(val)
    .trim()
    .replace(/([a-z0-9])([A-Z])/g, '$1_$2')
    .replace(/[\s-]+/g, '_')
    .toLowerCase();
}

function statusMeta(rawStatus) {
  const key = normalizeKey(rawStatus);
  switch (key) {
    case 'pass':
    case 'passed':
    case 'ok':
      return { key: 'pass', label: 'PASS', cls: 'badge-pass', isActive: false, group: 'pass' };
    case 'block':
    case 'blocked':
      return { key: 'block', label: 'BLOCK', cls: 'badge-block', isActive: false, group: 'block' };
    case 'running':
    case 'in_progress':
      return { key: 'running', label: 'RUNNING', cls: 'badge-running', isActive: true, group: 'active' };
    case 'queued':
    case 'pending':
      return { key: 'queued', label: 'QUEUED', cls: 'badge-queued', isActive: true, group: 'active' };
    case 'no_changes':
      return { key: 'no_changes', label: 'NO CHANGES', cls: 'badge-neutral', isActive: false, group: 'fail' };
    case 'interrupted':
    case 'cancelled':
    case 'canceled':
      return { key: 'interrupted', label: 'INTERRUPTED', cls: 'badge-neutral', isActive: false, group: 'fail' };
    case 'fail_verify':
      return { key: 'fail_verify', label: 'FAIL VERIFY', cls: 'badge-fail', isActive: false, group: 'fail' };
    case 'fail_repro':
      return { key: 'fail_repro', label: 'FAIL REPRO', cls: 'badge-fail', isActive: false, group: 'fail' };
    case 'fail_tree_mutated':
      return { key: 'fail_tree_mutated', label: 'TREE MUTATED', cls: 'badge-fail', isActive: false, group: 'fail' };
    case 'fail_branch_drift':
      return { key: 'fail_branch_drift', label: 'BRANCH DRIFT', cls: 'badge-fail', isActive: false, group: 'fail' };
    case 'budget_exceeded':
      return { key: 'budget_exceeded', label: 'BUDGET CAP', cls: 'badge-fail', isActive: false, group: 'fail' };
    case 'infra_error':
      return { key: 'infra_error', label: 'INFRA ERROR', cls: 'badge-fail', isActive: false, group: 'fail' };
    case 'error':
    case 'fail':
    case 'failed':
      return { key: 'error', label: 'FAIL', cls: 'badge-fail', isActive: false, group: 'fail' };
    default:
      return {
        key: key || 'unknown',
        label: rawStatus ? String(rawStatus).toUpperCase().replace(/_/g, ' ') : 'UNKNOWN',
        cls: 'badge-neutral',
        isActive: false,
        group: 'fail',
      };
  }
}

function workerStatusMeta(raw) {
  const key = normalizeKey(raw);
  if (key === 'online') return { label: 'ONLINE', badgeCls: 'badge-pass', cardCls: 'is-online', dotCls: 'dot-pass' };
  if (key === 'stale') return { label: 'STALE', badgeCls: 'badge-stale', cardCls: 'is-stale', dotCls: 'dot-queued' };
  return { label: 'OFFLINE', badgeCls: 'badge-offline', cardCls: 'is-offline', dotCls: 'dot-muted' };
}

function riskMeta(raw) {
  const key = normalizeKey(raw);
  if (key === 't2') return { key: 't2', label: 'T2', cls: 'badge-t2', title: RISK_DESCRIPTIONS.t2 };
  if (key === 't0') return { key: 't0', label: 'T0', cls: 'badge-t0', title: RISK_DESCRIPTIONS.t0 };
  return { key: 't1', label: 'T1', cls: 'badge-t1', title: RISK_DESCRIPTIONS.t1 };
}

function formatUsd(val) {
  const n = Number(val);
  if (!Number.isFinite(n)) return '$0.00';
  if (n > 0 && n < 0.01) return `$${n.toFixed(4)}`;
  return `$${n.toFixed(2)}`;
}

function formatPercent(val) {
  const n = Number(val);
  if (!Number.isFinite(n)) return '—';
  // Support both 0..1 ratios and 0..100 percentages
  const pct = n <= 1 && n >= 0 ? n * 100 : n;
  return `${pct.toFixed(1)}%`;
}

function formatTokens(n) {
  const num = Number(n);
  if (!Number.isFinite(num) || num <= 0) return '0';
  if (num >= 1_000_000) return `${(num / 1_000_000).toFixed(2)}M`;
  if (num >= 1_000) return `${(num / 1_000).toFixed(1)}k`;
  return String(Math.round(num));
}

function formatDurationMs(ms) {
  const n = Number(ms);
  if (!Number.isFinite(n) || n < 0) return '—';
  if (n < 1000) return `${Math.round(n)}ms`;
  if (n < 60_000) return `${(n / 1000).toFixed(1)}s`;
  const mins = Math.floor(n / 60_000);
  const secs = Math.round((n % 60_000) / 1000);
  return `${mins}m ${secs}s`;
}

function formatUptimeSec(sec) {
  const n = Number(sec);
  if (!Number.isFinite(n) || n < 0) return '—';
  if (n < 60) return `${Math.floor(n)}s`;
  if (n < 3600) return `${Math.floor(n / 60)}m`;
  const h = Math.floor(n / 3600);
  const m = Math.floor((n % 3600) / 60);
  if (h < 24) return `${h}h ${m}m`;
  const d = Math.floor(h / 24);
  return `${d}d ${h % 24}h`;
}

function parseTimestampMs(raw) {
  if (!raw) return null;
  if (typeof raw === 'number') {
    return raw < 1e12 ? raw * 1000 : raw;
  }
  const parsed = Date.parse(String(raw));
  return Number.isNaN(parsed) ? null : parsed;
}

function formatRelativeTime(raw) {
  const ts = parseTimestampMs(raw);
  if (!ts) return 'never';
  const diffSec = Math.round((Date.now() - ts) / 1000);
  if (diffSec < 0) return 'just now';
  if (diffSec < 5) return 'just now';
  if (diffSec < 60) return `${diffSec}s ago`;
  if (diffSec < 3600) return `${Math.floor(diffSec / 60)}m ago`;
  if (diffSec < 86_400) return `${Math.floor(diffSec / 3600)}h ago`;
  return `${Math.floor(diffSec / 86_400)}d ago`;
}

function formatClockTime(raw) {
  const ts = parseTimestampMs(raw);
  if (!ts) return '—';
  return new Date(ts).toLocaleTimeString([], { hour12: false, hour: '2-digit', minute: '2-digit', second: '2-digit' });
}

function shortSha(sha) {
  if (!sha) return '—';
  const s = String(sha);
  return s.length > 12 ? s.slice(0, 12) : s;
}

function shortId(id) {
  if (!id) return '—';
  const s = String(id);
  return s.length > 14 ? s.slice(0, 14) : s;
}

function formatBytes(bytes) {
  const n = Number(bytes);
  if (!Number.isFinite(n) || n <= 0) return '';
  if (n < 1024) return `${n} B`;
  if (n < 1024 * 1024) return `${(n / 1024).toFixed(1)} KiB`;
  return `${(n / (1024 * 1024)).toFixed(1)} MiB`;
}

function extractArray(payload, ...keys) {
  if (Array.isArray(payload)) return payload;
  if (payload && typeof payload === 'object') {
    for (const k of keys) {
      if (Array.isArray(payload[k])) return payload[k];
    }
  }
  return [];
}

function getRunId(run) {
  if (!run) return '';
  return String(run.run_id ?? run.id ?? '');
}

function getEvidenceFilename(item) {
  if (typeof item === 'string') return item;
  if (!item || typeof item !== 'object') return '';
  return String(item.filename ?? item.name ?? item.path ?? '').split('/').pop() || '';
}

function isImageEvidence(item) {
  const mime = typeof item === 'object' && item ? String(item.mime_type ?? item.mime ?? item.kind ?? '').toLowerCase() : '';
  if (mime.startsWith('image/') || mime === 'image' || mime === 'screenshot') return true;
  const filename = getEvidenceFilename(item);
  const ext = filename.includes('.') ? filename.split('.').pop().toLowerCase() : '';
  return IMAGE_EXTENSIONS.has(ext);
}

/* ============================================================================
 * Toast & Clipboard Utilities
 * ============================================================================ */

function showToast(message, kind = 'info') {
  const stack = document.getElementById('toast-stack');
  if (!stack) return;
  const cls = kind === 'pass' ? 'toast toast-pass' : kind === 'error' ? 'toast toast-error' : 'toast';
  const toast = el(
    'div',
    { className: cls, role: 'status' },
    el('span', { text: message }),
    el('button', {
      type: 'button',
      className: 'btn btn-link btn-xs',
      text: '✕',
      'aria-label': 'Dismiss notification',
      onClick: () => toast.remove(),
    })
  );
  stack.appendChild(toast);
  window.setTimeout(() => {
    if (toast.isConnected) toast.remove();
  }, 4500);
}

async function copyText(text, label = 'Copied') {
  if (!text) return;
  try {
    await navigator.clipboard.writeText(String(text));
    showToast(`${label} copied to clipboard`, 'pass');
  } catch {
    showToast('Clipboard write unavailable in this context', 'error');
  }
}

/* ============================================================================
 * HTTP Client & SSE Live Stream
 * ============================================================================ */

function authHeaders(extra = {}) {
  const headers = { Accept: 'application/json', ...extra };
  if (state.authToken) {
    headers.Authorization = `Bearer ${state.authToken}`;
  }
  return headers;
}

async function apiFetch(path, options = {}) {
  const headers = authHeaders(options.headers || {});
  if (options.body && !headers['Content-Type']) {
    headers['Content-Type'] = 'application/json';
  }
  const resp = await fetch(path, { ...options, headers });
  if (!resp.ok) {
    let detail = `${resp.status} ${resp.statusText}`;
    try {
      const errJson = await resp.json();
      detail = errJson.error || errJson.message || detail;
    } catch {
      try {
        const txt = await resp.text();
        if (txt) detail = txt.slice(0, 220);
      } catch {
        // Ignore
      }
    }
    const err = new Error(detail);
    err.status = resp.status;
    throw err;
  }
  if (resp.status === 204) return null;
  const contentType = resp.headers.get('content-type') || '';
  if (contentType.includes('application/json')) {
    return resp.json();
  }
  return resp.text();
}

function disconnectSse() {
  if (state.sseReconnectTimer) {
    window.clearTimeout(state.sseReconnectTimer);
    state.sseReconnectTimer = null;
  }
  if (state.sseSource) {
    state.sseSource.close();
    state.sseSource = null;
  }
  if (state.sseAbort) {
    state.sseAbort.abort();
    state.sseAbort = null;
  }
}

function setSseStatus(status) {
  state.sseStatus = status;
  const dot = document.getElementById('sse-dot');
  const label = document.getElementById('sse-label');
  if (!dot || !label) return;

  dot.className = 'status-dot';
  if (status === 'live') {
    dot.classList.add('dot-pass', 'dot-pulse');
    label.textContent = 'SSE LIVE';
  } else if (status === 'demo') {
    dot.classList.add('dot-queued');
    label.textContent = 'DEMO MODE';
  } else if (status === 'connecting') {
    dot.classList.add('dot-running');
    label.textContent = 'CONNECTING';
  } else if (status === 'reconnecting') {
    dot.classList.add('dot-queued', 'dot-pulse');
    label.textContent = 'RECONNECTING';
  } else {
    dot.classList.add('dot-block');
    label.textContent = 'DISCONNECTED';
  }
}

function scheduleSseReconnect() {
  if (state.demoMode) return;
  if (state.sseReconnectTimer) return;
  state.sseAttempt += 1;
  const delayMs = Math.min(15_000, 1000 * Math.pow(1.6, Math.min(state.sseAttempt, 6)));
  setSseStatus('reconnecting');
  state.sseReconnectTimer = window.setTimeout(() => {
    state.sseReconnectTimer = null;
    connectSse();
  }, delayMs);
}

function handleSseEvent(eventType, rawData) {
  let payload = null;
  if (rawData) {
    try {
      payload = JSON.parse(rawData);
    } catch {
      payload = { raw: rawData };
    }
  }
  const type = normalizeKey(eventType || payload?.type || payload?.event || 'message');
  scheduleLiveRefresh(type, payload);
}

function scheduleLiveRefresh(eventType, payload) {
  if (state.demoMode) return;
  if (state.refreshDebounceTimer) window.clearTimeout(state.refreshDebounceTimer);
  state.refreshDebounceTimer = window.setTimeout(async () => {
    state.refreshDebounceTimer = null;
    const isWorkerOnly = eventType.includes('worker') || eventType.includes('heartbeat');
    if (isWorkerOnly) {
      await fetchWorkersAndStatus();
      return;
    }
    await refreshDashboard({ quiet: true });
    const touchedRunId = payload?.run_id || payload?.id;
    if (state.selectedRunId && (!touchedRunId || touchedRunId === state.selectedRunId)) {
      await loadRunDetails(state.selectedRunId, { quiet: true });
    }
  }, 350);
}

/** Full state resync: events missed while the stream was down are never replayed. */
async function refreshAll() {
  if (state.demoMode) return;
  await refreshDashboard({ quiet: true });
  if (state.selectedRunId) {
    await loadRunDetails(state.selectedRunId, { quiet: true });
  }
}

/** Mark the stream live; after a drop (attempt > 0) resync everything that may have been missed. */
function onSseOpen() {
  const resync = state.sseAttempt > 0;
  state.sseAttempt = 0;
  setSseStatus('live');
  if (resync) refreshAll().catch(() => {});
}

function connectSse() {
  disconnectSse();
  if (state.demoMode) {
    setSseStatus('demo');
    return;
  }

  setSseStatus(state.sseAttempt > 0 ? 'reconnecting' : 'connecting');

  if (!state.authToken && typeof window.EventSource === 'function') {
    const es = new EventSource('/api/v1/events/stream');
    state.sseSource = es;

    es.onopen = onSseOpen;

    const namedEvents = [
      'run',
      'run_created',
      'run_updated',
      'run_completed',
      'run_event',
      'worker',
      'worker_heartbeat',
      'worker_updated',
      'intake',
      'status',
    ];
    for (const evt of namedEvents) {
      es.addEventListener(evt, (e) => handleSseEvent(evt, e.data));
    }
    es.onmessage = (e) => handleSseEvent('message', e.data);
    es.onerror = () => {
      es.close();
      state.sseSource = null;
      scheduleSseReconnect();
    };
    return;
  }

  // Authenticated fetch-based SSE reader (supports Authorization: Bearer over LAN/tunnels)
  const controller = new AbortController();
  state.sseAbort = controller;

  (async () => {
    try {
      const resp = await fetch('/api/v1/events/stream', {
        headers: authHeaders({ Accept: 'text/event-stream' }),
        signal: controller.signal,
      });
      if (!resp.ok || !resp.body) {
        throw new Error(`SSE HTTP ${resp.status}`);
      }
      onSseOpen();

      const reader = resp.body.getReader();
      const decoder = new TextDecoder();
      let buffer = '';
      let currentEvent = 'message';
      let dataLines = [];

      while (true) {
        const { done, value } = await reader.read();
        if (done) break;
        buffer += decoder.decode(value, { stream: true });
        const lines = buffer.split(/\r?\n/);
        buffer = lines.pop() ?? '';

        for (const line of lines) {
          if (line === '') {
            if (dataLines.length > 0) {
              handleSseEvent(currentEvent, dataLines.join('\n'));
            }
            currentEvent = 'message';
            dataLines = [];
          } else if (line.startsWith('event:')) {
            currentEvent = line.slice(6).trim();
          } else if (line.startsWith('data:')) {
            dataLines.push(line.slice(5).trimStart());
          }
        }
      }
      if (!controller.signal.aborted) {
        scheduleSseReconnect();
      }
    } catch {
      if (!controller.signal.aborted) {
        scheduleSseReconnect();
      }
    }
  })();
}

/* ============================================================================
 * Data Fetching (Live Server vs Explicit Demo Mode)
 * ============================================================================ */

async function fetchWorkersAndStatus() {
  if (state.demoMode) {
    renderTelemetryBar();
    renderFleetStrip();
    return;
  }
  const [statusRes, workersRes] = await Promise.allSettled([
    apiFetch('/api/v1/status'),
    apiFetch('/api/v1/workers'),
  ]);
  if (statusRes.status === 'fulfilled') state.status = statusRes.value;
  if (workersRes.status === 'fulfilled') {
    state.workers = extractArray(workersRes.value, 'workers', 'devices', 'items');
  }
  renderTelemetryBar();
  renderFleetStrip();
}

async function refreshDashboard({ quiet = false } = {}) {
  if (state.demoMode) {
    loadDemoDataIntoState();
    renderAll();
    return;
  }

  const runParams = new URLSearchParams();
  runParams.set('limit', '100');
  if (state.filters.repo) runParams.set('repo', state.filters.repo);

  const needsCompactStats = Boolean(state.compactFilters.repo) || (state.compactFilters.days || 30) !== 30;
  const statsParams = new URLSearchParams();
  statsParams.set('days', String(state.compactFilters.days || 30));
  if (state.compactFilters.repo) statsParams.set('repo', state.compactFilters.repo);

  const findingsParams = new URLSearchParams();
  findingsParams.set('severity', 'BLOCK');
  findingsParams.set('limit', '50');
  if (state.compactFilters.repo) findingsParams.set('repo', state.compactFilters.repo);

  const [healthRes, statusRes, workersRes, runsRes, globalStatsRes, compactStatsRes, findingsRes] = await Promise.allSettled([
    apiFetch('/api/v1/health'),
    apiFetch('/api/v1/status'),
    apiFetch('/api/v1/workers'),
    apiFetch(`/api/v1/runs?${runParams.toString()}`),
    apiFetch('/api/v1/stats?days=30'),
    needsCompactStats ? apiFetch(`/api/v1/stats?${statsParams.toString()}`) : Promise.resolve(null),
    apiFetch(`/api/v1/findings?${findingsParams.toString()}`),
  ]);

  let anySuccess = false;
  if (healthRes.status === 'fulfilled') {
    state.health = healthRes.value;
    anySuccess = true;
  }
  if (statusRes.status === 'fulfilled') {
    state.status = statusRes.value;
    anySuccess = true;
  }
  if (workersRes.status === 'fulfilled') {
    state.workers = extractArray(workersRes.value, 'workers', 'devices', 'items');
    anySuccess = true;
  }
  if (runsRes.status === 'fulfilled') {
    state.runs = extractArray(runsRes.value, 'runs', 'items');
    anySuccess = true;
  }
  if (globalStatsRes.status === 'fulfilled') {
    state.globalStats = globalStatsRes.value;
    anySuccess = true;
  }
  if (needsCompactStats && compactStatsRes.status === 'fulfilled' && compactStatsRes.value) {
    state.compactStats = compactStatsRes.value;
    anySuccess = true;
  } else {
    state.compactStats = state.globalStats;
  }
  if (findingsRes.status === 'fulfilled') {
    state.findings = extractArray(findingsRes.value, 'findings', 'items');
    anySuccess = true;
  }

  if (!anySuccess) {
    const firstErr = [healthRes, statusRes, runsRes].find((r) => r.status === 'rejected');
    state.connectionError = firstErr?.reason?.message || 'Coordinator unreachable at /api/v1/health';
  } else {
    state.connectionError = null;
  }

  populateRepoSelectors();
  renderBanner();
  renderTelemetryBar();
  renderFleetStrip();
  renderRunsList();
  renderCompactionView();

  // Auto-select run from URL hash or most recent run
  const hashRun = parseHashRunId();
  if (hashRun && !state.selectedRunId) {
    state.selectedRunId = hashRun;
    await loadRunDetails(hashRun, { quiet });
  } else if (!state.selectedRunId && state.runs.length > 0) {
    const firstId = getRunId(state.runs[0]);
    if (firstId) {
      state.selectedRunId = firstId;
      await loadRunDetails(firstId, { quiet });
    }
  } else if (state.selectedRunId && !quiet) {
    await loadRunDetails(state.selectedRunId, { quiet: true });
  } else {
    renderProofInspector();
  }
}

async function loadRunDetails(runId, { quiet = false } = {}) {
  if (!runId) return;
  state.selectedRunId = runId;
  updateUrlHash(runId);
  renderRunsList();

  if (state.demoMode) {
    const demo = state.demoStore;
    const rec = demo.runDetails[runId] || demo.runs.find((r) => getRunId(r) === runId) || null;
    state.selectedRunRecord = rec;
    state.selectedProof = demo.proofs[runId] || null;
    state.selectedRunLoading = false;
    state.selectedRunError = rec ? null : `Demo run ${runId} not found`;
    renderProofInspector();
    return;
  }

  if (!quiet) {
    state.selectedRunLoading = true;
    state.selectedRunError = null;
    renderProofInspector();
  }

  const encoded = encodeURIComponent(runId);
  const [runRes, proofRes] = await Promise.allSettled([
    apiFetch(`/api/v1/runs/${encoded}`),
    apiFetch(`/api/v1/runs/${encoded}/proof`),
  ]);

  if (state.selectedRunId !== runId) return; // Stale response guard

  state.selectedRunLoading = false;

  if (runRes.status === 'fulfilled') {
    state.selectedRunRecord = runRes.value;
    state.selectedRunError = null;
  } else {
    state.selectedRunRecord = state.runs.find((r) => getRunId(r) === runId) || null;
    state.selectedRunError = runRes.reason?.message || 'Failed to load run details';
  }

  if (proofRes.status === 'fulfilled') {
    state.selectedProof = proofRes.value;
  } else {
    // Active / queued runs may not yet have a finalized proof-packet.json
    state.selectedProof = state.selectedRunRecord?.proof_packet || state.selectedRunRecord?.proof || null;
  }

  renderProofInspector();
}

async function cancelRun(runId) {
  if (!runId) return;
  if (state.demoMode) {
    const target = state.demoStore.runs.find((r) => getRunId(r) === runId);
    if (target) {
      target.status = 'Interrupted';
      target.phase = 'Failed';
      if (state.demoStore.runDetails[runId]) {
        state.demoStore.runDetails[runId].status = 'Interrupted';
        state.demoStore.runDetails[runId].phase = 'Failed';
        state.demoStore.runDetails[runId].events.push({
          timestamp: new Date().toISOString(),
          phase: 'Failed',
          kind: 'cancelled',
          message: 'Cancellation requested by operator via Proof-Packet UI',
        });
      }
      if (state.demoStore.proofs[runId]) {
        state.demoStore.proofs[runId].status = 'Interrupted';
      }
      const w = state.demoStore.workers.find((wk) => wk.active_run_id === runId);
      if (w) w.active_run_id = null;
      loadDemoDataIntoState();
      renderAll();
      await loadRunDetails(runId);
      showToast(`Cancelled run ${shortId(runId)} (Demo Mode)`, 'pass');
    }
    return;
  }

  try {
    await apiFetch(`/api/v1/runs/${encodeURIComponent(runId)}/cancel`, { method: 'POST' });
    showToast(`Cancellation requested for ${shortId(runId)}`, 'pass');
    await refreshDashboard({ quiet: true });
    if (state.selectedRunId === runId) {
      await loadRunDetails(runId, { quiet: true });
    }
  } catch (err) {
    showToast(`Cancel failed: ${err.message}`, 'error');
  }
}

async function enqueueRunPayload(payload) {
  if (state.demoMode) {
    const newId = `run_demo_${Date.now().toString(36)}`;
    const nowIso = new Date().toISOString();
    const newRun = {
      run_id: newId,
      repo: payload.repo,
      blueprint: payload.blueprint,
      risk_tier: payload.risk_tier || 't1',
      status: 'Queued',
      phase: 'Queued',
      branch: `factory/${payload.blueprint}/${newId.slice(-6)}`,
      task: payload.task || (payload.issue ? `Resolve issue #${payload.issue}` : 'Enqueued run'),
      issue: payload.issue || null,
      builder: payload.builder || 'codex',
      draft_pr: Boolean(payload.draft_pr),
      required_tags: payload.required_tags || [],
      created_at: nowIso,
      updated_at: nowIso,
      cost_usd: 0,
    };
    state.demoStore.runs.unshift(newRun);
    state.demoStore.runDetails[newId] = {
      ...newRun,
      events: [
        { timestamp: nowIso, phase: 'Queued', kind: 'enqueued', message: `Enqueued ${payload.blueprint} run for ${payload.repo}` },
      ],
      turns: [],
      findings: [],
    };
    state.demoStore.proofs[newId] = {
      run_id: newId,
      repo: payload.repo,
      blueprint: payload.blueprint,
      risk_tier: payload.risk_tier || 't1',
      status: 'Queued',
      branch: newRun.branch,
      base_sha: 'e81dd3c4f190',
      verified_tree_sha: null,
      commit_sha: null,
      pr_url: null,
      repro: {
        required: payload.blueprint === 'bugfix' || payload.blueprint === 'security',
        base_failed: null,
        patched_passed: null,
        test_command: null,
        excerpt: null,
      },
      verify: { ok: false, mode: 'pending', tamper_ok: true, secrets_ok: true, steps: [] },
      holdout: { ok: false, skipped: false, infra_error: false, status: 'pending', duration_ms: 0, symptom_summary: null, evidence: [] },
      review: { ok: false, results: [] },
      cost: { total_usd: 0, input_tokens: 0, output_tokens: 0, budget_usd: 2.5 },
      diff_stat: '',
    };
    state.demoStore.status.queued_runs += 1;
    loadDemoDataIntoState();
    renderAll();
    state.activeTab = 'proof';
    syncTabsUi();
    await loadRunDetails(newId);
    showToast(`Enqueued ${payload.blueprint} run ${shortId(newId)} (Demo Mode)`, 'pass');
    return newRun;
  }

  const created = await apiFetch('/api/v1/runs', {
    method: 'POST',
    body: JSON.stringify(payload),
  });
  const createdId = getRunId(created) || getRunId(created?.run);
  showToast(`Enqueued ${payload.blueprint} run${createdId ? ` (${shortId(createdId)})` : ''}`, 'pass');
  await refreshDashboard({ quiet: true });
  if (createdId) {
    state.activeTab = 'proof';
    syncTabsUi();
    await loadRunDetails(createdId);
  }
  return created;
}

/* ============================================================================
 * Repository Selector Synchronization
 * ============================================================================ */

function collectKnownRepos() {
  const set = new Set();
  const statusRepos = extractArray(state.status, 'repos');
  for (const r of statusRepos) {
    const name = typeof r === 'string' ? r : r?.name ?? r?.repo;
    if (name) set.add(String(name));
  }
  for (const run of state.runs) {
    if (run?.repo) set.add(String(run.repo));
  }
  for (const f of state.findings) {
    if (f?.repo) set.add(String(f.repo));
  }
  if (set.size === 0 || state.demoMode) {
    for (const k of Object.keys(KNOWN_REPOS_META)) set.add(k);
  }
  return Array.from(set).sort((a, b) => a.localeCompare(b));
}

function populateRepoSelectors() {
  const repos = collectKnownRepos();
  const selects = [
    { id: 'filter-repo', includeAll: true, current: state.filters.repo },
    { id: 'compact-filter-repo', includeAll: true, current: state.compactFilters.repo },
    { id: 'eq-repo', includeAll: false, current: document.getElementById('eq-repo')?.value || repos[0] || '' },
  ];

  for (const cfg of selects) {
    const sel = document.getElementById(cfg.id);
    if (!sel) continue;
    clearEl(sel);
    if (cfg.includeAll) {
      sel.appendChild(el('option', { value: '', text: 'All repos' }));
    }
    for (const repo of repos) {
      sel.appendChild(el('option', { value: repo, text: repo }));
    }
    if (cfg.current && (cfg.includeAll || repos.includes(cfg.current))) {
      sel.value = cfg.current;
    } else if (!cfg.includeAll && repos.length > 0) {
      sel.value = repos[0];
    }
  }
}

/* ============================================================================
 * Rendering: Banner & Top Telemetry Bar
 * ============================================================================ */

function renderBanner() {
  const banner = document.getElementById('global-banner');
  if (!banner) return;
  clearEl(banner);

  if (state.demoMode) {
    banner.className = 'global-banner banner-demo';
    banner.appendChild(
      el(
        'div',
        { className: 'global-banner-left' },
        el('span', { className: 'badge badge-queued badge-xs', text: 'SIMULATED DATA' }),
        el('span', {
          text: 'Demo Mode is active. Telemetry, fleet workers, Proof Packets, and compaction candidates below are local preview fixtures.',
        })
      )
    );
    banner.appendChild(
      el('button', {
        type: 'button',
        className: 'btn btn-ghost btn-xs',
        text: 'Exit Demo Mode',
        onClick: () => toggleDemoMode(false),
      })
    );
    return;
  }

  if (state.connectionError) {
    banner.className = 'global-banner banner-error';
    banner.appendChild(
      el(
        'div',
        { className: 'global-banner-left' },
        el('span', { className: 'badge badge-fail badge-xs', text: 'COORDINATOR UNREACHABLE' }),
        el('span', {
          text: `${state.connectionError}. Start factory-server or click Demo Mode to inspect the UI layout offline.`,
        })
      )
    );
    banner.appendChild(
      el(
        'div',
        { style: { display: 'flex', gap: '6px' } },
        el('button', {
          type: 'button',
          className: 'btn btn-ghost btn-xs',
          text: 'Retry',
          onClick: () => refreshDashboard(),
        }),
        el('button', {
          type: 'button',
          className: 'btn btn-ghost btn-xs',
          text: 'Preview Demo Mode',
          onClick: () => toggleDemoMode(true),
        })
      )
    );
    return;
  }

  banner.className = 'global-banner hidden';
}

function renderTelemetryBar() {
  const modeBadge = document.getElementById('server-mode-badge');
  const healthMeta = document.getElementById('server-health-meta');
  const kpiPassRate = document.getElementById('kpi-pass-rate');
  const kpiPassAt1 = document.getElementById('kpi-pass-at-1');
  const kpiActiveQueued = document.getElementById('kpi-active-queued');
  const kpiWorkers = document.getElementById('kpi-workers');
  const kpiSpend = document.getElementById('kpi-spend');

  if (state.demoMode) {
    modeBadge.className = 'badge badge-queued badge-xs';
    modeBadge.textContent = 'DEMO';
    healthMeta.textContent = 'demo · up 14h 22m · sqlite-wal';
  } else if (state.health && state.health.ok !== false) {
    modeBadge.className = 'badge badge-pass badge-xs';
    modeBadge.textContent = String(state.health.mode || 'COORDINATOR').toUpperCase();
    const ver = state.health.version ? `v${String(state.health.version).replace(/^v/, '')}` : 'online';
    const up = state.health.uptime_sec !== undefined ? `up ${formatUptimeSec(state.health.uptime_sec)}` : 'healthy';
    const db = state.health.db_backend ? ` · ${state.health.db_backend}` : '';
    healthMeta.textContent = `${ver} · ${up}${db}`;
  } else {
    modeBadge.className = 'badge badge-fail badge-xs';
    modeBadge.textContent = 'OFFLINE';
    healthMeta.textContent = state.connectionError ? 'Coordinator unreachable' : 'Connecting…';
  }

  const stats = state.globalStats || {};
  kpiPassRate.textContent = stats.pass_rate !== undefined && stats.pass_rate !== null ? formatPercent(stats.pass_rate) : '—';
  kpiPassAt1.textContent = stats.pass_at_1 !== undefined && stats.pass_at_1 !== null ? formatPercent(stats.pass_at_1) : '—';

  const activeRuns =
    state.status?.active_runs ??
    state.runs.filter((r) => statusMeta(r.status).key === 'running').length;
  const queuedRuns =
    state.status?.queued_runs ??
    state.runs.filter((r) => statusMeta(r.status).key === 'queued').length;
  kpiActiveQueued.textContent = `${activeRuns} / ${queuedRuns}`;

  const workersOnline =
    state.status?.workers_online ??
    state.workers.filter((w) => normalizeKey(w.status) === 'online').length;
  kpiWorkers.textContent = `${workersOnline} / ${state.workers.length}`;

  const totalUsd =
    stats.total_usd ??
    stats.total_cost_usd ??
    stats.cost_breakdown?.total_usd ??
    state.runs.reduce((acc, r) => acc + (Number(r.cost_usd ?? r.cost?.total_usd) || 0), 0);
  kpiSpend.textContent = formatUsd(totalUsd);
}

/* ============================================================================
 * Rendering: Fleet Devices Strip
 * ============================================================================ */

function renderFleetStrip() {
  const grid = document.getElementById('fleet-grid');
  const summary = document.getElementById('fleet-summary-count');
  if (!grid || !summary) return;
  clearEl(grid);

  const onlineCount = state.workers.filter((w) => normalizeKey(w.status) === 'online').length;
  summary.textContent = `${onlineCount} online · ${state.workers.length} total`;

  if (state.workers.length === 0) {
    grid.appendChild(
      el(
        'div',
        { className: 'fleet-empty' },
        el('span', {
          text: 'No fleet workers registered yet. Connect a device via factory worker --server <url> (Workstation-macOS, Workstation-Linux, Laptop-Windows).',
        }),
        el('span', { className: 'mono', text: 'GET /api/v1/workers -> []' })
      )
    );
    return;
  }

  for (const w of state.workers) {
    const ws = workerStatusMeta(w.status);
    const label = w.label || w.worker_id || 'Unnamed Worker';
    const osArch = [w.os || 'auto', w.arch || 'auto'].join('/');
    const tags = Array.isArray(w.tags) ? w.tags : [];
    const activeRunId = w.active_run_id || null;

    const card = el(
      'article',
      { className: `worker-card ${ws.cardCls}` },
      el(
        'div',
        { className: 'worker-card-top' },
        el(
          'div',
          { className: 'worker-identity' },
          el('span', { className: `status-dot ${ws.dotCls}`, 'aria-hidden': 'true' }),
          el('span', { className: 'worker-label', text: label, title: `${label} (${w.worker_id || ''})` })
        ),
        el('span', { className: `badge badge-xs ${ws.badgeCls}`, text: ws.label })
      ),
      el(
        'div',
        { className: 'worker-meta-row mono' },
        el('span', { text: osArch }),
        el('span', {
          text: `hb ${formatRelativeTime(w.last_heartbeat_at)}`,
          title: w.last_heartbeat_at ? `Last heartbeat: ${w.last_heartbeat_at}` : 'No heartbeat received',
        })
      ),
      tags.length > 0
        ? el(
            'div',
            { className: 'worker-tags' },
            tags.map((t) => el('span', { className: 'tag-chip', text: t }))
          )
        : null,
      activeRunId
        ? el(
            'div',
            null,
            el(
              'button',
              {
                type: 'button',
                className: 'worker-active-link',
                title: `Inspect active run ${activeRunId}`,
                onClick: () => {
                  state.activeTab = 'proof';
                  syncTabsUi();
                  loadRunDetails(activeRunId);
                },
              },
              el('span', { className: 'status-dot dot-running', 'aria-hidden': 'true' }),
              el('span', { text: `RUN ${shortId(activeRunId)}` })
            )
          )
        : null
    );
    grid.appendChild(card);
  }
}

/* ============================================================================
 * Rendering: Runs Queue & History Sidebar
 * ============================================================================ */

function getFilteredRuns() {
  const q = state.filters.search.trim().toLowerCase();
  const repoFilter = state.filters.repo;
  const statusFilter = state.filters.status;

  return state.runs.filter((run) => {
    if (repoFilter && run.repo !== repoFilter) return false;
    const sm = statusMeta(run.status);
    if (statusFilter && sm.group !== statusFilter && sm.key !== statusFilter) return false;
    if (q) {
      const hay = [
        getRunId(run),
        run.repo,
        run.branch,
        run.blueprint,
        run.task,
        run.issue,
        run.phase,
      ]
        .filter(Boolean)
        .join(' ')
        .toLowerCase();
      if (!hay.includes(q)) return false;
    }
    return true;
  });
}

function renderRunsList() {
  const container = document.getElementById('runs-list');
  const countEl = document.getElementById('runs-count');
  if (!container || !countEl) return;
  clearEl(container);

  const filtered = getFilteredRuns();
  countEl.textContent = `${filtered.length}${filtered.length !== state.runs.length ? ` / ${state.runs.length}` : ''}`;

  if (filtered.length === 0) {
    container.appendChild(
      el(
        'div',
        { className: 'empty-state empty-state-compact' },
        el('p', { className: 'empty-title', text: state.runs.length === 0 ? 'No runs recorded yet' : 'No matching runs' }),
        el('p', {
          className: 'empty-desc',
          text:
            state.runs.length === 0
              ? 'Enqueue a Blueprint run to execute inside a fail-closed sandbox.'
              : 'Adjust the repo, status, or search filter.',
        }),
        state.runs.length === 0
          ? el(
              'div',
              { className: 'empty-actions' },
              el('button', {
                type: 'button',
                className: 'btn btn-primary btn-xs',
                text: '+ Enqueue Run',
                onClick: () => openEnqueueDrawer(),
              })
            )
          : null
      )
    );
    return;
  }

  for (const run of filtered) {
    const id = getRunId(run);
    const sm = statusMeta(run.status);
    const rm = riskMeta(run.risk_tier);
    const isSelected = id === state.selectedRunId;
    const costVal = run.cost_usd ?? run.cost?.total_usd;
    const taskSnippet = run.task || (run.issue ? `Issue #${run.issue}` : run.branch || '—');

    const item = el(
      'div',
      {
        className: `run-item${isSelected ? ' is-selected' : ''}`,
        role: 'option',
        tabindex: '0',
        'aria-selected': isSelected ? 'true' : 'false',
        onClick: () => {
          state.activeTab = 'proof';
          syncTabsUi();
          loadRunDetails(id);
        },
        onKeydown: (e) => {
          if (e.key === 'Enter' || e.key === ' ') {
            e.preventDefault();
            state.activeTab = 'proof';
            syncTabsUi();
            loadRunDetails(id);
          }
        },
      },
      el(
        'div',
        { className: 'run-item-row' },
        el(
          'div',
          { className: 'run-item-left' },
          el(
            'span',
            { className: `badge badge-xs ${sm.cls}` },
            sm.key === 'running' ? el('span', { className: 'status-dot dot-running', 'aria-hidden': 'true' }) : null,
            sm.label
          ),
          el('span', { className: 'run-repo-name', text: run.repo || 'unknown' })
        ),
        el('span', { className: `badge badge-xs ${rm.cls}`, text: rm.label, title: rm.title })
      ),
      el(
        'div',
        { className: 'run-item-row' },
        el(
          'div',
          { className: 'run-item-left' },
          el('span', { className: 'tag-chip', text: normalizeKey(run.blueprint) || 'feature' }),
          run.phase && sm.isActive ? el('span', { className: 'tag-chip', text: String(run.phase) }) : null
        ),
        el('span', { className: 'run-id-chip mono', text: shortId(id), title: id })
      ),
      el('div', { className: 'run-task-preview', text: taskSnippet, title: taskSnippet }),
      el(
        'div',
        { className: 'run-item-footer mono' },
        el('span', { text: formatRelativeTime(run.updated_at || run.created_at) }),
        costVal !== undefined && costVal !== null ? el('span', { text: formatUsd(costVal) }) : null,
        sm.isActive
          ? el('button', {
              type: 'button',
              className: 'btn btn-danger-ghost btn-xs run-cancel-inline',
              text: 'Cancel',
              onClick: (e) => {
                e.stopPropagation();
                cancelRun(id);
              },
            })
          : null
      )
    );
    container.appendChild(item);
  }
}

/* ============================================================================
 * Rendering: 1-Page Proof Packet Inspector
 * ============================================================================ */

function unwrapRunRecord(raw) {
  if (!raw || typeof raw !== 'object') return { run: null, events: [], turns: [], findings: [] };
  const base = raw.run && typeof raw.run === 'object' ? raw.run : raw;
  const events = extractArray(raw, 'events', 'run_events');
  const turns = extractArray(raw, 'turns', 'agent_turns');
  const findings = extractArray(raw, 'findings', 'review_findings');
  return { run: base, events, turns, findings };
}

function renderProofInspector() {
  const container = document.getElementById('proof-container');
  if (!container) return;
  clearEl(container);

  if (state.selectedRunLoading) {
    container.appendChild(
      el(
        'div',
        { className: 'empty-state' },
        el('p', { className: 'empty-title', text: 'Loading Proof Packet…' }),
        el('p', { className: 'empty-desc mono', text: state.selectedRunId || '' })
      )
    );
    return;
  }

  if (!state.selectedRunId || (!state.selectedRunRecord && !state.selectedProof)) {
    container.appendChild(
      el(
        'div',
        { className: 'empty-state' },
        el('p', { className: 'empty-title', text: 'Select a run to inspect its Proof Packet' }),
        el('p', {
          className: 'empty-desc',
          text: 'Review proof, not raw diffs: Repro Gate transitions, Anti-Tamper + Secret Scans, External Holdout Evidence, and Cross-Model Review Verdicts appear here.',
        }),
        el(
          'div',
          { className: 'empty-actions' },
          el('button', {
            type: 'button',
            className: 'btn btn-primary btn-sm',
            text: '+ Enqueue Run',
            onClick: () => openEnqueueDrawer(),
          }),
          !state.demoMode && state.runs.length === 0
            ? el('button', {
                type: 'button',
                className: 'btn btn-ghost btn-sm',
                text: 'Inspect Demo Proof Packet',
                onClick: () => toggleDemoMode(true),
              })
            : null
        )
      )
    );
    return;
  }

  const { run, events, turns, findings: runFindings } = unwrapRunRecord(state.selectedRunRecord);
  const proof = state.selectedProof || {};
  const runId = proof.run_id || getRunId(run) || state.selectedRunId;
  const repo = proof.repo || run?.repo || 'unknown';
  const blueprint = normalizeKey(proof.blueprint || run?.blueprint || 'feature');
  const risk = riskMeta(proof.risk_tier || run?.risk_tier || 't1');
  const sm = statusMeta(proof.status || run?.status);
  const branch = proof.branch || run?.branch || '—';
  const baseSha = proof.base_sha || run?.base_sha || null;
  const treeSha = proof.verified_tree_sha || run?.verified_tree_sha || null;
  const commitSha = proof.commit_sha || run?.commit_sha || null;
  const prUrl = proof.pr_url || run?.pr_url || null;
  const cost = proof.cost || {
    total_usd: run?.cost_usd ?? 0,
    input_tokens: run?.input_tokens ?? 0,
    output_tokens: run?.output_tokens ?? 0,
    budget_usd: run?.budget_usd ?? null,
  };

  // 1. Hero Header Card
  container.appendChild(
    buildProofHeaderCard({
      runId,
      repo,
      blueprint,
      risk,
      sm,
      phase: run?.phase,
      task: run?.task,
      issue: run?.issue,
      workerId: run?.worker_id,
      branch,
      baseSha,
      treeSha,
      commitSha,
      prUrl,
      cost,
      proof,
    })
  );

  // 2. 2-Column Proof Matrix (Repro Gate + Verify/Anti-Tamper + Holdout/Evidence + Review Swarm)
  const matrix = el(
    'div',
    { className: 'proof-matrix' },
    buildReproGateCard(proof.repro, blueprint),
    buildVerifyCard(proof.verify),
    buildHoldoutCard(proof.holdout, runId),
    buildReviewSwarmCard(proof.review, runFindings)
  );
  container.appendChild(matrix);

  // 3. Collapsible Diff Stat
  container.appendChild(buildDiffStatCard(proof.diff_stat));

  // 4. Live Event Timeline & Builder/Reviewer Turns
  container.appendChild(buildTimelineTurnsCard(events, turns));
}

function buildProvenanceCell(label, value, copyValue, extraBadge) {
  return el(
    'div',
    { className: 'prov-cell' },
    el('span', { className: 'prov-label', text: label }),
    el(
      'div',
      { className: 'prov-value-row' },
      el('span', { className: 'prov-value mono', text: value || '—', title: copyValue || value || '' }),
      extraBadge || null,
      copyValue
        ? el('button', {
            type: 'button',
            className: 'copy-mini-btn',
            text: 'copy',
            title: `Copy ${label}`,
            onClick: () => copyText(copyValue, label),
          })
        : null
    )
  );
}

function buildProofHeaderCard(info) {
  const safePr = safeUrl(info.prUrl);
  const totalUsd = Number(info.cost?.total_usd) || 0;
  const budgetUsd = info.cost?.budget_usd !== undefined && info.cost?.budget_usd !== null ? Number(info.cost.budget_usd) : null;
  const pct = budgetUsd && budgetUsd > 0 ? Math.min(100, (totalUsd / budgetUsd) * 100) : null;
  const barCls = pct !== null ? (pct >= 90 ? 'budget-fill is-danger' : pct >= 70 ? 'budget-fill is-warn' : 'budget-fill') : 'budget-fill';

  return el(
    'section',
    { className: 'card proof-hero', 'aria-label': 'Proof packet summary' },
    el(
      'div',
      { className: 'proof-hero-top' },
      el(
        'div',
        { className: 'proof-hero-identity' },
        el(
          'div',
          { className: 'proof-title-row' },
          el(
            'span',
            { className: `badge badge-lg ${info.sm.cls}` },
            info.sm.key === 'running' ? el('span', { className: 'status-dot dot-running', 'aria-hidden': 'true' }) : null,
            info.sm.label
          ),
          el('h1', { className: 'proof-repo-heading', text: info.repo }),
          el('span', { className: 'badge badge-subtle', text: info.blueprint }),
          el('span', { className: `badge ${info.risk.cls}`, text: info.risk.label, title: info.risk.title }),
          info.phase ? el('span', { className: 'tag-chip', text: `phase:${info.phase}` }) : null,
          info.issue ? el('span', { className: 'tag-chip', text: `#${info.issue}` }) : null
        ),
        el(
          'div',
          { className: 'proof-run-id mono' },
          `RUN ${info.runId}`,
          info.workerId ? ` · worker ${info.workerId}` : ''
        )
      ),
      el(
        'div',
        { className: 'proof-hero-actions' },
        safePr
          ? el('a', {
              className: 'btn btn-primary btn-sm',
              href: safePr,
              target: '_blank',
              rel: 'noopener noreferrer',
              text: 'Open PR / MR ↗',
            })
          : null,
        el('button', {
          type: 'button',
          className: 'btn btn-ghost btn-sm',
          text: 'Copy Proof JSON',
          onClick: () => copyText(JSON.stringify(info.proof, null, 2), 'Proof Packet JSON'),
        }),
        info.sm.isActive
          ? el('button', {
              type: 'button',
              className: 'btn btn-danger-ghost btn-sm',
              text: 'Cancel Run',
              onClick: () => cancelRun(info.runId),
            })
          : null
      )
    ),
    info.task ? el('div', { className: 'proof-task-box', text: info.task }) : null,
    el(
      'div',
      { className: 'provenance-grid' },
      buildProvenanceCell('Branch', info.branch, info.branch !== '—' ? info.branch : null),
      buildProvenanceCell('Base SHA', shortSha(info.baseSha), info.baseSha),
      buildProvenanceCell(
        'Verified Tree SHA',
        shortSha(info.treeSha),
        info.treeSha,
        info.treeSha ? el('span', { className: 'badge badge-pass badge-xs', text: 'SEALED' }) : null
      ),
      buildProvenanceCell('Commit SHA', shortSha(info.commitSha), info.commitSha),
      el(
        'div',
        { className: 'prov-cell cost-meter' },
        el('span', { className: 'prov-label', text: budgetUsd ? `Cost / Budget (${formatUsd(budgetUsd)})` : 'Recorded Cost' }),
        el(
          'div',
          { className: 'cost-row mono' },
          el('span', { className: 'cost-usd', text: formatUsd(totalUsd) }),
          el('span', {
            className: 'cost-tokens',
            text: `${formatTokens(info.cost?.input_tokens)} in · ${formatTokens(info.cost?.output_tokens)} out`,
          })
        ),
        pct !== null
          ? el(
              'div',
              { className: 'budget-track', title: `${pct.toFixed(1)}% of ${formatUsd(budgetUsd)} budget` },
              el('div', { className: barCls, style: { width: `${pct}%` } })
            )
          : null
      )
    )
  );
}

function buildReproGateCard(repro, blueprint) {
  const required = Boolean(repro?.required);
  let headerBadge = el('span', { className: 'badge badge-neutral', text: 'NOT REQUIRED' });
  if (required) {
    if (repro.base_failed === true && repro.patched_passed === true) {
      headerBadge = el('span', { className: 'badge badge-pass', text: 'VERIFIED' });
    } else if (repro.base_failed === false || repro.patched_passed === false) {
      headerBadge = el('span', { className: 'badge badge-fail', text: 'GATE FAILED' });
    } else {
      headerBadge = el('span', { className: 'badge badge-running', text: 'PENDING' });
    }
  }

  const bodyChildren = [];
  if (!required) {
    bodyChildren.push(
      el('p', {
        className: 'empty-desc',
        text: `Repro-first gate is not required for the "${blueprint}" Blueprint. Mandatory for bugfix and security Blueprints.`,
      })
    );
  } else {
    const baseState =
      repro.base_failed === true
        ? { text: 'FAILED (Expected)', cls: 'stage-expected-fail', badge: 'badge-block', short: 'FAILED' }
        : repro.base_failed === false
          ? { text: 'PASSED (Invalid Repro)', cls: 'stage-warn', badge: 'badge-queued', short: 'NO REPRO' }
          : { text: 'PENDING', cls: '', badge: 'badge-neutral', short: 'PENDING' };

    const patchedState =
      repro.patched_passed === true
        ? { text: 'PASSED', cls: 'stage-pass', badge: 'badge-pass', short: 'PASSED' }
        : repro.patched_passed === false
          ? { text: 'FAILED', cls: 'stage-expected-fail', badge: 'badge-fail', short: 'FAILED' }
          : { text: 'PENDING', cls: '', badge: 'badge-neutral', short: 'PENDING' };

    bodyChildren.push(
      el(
        'div',
        { className: 'repro-transition' },
        el(
          'div',
          { className: `repro-stage ${baseState.cls}` },
          el('span', { className: 'repro-stage-label mono', text: 'base_sha' }),
          el('span', { className: `badge ${baseState.badge}`, text: baseState.short }),
          el('span', { className: 'muted-count', text: baseState.text })
        ),
        el('div', { className: 'repro-arrow', text: '──▶', 'aria-hidden': 'true' }),
        el(
          'div',
          { className: `repro-stage ${patchedState.cls}` },
          el('span', { className: 'repro-stage-label mono', text: 'patched' }),
          el('span', { className: `badge ${patchedState.badge}`, text: patchedState.short }),
          el('span', { className: 'muted-count', text: patchedState.text })
        )
      )
    );

    if (repro.test_command) {
      bodyChildren.push(
        el(
          'div',
          { className: 'cmd-strip' },
          el('code', { text: `$ ${repro.test_command}` }),
          el('button', {
            type: 'button',
            className: 'copy-mini-btn',
            text: 'copy',
            onClick: () => copyText(repro.test_command, 'Test command'),
          })
        )
      );
    }

    if (repro.excerpt) {
      bodyChildren.push(el('pre', { className: 'code-block', text: repro.excerpt }));
    }
  }

  return el(
    'section',
    { className: 'card', 'aria-label': 'Repro gate' },
    el(
      'div',
      { className: 'card-header' },
      el('div', { className: 'card-title-group' }, el('h2', { className: 'card-title', text: 'Repro Gate' })),
      headerBadge
    ),
    el('div', { className: 'card-body' }, bodyChildren)
  );
}

function buildVerifyCard(verify) {
  const hasVerify = Boolean(verify && typeof verify === 'object');
  const steps = Array.isArray(verify?.steps) ? verify.steps : [];
  const overallBadge = !hasVerify || verify.mode === 'pending'
    ? el('span', { className: 'badge badge-neutral', text: 'PENDING' })
    : verify.ok
      ? el('span', { className: 'badge badge-pass', text: 'PASS' })
      : el('span', { className: 'badge badge-fail', text: 'FAIL' });

  const tamperBadge = !hasVerify
    ? el('span', { className: 'badge badge-neutral badge-xs', text: '—' })
    : verify.tamper_ok
      ? el('span', { className: 'badge badge-pass badge-xs', text: 'INTACT' })
      : el('span', { className: 'badge badge-fail badge-xs', text: 'TAMPERED' });

  const secretsBadge = !hasVerify
    ? el('span', { className: 'badge badge-neutral badge-xs', text: '—' })
    : verify.secrets_ok
      ? el('span', { className: 'badge badge-pass badge-xs', text: 'CLEAN' })
      : el('span', { className: 'badge badge-fail badge-xs', text: 'LEAK BLOCKED' });

  return el(
    'section',
    { className: 'card', 'aria-label': 'Deterministic verify and anti-tamper' },
    el(
      'div',
      { className: 'card-header' },
      el(
        'div',
        { className: 'card-title-group' },
        el('h2', { className: 'card-title', text: 'Deterministic Verify & Anti-Tamper' }),
        verify?.mode ? el('span', { className: 'tag-chip', text: verify.mode }) : null
      ),
      overallBadge
    ),
    el(
      'div',
      { className: 'card-body' },
      el(
        'div',
        { className: 'invariant-row' },
        el('div', { className: 'invariant-box' }, el('span', { className: 'invariant-name', text: 'Anti-Tamper Guard' }), tamperBadge),
        el('div', { className: 'invariant-box' }, el('span', { className: 'invariant-name', text: 'Secret Scan (gitleaks)' }), secretsBadge)
      ),
      steps.length > 0
        ? el(
            'div',
            { className: 'steps-pills' },
            steps.map((step) => {
              const stepOk = step.ok === true || normalizeKey(step.status) === 'pass';
              return el(
                'div',
                {
                  className: `step-pill ${stepOk ? 'is-pass' : 'is-fail'}`,
                  title: step.command || step.name || '',
                },
                el('span', {
                  className: `status-dot ${stepOk ? 'dot-pass' : 'dot-block'}`,
                  'aria-hidden': 'true',
                }),
                el('span', { text: step.name || 'step' }),
                el('span', { className: 'step-duration', text: formatDurationMs(step.duration_ms) })
              );
            })
          )
        : el('p', { className: 'empty-desc', text: 'No verification steps recorded yet.' })
    )
  );
}

function buildHoldoutCard(holdout, runId) {
  const hasHoldout = Boolean(holdout && typeof holdout === 'object');
  let badge = el('span', { className: 'badge badge-neutral', text: 'PENDING' });
  if (hasHoldout) {
    if (holdout.skipped) {
      badge = el('span', { className: 'badge badge-skipped', text: 'SKIPPED (77)' });
    } else if (holdout.infra_error) {
      badge = el('span', { className: 'badge badge-fail', text: 'INFRA ERROR (3)' });
    } else if (holdout.ok) {
      badge = el('span', { className: 'badge badge-pass', text: 'PASS (0)' });
    } else if (normalizeKey(holdout.status) === 'pending') {
      badge = el('span', { className: 'badge badge-neutral', text: 'PENDING' });
    } else {
      badge = el('span', { className: 'badge badge-fail', text: String(holdout.status || 'FAIL').toUpperCase() });
    }
  }

  const evidenceList = Array.isArray(holdout?.evidence) ? holdout.evidence : [];

  return el(
    'section',
    { className: 'card', 'aria-label': 'External holdout and visual evidence' },
    el(
      'div',
      { className: 'card-header' },
      el(
        'div',
        { className: 'card-title-group' },
        el('h2', { className: 'card-title', text: 'External Holdout & Visual Evidence' }),
        holdout?.duration_ms ? el('span', { className: 'tag-chip', text: formatDurationMs(holdout.duration_ms) }) : null
      ),
      badge
    ),
    el(
      'div',
      { className: 'card-body' },
      holdout?.symptom_summary
        ? el(
            'div',
            { className: 'symptom-box' },
            el('span', { className: 'symptom-header mono', text: 'Sanitized Symptom Summary (FACTORY_SYMPTOM_FILE)' }),
            el('pre', { className: 'code-block', text: holdout.symptom_summary })
          )
        : null,
      evidenceList.length > 0
        ? el(
            'div',
            { className: 'evidence-grid' },
            evidenceList.map((item) => buildEvidenceTile(item, runId))
          )
        : el('p', {
            className: 'empty-desc',
            text: holdout?.skipped
              ? 'Holdout suite returned exit 77 (skipped stub). No evidence artifacts emitted.'
              : 'No holdout evidence artifacts attached to this run.',
          })
    )
  );
}

function buildEvidenceTile(item, runId) {
  const filename = getEvidenceFilename(item);
  const isImg = isImageEvidence(item);
  const sizeLabel = formatBytes(item?.size_bytes);
  const demoInlineUrl = item?.demo_data_url || null;
  const endpointUrl = `/api/v1/runs/${encodeURIComponent(runId)}/evidence/${encodeURIComponent(filename)}`;

  const thumbWrap = el('div', { className: 'evidence-thumb-wrap' });
  if (isImg) {
    if (demoInlineUrl) {
      thumbWrap.appendChild(el('img', { className: 'evidence-thumb-img', src: demoInlineUrl, alt: filename, loading: 'lazy' }));
    } else if (!state.authToken) {
      thumbWrap.appendChild(el('img', { className: 'evidence-thumb-img', src: endpointUrl, alt: filename, loading: 'lazy' }));
    } else {
      thumbWrap.appendChild(el('span', { className: 'evidence-log-icon', text: 'IMG · CLICK' }));
    }
  } else {
    const ext = filename.includes('.') ? filename.split('.').pop().toUpperCase() : 'LOG';
    thumbWrap.appendChild(el('span', { className: 'evidence-log-icon', text: ext }));
  }

  return el(
    'button',
    {
      type: 'button',
      className: 'evidence-tile',
      title: `Inspect ${filename}`,
      onClick: () => openEvidenceLightbox(runId, item),
    },
    thumbWrap,
    el(
      'div',
      { className: 'evidence-caption' },
      el('span', { className: 'evidence-name', text: filename }),
      el('span', { className: 'evidence-meta mono', text: item?.caption || sizeLabel || (isImg ? 'image' : 'text log') })
    )
  );
}

function buildReviewSwarmCard(review, runFindings) {
  const results = Array.isArray(review?.results) ? review.results : [];
  const hasResults = results.length > 0;
  const overallBadge = !hasResults
    ? el('span', { className: 'badge badge-neutral', text: 'PENDING' })
    : review.ok
      ? el('span', { className: 'badge badge-pass', text: 'PASS' })
      : el('span', { className: 'badge badge-block', text: 'BLOCK' });

  // Merge findings from run record and nested reviewer results (deduplicated)
  const mergedFindings = [];
  const seenKey = new Set();
  const pushFinding = (f, fallbackRole) => {
    if (!f || typeof f !== 'object') return;
    const role = f.role || f.reviewer_role || fallbackRole || 'reviewer';
    const severity = normalizeKey(f.severity || 'nit').toUpperCase();
    const file = f.file || f.path || '(general)';
    const line = f.line ?? f.start_line ?? '';
    const message = f.message || f.description || f.title || '';
    const key = `${role}|${severity}|${file}|${line}|${message}`;
    if (seenKey.has(key)) return;
    seenKey.add(key);
    mergedFindings.push({
      role,
      severity: severity === 'BLOCK' ? 'BLOCK' : 'NIT',
      file,
      line,
      message,
      suggestion: f.suggestion || f.fix || null,
      rule: f.rule || f.category || null,
    });
  };

  for (const r of results) {
    if (Array.isArray(r.findings)) {
      for (const f of r.findings) pushFinding(f, r.role);
    }
  }
  for (const f of runFindings || []) {
    pushFinding(f, f.role);
  }

  const blockCount = mergedFindings.filter((f) => f.severity === 'BLOCK').length;
  const nitCount = mergedFindings.filter((f) => f.severity === 'NIT').length;

  const filteredFindings = mergedFindings.filter((f) => {
    if (state.findingsFilter === 'block') return f.severity === 'BLOCK';
    if (state.findingsFilter === 'nit') return f.severity === 'NIT';
    return true;
  });

  // Group findings by file
  const grouped = new Map();
  for (const f of filteredFindings) {
    if (!grouped.has(f.file)) grouped.set(f.file, []);
    grouped.get(f.file).push(f);
  }

  return el(
    'section',
    { className: 'card', 'aria-label': 'Cross-model review swarm' },
    el(
      'div',
      { className: 'card-header' },
      el('div', { className: 'card-title-group' }, el('h2', { className: 'card-title', text: 'Cross-Model Review Swarm' })),
      overallBadge
    ),
    el(
      'div',
      { className: 'card-body' },
      hasResults
        ? el(
            'div',
            { className: 'review-roles-grid' },
            results.map((r) => {
              const verdictKey = normalizeKey(r.verdict || r.status || (r.ok === true ? 'pass' : r.ok === false ? 'block' : 'pending'));
              const isPass = verdictKey === 'pass' || verdictKey === 'ok' || verdictKey === 'approve';
              const isBlock = verdictKey === 'block' || verdictKey === 'fail' || verdictKey === 'error';
              const badgeCls = isPass ? 'badge-pass' : isBlock ? 'badge-block' : 'badge-neutral';
              const cardCls = isPass ? 'is-pass' : isBlock ? 'is-block' : '';
              const cliModel = [r.cli, r.model].filter(Boolean).join(' · ');

              return el(
                'div',
                { className: `reviewer-card ${cardCls}` },
                el(
                  'div',
                  { className: 'reviewer-top' },
                  el('span', { className: 'reviewer-role', text: r.label || String(r.role || 'reviewer') }),
                  el('span', { className: `badge badge-xs ${badgeCls}`, text: isPass ? 'PASS' : isBlock ? 'BLOCK' : verdictKey.toUpperCase() })
                ),
                el(
                  'div',
                  { className: 'reviewer-cli-row' },
                  cliModel ? el('span', { className: 'tag-chip', text: cliModel }) : null,
                  r.duration_ms ? el('span', { className: 'tag-chip', text: formatDurationMs(r.duration_ms) }) : null
                ),
                r.summary ? el('div', { className: 'reviewer-summary', text: r.summary }) : null
              );
            })
          )
        : el('p', { className: 'empty-desc', text: 'Awaiting stateless cross-model review swarm.' }),
      mergedFindings.length > 0
        ? el(
            'div',
            { className: 'findings-section' },
            el(
              'div',
              { className: 'findings-toolbar' },
              el('span', { className: 'section-eyebrow', text: `Structured Findings (${mergedFindings.length})` }),
              el(
                'div',
                { className: 'pill-filters' },
                [
                  { id: 'all', label: `All (${mergedFindings.length})` },
                  { id: 'block', label: `BLOCK (${blockCount})` },
                  { id: 'nit', label: `NIT (${nitCount})` },
                ].map((p) =>
                  el('button', {
                    type: 'button',
                    className: `pill-btn${state.findingsFilter === p.id ? ' is-active' : ''}`,
                    text: p.label,
                    onClick: () => {
                      state.findingsFilter = p.id;
                      renderProofInspector();
                    },
                  })
                )
              )
            ),
            Array.from(grouped.entries()).map(([file, items]) =>
              el(
                'div',
                { className: 'finding-file-group' },
                el(
                  'div',
                  { className: 'finding-file-header' },
                  el('span', { text: file }),
                  el('span', { className: 'muted-count', text: `${items.length}` })
                ),
                items.map((f) =>
                  el(
                    'div',
                    { className: 'finding-row' },
                    el(
                      'div',
                      { className: 'finding-row-top' },
                      el('span', {
                        className: `badge badge-xs ${f.severity === 'BLOCK' ? 'badge-block' : 'badge-nit'}`,
                        text: f.severity,
                      }),
                      el('span', {
                        className: 'finding-loc',
                        text: f.line ? `${f.file}:${f.line}` : f.file,
                      }),
                      el('span', { className: 'tag-chip', text: f.role }),
                      f.rule ? el('span', { className: 'tag-chip', text: f.rule }) : null
                    ),
                    el('div', { className: 'finding-msg', text: f.message }),
                    f.suggestion ? el('div', { className: 'finding-suggestion', text: `Suggested fix: ${f.suggestion}` }) : null
                  )
                )
              )
            )
          )
        : null
    )
  );
}

function buildDiffStatCard(diffStat) {
  const hasDiff = Boolean(diffStat && String(diffStat).trim());
  const lines = hasDiff ? String(diffStat).split('\n') : [];
  const summaryHint = hasDiff ? `${lines.length} line${lines.length === 1 ? '' : 's'}` : 'empty';

  const pre = el('pre', { className: 'diff-stat-pre' });
  if (hasDiff) {
    lines.forEach((line, idx) => {
      // Safely color trailing +++--- diffstat bars without innerHTML
      const match = line.match(/^(.*?)(\++-*|-+\+*|\++|-+)\s*$/);
      if (match && line.includes('|')) {
        pre.appendChild(document.createTextNode(match[1]));
        for (const ch of match[2]) {
          if (ch === '+') pre.appendChild(el('span', { className: 'diff-plus', text: '+' }));
          else if (ch === '-') pre.appendChild(el('span', { className: 'diff-minus', text: '-' }));
          else pre.appendChild(document.createTextNode(ch));
        }
      } else {
        pre.appendChild(document.createTextNode(line));
      }
      if (idx < lines.length - 1) pre.appendChild(document.createTextNode('\n'));
    });
  } else {
    pre.textContent = 'No diff stat recorded for this run yet.';
  }

  return el(
    'details',
    { className: 'diff-details', open: hasDiff && lines.length <= 14 ? true : undefined },
    el(
      'summary',
      { className: 'diff-summary' },
      el(
        'div',
        { className: 'card-title-group' },
        el('span', { className: 'card-title', text: 'Diff Stat (git diff --stat)' }),
        el('span', { className: 'tag-chip', text: summaryHint })
      ),
      el('span', { className: 'muted-count mono', text: 'toggle' })
    ),
    el('div', { className: 'diff-body' }, pre)
  );
}

function buildTimelineTurnsCard(events, turns) {
  const isTurns = state.timelineSubtab === 'turns';
  const body = el('div', { className: 'card-body' });

  if (!isTurns) {
    if (!events || events.length === 0) {
      body.appendChild(el('p', { className: 'empty-desc', text: 'No chronological run events recorded yet.' }));
    } else {
      body.appendChild(
        el(
          'div',
          { className: 'table-wrap' },
          el(
            'table',
            { className: 'data-table' },
            el(
              'thead',
              null,
              el(
                'tr',
                null,
                el('th', { text: 'Time' }),
                el('th', { text: 'Phase' }),
                el('th', { text: 'Event' }),
                el('th', { text: 'Message / Detail' })
              )
            ),
            el(
              'tbody',
              null,
              events.map((ev) =>
                el(
                  'tr',
                  null,
                  el('td', { className: 'mono', text: formatClockTime(ev.timestamp || ev.created_at || ev.at) }),
                  el('td', null, el('span', { className: 'tag-chip', text: String(ev.phase || '—') })),
                  el('td', { className: 'mono', text: String(ev.kind || ev.event || ev.type || 'event') }),
                  el('td', { text: String(ev.message || ev.detail || ev.summary || '') })
                )
              )
            )
          )
        )
      );
    }
  } else {
    if (!turns || turns.length === 0) {
      body.appendChild(el('p', { className: 'empty-desc', text: 'No builder or reviewer turns recorded yet.' }));
    } else {
      body.appendChild(
        el(
          'div',
          { className: 'table-wrap' },
          el(
            'table',
            { className: 'data-table' },
            el(
              'thead',
              null,
              el(
                'tr',
                null,
                el('th', { text: '#' }),
                el('th', { text: 'Role / Stage' }),
                el('th', { text: 'CLI / Model' }),
                el('th', { text: 'Tokens (in / out)' }),
                el('th', { text: 'Cost' }),
                el('th', { text: 'Duration' }),
                el('th', { text: 'Status' })
              )
            ),
            el(
              'tbody',
              null,
              turns.map((t, idx) => {
                const tm = statusMeta(t.status || (t.ok === true ? 'pass' : t.ok === false ? 'fail' : 'pass'));
                return el(
                  'tr',
                  null,
                  el('td', { className: 'mono', text: String(t.turn_index ?? idx + 1) }),
                  el('td', null, el('span', { className: 'tag-chip', text: String(t.role || t.stage || 'builder') })),
                  el('td', { className: 'mono', text: [t.cli, t.model].filter(Boolean).join(' · ') || '—' }),
                  el('td', {
                    className: 'mono',
                    text: `${formatTokens(t.input_tokens)} / ${formatTokens(t.output_tokens)}`,
                  }),
                  el('td', { className: 'mono', text: formatUsd(t.cost_usd ?? t.usd ?? 0) }),
                  el('td', { className: 'mono', text: formatDurationMs(t.duration_ms) }),
                  el('td', null, el('span', { className: `badge badge-xs ${tm.cls}`, text: tm.label }))
                );
              })
            )
          )
        )
      );
    }
  }

  return el(
    'section',
    { className: 'card', 'aria-label': 'Event timeline and agent turns' },
    el(
      'div',
      { className: 'card-header' },
      el('h2', { className: 'card-title', text: 'Live Event Timeline & Agent Turns' }),
      el(
        'div',
        { className: 'subtabs', role: 'tablist' },
        el('button', {
          type: 'button',
          className: `subtab-btn${!isTurns ? ' is-active' : ''}`,
          text: `Events (${events.length})`,
          onClick: () => {
            state.timelineSubtab = 'events';
            renderProofInspector();
          },
        }),
        el('button', {
          type: 'button',
          className: `subtab-btn${isTurns ? ' is-active' : ''}`,
          text: `Turns (${turns.length})`,
          onClick: () => {
            state.timelineSubtab = 'turns';
            renderProofInspector();
          },
        })
      )
    ),
    body
  );
}

/* ============================================================================
 * Rendering: Inverse-Pyramid Compaction Panel
 * ============================================================================ */

function deriveRecurringFindings() {
  const repoFilter = state.compactFilters.repo;
  const statsSrc = state.compactStats || state.globalStats;
  const fromStats =
    statsSrc?.top_recurring_findings ||
    statsSrc?.recurring_blocks ||
    statsSrc?.recurring_findings ||
    null;

  if (Array.isArray(fromStats) && fromStats.length > 0) {
    return fromStats
      .map((item) => ({
        repo: item.repo || repoFilter || 'factory',
        role: item.role || item.reviewer_role || 'security',
        rule: item.rule || item.category || item.fingerprint || 'recurring-block',
        message: item.message || item.pattern || item.summary || 'Recurring BLOCK finding',
        count: Number(item.count ?? item.occurrences ?? 1),
        locations: Array.isArray(item.locations) ? item.locations : item.sample_file ? [item.sample_file] : [],
        lastSeen: item.last_seen_at || item.updated_at || null,
      }))
      .filter((item) => !repoFilter || item.repo === repoFilter);
  }

  // Fallback: cluster raw /api/v1/findings entries by (repo, rule || normalized message)
  const buckets = new Map();
  for (const f of state.findings) {
    if (normalizeKey(f.severity || 'block') !== 'block') continue;
    const repo = f.repo || repoFilter || 'unknown';
    if (repoFilter && repo !== repoFilter) continue;
    const keyPart = (f.rule || f.category || f.message || '').trim().toLowerCase().slice(0, 96);
    const key = `${repo}::${keyPart}`;
    if (!buckets.has(key)) {
      buckets.set(key, {
        repo,
        role: f.role || f.reviewer_role || 'reviewer',
        rule: f.rule || f.category || 'recurring-block',
        message: f.message || f.description || 'Recurring BLOCK finding',
        count: 0,
        locations: new Set(),
        lastSeen: f.created_at || f.timestamp || null,
      });
    }
    const b = buckets.get(key);
    b.count += Number(f.count || 1);
    const loc = f.file ? (f.line ? `${f.file}:${f.line}` : f.file) : null;
    if (loc) b.locations.add(loc);
  }

  return Array.from(buckets.values())
    .map((b) => ({ ...b, locations: Array.from(b.locations).slice(0, 4) }))
    .sort((a, b) => b.count - a.count);
}

function buildCompactTaskPrompt(candidate) {
  const locText = candidate.locations.length > 0 ? ` Observed at: ${candidate.locations.join(', ')}.` : '';
  return `Promote recurring ${candidate.role} BLOCK finding (${candidate.rule}, seen ${candidate.count}x) into a deterministic static linter/verify check so it is caught before LLM review: ${candidate.message}.${locText}`;
}

function renderCompactionView() {
  const container = document.getElementById('compaction-container');
  const tabBadge = document.getElementById('tab-compaction-badge');
  if (!container) return;
  clearEl(container);

  const recurring = deriveRecurringFindings();
  if (tabBadge) {
    if (recurring.length > 0) {
      tabBadge.textContent = String(recurring.length);
      tabBadge.classList.remove('hidden');
    } else {
      tabBadge.classList.add('hidden');
    }
  }

  const stats = state.compactStats || state.globalStats || {};

  // 1. Stats Summary KPI Grid
  container.appendChild(
    el(
      'div',
      { className: 'stats-kpi-grid' },
      el(
        'div',
        { className: 'stat-card' },
        el('span', { className: 'kpi-label', text: 'PASS RATE' }),
        el('span', { className: 'stat-card-value mono', text: stats.pass_rate !== undefined ? formatPercent(stats.pass_rate) : '—' }),
        el('span', { className: 'stat-card-sub mono', text: `${stats.total_runs ?? state.runs.length} runs in ${state.compactFilters.days}d` })
      ),
      el(
        'div',
        { className: 'stat-card' },
        el('span', { className: 'kpi-label', text: 'PASS@1' }),
        el('span', { className: 'stat-card-value mono', text: stats.pass_at_1 !== undefined ? formatPercent(stats.pass_at_1) : '—' }),
        el('span', { className: 'stat-card-sub', text: 'First-attempt deterministic + review pass' })
      ),
      el(
        'div',
        { className: 'stat-card' },
        el('span', { className: 'kpi-label', text: 'AVG REPAIRS' }),
        el('span', {
          className: 'stat-card-value mono',
          text: stats.avg_repairs !== undefined && stats.avg_repairs !== null ? Number(stats.avg_repairs).toFixed(2) : '—',
        }),
        el('span', { className: 'stat-card-sub', text: 'Repair turns per passing run' })
      ),
      el(
        'div',
        { className: 'stat-card' },
        el('span', { className: 'kpi-label', text: 'RECORDED SPEND' }),
        el('span', {
          className: 'stat-card-value mono',
          text: formatUsd(stats.total_usd ?? stats.total_cost_usd ?? stats.cost_breakdown?.total_usd ?? 0),
        }),
        el('span', { className: 'stat-card-sub', text: 'Host proxy metered Codex + Claude USD' })
      )
    )
  );

  // 2. Reviewer Block Rates Bar Card (when provided by /api/v1/stats)
  const blockRates = stats.reviewer_block_rates;
  if (blockRates && typeof blockRates === 'object') {
    const entries = Array.isArray(blockRates)
      ? blockRates.map((x) => [x.role || x.name, Number(x.block_rate ?? x.rate ?? 0)])
      : Object.entries(blockRates).map(([k, v]) => [k, Number(v)]);

    if (entries.length > 0) {
      container.appendChild(
        el(
          'section',
          { className: 'card', 'aria-label': 'Reviewer block rates' },
          el('div', { className: 'card-header' }, el('h2', { className: 'card-title', text: 'Reviewer Role Block Rates' })),
          el(
            'div',
            { className: 'card-body bar-list' },
            entries.map(([role, rawRate]) => {
              const pct = rawRate <= 1 && rawRate >= 0 ? rawRate * 100 : rawRate;
              return el(
                'div',
                { className: 'bar-row' },
                el('span', { className: 'mono', text: role }),
                el('div', { className: 'bar-track' }, el('div', { className: 'bar-fill', style: { width: `${Math.min(100, Math.max(0, pct))}%` } })),
                el('span', { className: 'mono', text: `${pct.toFixed(1)}%` })
              );
            })
          )
        )
      );
    }
  }

  // 3. Top Recurring BLOCK Findings Card
  const recBody = el('div', { className: 'card-body' });
  if (recurring.length === 0) {
    recBody.appendChild(
      el(
        'div',
        { className: 'empty-state empty-state-compact' },
        el('p', { className: 'empty-title', text: 'No recurring BLOCK findings detected' }),
        el('p', {
          className: 'empty-desc',
          text: 'When reviewers repeatedly flag the same failure class across runs, candidates appear here for 1-click promotion into deterministic repo linters.',
        })
      )
    );
  } else {
    recBody.appendChild(
      el(
        'div',
        { className: 'recurring-list' },
        recurring.map((cand) => {
          const defaultRisk = KNOWN_REPOS_META[cand.repo]?.risk || 't1';
          const prompt = buildCompactTaskPrompt(cand);

          return el(
            'article',
            { className: 'recurring-card' },
            el(
              'div',
              { className: 'recurring-main' },
              el(
                'div',
                { className: 'recurring-meta-row' },
                el('span', { className: 'badge badge-block', text: `×${cand.count} BLOCK` }),
                el('span', { className: 'badge badge-subtle', text: cand.repo }),
                el('span', { className: 'tag-chip', text: cand.role }),
                el('span', { className: 'tag-chip', text: cand.rule })
              ),
              el('div', { className: 'recurring-title', text: cand.message }),
              cand.locations.length > 0
                ? el(
                    'div',
                    { className: 'recurring-locations' },
                    cand.locations.map((loc) => el('span', { className: 'tag-chip', text: loc }))
                  )
                : null
            ),
            el(
              'div',
              { className: 'recurring-actions' },
              el('button', {
                type: 'button',
                className: 'btn btn-ghost btn-xs',
                text: 'Edit…',
                title: 'Open Enqueue Drawer pre-filled with this compact task',
                onClick: () =>
                  openEnqueueDrawer({
                    repo: cand.repo,
                    blueprint: 'compact',
                    risk_tier: defaultRisk,
                    task: prompt,
                  }),
              }),
              el('button', {
                type: 'button',
                className: 'btn btn-primary btn-xs',
                text: 'Enqueue compact Run',
                title: 'Directly queue a compact Blueprint run to codify this rule into a static linter',
                onClick: async (e) => {
                  const btn = e.currentTarget;
                  btn.disabled = true;
                  btn.textContent = 'Enqueuing…';
                  try {
                    await enqueueRunPayload({
                      repo: cand.repo,
                      blueprint: 'compact',
                      task: prompt,
                      risk_tier: defaultRisk,
                      draft_pr: false,
                    });
                  } catch (err) {
                    showToast(`Failed to enqueue compact run: ${err.message}`, 'error');
                  } finally {
                    btn.disabled = false;
                    btn.textContent = 'Enqueue compact Run';
                  }
                },
              })
            )
          );
        })
      )
    );
  }

  container.appendChild(
    el(
      'section',
      { className: 'card', 'aria-label': 'Recurring BLOCK findings' },
      el(
        'div',
        { className: 'card-header' },
        el(
          'div',
          { className: 'card-title-group' },
          el('h2', { className: 'card-title', text: 'Top Recurring BLOCK Findings (Linter Promotion Queue)' }),
          el('span', { className: 'tag-chip', text: `${recurring.length} candidate${recurring.length === 1 ? '' : 's'}` })
        )
      ),
      recBody
    )
  );
}

/* ============================================================================
 * Evidence Lightbox Modal (Images + Text Logs)
 * ============================================================================ */

function revokeActiveBlobs() {
  while (state.activeBlobUrls.length > 0) {
    URL.revokeObjectURL(state.activeBlobUrls.pop());
  }
}

async function openEvidenceLightbox(runId, item) {
  const backdrop = document.getElementById('lightbox-backdrop');
  const titleEl = document.getElementById('lightbox-title');
  const metaEl = document.getElementById('lightbox-meta');
  const rawLink = document.getElementById('lightbox-raw-link');
  const body = document.getElementById('lightbox-body');
  if (!backdrop || !body) return;

  revokeActiveBlobs();
  clearEl(body);

  const filename = getEvidenceFilename(item);
  const isImg = isImageEvidence(item);
  const endpointUrl = `/api/v1/runs/${encodeURIComponent(runId)}/evidence/${encodeURIComponent(filename)}`;

  titleEl.textContent = filename;
  metaEl.textContent = [item?.caption, formatBytes(item?.size_bytes), isImg ? 'image' : 'text'].filter(Boolean).join(' · ');

  if (!state.demoMode && !state.authToken) {
    rawLink.setAttribute('href', endpointUrl);
    rawLink.classList.remove('hidden');
  } else {
    rawLink.classList.add('hidden');
  }

  backdrop.classList.remove('hidden');
  backdrop.setAttribute('aria-hidden', 'false');

  // Demo Mode inline evidence
  if (state.demoMode) {
    if (isImg && item?.demo_data_url) {
      body.appendChild(el('img', { className: 'lightbox-image', src: item.demo_data_url, alt: filename }));
    } else {
      body.appendChild(el('pre', { className: 'lightbox-log', text: item?.demo_text || '(Empty demo artifact)' }));
    }
    return;
  }

  body.appendChild(el('p', { className: 'empty-desc mono', text: `Loading ${endpointUrl}…` }));

  try {
    const resp = await fetch(endpointUrl, { headers: authHeaders({ Accept: '*/*' }) });
    if (!resp.ok) {
      throw new Error(`HTTP ${resp.status} ${resp.statusText}`);
    }
    const contentType = (resp.headers.get('content-type') || '').toLowerCase();
    clearEl(body);

    if (isImg || contentType.startsWith('image/')) {
      const blob = await resp.blob();
      const objUrl = URL.createObjectURL(blob);
      state.activeBlobUrls.push(objUrl);
      body.appendChild(el('img', { className: 'lightbox-image', src: objUrl, alt: filename }));
    } else {
      const text = await resp.text();
      body.appendChild(el('pre', { className: 'lightbox-log', text: text || '(Empty log artifact)' }));
    }
  } catch (err) {
    clearEl(body);
    body.appendChild(el('p', { className: 'form-alert form-alert-error', text: `Failed to load evidence: ${err.message}` }));
  }
}

function closeEvidenceLightbox() {
  const backdrop = document.getElementById('lightbox-backdrop');
  if (!backdrop) return;
  backdrop.classList.add('hidden');
  backdrop.setAttribute('aria-hidden', 'true');
  revokeActiveBlobs();
}

/* ============================================================================
 * Enqueue Run Slide-Over Drawer
 * ============================================================================ */

function setSegmentedValue(groupId, value) {
  const group = document.getElementById(groupId);
  if (!group) return;
  for (const btn of group.querySelectorAll('.seg-btn')) {
    const selected = btn.dataset.value === value;
    btn.classList.toggle('is-selected', selected);
    btn.setAttribute('aria-checked', selected ? 'true' : 'false');
  }
}

function updateDagPreview() {
  const preview = document.getElementById('eq-dag-preview');
  if (preview) {
    preview.textContent = BLUEPRINT_DAGS[state.enqueue.blueprint] || BLUEPRINT_DAGS.feature;
  }
}

function applyRepoDefaults(repoName) {
  const meta = KNOWN_REPOS_META[repoName];
  const hint = document.getElementById('eq-repo-hint');
  const tagsInput = document.getElementById('eq-tags');
  if (meta) {
    state.enqueue.riskTier = meta.risk;
    setSegmentedValue('eq-risk-group', meta.risk);
    if (tagsInput && !tagsInput.dataset.userEdited) {
      tagsInput.value = meta.tags.join(', ');
    }
    if (hint) {
      hint.textContent = `Default risk ${meta.risk.toUpperCase()} · host ${meta.host}${meta.host === 'gitlab' ? ' (glab only, never gh)' : ''}`;
    }
  } else if (hint) {
    hint.textContent = 'Select a configured repository from factory.toml.';
  }
}

function openEnqueueDrawer(prefill = {}) {
  const backdrop = document.getElementById('enqueue-backdrop');
  const errBox = document.getElementById('eq-error');
  const repoSel = document.getElementById('eq-repo');
  const taskInput = document.getElementById('eq-task');
  const issueInput = document.getElementById('eq-issue');
  const builderSel = document.getElementById('eq-builder');
  const tagsInput = document.getElementById('eq-tags');
  const draftPr = document.getElementById('eq-draft-pr');
  if (!backdrop) return;

  populateRepoSelectors();
  errBox.classList.add('hidden');
  errBox.textContent = '';

  if (tagsInput) delete tagsInput.dataset.userEdited;

  if (prefill.repo && repoSel) {
    const exists = Array.from(repoSel.options).some((o) => o.value === prefill.repo);
    if (!exists) repoSel.appendChild(el('option', { value: prefill.repo, text: prefill.repo }));
    repoSel.value = prefill.repo;
  }

  state.enqueue.blueprint = prefill.blueprint || 'bugfix';
  setSegmentedValue('eq-blueprint-group', state.enqueue.blueprint);
  updateDagPreview();

  if (repoSel?.value) applyRepoDefaults(repoSel.value);
  if (prefill.risk_tier) {
    state.enqueue.riskTier = normalizeKey(prefill.risk_tier);
    setSegmentedValue('eq-risk-group', state.enqueue.riskTier);
  }

  if (taskInput) taskInput.value = prefill.task || '';
  if (issueInput) issueInput.value = prefill.issue || '';
  if (builderSel) builderSel.value = prefill.builder || '';
  if (draftPr) draftPr.checked = Boolean(prefill.draft_pr); // Always defaults to false

  backdrop.classList.remove('hidden');
  backdrop.setAttribute('aria-hidden', 'false');
  window.setTimeout(() => taskInput?.focus(), 30);
}

function closeEnqueueDrawer() {
  const backdrop = document.getElementById('enqueue-backdrop');
  if (!backdrop) return;
  backdrop.classList.add('hidden');
  backdrop.setAttribute('aria-hidden', 'true');
}

async function handleEnqueueSubmit(e) {
  e.preventDefault();
  const errBox = document.getElementById('eq-error');
  const submitBtn = document.getElementById('btn-submit-enqueue');
  errBox.classList.add('hidden');

  const repo = document.getElementById('eq-repo')?.value?.trim();
  const task = document.getElementById('eq-task')?.value?.trim() || '';
  const issueRaw = document.getElementById('eq-issue')?.value?.trim() || '';
  const builder = document.getElementById('eq-builder')?.value?.trim() || '';
  const tagsRaw = document.getElementById('eq-tags')?.value?.trim() || '';
  const draftPr = Boolean(document.getElementById('eq-draft-pr')?.checked);

  if (!repo) {
    errBox.textContent = 'Target repository is required.';
    errBox.classList.remove('hidden');
    return;
  }
  if (!task && !issueRaw) {
    errBox.textContent = 'Provide either a task prompt or an issue/MR number.';
    errBox.classList.remove('hidden');
    return;
  }

  const requiredTags = tagsRaw
    ? tagsRaw
        .split(',')
        .map((s) => s.trim())
        .filter(Boolean)
    : [];

  const payload = {
    repo,
    blueprint: state.enqueue.blueprint,
    risk_tier: state.enqueue.riskTier,
    draft_pr: draftPr,
  };
  if (task) payload.task = task;
  if (issueRaw) {
    const asNum = Number(issueRaw);
    payload.issue = Number.isInteger(asNum) && asNum > 0 ? asNum : issueRaw;
  }
  if (builder) payload.builder = builder;
  if (requiredTags.length > 0) payload.required_tags = requiredTags;

  submitBtn.disabled = true;
  submitBtn.textContent = 'Enqueuing…';
  try {
    await enqueueRunPayload(payload);
    closeEnqueueDrawer();
  } catch (err) {
    errBox.textContent = err.message || 'Failed to enqueue run';
    errBox.classList.remove('hidden');
  } finally {
    submitBtn.disabled = false;
    submitBtn.textContent = 'Enqueue Run';
  }
}

/* ============================================================================
 * Auth Modal & Demo Mode Toggle
 * ============================================================================ */

function openAuthModal() {
  const backdrop = document.getElementById('auth-backdrop');
  const input = document.getElementById('auth-token-input');
  if (!backdrop || !input) return;
  input.value = state.authToken;
  backdrop.classList.remove('hidden');
  backdrop.setAttribute('aria-hidden', 'false');
  window.setTimeout(() => input.focus(), 30);
}

function closeAuthModal() {
  const backdrop = document.getElementById('auth-backdrop');
  if (!backdrop) return;
  backdrop.classList.add('hidden');
  backdrop.setAttribute('aria-hidden', 'true');
}

function toggleDemoMode(forceValue) {
  const next = typeof forceValue === 'boolean' ? forceValue : !state.demoMode;
  state.demoMode = next;

  const btn = document.getElementById('btn-demo-mode');
  if (btn) {
    btn.classList.toggle('is-active', next);
    btn.setAttribute('aria-pressed', next ? 'true' : 'false');
    btn.textContent = next ? 'Exit Demo' : 'Demo Mode';
  }

  if (next) {
    disconnectSse();
    setSseStatus('demo');
    if (!state.demoStore) state.demoStore = createDemoFixtures();
    state.selectedRunId = getRunId(state.demoStore.runs[0]);
    loadDemoDataIntoState();
    renderAll();
    loadRunDetails(state.selectedRunId);
  } else {
    state.selectedRunId = null;
    state.selectedRunRecord = null;
    state.selectedProof = null;
    state.workers = [];
    state.runs = [];
    state.findings = [];
    state.globalStats = null;
    state.compactStats = null;
    connectSse();
    refreshDashboard();
  }
}

function syncTabsUi() {
  const isProof = state.activeTab === 'proof';
  document.getElementById('tab-proof')?.classList.toggle('is-active', isProof);
  document.getElementById('tab-proof')?.setAttribute('aria-selected', isProof ? 'true' : 'false');
  document.getElementById('tab-compaction')?.classList.toggle('is-active', !isProof);
  document.getElementById('tab-compaction')?.setAttribute('aria-selected', !isProof ? 'true' : 'false');
  document.getElementById('view-proof')?.classList.toggle('hidden', !isProof);
  document.getElementById('view-compaction')?.classList.toggle('hidden', isProof);
}

function renderAll() {
  populateRepoSelectors();
  renderBanner();
  renderTelemetryBar();
  renderFleetStrip();
  renderRunsList();
  renderProofInspector();
  renderCompactionView();
}

/* ============================================================================
 * URL Hash State (#run=<id>)
 * ============================================================================ */

function parseHashRunId() {
  const h = window.location.hash || '';
  const m = h.match(/run=([^&]+)/);
  return m ? decodeURIComponent(m[1]) : null;
}

function updateUrlHash(runId) {
  if (!runId) return;
  const next = `#run=${encodeURIComponent(runId)}`;
  if (window.location.hash !== next) {
    window.history.replaceState(null, '', next);
  }
}

/* ============================================================================
 * Explicit Demo Mode Fixtures (ONLY loaded when user clicks "Demo Mode")
 * ============================================================================ */

function buildDemoSvgDataUrl(title, subtitle, accentHex) {
  const svg = [
    '<svg xmlns="http://www.w3.org/2000/svg" width="760" height="420" viewBox="0 0 760 420">',
    '<rect width="760" height="420" fill="#0b0e14"/>',
    '<rect x="18" y="18" width="724" height="384" rx="8" fill="#10151e" stroke="#293242" stroke-width="1.5"/>',
    '<rect x="18" y="18" width="724" height="40" rx="8" fill="#161c27"/>',
    `<circle cx="40" cy="38" r="5" fill="${accentHex}"/>`,
    `<text x="58" y="42" fill="#edf2f7" font-family="monospace" font-size="13" font-weight="bold">${title}</text>`,
    `<text x="40" y="92" fill="#9aa5b4" font-family="monospace" font-size="12">${subtitle}</text>`,
    '<rect x="40" y="114" width="680" height="106" rx="6" fill="#090c11" stroke="#242c3a"/>',
    '<text x="58" y="144" fill="#4ade80" font-family="monospace" font-size="12">[PASS] sandbox policy denies ~/.ssh, ~/.aws, and sibling .env reads</text>',
    '<text x="58" y="170" fill="#4ade80" font-family="monospace" font-size="12">[PASS] sealed git tree SHA unchanged across verify + holdout + commit</text>',
    '<text x="58" y="196" fill="#7dd3fc" font-family="monospace" font-size="12">[INFO] evidence captured inside isolated holdout harness (port 19140)</text>',
    '<rect x="40" y="242" width="330" height="136" rx="6" fill="#0d1118" stroke="#242c3a"/>',
    '<text x="58" y="270" fill="#a1adbd" font-family="monospace" font-size="11">LATENCY P95</text>',
    '<text x="58" y="308" fill="#edf2f7" font-family="monospace" font-size="28" font-weight="bold">42.8 ms</text>',
    '<text x="58" y="340" fill="#4ade80" font-family="monospace" font-size="11">0 regressions vs baseline</text>',
    '<rect x="390" y="242" width="330" height="136" rx="6" fill="#0d1118" stroke="#242c3a"/>',
    '<text x="408" y="270" fill="#a1adbd" font-family="monospace" font-size="11">VERIFY INVARIANTS</text>',
    '<text x="408" y="308" fill="#4ade80" font-family="monospace" font-size="28" font-weight="bold">6 / 6 OK</text>',
    '<text x="408" y="340" fill="#9aa5b4" font-family="monospace" font-size="11">tamper: clean · gitleaks: 0 hits</text>',
    '</svg>',
  ].join('');
  return `data:image/svg+xml;charset=utf-8,${encodeURIComponent(svg)}`;
}

function createDemoFixtures() {
  const now = Date.now();
  const ago = (sec) => new Date(now - sec * 1000).toISOString();

  const workers = [
    {
      worker_id: 'macbook-pro',
      label: 'Workstation-macOS',
      os: 'macos',
      arch: 'arm64',
      tags: ['os:macos', 'arch:arm64', 'rust', 'node', 'python', 'playwright'],
      status: 'online',
      active_run_id: 'run_01jfd9desktop01',
      last_heartbeat_at: ago(8),
      t3_environment_id: '00000000-0000-4000-8000-000000000001',
    },
    {
      worker_id: 'linux-workstation',
      label: 'Workstation-Linux',
      os: 'linux',
      arch: 'x86_64',
      tags: ['os:linux', 'rust', 'heavy-rust', 'intermittent'],
      status: 'stale',
      active_run_id: null,
      last_heartbeat_at: ago(215),
      t3_environment_id: '00000000-0000-4000-8000-000000000002',
    },
    {
      worker_id: 'windows-laptop',
      label: 'Laptop-Windows',
      os: 'windows',
      arch: 'x86_64',
      tags: ['os:windows', 'node', 'intermittent'],
      status: 'offline',
      active_run_id: null,
      last_heartbeat_at: ago(7400),
      t3_environment_id: '00000000-0000-4000-8000-000000000003',
    },
  ];

  const runs = [
    {
      run_id: 'run_01jfd8factory01',
      repo: 'factory',
      blueprint: 'bugfix',
      risk_tier: 't2',
      status: 'Pass',
      phase: 'Done',
      branch: 'factory/bugfix/lease-reaper-race',
      task: 'Prevent TTL lease reaper from re-queuing active runs when heartbeat arrives within grace window',
      issue: 18,
      worker_id: 'macbook-pro',
      cost_usd: 0.41,
      created_at: ago(2400),
      updated_at: ago(1900),
    },
    {
      run_id: 'run_01jfd9desktop01',
      repo: 'example-desktop',
      blueprint: 'feature',
      risk_tier: 't1',
      status: 'Running',
      phase: 'Verifying',
      branch: 'factory/feature/menu-health-poll',
      task: 'Add exponential backoff to background container health probe without blocking macOS tao event loop',
      issue: 42,
      worker_id: 'macbook-pro',
      cost_usd: 0.19,
      created_at: ago(180),
      updated_at: ago(6),
    },
    {
      run_id: 'run_01jfd7websec01',
      repo: 'example-web',
      blueprint: 'security',
      risk_tier: 't2',
      status: 'Block',
      phase: 'Done',
      branch: 'factory/security/idempotency-minor-units',
      task: 'Enforce strict integer minor-unit rounding and tenant-scoped idempotency key lookup in settlement API',
      issue: 114,
      worker_id: 'linux-workstation',
      cost_usd: 0.67,
      created_at: ago(5400),
      updated_at: ago(4600),
    },
    {
      run_id: 'run_01jfd6service01',
      repo: 'example-service',
      blueprint: 'gc',
      risk_tier: 't2',
      status: 'Queued',
      phase: 'Queued',
      branch: 'factory/gc/symlink-guard-audit',
      task: 'Audit upload extractor for symlink traversal and remove dead OpenCV 4 fallback flags',
      issue: null,
      worker_id: null,
      cost_usd: 0,
      created_at: ago(95),
      updated_at: ago(95),
    },
  ];

  const proofs = {
    run_01jfd8factory01: {
      run_id: 'run_01jfd8factory01',
      repo: 'factory',
      blueprint: 'bugfix',
      risk_tier: 't2',
      status: 'Pass',
      branch: 'factory/bugfix/lease-reaper-race',
      base_sha: 'e81dd3c4f1907a2c88b2',
      verified_tree_sha: '9a4b71e20c5d883f1a90',
      commit_sha: '4d20f91a66c1b308e447',
      pr_url: 'https://github.com/imsobluu/factory/pull/19',
      repro: {
        required: true,
        base_failed: true,
        patched_passed: true,
        test_command: 'cargo test -p factory-store lease_reaper_respects_grace_window -- --nocapture',
        excerpt:
          'BASE_SHA (e81dd3c4): FAILED — assertion `left == right` failed: run was requeued while heartbeat lease had 4s remaining\nPATCHED  (4d20f91a): ok. 1 passed; 0 failed; finished in 0.14s',
      },
      verify: {
        ok: true,
        mode: 'scripts/verify.sh',
        tamper_ok: true,
        secrets_ok: true,
        steps: [
          { name: 'cargo fmt --check', ok: true, duration_ms: 480 },
          { name: 'cargo clippy -D warnings', ok: true, duration_ms: 8920 },
          { name: 'cargo test --workspace', ok: true, duration_ms: 14350 },
          { name: 'gitleaks --redact', ok: true, duration_ms: 610 },
        ],
      },
      holdout: {
        ok: true,
        skipped: false,
        infra_error: false,
        status: 'pass',
        duration_ms: 6240,
        symptom_summary: null,
        evidence: [
          {
            filename: 'holdout-seatbelt-summary.svg',
            mime_type: 'image/svg+xml',
            size_bytes: 2840,
            caption: 'Seatbelt + Tree Seal Holdout Matrix',
            demo_data_url: buildDemoSvgDataUrl(
              'HOLDOUT HARNESS · factory',
              'run_01jfd8factory01 · Lease Reaper Concurrency & Seatbelt Check',
              '#4ade80'
            ),
          },
          {
            filename: 'holdout-lease-race.log',
            mime_type: 'text/plain',
            size_bytes: 1120,
            caption: 'Sanitized holdout runner trace',
            demo_text: [
              'FACTORY_REPO_NAME=factory',
              'FACTORY_PORT_BASE=19140',
              '[00:00.12] spawned coordinator on 127.0.0.1:19140 (sqlite WAL)',
              '[00:01.04] worker-a claimed run_sim_01 (lease_ttl_sec=2)',
              '[00:02.60] worker-a renewed heartbeat inside 2s lease + grace window',
              '[00:03.20] lease reaper tick -> 0 false evictions (PASS)',
              '[00:06.24] holdout exit code: 0 (PASS)',
            ].join('\n'),
          },
        ],
      },
      review: {
        ok: true,
        results: [
          {
            role: 'change',
            label: 'Change Reviewer',
            cli: 'claude',
            model: 'claude-sonnet-4',
            verdict: 'PASS',
            duration_ms: 14200,
            summary: 'Atomic SQLite lease renewal predicate cleanly closes the TOCTOU gap without altering claim throughput.',
            findings: [
              {
                severity: 'NIT',
                file: 'crates/factory-store/src/leases.rs',
                line: 142,
                rule: 'clarity',
                message: 'Consider documenting why lease_expires_at comparison uses strictly `<` rather than `<=` in the SQL comment.',
                suggestion: 'Add a 1-line SQL comment referencing boundary inclusivity.',
              },
            ],
          },
          {
            role: 'security',
            label: 'Security Reviewer',
            cli: 'codex',
            model: 'gpt-5',
            verdict: 'PASS',
            duration_ms: 16800,
            summary: 'No credential exposure, parameterized SQLite bindings preserved, and no unsafe blocks introduced.',
            findings: [],
          },
          {
            role: 'qa',
            label: 'QA Reviewer',
            cli: 'claude',
            model: 'claude-sonnet-4',
            verdict: 'PASS',
            duration_ms: 11400,
            summary: 'Repro test deterministically fails on base_sha and passes after patch with zero flaky sleeps.',
            findings: [],
          },
        ],
      },
      cost: {
        total_usd: 0.41,
        input_tokens: 48200,
        output_tokens: 7940,
        budget_usd: 2.5,
      },
      diff_stat: [
        ' crates/factory-store/src/leases.rs        | 24 ++++++++++++++++--------',
        ' crates/factory-store/tests/lease_race.rs  | 58 ++++++++++++++++++++++++++++++++++++++++++++++++++++++++++',
        ' 2 files changed, 74 insertions(+), 8 deletions(-)',
      ].join('\n'),
    },

    run_01jfd9desktop01: {
      run_id: 'run_01jfd9desktop01',
      repo: 'example-desktop',
      blueprint: 'feature',
      risk_tier: 't1',
      status: 'Running',
      branch: 'factory/feature/menu-health-poll',
      base_sha: 'b192c40e881a',
      verified_tree_sha: null,
      commit_sha: null,
      pr_url: null,
      repro: { required: false, base_failed: null, patched_passed: null, test_command: null, excerpt: null },
      verify: {
        ok: false,
        mode: 'scripts/verify.sh',
        tamper_ok: true,
        secrets_ok: true,
        steps: [
          { name: 'cargo fmt --check', ok: true, duration_ms: 390 },
          { name: 'cargo clippy -D warnings', ok: true, duration_ms: 6100 },
        ],
      },
      holdout: { ok: false, skipped: false, infra_error: false, status: 'pending', duration_ms: 0, symptom_summary: null, evidence: [] },
      review: { ok: false, results: [] },
      cost: { total_usd: 0.19, input_tokens: 21400, output_tokens: 3820, budget_usd: 1.5 },
      diff_stat: ' src/control.rs | 34 +++++++++++++++++++++++++++++-----\n 1 file changed, 29 insertions(+), 5 deletions(-)',
    },

    run_01jfd7websec01: {
      run_id: 'run_01jfd7websec01',
      repo: 'example-web',
      blueprint: 'security',
      risk_tier: 't2',
      status: 'Block',
      branch: 'factory/security/idempotency-minor-units',
      base_sha: '7c4e1209ab82',
      verified_tree_sha: '1f90e84d55c2',
      commit_sha: null,
      pr_url: null,
      repro: {
        required: true,
        base_failed: true,
        patched_passed: true,
        test_command: 'pnpm test src/lib/__tests__/idempotency-tenant.test.ts',
        excerpt: 'BASE_SHA: FAILED — cross-tenant idempotency key returned cached ledger payload\nPATCHED : PASS (3/3 assertions)',
      },
      verify: {
        ok: true,
        mode: 'scripts/verify.sh',
        tamper_ok: true,
        secrets_ok: true,
        steps: [
          { name: 'pnpm typecheck', ok: true, duration_ms: 3120 },
          { name: 'pnpm lint', ok: true, duration_ms: 1490 },
          { name: 'pnpm test', ok: true, duration_ms: 5210 },
          { name: 'gitleaks --redact', ok: true, duration_ms: 420 },
        ],
      },
      holdout: {
        ok: false,
        skipped: false,
        infra_error: false,
        status: 'fail',
        duration_ms: 4890,
        symptom_summary:
          'Settlement endpoint returned HTTP 200 with floating-point drift (100.00000000000001) on JPY -> USD multi-currency conversion edge case. Expected integer minor units.',
        evidence: [
          {
            filename: 'holdout-settlement-symptom.txt',
            mime_type: 'text/plain',
            size_bytes: 540,
            caption: 'Sanitized symptom excerpt',
            demo_text:
              'Case: multi-currency-zero-decimal-jpy\nExpected minor_units: 1000 (integer)\nObserved payload field: amountMinor=1000.0000001\nStatus: FAIL (exit 1)',
          },
        ],
      },
      review: {
        ok: false,
        results: [
          {
            role: 'security',
            label: 'Security Reviewer',
            cli: 'claude',
            model: 'claude-sonnet-4',
            verdict: 'BLOCK',
            duration_ms: 18400,
            summary: 'Found floating-point intermediate multiplication on currency amount before Math.round in settlement route.',
            findings: [
              {
                severity: 'BLOCK',
                file: 'src/app/api/settlements/route.ts',
                line: 88,
                rule: 'finance/no-float-minor-units',
                message: 'Multi-currency conversion uses JS Number division/multiplication instead of integer minor-unit BigInt scaling.',
                suggestion: 'Use integer scaleMoneyMinorUnits() helper from src/lib/money.ts.',
              },
              {
                severity: 'BLOCK',
                file: 'src/lib/idempotency.ts',
                line: 54,
                rule: 'auth/tenant-key-prefix',
                message: 'Fallback cache lookup omits workspaceId in composite unique index query.',
                suggestion: 'Require composite (workspaceId, idempotencyKey) WHERE clause.',
              },
            ],
          },
          {
            role: 'change',
            label: 'Change Reviewer',
            cli: 'codex',
            model: 'gpt-5',
            verdict: 'PASS',
            duration_ms: 12100,
            summary: 'Scope is minimal and preserves existing API error envelope shape.',
            findings: [],
          },
          {
            role: 'design',
            label: 'Design Reviewer',
            cli: 'codex',
            model: 'gpt-5',
            verdict: 'PASS',
            duration_ms: 9300,
            summary: 'No UI surface modifications in diff.',
            findings: [],
          },
        ],
      },
      cost: { total_usd: 0.67, input_tokens: 79100, output_tokens: 14200, budget_usd: 0.8 },
      diff_stat: [
        ' src/app/api/settlements/route.ts | 31 +++++++++++++++++++++----------',
        ' src/lib/idempotency.ts           | 19 ++++++++++++-------',
        ' 2 files changed, 33 insertions(+), 17 deletions(-)',
      ].join('\n'),
    },

    run_01jfd6service01: {
      run_id: 'run_01jfd6service01',
      repo: 'example-service',
      blueprint: 'gc',
      risk_tier: 't2',
      status: 'Queued',
      branch: 'factory/gc/symlink-guard-audit',
      base_sha: '3a9f0021de44',
      verified_tree_sha: null,
      commit_sha: null,
      pr_url: null,
      repro: { required: false, base_failed: null, patched_passed: null, test_command: null, excerpt: null },
      verify: { ok: false, mode: 'pending', tamper_ok: true, secrets_ok: true, steps: [] },
      holdout: { ok: false, skipped: false, infra_error: false, status: 'pending', duration_ms: 0, symptom_summary: null, evidence: [] },
      review: { ok: false, results: [] },
      cost: { total_usd: 0, input_tokens: 0, output_tokens: 0, budget_usd: 2.0 },
      diff_stat: '',
    },
  };

  const runDetails = {
    run_01jfd8factory01: {
      ...runs[0],
      events: [
        { timestamp: ago(2400), phase: 'Queued', kind: 'enqueued', message: 'Run queued for repo factory (tags: rust)' },
        { timestamp: ago(2385), phase: 'Hydrating', kind: 'claimed', message: 'Claimed by worker macbook-pro (APFS CoW worktree hydrated)' },
        { timestamp: ago(2310), phase: 'Reproducing', kind: 'repro_gate', message: 'Repro test deterministically FAILED on base_sha e81dd3c4' },
        { timestamp: ago(2180), phase: 'Building', kind: 'builder_done', message: 'Builder turn completed inside deny-default-write Seatbelt sandbox' },
        { timestamp: ago(2120), phase: 'Verifying', kind: 'verify_pass', message: 'Anti-tamper intact, gitleaks clean, 4/4 verify steps passed' },
        { timestamp: ago(2060), phase: 'Holdout', kind: 'holdout_pass', message: 'External holdout exited 0 with 2 evidence artifacts' },
        { timestamp: ago(2040), phase: 'Sealing', kind: 'tree_sealed', message: 'Verified tree SHA 9a4b71e20c5d sealed prior to review' },
        { timestamp: ago(1920), phase: 'Reviewing', kind: 'review_pass', message: 'Cross-model review swarm approved (3/3 PASS)' },
        { timestamp: ago(1900), phase: 'Done', kind: 'committed', message: 'Committed 4d20f91a66c1 and opened draft PR #19' },
      ],
      turns: [
        { turn_index: 1, role: 'repro', cli: 'codex', model: 'gpt-5', input_tokens: 11200, output_tokens: 1840, cost_usd: 0.09, duration_ms: 19400, status: 'Pass' },
        { turn_index: 2, role: 'builder', cli: 'codex', model: 'gpt-5', input_tokens: 16400, output_tokens: 3120, cost_usd: 0.14, duration_ms: 28100, status: 'Pass' },
        { turn_index: 3, role: 'review:change', cli: 'claude', model: 'claude-sonnet-4', input_tokens: 7800, output_tokens: 1100, cost_usd: 0.06, duration_ms: 14200, status: 'Pass' },
        { turn_index: 4, role: 'review:security', cli: 'codex', model: 'gpt-5', input_tokens: 6900, output_tokens: 980, cost_usd: 0.07, duration_ms: 16800, status: 'Pass' },
        { turn_index: 5, role: 'review:qa', cli: 'claude', model: 'claude-sonnet-4', input_tokens: 5900, output_tokens: 900, cost_usd: 0.05, duration_ms: 11400, status: 'Pass' },
      ],
      findings: proofs.run_01jfd8factory01.review.results[0].findings,
    },
    run_01jfd9desktop01: {
      ...runs[1],
      events: [
        { timestamp: ago(180), phase: 'Queued', kind: 'enqueued', message: 'Run queued for repo example-desktop (tags: os:macos, rust)' },
        { timestamp: ago(165), phase: 'Hydrating', kind: 'claimed', message: 'Claimed by worker macbook-pro' },
        { timestamp: ago(65), phase: 'Building', kind: 'builder_done', message: 'Builder applied patch to src/control.rs' },
        { timestamp: ago(6), phase: 'Verifying', kind: 'verify_step', message: 'Running cargo test --workspace inside Seatbelt sandbox…' },
      ],
      turns: [
        { turn_index: 1, role: 'builder', cli: 'codex', model: 'gpt-5', input_tokens: 21400, output_tokens: 3820, cost_usd: 0.19, duration_ms: 41200, status: 'Pass' },
      ],
      findings: [],
    },
    run_01jfd7websec01: {
      ...runs[2],
      events: [
        { timestamp: ago(5400), phase: 'Queued', kind: 'enqueued', message: 'Security Blueprint queued for example-web (T2)' },
        { timestamp: ago(5320), phase: 'Reproducing', kind: 'repro_gate', message: 'Exploit PoC failed on base_sha as expected' },
        { timestamp: ago(4900), phase: 'Holdout', kind: 'holdout_fail', message: 'External holdout exited 1; sanitized symptom captured' },
        { timestamp: ago(4600), phase: 'Done', kind: 'review_block', message: 'Security reviewer issued 2 BLOCK findings' },
      ],
      turns: [
        { turn_index: 1, role: 'exploit_poc', cli: 'codex', model: 'gpt-5', input_tokens: 18900, output_tokens: 3100, cost_usd: 0.16, duration_ms: 24000, status: 'Pass' },
        { turn_index: 2, role: 'patch', cli: 'codex', model: 'gpt-5', input_tokens: 31200, output_tokens: 6800, cost_usd: 0.28, duration_ms: 52000, status: 'Pass' },
        { turn_index: 3, role: 'review:security', cli: 'claude', model: 'claude-sonnet-4', input_tokens: 16400, output_tokens: 2700, cost_usd: 0.14, duration_ms: 18400, status: 'Block' },
        { turn_index: 4, role: 'review:change', cli: 'codex', model: 'gpt-5', input_tokens: 12600, output_tokens: 1600, cost_usd: 0.09, duration_ms: 12100, status: 'Pass' },
      ],
      findings: proofs.run_01jfd7websec01.review.results[0].findings,
    },
    run_01jfd6service01: {
      ...runs[3],
      events: [
        { timestamp: ago(95), phase: 'Queued', kind: 'enqueued', message: 'Awaiting worker with capability tag rust' },
      ],
      turns: [],
      findings: [],
    },
  };

  const stats = {
    total_runs: 34,
    pass_rate: 0.853,
    pass_at_1: 0.706,
    avg_repairs: 0.38,
    total_usd: 14.82,
    reviewer_block_rates: {
      security: 0.176,
      change: 0.088,
      qa: 0.059,
      design: 0.029,
    },
    top_recurring_findings: [
      {
        repo: 'example-web',
        role: 'security',
        rule: 'finance/no-float-minor-units',
        message: 'Floating-point arithmetic used on minor-unit currency values instead of integer BigInt helpers',
        count: 6,
        locations: ['src/app/api/settlements/route.ts:88', 'src/lib/ingest/fx.ts:41'],
      },
      {
        repo: 'factory',
        role: 'change',
        rule: 'rust/no-prod-unwrap',
        message: 'Direct .unwrap() called on fallible I/O or lock result in non-test production crate',
        count: 5,
        locations: ['crates/factory-worker/src/runner.rs:211', 'crates/factory-proxy/src/meter.rs:74'],
      },
      {
        repo: 'example-service',
        role: 'security',
        rule: 'fs/reject-symlink-traversal',
        message: 'Archive/upload extraction path lacks canonicalize + symlink rejection check before open',
        count: 4,
        locations: ['server/src/upload.rs:119', 'src/extract.rs:63'],
      },
    ],
  };

  const status = {
    repos: Object.keys(KNOWN_REPOS_META),
    active_runs: 1,
    queued_runs: 1,
    workers_online: 1,
  };

  return {
    health: { ok: true, version: '2.0.0-demo', mode: 'demo', uptime_sec: 51720, db_backend: 'sqlite-wal' },
    status,
    workers,
    runs,
    runDetails,
    proofs,
    stats,
    findings: [],
  };
}

function loadDemoDataIntoState() {
  const d = state.demoStore;
  state.health = d.health;
  state.status = d.status;
  state.workers = d.workers;
  state.runs = d.runs;
  state.globalStats = d.stats;
  state.compactStats = d.stats;
  state.findings = d.findings;
  state.connectionError = null;
}

/* ============================================================================
 * Event Binding & Initialization
 * ============================================================================ */

function wireEventListeners() {
  // Top bar buttons
  document.getElementById('btn-demo-mode')?.addEventListener('click', () => toggleDemoMode());
  document.getElementById('btn-refresh')?.addEventListener('click', () => refreshDashboard());
  document.getElementById('btn-open-enqueue')?.addEventListener('click', () => openEnqueueDrawer());
  document.getElementById('btn-auth-token')?.addEventListener('click', () => openAuthModal());

  // Fleet collapse toggle
  document.getElementById('btn-toggle-fleet')?.addEventListener('click', (e) => {
    const strip = document.querySelector('.fleet-strip');
    if (!strip) return;
    const collapsed = strip.classList.toggle('is-collapsed');
    e.currentTarget.textContent = collapsed ? 'Expand' : 'Collapse';
    e.currentTarget.setAttribute('aria-expanded', collapsed ? 'false' : 'true');
  });

  // Main stage tabs
  document.getElementById('tab-proof')?.addEventListener('click', () => {
    state.activeTab = 'proof';
    syncTabsUi();
  });
  document.getElementById('tab-compaction')?.addEventListener('click', () => {
    state.activeTab = 'compaction';
    syncTabsUi();
    renderCompactionView();
  });

  // Sidebar filters
  document.getElementById('filter-repo')?.addEventListener('change', (e) => {
    state.filters.repo = e.target.value;
    if (state.demoMode) renderRunsList();
    else refreshDashboard({ quiet: true });
  });
  document.getElementById('filter-status')?.addEventListener('change', (e) => {
    state.filters.status = e.target.value;
    renderRunsList();
  });
  document.getElementById('filter-search')?.addEventListener('input', (e) => {
    state.filters.search = e.target.value;
    renderRunsList();
  });

  // Compaction filters
  document.getElementById('compact-filter-repo')?.addEventListener('change', (e) => {
    state.compactFilters.repo = e.target.value;
    if (state.demoMode) renderCompactionView();
    else refreshDashboard({ quiet: true });
  });
  document.getElementById('compact-filter-days')?.addEventListener('change', (e) => {
    state.compactFilters.days = Number(e.target.value) || 30;
    if (state.demoMode) renderCompactionView();
    else refreshDashboard({ quiet: true });
  });

  // Enqueue Drawer controls
  document.getElementById('btn-close-enqueue')?.addEventListener('click', closeEnqueueDrawer);
  document.getElementById('btn-cancel-enqueue')?.addEventListener('click', closeEnqueueDrawer);
  document.getElementById('enqueue-backdrop')?.addEventListener('click', (e) => {
    if (e.target === e.currentTarget) closeEnqueueDrawer();
  });
  document.getElementById('enqueue-form')?.addEventListener('submit', handleEnqueueSubmit);

  document.getElementById('eq-repo')?.addEventListener('change', (e) => applyRepoDefaults(e.target.value));
  document.getElementById('eq-tags')?.addEventListener('input', (e) => {
    e.target.dataset.userEdited = '1';
  });

  document.getElementById('eq-blueprint-group')?.addEventListener('click', (e) => {
    const btn = e.target.closest('.seg-btn');
    if (!btn) return;
    state.enqueue.blueprint = btn.dataset.value;
    setSegmentedValue('eq-blueprint-group', state.enqueue.blueprint);
    updateDagPreview();
  });

  document.getElementById('eq-risk-group')?.addEventListener('click', (e) => {
    const btn = e.target.closest('.seg-btn');
    if (!btn) return;
    state.enqueue.riskTier = btn.dataset.value;
    setSegmentedValue('eq-risk-group', state.enqueue.riskTier);
  });

  // Lightbox Modal
  document.getElementById('btn-close-lightbox')?.addEventListener('click', closeEvidenceLightbox);
  document.getElementById('lightbox-backdrop')?.addEventListener('click', (e) => {
    if (e.target === e.currentTarget) closeEvidenceLightbox();
  });

  // Auth Token Modal
  document.getElementById('btn-close-auth')?.addEventListener('click', closeAuthModal);
  document.getElementById('auth-backdrop')?.addEventListener('click', (e) => {
    if (e.target === e.currentTarget) closeAuthModal();
  });
  document.getElementById('btn-clear-auth')?.addEventListener('click', () => {
    state.authToken = '';
    saveSessionToken('');
    closeAuthModal();
    showToast('Coordinator auth token cleared', 'info');
    if (!state.demoMode) {
      connectSse();
      refreshDashboard();
    }
  });
  document.getElementById('auth-form')?.addEventListener('submit', (e) => {
    e.preventDefault();
    const val = document.getElementById('auth-token-input')?.value?.trim() || '';
    state.authToken = val;
    saveSessionToken(val);
    closeAuthModal();
    showToast(val ? 'Coordinator bearer token saved for this session' : 'Bearer token cleared', 'pass');
    if (!state.demoMode) {
      connectSse();
      refreshDashboard();
    }
  });

  // Keyboard shortcuts
  document.addEventListener('keydown', (e) => {
    if (e.key === 'Escape') {
      closeEvidenceLightbox();
      closeEnqueueDrawer();
      closeAuthModal();
      return;
    }
    const tag = (e.target?.tagName || '').toLowerCase();
    if (tag === 'input' || tag === 'textarea' || tag === 'select' || e.metaKey || e.ctrlKey || e.altKey) {
      return;
    }
    if (e.key === 'n') {
      e.preventDefault();
      openEnqueueDrawer();
    } else if (e.key === 'r') {
      e.preventDefault();
      refreshDashboard();
    } else if (e.key === '1') {
      state.activeTab = 'proof';
      syncTabsUi();
    } else if (e.key === '2') {
      state.activeTab = 'compaction';
      syncTabsUi();
      renderCompactionView();
    }
  });

  // Keep relative heartbeat / run timestamps fresh
  window.setInterval(() => {
    renderFleetStrip();
    renderRunsList();
  }, 15_000);
}

function init() {
  wireEventListeners();
  populateRepoSelectors();
  syncTabsUi();
  connectSse();
  refreshDashboard();
}

if (document.readyState === 'loading') {
  document.addEventListener('DOMContentLoaded', init);
} else {
  init();
}
