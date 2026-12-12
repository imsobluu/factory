import { AlertTriangle, KeyRound } from 'lucide-react';
import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import type { CSSProperties } from 'react';
import { CommandPalette } from './components/CommandPalette';
import type { CommandPaletteMode } from './components/CommandPalette';
import { CompactionView } from './components/CompactionView';
import { ConfigView } from './components/ConfigView';
import { FleetView } from './components/FleetView';
import { IssuesView } from './components/IssuesView';
import { EMPTY_NEW_RUN_DRAFT, NewRunComposer } from './components/NewRunComposer';
import type { NewRunDraft } from './components/NewRunComposer';
import {
  draftHasUserContent,
  draftPreviewText,
  listSidebarDrafts,
  loadDraftStoreState,
  openDraftForRepo,
  pruneEmptyDrafts,
  removeDraft,
  retargetDraftRepo,
  saveDraftStoreState,
  updateDraft,
} from './lib/draftStore';
import type { DraftStoreState, RunDraft } from './lib/draftStore';
import { ResizablePane } from './components/ResizablePane';
import { RunInspector } from './components/RunInspector';
import { RunThreadView } from './components/RunThreadView';
import { SettingsSidebar, SettingsView } from './components/SettingsView';
import type { SettingsSectionId } from './components/SettingsView';
import { Sidebar } from './components/Sidebar';
import { SidebarChromeHeader, SidebarControl } from './components/sidebar/SidebarChrome';
import { TopBar } from './components/TopBar';
import { usagePreferences } from './lib/usagePreferences';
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
const SIDEBAR_COLLAPSED_KEY = 'factory:sidebar:collapsed:v1';

function loadSidebarCollapsed(): boolean {
  try {
    return window.localStorage.getItem(SIDEBAR_COLLAPSED_KEY) === 'true';
  } catch {
    return false;
  }
}

function saveSidebarCollapsed(collapsed: boolean): void {
  try {
    window.localStorage.setItem(SIDEBAR_COLLAPSED_KEY, String(collapsed));
  } catch {
    // Ignore restricted storage.
  }
}

function useIsFullscreen(): boolean {
  const [fullscreen, setFullscreen] = useState(() => {
    if (typeof document === 'undefined') return false;
    return Boolean(document.fullscreenElement) || Boolean(window.matchMedia?.('(display-mode: fullscreen)').matches);
  });
  useEffect(() => {
    if (typeof document === 'undefined') return;
    const media = typeof window.matchMedia === 'function' ? window.matchMedia('(display-mode: fullscreen)') : null;
    const sync = () => setFullscreen(Boolean(document.fullscreenElement) || Boolean(media?.matches));
    document.addEventListener('fullscreenchange', sync);
    media?.addEventListener('change', sync);
    return () => {
      document.removeEventListener('fullscreenchange', sync);
      media?.removeEventListener('change', sync);
    };
  }, []);
  return fullscreen;
}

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

interface HistoryEntry {
  readonly view: ActiveView;
  readonly runId: string | null;
  readonly draftId: string | null;
}

const UNDO_NOTICE_DURATION_MS = 6000;

function useIsMobileViewport(): boolean {
  const [isMobile, setIsMobile] = useState(() =>
    typeof window !== 'undefined' && typeof window.matchMedia === 'function'
      ? window.matchMedia('(max-width: 767px)').matches
      : false,
  );
  useEffect(() => {
    if (typeof window === 'undefined' || typeof window.matchMedia !== 'function') return;
    const media = window.matchMedia('(max-width: 767px)');
    const onChange = () => setIsMobile(media.matches);
    onChange();
    media.addEventListener('change', onChange);
    return () => media.removeEventListener('change', onChange);
  }, []);
  return isMobile;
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
    selectedRun,
    selectRun,
    refresh,
  } = useFactory();

  const isMobile = useIsMobileViewport();
  const isFullscreen = useIsFullscreen();
  const [activeView, setActiveView] = useState<ActiveView>('runs');
  const [usageTab, setUsageTab] = useState<UsageTab>(() => usagePreferences().tab);
  const [sidebarCollapsed, setSidebarCollapsed] = useState<boolean>(() => loadSidebarCollapsed());
  const [mobileSidebarOpen, setMobileSidebarOpen] = useState(false);
  const [inspectorOpen, setInspectorOpen] = useState(() =>
    typeof window !== 'undefined' ? window.innerWidth >= 1180 : true,
  );
  const inspectorManualRef = useRef(false);
  const toggleInspector = useCallback(() => {
    inspectorManualRef.current = true;
    setInspectorOpen((prev) => !prev);
  }, []);
  useEffect(() => {
    if (typeof window === 'undefined' || typeof window.matchMedia !== 'function') return;
    const media = window.matchMedia('(min-width: 1180px)');
    const onChange = () => {
      if (!inspectorManualRef.current) setInspectorOpen(media.matches);
    };
    media.addEventListener('change', onChange);
    return () => media.removeEventListener('change', onChange);
  }, []);
  useEffect(() => {
    saveSidebarCollapsed(sidebarCollapsed);
  }, [sidebarCollapsed]);
  const [paletteMode, setPaletteMode] = useState<CommandPaletteMode | null>(null);
  const [settingsSection, setSettingsSection] = useState<SettingsSectionId>('general');
  const [draftStore, setDraftStore] = useState<DraftStoreState>(() => loadDraftStoreState());
  const draftStoreRef = useRef(draftStore);
  draftStoreRef.current = draftStore;
  const [activeDraftId, setActiveDraftId] = useState<string | null>(null);
  const [frozenOpenDraft, setFrozenOpenDraft] = useState<RunDraft | null>(null);
  const [compactionRepo, setCompactionRepo] = useState<string | undefined>(undefined);
  const [theme, setThemeState] = useState<ThemePreference>(() => loadThemePreference());
  const [history, setHistory] = useState<{ entries: HistoryEntry[]; index: number }>(() => ({
    entries: [{ view: 'runs', runId: selectedRunId, draftId: null }],
    index: 0,
  }));
  const lastMainEntryRef = useRef<{ view: 'runs' | 'new-run'; draftId: string | null }>({
    view: 'runs',
    draftId: null,
  });
  const [undoEntry, setUndoEntry] = useState<{ summary: string; undo: () => void } | null>(null);
  const undoTimerRef = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);

  useEffect(() => () => clearTimeout(undoTimerRef.current), []);

  useEffect(() => {
    saveDraftStoreState(draftStore);
  }, [draftStore]);

  useEffect(() => {
    if (!isMobile && mobileSidebarOpen) setMobileSidebarOpen(false);
  }, [isMobile, mobileSidebarOpen]);

  const notifyUndo = useCallback((summary: string, undo: () => void) => {
    clearTimeout(undoTimerRef.current);
    setUndoEntry({ summary, undo });
    undoTimerRef.current = setTimeout(() => setUndoEntry(null), UNDO_NOTICE_DURATION_MS);
  }, []);

  const triggerUndo = useCallback(() => {
    if (!undoEntry) return;
    clearTimeout(undoTimerRef.current);
    const fn = undoEntry.undo;
    setUndoEntry(null);
    fn();
  }, [undoEntry]);

  const pushHistory = useCallback((entry: HistoryEntry) => {
    if (entry.view === 'runs' || entry.view === 'new-run') {
      lastMainEntryRef.current = { view: entry.view, draftId: entry.draftId };
    }
    setHistory((prev) => {
      const current = prev.entries[prev.index];
      if (
        current &&
        current.view === entry.view &&
        current.runId === entry.runId &&
        current.draftId === entry.draftId
      ) {
        return prev;
      }
      const nextEntries = prev.entries.slice(0, prev.index + 1).concat(entry).slice(-50);
      return { entries: nextEntries, index: nextEntries.length - 1 };
    });
  }, []);

  const applyHistoryEntry = useCallback(
    (entry: HistoryEntry) => {
      if (entry.view === 'new-run' && entry.draftId && draftStoreRef.current.draftsById[entry.draftId]) {
        const target = draftStoreRef.current.draftsById[entry.draftId];
        setActiveDraftId(entry.draftId);
        setFrozenOpenDraft(draftHasUserContent(target) ? target : null);
        setActiveView('new-run');
        return;
      }
      setActiveDraftId(null);
      setFrozenOpenDraft(null);
      setDraftStore((prev) => pruneEmptyDrafts(prev, null));
      if (entry.runId) selectRun(entry.runId);
      setActiveView(entry.view === 'new-run' ? 'runs' : entry.view);
    },
    [selectRun],
  );

  const canGoBack = history.index > 0;
  const canGoForward = history.index < history.entries.length - 1;

  const goBack = useCallback(() => {
    setHistory((prev) => {
      if (prev.index <= 0) return prev;
      const nextIndex = prev.index - 1;
      const target = prev.entries[nextIndex];
      if (target) applyHistoryEntry(target);
      return { ...prev, index: nextIndex };
    });
  }, [applyHistoryEntry]);

  const goForward = useCallback(() => {
    setHistory((prev) => {
      if (prev.index >= prev.entries.length - 1) return prev;
      const nextIndex = prev.index + 1;
      const target = prev.entries[nextIndex];
      if (target) applyHistoryEntry(target);
      return { ...prev, index: nextIndex };
    });
  }, [applyHistoryEntry]);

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

  const openNewRun = useCallback((initial: ComposerDraft | null = null) => {
    const currentStore = draftStoreRef.current;
    const currentDraftRepo = activeDraftId ? currentStore.draftsById[activeDraftId]?.repo : undefined;
    const defaultRepo =
      initial?.repo ??
      (initial?.blueprint === 'compact'
        ? ''
        : currentDraftRepo || selectedRun?.repo || currentStore.lastUsedRepo || status?.repos[0]?.name || 'factory');
    const opened = openDraftForRepo(currentStore, defaultRepo, {
      repo: defaultRepo,
      ...(initial?.task !== undefined ? { task: initial.task } : {}),
      ...(initial?.issue !== undefined ? { issue: initial.issue } : {}),
      ...(initial?.blueprint !== undefined ? { blueprint: initial.blueprint } : {}),
      ...(initial?.riskTier !== undefined ? { riskTier: initial.riskTier } : {}),
    });
    const pruned = pruneEmptyDrafts(opened.state, opened.draftId);
    const arrival = pruned.draftsById[opened.draftId] ?? null;
    setDraftStore(pruned);
    setActiveDraftId(opened.draftId);
    // Freeze the arrival snapshot like T3 Code's useSidebarDrafts: an empty draft does not pop
    // into the sidebar while you type on it; a pre-populated draft keeps its stable row.
    setFrozenOpenDraft(arrival && draftHasUserContent(arrival) ? arrival : null);
    setActiveView('new-run');
    pushHistory({ view: 'new-run', runId: selectedRunId, draftId: opened.draftId });
  }, [activeDraftId, pushHistory, selectedRun?.repo, selectedRunId, status?.repos]);

  const openNewRunPicker = useCallback(() => {
    if ((status?.repos.length ?? 0) > 1) {
      setPaletteMode('new-run-in');
    } else {
      openNewRun(null);
    }
  }, [openNewRun, status?.repos.length]);

  const handleChangeView = useCallback((nextView: ActiveView) => {
    setActiveView(nextView);
    if (nextView !== 'new-run') {
      setActiveDraftId(null);
      setFrozenOpenDraft(null);
      setDraftStore((prev) => pruneEmptyDrafts(prev, null));
    }
    pushHistory({ view: nextView, runId: selectedRunId, draftId: nextView === 'new-run' ? activeDraftId : null });
  }, [activeDraftId, pushHistory, selectedRunId]);

  const handleBackFromUtility = useCallback(() => {
    const target = lastMainEntryRef.current;
    if (target.view === 'new-run' && target.draftId && draftStoreRef.current.draftsById[target.draftId]) {
      const draft = draftStoreRef.current.draftsById[target.draftId];
      setActiveDraftId(target.draftId);
      setFrozenOpenDraft(draftHasUserContent(draft) ? draft : null);
      setActiveView('new-run');
      pushHistory({ view: 'new-run', runId: selectedRunId, draftId: target.draftId });
      return;
    }
    handleChangeView('runs');
  }, [handleChangeView, pushHistory, selectedRunId]);

  const handleOpenDraft = useCallback((draftId: string) => {
    const current = draftStoreRef.current.draftsById[draftId] ?? null;
    if (!current) return;
    setDraftStore((prev) => pruneEmptyDrafts(prev, draftId));
    setActiveDraftId(draftId);
    setFrozenOpenDraft(draftHasUserContent(current) ? current : null);
    setActiveView('new-run');
    pushHistory({ view: 'new-run', runId: selectedRunId, draftId });
  }, [pushHistory, selectedRunId]);

  const handleRetargetDraftRepo = useCallback((nextRepo: string) => {
    if (!activeDraftId) return;
    const moved = retargetDraftRepo(draftStoreRef.current, activeDraftId, nextRepo);
    setDraftStore(moved.state);
    const arrival = moved.state.draftsById[moved.draftId] ?? null;
    if (moved.draftId !== activeDraftId) {
      setActiveDraftId(moved.draftId);
      setFrozenOpenDraft(arrival && draftHasUserContent(arrival) ? arrival : null);
      setHistory((prev) => ({
        ...prev,
        entries: prev.entries.map((entry) =>
          entry.draftId === activeDraftId ? { ...entry, draftId: moved.draftId } : entry,
        ),
      }));
    } else if (arrival && draftHasUserContent(arrival)) {
      // Keep the frozen sidebar draft row's repo synced when moving a contentful draft.
      setFrozenOpenDraft((prev) => (prev ? { ...prev, repo: arrival.repo } : prev));
    }
  }, [activeDraftId]);

  const handleDiscardDraft = useCallback((draftId: string) => {
    const discarded = draftStoreRef.current.draftsById[draftId] ?? null;
    const nextState = removeDraft(draftStoreRef.current, draftId);
    setDraftStore(nextState);
    if (discarded && draftHasUserContent(discarded)) {
      notifyUndo('Discarded,', () => {
        setDraftStore((prev) => ({
          ...prev,
          draftsById: { ...prev.draftsById, [discarded.id]: discarded },
        }));
      });
    }
    if (draftId === activeDraftId) {
      const remaining = Object.values(nextState.draftsById)
        .filter((item) => draftHasUserContent(item))
        .sort((a, b) => b.createdAt - a.createdAt);
      const fallback = remaining[0] ?? null;
      if (fallback && activeView === 'new-run') {
        setActiveDraftId(fallback.id);
        setFrozenOpenDraft(fallback);
      } else {
        setActiveDraftId(null);
        setFrozenOpenDraft(null);
        setActiveView((prev) => (prev === 'new-run' ? 'runs' : prev));
      }
    }
  }, [activeDraftId, activeView, notifyUndo]);

  const handleSelectRunFromPalette = useCallback(
    (runId: string) => {
      selectRun(runId);
      setActiveDraftId(null);
      setFrozenOpenDraft(null);
      setDraftStore((prev) => pruneEmptyDrafts(prev, null));
      setActiveView('runs');
      pushHistory({ view: 'runs', runId, draftId: null });
    },
    [pushHistory, selectRun],
  );

  const handleJumpToCompaction = useCallback((repo?: string) => {
    setCompactionRepo(repo);
    handleChangeView('compaction');
  }, [handleChangeView]);

  const handleEnqueueCompact = useCallback(
    (draft: { repo?: string; blueprint: 'compact'; task: string; riskTier?: RiskTier }) => {
      openNewRun(draft);
    },
    [openNewRun],
  );

  const handleEnqueued = useCallback(
    (runId: string) => {
      if (activeDraftId) {
        const retiredDraftId = activeDraftId;
        setDraftStore((prev) => removeDraft(prev, retiredDraftId));
        setHistory((prev) => ({
          ...prev,
          entries: prev.entries.map((entry) =>
            entry.draftId === retiredDraftId ? { view: 'runs', runId, draftId: null } : entry,
          ),
        }));
      }
      setActiveDraftId(null);
      setFrozenOpenDraft(null);
      selectRun(runId);
      setActiveView('runs');
      pushHistory({ view: 'runs', runId, draftId: null });
    },
    [activeDraftId, pushHistory, selectRun],
  );

  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.defaultPrevented || event.isComposing || event.keyCode === 229 || document.querySelector('dialog[open]')) return;
      const mod = event.metaKey || event.ctrlKey;
      const key = event.key.toLowerCase();

      if (mod && !event.shiftKey && !event.altKey && key === 'k') {
        event.preventDefault();
        event.stopPropagation();
        setPaletteMode((prev) => (prev === 'search' ? null : 'search'));
        return;
      }

      if (mod && !event.altKey && key === 'n') {
        event.preventDefault();
        event.stopPropagation();
        if (event.shiftKey) {
          const currentDraftRepo = activeDraftId ? draftStoreRef.current.draftsById[activeDraftId]?.repo : undefined;
          const targetRepo = currentDraftRepo || selectedRun?.repo;
          openNewRun(targetRepo ? { repo: targetRepo } : null);
        } else {
          openNewRunPicker();
        }
        return;
      }

      if (mod && !event.shiftKey && !event.altKey && key === 'b') {
        event.preventDefault();
        event.stopPropagation();
        if (isMobile) setMobileSidebarOpen((prev) => !prev);
        else setSidebarCollapsed((prev) => !prev);
        return;
      }

      if (mod && !event.shiftKey && !event.altKey && key === 'i') {
        event.preventDefault();
        event.stopPropagation();
        toggleInspector();
        return;
      }

      if ((mod && !event.shiftKey && !event.altKey && key === '[') || (!mod && !event.shiftKey && event.altKey && event.key === 'ArrowLeft')) {
        if (!isEditableTarget(event.target) && canGoBack) {
          event.preventDefault();
          event.stopPropagation();
          goBack();
          return;
        }
      }

      if ((mod && !event.shiftKey && !event.altKey && key === ']') || (!mod && !event.shiftKey && event.altKey && event.key === 'ArrowRight')) {
        if (!isEditableTarget(event.target) && canGoForward) {
          event.preventDefault();
          event.stopPropagation();
          goForward();
          return;
        }
      }

      if (mod && !event.shiftKey && !event.altKey && key === 'z' && undoEntry && !isEditableTarget(event.target)) {
        event.preventDefault();
        event.stopPropagation();
        triggerUndo();
        return;
      }

      if (event.key === 'Escape' && mobileSidebarOpen) {
        event.preventDefault();
        event.stopPropagation();
        setMobileSidebarOpen(false);
        return;
      }

      if (paletteMode !== null) return;
      if (isEditableTarget(event.target) || mod || event.altKey || event.shiftKey) return;

      if (key === 'r') {
        event.preventDefault();
        refresh();
        return;
      }

      if (key === '1') {
        handleChangeView('runs');
        return;
      }
      if (key === '2') {
        handleChangeView('fleet');
        return;
      }
      if (key === '3') {
        handleChangeView('compaction');
        return;
      }
      if (key === '4') {
        handleChangeView('usage');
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
          handleChangeView('runs');
        }
      }
    };

    window.addEventListener('keydown', onKeyDown, true);
    return () => window.removeEventListener('keydown', onKeyDown, true);
  }, [
    activeDraftId,
    activeView,
    canGoBack,
    canGoForward,
    filteredRuns,
    goBack,
    goForward,
    handleChangeView,
    isMobile,
    mobileSidebarOpen,
    openNewRun,
    openNewRunPicker,
    paletteMode,
    refresh,
    selectRun,
    selectedRun?.repo,
    selectedRunId,
    toggleInspector,
    triggerUndo,
    undoEntry,
  ]);

  const showBanner = authRequired || Boolean(connectionError);
  const activeDraft = activeDraftId ? draftStore.draftsById[activeDraftId] ?? null : null;
  const sidebarDrafts = useMemo(
    () =>
      listSidebarDrafts(draftStore, activeView === 'new-run' ? activeDraftId : null, frozenOpenDraft).map(
        (item) => ({
          id: item.id,
          repo: item.repo || status?.repos[0]?.name || 'factory',
          preview: draftPreviewText(item),
        }),
      ),
    [activeDraftId, activeView, draftStore, frozenOpenDraft, status?.repos],
  );

  const sidebarVisible = isMobile ? mobileSidebarOpen : !sidebarCollapsed;
  const toggleSidebar = useCallback(() => {
    if (isMobile) setMobileSidebarOpen((prev) => !prev);
    else setSidebarCollapsed((prev) => !prev);
  }, [isMobile]);

  const needsMacTrafficLightInset = isDesktop && isMacPlatform() && !isFullscreen;
  const shellStyle = (
    needsMacTrafficLightInset
      ? { '--workspace-controls-left': 'var(--traffic-light-inset)' }
      : {}
  ) as CSSProperties;

  return (
    <div
      data-workspace-shell=""
      style={shellStyle}
      className="flex h-dvh w-screen overflow-hidden bg-canvas text-fg"
    >
      <SidebarControl
        isOpen={sidebarVisible}
        onToggle={toggleSidebar}
        hidden={isMobile && mobileSidebarOpen}
      />

      {activeView === 'settings' && !isMobile ? (
        <ResizablePane
          pane="sidebar"
          label="Settings navigation"
          collapsed={sidebarCollapsed}
          onCollapse={() => setSidebarCollapsed(true)}
          onExpand={() => setSidebarCollapsed(false)}
          className="surface-grain flex min-h-0 shrink-0 flex-col bg-sidebar text-sidebar-fg select-none"
        >
          <SidebarChromeHeader
            canGoBack={canGoBack}
            canGoForward={canGoForward}
            onGoBack={goBack}
            onGoForward={goForward}
            onGoHome={handleBackFromUtility}
          />
          <SettingsSidebar
            activeSection={settingsSection}
            onSelectSection={setSettingsSection}
            onBack={handleBackFromUtility}
            className="flex min-h-0 flex-1 flex-col gap-1 px-2.5 py-2 text-sidebar-fg"
          />
        </ResizablePane>
      ) : (
        <Sidebar
          activeView={activeView}
          onChangeView={handleChangeView}
          onBackFromUtility={handleBackFromUtility}
          onOpenNewRun={() => openNewRun(null)}
          onOpenNewRunPicker={openNewRunPicker}
          onOpenNewRunForRepo={(repo) => openNewRun({ repo })}
          onOpenCommandPalette={() => setPaletteMode('search')}
          onOpenSettings={() => {
            setSettingsSection(authRequired ? 'authentication' : 'general');
            handleChangeView('settings');
          }}
          drafts={sidebarDrafts}
          activeDraftId={activeDraftId}
          onOpenDraft={handleOpenDraft}
          onDiscardDraft={handleDiscardDraft}
          canGoBack={canGoBack}
          canGoForward={canGoForward}
          onGoBack={goBack}
          onGoForward={goForward}
          undoNotice={undoEntry ? { summary: undoEntry.summary, actionLabel: 'Undo' } : null}
          onUndo={triggerUndo}
          onNotifyUndo={notifyUndo}
          isDesktop={isDesktop}
          collapsed={sidebarCollapsed}
          mobileOpen={mobileSidebarOpen}
          onCloseMobile={() => setMobileSidebarOpen(false)}
          onCollapse={() => setSidebarCollapsed(true)}
          onExpand={() => setSidebarCollapsed(false)}
          onToggleCollapse={toggleSidebar}
        />
      )}

      <div className="flex min-w-0 flex-1 flex-col overflow-hidden">
        {(activeView === 'runs' || activeView === 'new-run') && (
          <TopBar
            activeView={activeView}
            sidebarCollapsed={sidebarCollapsed}
            inspectorOpen={inspectorOpen}
            onToggleInspector={toggleInspector}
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
                onClick={() => {
                  setSettingsSection(authRequired ? 'authentication' : 'connection');
                  handleChangeView('settings');
                }}
                className="cursor-pointer rounded-md border border-line bg-elevated px-2.5 py-1 text-xs font-medium text-fg transition-colors hover:bg-hover"
              >
                {authRequired ? 'Configure Token' : 'Connection Settings'}
              </button>
            </div>
          </div>
        )}

        <div className="flex min-h-0 flex-1 overflow-hidden">
          <main className="flex min-w-0 flex-1 flex-col overflow-hidden bg-canvas">
            {activeView === 'new-run' && (
              <NewRunComposer
                key={activeDraftId ?? 'draft'}
                draft={activeDraft ?? EMPTY_NEW_RUN_DRAFT}
                onChangeDraft={(updater) => {
                  if (!activeDraftId) return;
                  setDraftStore((prev) =>
                    updateDraft(prev, activeDraftId, (current) => {
                      const next: NewRunDraft = updater(current);
                      return {
                        ...current,
                        ...next,
                        repo: next.repo ?? current.repo,
                      };
                    }),
                  );
                }}
                onSelectRepo={handleRetargetDraftRepo}
                onEnqueued={handleEnqueued}
                onDiscard={activeDraftId ? () => handleDiscardDraft(activeDraftId) : undefined}
              />
            )}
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
              />
            )}
            {activeView === 'fleet' && (
              <FleetView
                onOpenNewRun={() => openNewRun(null)}
                sidebarCollapsed={sidebarCollapsed}
              />
            )}
            {activeView === 'usage' && (
              <UsageView
                tab={usageTab}
                onTab={setUsageTab}
                sidebarCollapsed={sidebarCollapsed}
              />
            )}
            <ConfigView
              key={coordinatorUrl}
              active={activeView === 'config'}
              sidebarCollapsed={sidebarCollapsed}
            />
            {activeView === 'compaction' && (
              <CompactionView
                initialRepo={compactionRepo}
                sidebarCollapsed={sidebarCollapsed}
                onEnqueueCompact={handleEnqueueCompact}
              />
            )}
            {activeView === 'settings' && (
              <SettingsView
                isDesktop={isDesktop}
                coordinatorUrl={coordinatorUrl}
                onSaveCoordinatorUrl={onSaveCoordinatorUrl}
                theme={theme}
                onChangeTheme={setTheme}
                sidebarCollapsed={sidebarCollapsed}
                section={settingsSection}
                onChangeSection={setSettingsSection}
                showInlineSidebar={isMobile}
                onOpenConfig={() => handleChangeView('config')}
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
        open={paletteMode !== null}
        mode={paletteMode ?? 'search'}
        currentRepo={activeDraft?.repo ?? selectedRun?.repo ?? draftStore.lastUsedRepo ?? null}
        onClose={() => setPaletteMode(null)}
        onSelectRun={handleSelectRunFromPalette}
        onChangeView={handleChangeView}
        onOpenNewRun={() => openNewRun(null)}
        onOpenNewRunForRepo={(repo) => openNewRun({ repo })}
        onOpenSettings={() => {
          setSettingsSection(authRequired ? 'authentication' : 'general');
          handleChangeView('settings');
        }}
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
