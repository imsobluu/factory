import { AlertTriangle, KeyRound } from 'lucide-react';
import { useCallback, useEffect, useState } from 'react';
import { CommandPalette } from './components/CommandPalette';
import { CompactionView } from './components/CompactionView';
import { ConfigView } from './components/ConfigView';
import { FleetView } from './components/FleetView';
import { IssuesView } from './components/IssuesView';
import { NewRunComposer } from './components/NewRunComposer';
import { RunInspector } from './components/RunInspector';
import { RunThreadView } from './components/RunThreadView';
import { SettingsModal } from './components/SettingsModal';
import { Sidebar } from './components/Sidebar';
import { TopBar } from './components/TopBar';
import { UsageView, usageTabs } from './components/UsageView';
import {
  clearSavedToken,
  DEFAULT_COORDINATOR_URL,
  getCoordinatorUrl,
  getSavedToken,
  isMacPlatform,
  isTauriDesktop,
  normalizeCoordinatorUrl,
  notifyRunComplete,
  setCoordinatorUrl as saveDesktopCoordinatorUrl,
  setSavedToken,
  updateTrayStatus,
} from './lib/desktop';
import { applyTheme, loadThemePreference, saveThemePreference } from './lib/theme';
import type { ThemePreference } from './lib/theme';
import { FactoryProvider, useFactory } from './store/FactoryContext';
import type { ActiveView, BlueprintKind, RiskTier, UsageTab } from './types/factory';

interface ComposerDraft {
  repo?: string;
  issue?: number;
  blueprint?: BlueprintKind;
  task?: string;
  riskTier?: RiskTier;
}

const BROWSER_COORDINATOR_KEY = 'factory_coordinator_url';

function loadBrowserCoordinatorUrl(): string {
  try {
    return window.sessionStorage.getItem(BROWSER_COORDINATOR_KEY) || '';
  } catch {
    return '';
  }
}

function saveBrowserCoordinatorUrl(url: string) {
  try {
    if (url) {
      window.sessionStorage.setItem(BROWSER_COORDINATOR_KEY, url);
    } else {
      window.sessionStorage.removeItem(BROWSER_COORDINATOR_KEY);
    }
  } catch {
    // Ignore restricted storage contexts.
  }
}

function isEditableTarget(target: EventTarget | null): boolean {
  if (!(target instanceof HTMLElement)) return false;
  const tag = target.tagName;
  if (tag === 'INPUT' || tag === 'TEXTAREA' || tag === 'SELECT') return true;
  return target.isContentEditable;
}

interface WorkspaceShellProps {
  isDesktop: boolean;
  coordinatorUrl: string;
  onSaveCoordinatorUrl: (url: string) => Promise<void>;
}

function WorkspaceShell({
  isDesktop,
  coordinatorUrl,
  onSaveCoordinatorUrl,
}: WorkspaceShellProps) {
  const {
    authRequired,
    connectionError,
    status,
    filteredRuns,
    selectedRunId,
    selectRun,
    refresh,
  } = useFactory();

  const [activeView, setActiveView] = useState<ActiveView>('runs');
  const [usageTab, setUsageTab] = useState<UsageTab>('limits');
  const [sidebarCollapsed, setSidebarCollapsed] = useState(false);
  const [inspectorOpen, setInspectorOpen] = useState(() =>
    typeof window !== 'undefined' ? window.innerWidth >= 1180 : true,
  );
  const [commandPaletteOpen, setCommandPaletteOpen] = useState(false);
  const [settingsOpen, setSettingsOpen] = useState(false);
  const [composerOpen, setComposerOpen] = useState(false);
  const [composerDraft, setComposerDraft] = useState<ComposerDraft | null>(null);
  const [compactionRepo, setCompactionRepo] = useState<string | undefined>(undefined);
  const [theme, setThemeState] = useState<ThemePreference>(() => loadThemePreference());

  const setTheme = useCallback((next: ThemePreference) => {
    setThemeState(next);
    saveThemePreference(next);
    applyTheme(next);
  }, []);

  useEffect(() => {
    applyTheme(theme);
    if (theme !== 'system' || typeof window === 'undefined' || typeof window.matchMedia !== 'function') return;
    const media = window.matchMedia('(prefers-color-scheme: light)');
    const onChange = () => applyTheme('system');
    media.addEventListener('change', onChange);
    return () => media.removeEventListener('change', onChange);
  }, [theme]);

  const active = status?.active_runs ?? 0;
  const queued = status?.queued_runs ?? 0;
  const onlineWorkers = status?.workers_online ?? 0;
  useEffect(() => {
    if (isDesktop) void updateTrayStatus(active, queued, onlineWorkers).catch(() => {});
  }, [isDesktop, active, queued, onlineWorkers]);

  const openNewRun = useCallback((draft: ComposerDraft | null = null) => {
    setComposerDraft(draft);
    setComposerOpen(true);
  }, []);

  const handleSelectRunFromPalette = useCallback(
    (runId: string) => {
      selectRun(runId);
      setActiveView('runs');
    },
    [selectRun],
  );

  const handleJumpToCompaction = useCallback((repo?: string) => {
    setCompactionRepo(repo);
    setActiveView('compaction');
  }, []);

  const handleEnqueueCompact = useCallback(
    (draft: { repo?: string; blueprint: 'compact'; task: string; riskTier?: RiskTier }) => {
      openNewRun(draft);
    },
    [openNewRun],
  );

  const handleEnqueued = useCallback(
    (runId: string) => {
      selectRun(runId);
      setActiveView('runs');
    },
    [selectRun],
  );

  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      const mod = event.metaKey || event.ctrlKey;
      const key = event.key.toLowerCase();

      if (mod && key === 'k') {
        event.preventDefault();
        setCommandPaletteOpen((prev) => !prev);
        return;
      }

      if (mod && key === 'n') {
        event.preventDefault();
        openNewRun(null);
        return;
      }

      if (mod && key === 'b') {
        event.preventDefault();
        setSidebarCollapsed((prev) => !prev);
        return;
      }

      if (mod && key === 'i') {
        event.preventDefault();
        setInspectorOpen((prev) => !prev);
        return;
      }

      if (commandPaletteOpen || settingsOpen || composerOpen) return;
      if (isEditableTarget(event.target) || mod || event.altKey) return;

      if (key === 'r') {
        event.preventDefault();
        refresh();
        return;
      }

      if (key === '1') {
        setActiveView('runs');
        return;
      }
      if (key === '2') {
        setActiveView('fleet');
        return;
      }
      if (key === '3') {
        setActiveView('compaction');
        return;
      }
      if (key === '4') {
        setActiveView('usage');
        return;
      }
      if (activeView === 'usage') {
        const tab = usageTabs.find((item) => item.key.toLowerCase() === key);
        if (tab) {
          event.preventDefault();
          setUsageTab(tab.id);
          return;
        }
      }

      if ((key === 'j' || key === 'k') && filteredRuns.length > 0) {
        event.preventDefault();
        const currentIndex = filteredRuns.findIndex((r) => r.run_id === selectedRunId);
        const nextIndex =
          key === 'j'
            ? currentIndex < 0
              ? 0
              : Math.min(filteredRuns.length - 1, currentIndex + 1)
            : currentIndex <= 0
              ? 0
              : currentIndex - 1;
        const targetRun = filteredRuns[nextIndex];
        if (targetRun) {
          selectRun(targetRun.run_id);
          setActiveView('runs');
        }
      }
    };

    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, [
    activeView,
    commandPaletteOpen,
    composerOpen,
    filteredRuns,
    openNewRun,
    refresh,
    selectRun,
    selectedRunId,
    settingsOpen,
  ]);

  const showBanner = authRequired || Boolean(connectionError);

  return (
    <div className="flex h-screen w-screen overflow-hidden bg-canvas text-fg">
      <Sidebar
        activeView={activeView}
        onChangeView={setActiveView}
        onOpenNewRun={() => openNewRun(null)}
        onOpenNewRunForRepo={(repo) => openNewRun({ repo })}
        onOpenCommandPalette={() => setCommandPaletteOpen(true)}
        onOpenSettings={() => setSettingsOpen(true)}
        isDesktop={isDesktop}
        collapsed={sidebarCollapsed}
        onToggleCollapse={() => setSidebarCollapsed((prev) => !prev)}
      />

      <div className="flex min-w-0 flex-1 flex-col overflow-hidden">
        {activeView !== 'usage' && activeView !== 'issues' && (
          <TopBar
            activeView={activeView}
            sidebarCollapsed={sidebarCollapsed}
            onToggleSidebar={() => setSidebarCollapsed((prev) => !prev)}
            inspectorOpen={inspectorOpen}
            onToggleInspector={() => setInspectorOpen((prev) => !prev)}
            onOpenNewRun={() => openNewRun(null)}
            onOpenCommandPalette={() => setCommandPaletteOpen(true)}
            isDesktop={isDesktop}
          />
        )}

        {showBanner && (
          <div
            role="status"
            className="flex flex-wrap items-center justify-between gap-3 border-b border-line-subtle bg-surface px-4 py-2 text-xs text-fg-secondary"
          >
            <div className="flex items-center gap-2">
              {authRequired ? (
                <KeyRound size={14} className="shrink-0 text-queued" aria-hidden="true" />
              ) : (
                <AlertTriangle size={14} className="shrink-0 text-block" aria-hidden="true" />
              )}
              <span>
                {authRequired
                  ? 'Coordinator requires a bearer token (FACTORY_SERVER_TOKEN).'
                  : `Coordinator unreachable: ${connectionError}`}
              </span>
            </div>
            <div className="flex items-center gap-2">
              <button
                type="button"
                onClick={() => setSettingsOpen(true)}
                className="rounded-md border border-line bg-elevated px-2.5 py-1 text-xs font-medium text-fg transition-colors hover:bg-hover"
              >
                {authRequired ? 'Configure Token' : 'Connection Settings'}
              </button>
            </div>
          </div>
        )}

        <div className="flex min-h-0 flex-1 overflow-hidden">
          <main
            className={`min-w-0 flex-1 bg-canvas ${
              activeView === 'usage' || activeView === 'issues' ? 'flex flex-col overflow-hidden' : 'overflow-y-auto'
            }`}
          >
            {activeView === 'runs' && (
              <RunThreadView
                onOpenNewRun={() => openNewRun(null)}
                onJumpToCompaction={handleJumpToCompaction}
              />
            )}
            {activeView === 'issues' && (
              <IssuesView
                onRunIssue={(draft) => openNewRun(draft)}
                onSelectRun={handleSelectRunFromPalette}
                sidebarCollapsed={sidebarCollapsed}
                onToggleSidebar={() => setSidebarCollapsed((prev) => !prev)}
                isDesktop={isDesktop}
              />
            )}
            {activeView === 'fleet' && (
              <FleetView onOpenNewRun={() => openNewRun(null)} />
            )}
            {activeView === 'usage' && (
              <UsageView
                tab={usageTab}
                onTab={setUsageTab}
                sidebarCollapsed={sidebarCollapsed}
                onToggleSidebar={() => setSidebarCollapsed((prev) => !prev)}
                isDesktop={isDesktop}
              />
            )}
            <ConfigView key={coordinatorUrl} active={activeView === 'config'} />
            {activeView === 'compaction' && (
              <CompactionView
                initialRepo={compactionRepo}
                onEnqueueCompact={handleEnqueueCompact}
              />
            )}
          </main>

          {activeView === 'runs' && (
            <RunInspector
              open={inspectorOpen}
              onClose={() => setInspectorOpen(false)}
            />
          )}
        </div>
      </div>

      <CommandPalette
        open={commandPaletteOpen}
        onClose={() => setCommandPaletteOpen(false)}
        onSelectRun={handleSelectRunFromPalette}
        onChangeView={setActiveView}
        onOpenNewRun={() => openNewRun(null)}
        onOpenSettings={() => setSettingsOpen(true)}
        theme={theme}
        onChangeTheme={setTheme}
      />

      <NewRunComposer
        open={composerOpen}
        onClose={() => setComposerOpen(false)}
        initialDraft={composerDraft}
        onEnqueued={handleEnqueued}
      />

      <SettingsModal
        open={settingsOpen}
        onClose={() => setSettingsOpen(false)}
        isDesktop={isDesktop}
        coordinatorUrl={coordinatorUrl}
        onSaveCoordinatorUrl={onSaveCoordinatorUrl}
        theme={theme}
        onChangeTheme={setTheme}
      />
    </div>
  );
}

async function persistDesktopToken(token: string): Promise<void> {
  const saved = token ? await setSavedToken(token) : await clearSavedToken();
  if (!saved) throw new Error('Keychain storage is unavailable.');
}

export default function App() {
  const [isDesktop] = useState<boolean>(() => isTauriDesktop());
  const usesKeychain = isDesktop && isMacPlatform();
  const [coordinatorUrl, setCoordinatorUrl] = useState<string>(() =>
    isDesktop ? DEFAULT_COORDINATOR_URL : loadBrowserCoordinatorUrl(),
  );
  const [desktopReady, setDesktopReady] = useState(!isDesktop);
  const [initialAuthToken, setInitialAuthToken] = useState<string>();

  useEffect(() => {
    if (!isDesktop) return;
    let cancelled = false;
    async function loadDesktopSettings() {
      try {
        const url = await getCoordinatorUrl().catch(() => null);
        if (cancelled) return;
        const token = usesKeychain ? await getSavedToken().catch(() => null) : null;
        if (cancelled) return;
        if (url) setCoordinatorUrl(url);
        if (usesKeychain) setInitialAuthToken(token ?? '');
      } finally {
        if (!cancelled) setDesktopReady(true);
      }
    }
    void loadDesktopSettings();
    return () => {
      cancelled = true;
    };
  }, [isDesktop, usesKeychain]);

  const handleSaveCoordinatorUrl = useCallback(
    async (raw: string) => {
      const trimmed = raw.trim();
      if (isDesktop) {
        const next = trimmed ? normalizeCoordinatorUrl(trimmed) : DEFAULT_COORDINATOR_URL;
        if (!next) {
          throw new Error('Enter a valid http:// or https:// coordinator URL.');
        }
        await saveDesktopCoordinatorUrl(next);
        setCoordinatorUrl(next);
        return;
      }
      if (!trimmed) {
        saveBrowserCoordinatorUrl('');
        setCoordinatorUrl('');
        return;
      }
      const next = normalizeCoordinatorUrl(trimmed);
      if (!next) {
        throw new Error('Enter a valid http:// or https:// coordinator URL.');
      }
      saveBrowserCoordinatorUrl(next);
      setCoordinatorUrl(next);
    },
    [isDesktop],
  );

  if (!desktopReady) return null;

  return (
    <FactoryProvider
      baseUrl={coordinatorUrl}
      initialAuthToken={initialAuthToken}
      persistAuthToken={usesKeychain ? persistDesktopToken : undefined}
      onRunComplete={isDesktop ? notifyRunComplete : undefined}
    >
      <WorkspaceShell
        isDesktop={isDesktop}
        coordinatorUrl={coordinatorUrl}
        onSaveCoordinatorUrl={handleSaveCoordinatorUrl}
      />
    </FactoryProvider>
  );
}
