// Full-page Settings view with reusable SettingsSidebar for single-sidebar or standalone layouts.
import {
  ArrowLeft,
  Check,
  Eye,
  EyeOff,
  FileCode2,
  Info,
  KeyRound,
  Monitor,
  Moon,
  Plug,
  RotateCcw,
  RotateCw,
  Server,
  SlidersHorizontal,
  Sun,
} from 'lucide-react';
import { useEffect, useId, useRef, useState } from 'react';
import type { ComponentType, FormEvent, ReactNode } from 'react';
import { DEFAULT_COORDINATOR_URL, getDesktopEnv, isMacPlatform, normalizeCoordinatorUrl } from '../lib/desktop';
import type { DesktopEnv } from '../lib/desktop';
import type { ThemePreference } from '../lib/theme';
import { setUsageLimitsShowUsed, useUsageLimitsShowUsed } from '../lib/usageDisplay';
import { useFactory } from '../store/FactoryContext';
import { ProvidersSettingsSection, providerHealthSeverity } from './settings/ProvidersSettingsSection';
import type { ProviderHealthSeverity } from './settings/ProvidersSettingsSection';
import { WorkspacePageHeader } from './WorkspacePageHeader';

export type SettingsSectionId = 'general' | 'providers' | 'connection' | 'authentication' | 'about';

export interface SettingsViewProps {
  readonly isDesktop: boolean;
  readonly coordinatorUrl: string;
  readonly onSaveCoordinatorUrl: (url: string) => Promise<void>;
  readonly theme: ThemePreference;
  readonly onChangeTheme: (theme: ThemePreference) => void;
  readonly sidebarCollapsed?: boolean;
  readonly initialSection?: SettingsSectionId;
  readonly section?: SettingsSectionId;
  readonly onChangeSection?: (section: SettingsSectionId) => void;
  readonly showInlineSidebar?: boolean;
  readonly onOpenConfig?: () => void;
}

export interface SettingsSidebarProps {
  readonly activeSection: SettingsSectionId;
  readonly onSelectSection: (section: SettingsSectionId) => void;
  readonly onBack?: () => void;
  readonly providerHealth?: ProviderHealthSeverity;
  readonly className?: string;
}

type SaveState = { kind: 'idle' } | { kind: 'saving' } | { kind: 'saved' } | { kind: 'error'; message: string };

const SETTINGS_NAV: readonly {
  readonly id: SettingsSectionId;
  readonly label: string;
  readonly description: string;
  readonly icon: ComponentType<{ className?: string }>;
}[] = [
  { id: 'general', label: 'General', description: 'Appearance & keyboard shortcuts', icon: SlidersHorizontal },
  { id: 'providers', label: 'Providers', description: 'Connect provider accounts for all fleet workers', icon: Plug },
  { id: 'connection', label: 'Connection', description: 'Coordinator endpoint & build updates', icon: Server },
  { id: 'authentication', label: 'Authentication', description: 'Bearer token & Keychain storage', icon: KeyRound },
  { id: 'about', label: 'About', description: 'Runtime info & coordinator config', icon: Info },
];

export function SettingsSidebar({
  activeSection,
  onSelectSection,
  onBack,
  providerHealth: providerHealthOverride,
  className,
}: SettingsSidebarProps) {
  const { authToken, authRequired, providers } = useFactory();
  const hasToken = Boolean(authToken);
  const providerHealth =
    providerHealthOverride !== undefined ? providerHealthOverride : providerHealthSeverity(providers);

  return (
    <nav
      aria-label="Settings sections"
      data-testid="settings-sidebar"
      className={
        className ??
        'flex h-full min-h-0 flex-col gap-1 bg-sidebar px-2.5 py-3 text-sidebar-fg'
      }
    >
      {onBack && (
        <button
          type="button"
          onClick={onBack}
          className="mb-2 flex h-8 shrink-0 cursor-pointer items-center gap-2 rounded-lg px-2.5 text-left text-[13px] font-medium text-fg-secondary transition-colors hover:bg-sidebar-row-hover hover:text-fg"
        >
          <ArrowLeft className="size-3.5 shrink-0" aria-hidden="true" />
          <span>Back</span>
        </button>
      )}
      {SETTINGS_NAV.map((item) => {
        const Icon = item.icon;
        const active = activeSection === item.id;
        return (
          <button
            key={item.id}
            type="button"
            aria-current={active ? 'page' : undefined}
            onClick={() => onSelectSection(item.id)}
            className={`flex h-8 shrink-0 cursor-pointer items-center gap-2.5 rounded-lg px-2.5 text-left text-[13px] transition-colors outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-[var(--focus-ring)] ${
              active
                ? 'bg-sidebar-row-active font-medium text-fg'
                : 'text-fg-muted hover:bg-sidebar-row-hover hover:text-fg'
            }`}
          >
            <Icon className="size-3.5 shrink-0 opacity-85" />
            <span className="truncate">{item.label}</span>
            {item.id === 'providers' && providerHealth && (
              <span
                data-testid="sidebar-providers-health-dot"
                className={`dot ${providerHealth === 'error' ? 'dot-block' : 'dot-queued'} ml-auto size-1.5!`}
                aria-label={providerHealth === 'error' ? 'Provider account error' : 'Provider account expired'}
                title={
                  providerHealth === 'error'
                    ? 'One or more provider accounts have an error'
                    : 'One or more provider accounts need reconnection'
                }
              />
            )}
            {item.id === 'authentication' && authRequired && !hasToken && (
              <span className="dot dot-queued ml-auto size-1.5!" aria-label="Token required" />
            )}
          </button>
        );
      })}
    </nav>
  );
}

export function SettingsView({
  isDesktop,
  coordinatorUrl,
  onSaveCoordinatorUrl,
  theme,
  onChangeTheme,
  sidebarCollapsed = false,
  initialSection = 'general',
  section: controlledSection,
  onChangeSection,
  showInlineSidebar = true,
  onOpenConfig,
}: SettingsViewProps) {
  const { authToken, setAuthToken, runtimeToken, authRequired, health, status, sseStatus, refresh, triggerUpdate } =
    useFactory();
  const [uncontrolledSection, setUncontrolledSection] = useState<SettingsSectionId>(initialSection);
  const section = controlledSection ?? uncontrolledSection;
  const setSection = (next: SettingsSectionId) => {
    if (controlledSection === undefined) setUncontrolledSection(next);
    onChangeSection?.(next);
  };
  const titleId = useId();
  const showUsed = useUsageLimitsShowUsed();
  const [checkingUpdate, setCheckingUpdate] = useState(false);
  const [updateNotice, setUpdateNotice] = useState<string | null>(null);
  const updateTimer = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);
  const coordinatorBuild = status?.coordinator_build_id ?? health?.build_id;

  const [tokenDraft, setTokenDraft] = useState('');
  const [showToken, setShowToken] = useState(false);
  const [tokenState, setTokenState] = useState<SaveState | { kind: 'cleared' }>({ kind: 'idle' });

  const [urlDraft, setUrlDraft] = useState(coordinatorUrl);
  const [urlState, setUrlState] = useState<SaveState>({ kind: 'idle' });
  const [env, setEnv] = useState<DesktopEnv | null>(null);

  useEffect(() => setUrlDraft(coordinatorUrl), [coordinatorUrl]);
  useEffect(() => () => clearTimeout(updateTimer.current), []);

  useEffect(() => {
    if (!isDesktop) return;
    let alive = true;
    void getDesktopEnv().then((value) => {
      if (alive) setEnv(value);
    });
    return () => {
      alive = false;
    };
  }, [isDesktop]);

  useEffect(() => {
    if (tokenState.kind !== 'saved' && tokenState.kind !== 'cleared') return;
    const timer = setTimeout(() => setTokenState({ kind: 'idle' }), 2200);
    return () => clearTimeout(timer);
  }, [tokenState.kind]);

  function handleCheckUpdate() {
    setCheckingUpdate(true);
    clearTimeout(updateTimer.current);
    if (health?.update_trigger_supported) {
      setUpdateNotice('Checking for build…');
      void triggerUpdate()
        .then((res) => {
          setUpdateNotice(res.triggered ? 'Pulling latest build…' : 'Check already in progress');
        })
        .catch(() => {
          setUpdateNotice('Update check failed');
          refresh();
        })
        .finally(() => {
          updateTimer.current = setTimeout(() => {
            setCheckingUpdate(false);
            setUpdateNotice(null);
          }, 4000);
        });
    } else {
      refresh();
      setUpdateNotice('Refreshed');
      updateTimer.current = setTimeout(() => {
        setCheckingUpdate(false);
        setUpdateNotice(null);
      }, 1500);
    }
  }

  const hasToken = Boolean(authToken);
  const savingToken = tokenState.kind === 'saving';
  const usesKeychain = isDesktop && isMacPlatform();
  const trimmedUrl = urlDraft.trim();
  const normalizedUrl = normalizeCoordinatorUrl(trimmedUrl);
  const urlInvalid = trimmedUrl !== '' && normalizedUrl === null;
  const urlDirty =
    (normalizedUrl ?? trimmedUrl) !== (normalizeCoordinatorUrl(coordinatorUrl) ?? coordinatorUrl.trim());

  async function saveToken(value: string) {
    if (savingToken) return;
    setTokenState({ kind: 'saving' });
    try {
      await setAuthToken(value);
      setTokenDraft('');
      setShowToken(false);
      setTokenState({ kind: value ? 'saved' : 'cleared' });
    } catch (reason) {
      setTokenState({ kind: 'error', message: reason instanceof Error ? reason.message : String(reason) });
    }
  }

  async function saveUrl(event: FormEvent) {
    event.preventDefault();
    const value = trimmedUrl === '' ? (isDesktop ? DEFAULT_COORDINATOR_URL : '') : normalizedUrl;
    if (value === null) {
      setUrlState({
        kind: 'error',
        message: 'Enter an absolute http(s) URL without credentials, query, or fragment.',
      });
      return;
    }
    setUrlState({ kind: 'saving' });
    try {
      await onSaveCoordinatorUrl(value);
      setUrlDraft(value);
      setUrlState({ kind: 'saved' });
    } catch (reason) {
      setUrlState({ kind: 'error', message: reason instanceof Error ? reason.message : String(reason) });
    }
  }

  const activeNav = SETTINGS_NAV.find((item) => item.id === section) ?? SETTINGS_NAV[0];

  return (
    <div data-testid="settings-view" className="flex h-full min-h-0 flex-col bg-canvas text-fg">
      <WorkspacePageHeader
        title="Settings"
        subtitle={activeNav.description}
        sidebarCollapsed={sidebarCollapsed}
      />

      <div className="flex min-h-0 flex-1 flex-col overflow-hidden md:flex-row">
        {showInlineSidebar && (
          <SettingsSidebar
            activeSection={section}
            onSelectSection={setSection}
            className="flex shrink-0 gap-1 overflow-x-auto border-b border-sidebar-border/70 bg-sidebar px-4 py-2 text-sidebar-fg md:w-56 md:flex-col md:border-r md:border-b-0 md:px-3 md:py-4"
          />
        )}

        {/* Scrollable settings body */}
        <div className="min-h-0 flex-1 overflow-y-auto px-5 py-6 sm:px-8">
          <div className="mx-auto max-w-2xl space-y-6">
            {section === 'general' && (
              <>
                <SettingsCard
                  title="Appearance"
                  description="Choose how Factory Operator Console renders across light and dark surfaces."
                >
                  <div className="flex flex-wrap items-center justify-between gap-3">
                    <div>
                      <p className="text-[13px] font-medium text-fg">Theme</p>
                      <p className="text-xs text-fg-muted">Switch between dark, light, or system appearance.</p>
                    </div>
                    <div
                      role="radiogroup"
                      aria-label="Theme preference"
                      className="inline-flex items-center gap-0.5 rounded-lg bg-input p-0.5"
                    >
                      {(
                        [
                          { value: 'system', label: 'System', icon: Monitor },
                          { value: 'light', label: 'Light', icon: Sun },
                          { value: 'dark', label: 'Dark', icon: Moon },
                        ] as const
                      ).map(({ value, label, icon: Icon }) => {
                        const selected = theme === value;
                        return (
                          <button
                            key={value}
                            type="button"
                            role="radio"
                            aria-checked={selected}
                            onClick={() => onChangeTheme(value)}
                            className={`inline-flex h-7 cursor-pointer items-center gap-1.5 rounded-md px-2.5 text-xs font-medium transition-colors ${
                              selected ? 'bg-active text-fg shadow-xs' : 'text-fg-muted hover:text-fg'
                            }`}
                          >
                            <Icon size={12} aria-hidden="true" />
                            {label}
                          </button>
                        );
                      })}
                    </div>
                  </div>
                </SettingsCard>

                <SettingsCard title="Display">
                  <div className="flex items-center justify-between gap-3">
                    <div>
                      <label htmlFor="usage-limits-show-used" className="cursor-pointer text-[13px] font-medium text-fg">
                        Show usage consumed
                      </label>
                      <p id="usage-limits-description" className="text-xs text-fg-muted">
                        Fill usage limit bars from 0% to 100% as you use your allowance.
                      </p>
                    </div>
                    <div className="flex shrink-0 items-center gap-2">
                      {showUsed && (
                        <button
                          type="button"
                          aria-label="Reset usage limit bar direction to default"
                          title="Reset to default"
                          onClick={() => setUsageLimitsShowUsed(false)}
                          className="grid size-6 cursor-pointer place-items-center rounded-md text-fg-muted hover:bg-hover hover:text-fg"
                        >
                          <RotateCcw size={13} aria-hidden="true" />
                        </button>
                      )}
                      <button
                        id="usage-limits-show-used"
                        type="button"
                        role="switch"
                        aria-checked={showUsed}
                        aria-describedby="usage-limits-description"
                        onClick={() => setUsageLimitsShowUsed(!showUsed)}
                        className="group inline-flex h-5.5 w-9.5 cursor-pointer items-center rounded-full bg-line-strong p-0.5 transition-colors outline-none focus-visible:ring-2 focus-visible:ring-[var(--focus-ring)] aria-checked:bg-accent sm:h-4.5 sm:w-7.5"
                      >
                        <span className="size-4.5 rounded-full bg-canvas shadow-xs transition-transform group-aria-checked:translate-x-4 sm:size-3.5 sm:group-aria-checked:translate-x-3 dark:bg-fg-secondary dark:group-aria-checked:bg-accent-fg" />
                      </button>
                    </div>
                  </div>
                </SettingsCard>

                <SettingsCard
                  title="Keyboard shortcuts"
                  description="Workspace navigation and composer shortcuts."
                >
                  <dl className="divide-y divide-sidebar-border/70 text-xs">
                    {[
                      ['Open command palette', '⌘K'],
                      ['New run in repository', '⌘N'],
                      ['New run in current repository', '⌘⇧N'],
                      ['Toggle sidebar', '⌘B'],
                      ['Toggle run details inspector', '⌘I'],
                      ['Navigate back / forward', '⌘[ / ⌘]'],
                      ['Jump to visible run 1–9', '⌘1–⌘9'],
                      ['Undo settle / snooze', '⌘Z'],
                      ['Stash current composer prompt', '⌥S'],
                    ].map(([label, keys]) => (
                      <div key={label} className="flex items-center justify-between gap-4 py-2 first:pt-0 last:pb-0">
                        <dt className="text-fg-secondary">{label}</dt>
                        <dd>
                          <span className="kbd">{keys}</span>
                        </dd>
                      </div>
                    ))}
                  </dl>
                </SettingsCard>
              </>
            )}

            {section === 'providers' && <ProvidersSettingsSection />}

            {section === 'connection' && (
              <>
                <SettingsCard
                  title="Coordinator endpoint"
                  description={
                    isDesktop
                      ? 'Where Factory Desktop connects for runs, fleet heartbeats, and live SSE events.'
                      : 'Optional override for this browser session. Leave empty to use the same origin.'
                  }
                >
                  <form onSubmit={(event) => void saveUrl(event)} className="space-y-2.5">
                    <FieldLabel
                      htmlFor={`${titleId}-url`}
                      hint={isDesktop ? 'Saved by the desktop app' : 'Applied for this session'}
                    >
                      Coordinator URL
                    </FieldLabel>
                    <div className="flex gap-2">
                      <input
                        id={`${titleId}-url`}
                        type="url"
                        inputMode="url"
                        value={urlDraft}
                        onChange={(event) => {
                          setUrlDraft(event.target.value);
                          if (urlState.kind !== 'saving') setUrlState({ kind: 'idle' });
                        }}
                        placeholder={DEFAULT_COORDINATOR_URL}
                        spellCheck={false}
                        autoComplete="off"
                        aria-invalid={urlInvalid || undefined}
                        className={`metric h-8 min-w-0 flex-1 rounded-lg border bg-input px-2.5 text-[12.5px] transition-colors ${
                          urlInvalid
                            ? 'border-[var(--status-block-border)]'
                            : 'border-sidebar-border hover:border-line focus:border-line-strong'
                        }`}
                      />
                      <PrimaryButton type="submit" disabled={urlInvalid || urlState.kind === 'saving' || !urlDirty}>
                        {urlState.kind === 'saving' ? 'Saving…' : 'Save'}
                      </PrimaryButton>
                    </div>
                    <div className="flex min-h-4 items-center justify-between gap-2 text-[11.5px]">
                      {urlState.kind === 'error' ? (
                        <span role="alert" className="text-block">{urlState.message}</span>
                      ) : urlState.kind === 'saved' ? (
                        <span role="status" className="flex items-center gap-1 text-pass">
                          <Check size={12} /> Saved — reconnecting
                        </span>
                      ) : urlInvalid ? (
                        <span className="text-block">
                          Must be an absolute http(s) URL with no credentials, query, or fragment.
                        </span>
                      ) : (
                        <span className="text-fg-muted">
                          {isDesktop
                            ? 'Leave empty to use the default local coordinator.'
                            : 'Leave empty to use the same origin as this console.'}
                        </span>
                      )}
                      {trimmedUrl !== (isDesktop ? DEFAULT_COORDINATOR_URL : '') && (
                        <button
                          type="button"
                          onClick={() => {
                            setUrlDraft(isDesktop ? DEFAULT_COORDINATOR_URL : '');
                            setUrlState({ kind: 'idle' });
                          }}
                          className="shrink-0 cursor-pointer text-fg-muted underline-offset-2 hover:text-fg-secondary hover:underline"
                        >
                          Reset to default
                        </button>
                      )}
                    </div>
                  </form>
                </SettingsCard>

                <SettingsCard
                  title="Coordinator build & stream"
                  description="Live coordinator version, rollout check, and SSE stream status."
                >
                  <div className="flex flex-wrap items-center justify-between gap-3">
                    <div className="space-y-0.5">
                      <p className="text-[13px] font-medium text-fg">
                        Build <code className="metric text-fg-secondary">{coordinatorBuild ? coordinatorBuild.slice(0, 7) : 'Unknown'}</code>
                      </p>
                      <p className="text-xs text-fg-muted">
                        Event stream: <span className="capitalize text-fg-secondary">{sseStatus}</span>
                        {updateNotice ? ` · ${updateNotice}` : ''}
                      </p>
                    </div>
                    <button
                      type="button"
                      aria-busy={checkingUpdate}
                      onClick={handleCheckUpdate}
                      className={`inline-flex h-8 cursor-pointer items-center gap-1.5 rounded-lg border border-sidebar-border bg-input px-3 text-xs font-medium text-fg-secondary transition-colors hover:border-line hover:bg-hover hover:text-fg ${
                        checkingUpdate ? 'pointer-events-none opacity-60' : ''
                      }`}
                    >
                      <RotateCw
                        size={12}
                        aria-hidden="true"
                        className={checkingUpdate ? 'animate-spin [animation-duration:700ms]' : ''}
                      />
                      {health?.update_trigger_supported ? 'Check for update' : 'Refresh'}
                    </button>
                  </div>
                </SettingsCard>
              </>
            )}

            {section === 'authentication' && (
              <SettingsCard
                title="Bearer authentication"
                description="Token sent via Authorization: Bearer to the Factory coordinator API."
              >
                {runtimeToken ? (
                  <p className="rounded-lg border border-sidebar-border bg-input px-3 py-2 text-xs text-fg-secondary">
                    A token was provided at launch and cannot be modified here.
                  </p>
                ) : (
                  <form
                    onSubmit={(event) => {
                      event.preventDefault();
                      const value = tokenDraft.trim();
                      if (value) void saveToken(value);
                    }}
                    className="space-y-2.5"
                  >
                    <FieldLabel
                      htmlFor={`${titleId}-token`}
                      hint={
                        <span className="flex items-center gap-1.5">
                          <span
                            className={`dot ${hasToken ? 'dot-pass' : authRequired ? 'dot-queued' : 'dot-muted'}`}
                          />
                          {hasToken ? 'Token set' : authRequired ? 'Required' : 'Not set'}
                        </span>
                      }
                    >
                      <span className="metric text-[11.5px]">FACTORY_SERVER_TOKEN</span>
                    </FieldLabel>
                    <div className="flex gap-2">
                      <div className="relative min-w-0 flex-1">
                        <input
                          id={`${titleId}-token`}
                          type={showToken ? 'text' : 'password'}
                          value={tokenDraft}
                          disabled={savingToken}
                          onChange={(event) => setTokenDraft(event.target.value)}
                          placeholder={hasToken ? '•••••••••••• (replace token)' : 'Paste coordinator token'}
                          autoComplete="off"
                          spellCheck={false}
                          className="metric h-8 w-full rounded-lg border border-sidebar-border bg-input pl-2.5 pr-8 text-[12.5px] transition-colors hover:border-line focus:border-line-strong"
                        />
                        <button
                          type="button"
                          onClick={() => setShowToken((value) => !value)}
                          aria-label={showToken ? 'Hide token' : 'Show token'}
                          aria-pressed={showToken}
                          className="absolute right-1 top-1/2 grid size-6 -translate-y-1/2 cursor-pointer place-items-center rounded text-fg-muted hover:text-fg"
                        >
                          {showToken ? <EyeOff size={13} /> : <Eye size={13} />}
                        </button>
                      </div>
                      <PrimaryButton type="submit" disabled={savingToken || !tokenDraft.trim()}>
                        Save
                      </PrimaryButton>
                      {hasToken && (
                        <SecondaryButton disabled={savingToken} onClick={() => void saveToken('')}>
                          Clear
                        </SecondaryButton>
                      )}
                    </div>
                    <p className="min-h-4 text-[11.5px]">
                      {tokenState.kind === 'error' ? (
                        <span role="alert" className="text-block">{tokenState.message}</span>
                      ) : savingToken ? (
                        <span role="status" className="text-fg-secondary">Updating token…</span>
                      ) : tokenState.kind === 'saved' ? (
                        <span role="status" className="flex items-center gap-1 text-pass">
                          <Check size={12} /> Token saved
                        </span>
                      ) : tokenState.kind === 'cleared' ? (
                        <span role="status" className="text-fg-secondary">Token cleared</span>
                      ) : (
                        <span className="text-fg-muted">
                          {usesKeychain
                            ? 'Saved in macOS Keychain. macOS may ask to allow access.'
                            : 'Stored for this browser session.'}
                        </span>
                      )}
                    </p>
                  </form>
                )}
              </SettingsCard>
            )}

            {section === 'about' && (
              <SettingsCard
                title="Factory Operator Console"
                description="Control plane interface for sandboxed software factory runs and Proof Packets."
              >
                <dl className="divide-y divide-sidebar-border/70 text-xs">
                  <div className="flex items-center justify-between py-2 first:pt-0">
                    <dt className="text-fg-muted">Coordinator version</dt>
                    <dd className="metric text-fg-secondary">{health?.version ?? '—'}</dd>
                  </div>
                  <div className="flex items-center justify-between py-2">
                    <dt className="text-fg-muted">Coordinator mode</dt>
                    <dd className="capitalize text-fg-secondary">{health?.mode ?? '—'}</dd>
                  </div>
                  <div className="flex items-center justify-between py-2">
                    <dt className="text-fg-muted">Storage backend</dt>
                    <dd className="metric text-fg-secondary">{health?.db_backend ?? '—'}</dd>
                  </div>
                  {isDesktop && env && (
                    <div className="flex items-center justify-between py-2 last:pb-0">
                      <dt className="text-fg-muted">Desktop runtime</dt>
                      <dd className="metric text-fg-secondary">
                        v{env.version} · {env.os}/{env.arch}
                      </dd>
                    </div>
                  )}
                </dl>
                {onOpenConfig && (
                  <div className="mt-4 border-t border-sidebar-border/70 pt-3">
                    <button
                      type="button"
                      onClick={onOpenConfig}
                      className="inline-flex h-8 cursor-pointer items-center gap-1.5 rounded-lg border border-sidebar-border bg-input px-3 text-xs font-medium text-fg-secondary transition-colors hover:border-line hover:bg-hover hover:text-fg"
                    >
                      <FileCode2 size={13} aria-hidden="true" />
                      Open Coordinator Config (factory.toml)
                    </button>
                  </div>
                )}
              </SettingsCard>
            )}
          </div>
        </div>
      </div>
    </div>
  );
}

function SettingsCard({
  title,
  description,
  children,
}: {
  readonly title: string;
  readonly description?: string;
  readonly children: ReactNode;
}) {
  return (
    <section className="rounded-xl border border-sidebar-border bg-surface p-5">
      <div className="mb-4">
        <h2 className="text-sm font-semibold tracking-tight text-fg">{title}</h2>
        {description && <p className="mt-0.5 text-xs text-fg-muted">{description}</p>}
      </div>
      {children}
    </section>
  );
}

function FieldLabel({ htmlFor, hint, children }: { htmlFor: string; hint?: ReactNode; children: ReactNode }) {
  return (
    <div className="flex items-center justify-between gap-2">
      <label htmlFor={htmlFor} className="text-xs font-medium text-fg-secondary">{children}</label>
      {hint && <span className="text-[11px] text-fg-muted">{hint}</span>}
    </div>
  );
}

function PrimaryButton({ children, type = 'button', disabled }: { children: ReactNode; type?: 'button' | 'submit'; disabled?: boolean }) {
  return (
    <button
      type={type}
      disabled={disabled}
      className="h-8 shrink-0 cursor-pointer rounded-lg bg-accent px-3 text-xs font-medium text-accent-fg transition-opacity hover:opacity-90 disabled:cursor-not-allowed disabled:opacity-35"
    >
      {children}
    </button>
  );
}

function SecondaryButton({ children, onClick, disabled }: { children: ReactNode; onClick: () => void; disabled?: boolean }) {
  return (
    <button
      type="button"
      onClick={onClick}
      disabled={disabled}
      className="h-8 shrink-0 cursor-pointer rounded-lg border border-sidebar-border px-3 text-xs font-medium text-fg-secondary transition-colors hover:border-line hover:bg-hover hover:text-fg disabled:cursor-not-allowed disabled:opacity-35"
    >
      {children}
    </button>
  );
}
