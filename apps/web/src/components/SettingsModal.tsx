import { Check, Eye, EyeOff, KeyRound, Monitor, Moon, RotateCw, Server, Sun, X } from 'lucide-react';
import { useEffect, useId, useRef, useState } from 'react';
import type { FormEvent, KeyboardEvent, ReactNode } from 'react';
import { DEFAULT_COORDINATOR_URL, getDesktopEnv, isMacPlatform, normalizeCoordinatorUrl } from '../lib/desktop';
import type { DesktopEnv } from '../lib/desktop';
import type { ThemePreference } from '../lib/theme';
import { useFactory } from '../store/FactoryContext';

export interface SettingsModalProps {
  open: boolean;
  onClose: () => void;
  isDesktop: boolean;
  coordinatorUrl: string;
  onSaveCoordinatorUrl: (url: string) => Promise<void>;
  theme: ThemePreference;
  onChangeTheme: (theme: ThemePreference) => void;
}

type SaveState = { kind: 'idle' } | { kind: 'saving' } | { kind: 'saved' } | { kind: 'error'; message: string };

export function SettingsModal(props: SettingsModalProps) {
  if (!props.open) return null;
  // Mounted fresh on every open so drafts reset to current values.
  return <SettingsDialog {...props} />;
}

function SettingsDialog({
  onClose,
  isDesktop,
  coordinatorUrl,
  onSaveCoordinatorUrl,
  theme,
  onChangeTheme,
}: SettingsModalProps) {
  const { authToken, setAuthToken, runtimeToken, authRequired, health, status, refresh, triggerUpdate } = useFactory();
  const titleId = useId();
  const dialogRef = useRef<HTMLDivElement>(null);
  const firstFieldRef = useRef<HTMLInputElement>(null);
  const [checkingUpdate, setCheckingUpdate] = useState(false);
  const [updateNotice, setUpdateNotice] = useState<string | null>(null);
  const updateTimer = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);
  const coordinatorBuild = status?.coordinator_build_id ?? health?.build_id;

  useEffect(() => () => clearTimeout(updateTimer.current), []);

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

  // Token
  const [tokenDraft, setTokenDraft] = useState('');
  const [showToken, setShowToken] = useState(false);
  const [tokenState, setTokenState] = useState<SaveState | { kind: 'cleared' }>({ kind: 'idle' });

  // Coordinator URL
  const [urlDraft, setUrlDraft] = useState(coordinatorUrl);
  const [urlState, setUrlState] = useState<SaveState>({ kind: 'idle' });
  const [env, setEnv] = useState<DesktopEnv | null>(null);

  useEffect(() => {
    const previous = document.activeElement instanceof HTMLElement ? document.activeElement : null;
    (firstFieldRef.current ?? dialogRef.current)?.focus();
    return () => previous?.focus?.();
  }, []);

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

  const hasToken = Boolean(authToken);
  const savingToken = tokenState.kind === 'saving';
  const usesKeychain = isDesktop && isMacPlatform();
  const trimmedUrl = urlDraft.trim();
  const normalizedUrl = normalizeCoordinatorUrl(trimmedUrl);
  const urlInvalid = trimmedUrl !== '' && normalizedUrl === null;
  const urlDirty = (normalizedUrl ?? trimmedUrl) !== (normalizeCoordinatorUrl(coordinatorUrl) ?? coordinatorUrl.trim());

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
    // Empty means: desktop → bundled default; browser → same origin as the console.
    const value = trimmedUrl === '' ? (isDesktop ? DEFAULT_COORDINATOR_URL : '') : normalizedUrl;
    if (value === null) {
      setUrlState({ kind: 'error', message: 'Enter an absolute http(s) URL without credentials, query, or fragment.' });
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

  function onKeyDown(event: KeyboardEvent<HTMLDivElement>) {
    if (event.key === 'Escape') {
      event.preventDefault();
      event.stopPropagation();
      if (!savingToken) onClose();
      return;
    }
    if (event.key !== 'Tab' || !dialogRef.current) return;
    const focusables = [...dialogRef.current.querySelectorAll<HTMLElement>(
      'button:not([disabled]), input:not([disabled]), summary, [href], [tabindex]:not([tabindex="-1"])',
    )].filter((node) => node.offsetParent !== null);
    if (!focusables.length) return;
    const first = focusables[0];
    const last = focusables[focusables.length - 1];
    if (event.shiftKey && document.activeElement === first) {
      event.preventDefault();
      last.focus();
    } else if (!event.shiftKey && document.activeElement === last) {
      event.preventDefault();
      first.focus();
    }
  }

  const coordinatorSection = (
    <form onSubmit={(event) => void saveUrl(event)} className="space-y-2">
      <FieldLabel htmlFor={`${titleId}-url`} hint={isDesktop ? 'Saved by the desktop app' : 'Applied for this session'}>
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
          className={`metric h-8 min-w-0 flex-1 rounded-md border bg-input px-2.5 text-[12.5px] transition-colors ${
            urlInvalid ? 'border-[var(--status-block-border)]' : 'border-line-subtle hover:border-line focus:border-line-strong'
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
          <span role="status" className="flex items-center gap-1 text-pass"><Check size={12} /> Saved — reconnecting</span>
        ) : urlInvalid ? (
          <span className="text-block">Must be an absolute http(s) URL with no credentials, query, or fragment.</span>
        ) : (
          <span className="text-fg-muted">
            {isDesktop ? 'Leave empty to use the default local coordinator.' : 'Leave empty to use the same origin as this console.'}
          </span>
        )}
        {trimmedUrl !== (isDesktop ? DEFAULT_COORDINATOR_URL : '') && (
          <button
            type="button"
            onClick={() => {
              setUrlDraft(isDesktop ? DEFAULT_COORDINATOR_URL : '');
              setUrlState({ kind: 'idle' });
            }}
            className="shrink-0 text-fg-muted underline-offset-2 hover:text-fg-secondary hover:underline"
          >
            Reset to default
          </button>
        )}
      </div>
    </form>
  );

  return (
    <div
      className="animate-fade-in fixed inset-0 z-50 flex items-start justify-center overflow-y-auto bg-[var(--bg-overlay)] px-4 py-[10vh] backdrop-blur-[3px]"
      onMouseDown={(event) => {
        if (!savingToken && event.target === event.currentTarget) onClose();
      }}
    >
      <div
        ref={dialogRef}
        tabIndex={-1}
        role="dialog"
        aria-modal="true"
        aria-labelledby={titleId}
        onKeyDown={onKeyDown}
        className="animate-pop-in surface-glass w-full max-w-[520px] overflow-hidden rounded-[var(--radius-lg)] border border-line shadow-[var(--shadow-pop)]"
      >
        <div className="flex h-12 items-center justify-between border-b border-line-subtle pl-5 pr-2.5">
          <h2 id={titleId} className="text-[14px] font-semibold tracking-tight text-fg">Settings</h2>
          <button
            type="button"
            onClick={onClose}
            disabled={savingToken}
            aria-label="Close settings"
            className="grid size-7 place-items-center rounded-md text-fg-muted transition-colors hover:bg-hover hover:text-fg"
          >
            <X size={15} />
          </button>
        </div>

        <div className="divide-y divide-[var(--border-subtle)]">
          {/* Authentication */}
          <Section icon={<KeyRound size={14} />} title="Authentication" description="Bearer token for the Factory coordinator API.">
            {runtimeToken ? (
              <p className="rounded-md border border-line-subtle bg-input px-3 py-2 text-[12px] text-fg-secondary">
                A token was provided at launch and can't be changed here.
              </p>
            ) : (
              <form onSubmit={(event) => {
                event.preventDefault();
                const value = tokenDraft.trim();
                if (value) void saveToken(value);
              }} className="space-y-2">
                <FieldLabel
                  htmlFor={`${titleId}-token`}
                  hint={
                    <span className="flex items-center gap-1.5">
                      <span className={`dot ${hasToken ? 'dot-pass' : authRequired ? 'dot-queued' : 'dot-muted'}`} />
                      {hasToken ? 'Token set' : authRequired ? 'Required' : 'Not set'}
                    </span>
                  }
                >
                  <span className="metric text-[11.5px]">FACTORY_SERVER_TOKEN</span>
                </FieldLabel>
                <div className="flex gap-2">
                  <div className="relative min-w-0 flex-1">
                    <input
                      ref={firstFieldRef}
                      id={`${titleId}-token`}
                      type={showToken ? 'text' : 'password'}
                      value={tokenDraft}
                      disabled={savingToken}
                      onChange={(event) => setTokenDraft(event.target.value)}
                      placeholder={hasToken ? '•••••••••••• (replace token)' : 'Paste coordinator token'}
                      autoComplete="off"
                      spellCheck={false}
                      className="metric h-8 w-full rounded-md border border-line-subtle bg-input pl-2.5 pr-8 text-[12.5px] transition-colors hover:border-line focus:border-line-strong"
                    />
                    <button
                      type="button"
                      onClick={() => setShowToken((value) => !value)}
                      aria-label={showToken ? 'Hide token' : 'Show token'}
                      aria-pressed={showToken}
                      className="absolute right-1 top-1/2 grid size-6 -translate-y-1/2 place-items-center rounded text-fg-muted hover:text-fg"
                    >
                      {showToken ? <EyeOff size={13} /> : <Eye size={13} />}
                    </button>
                  </div>
                  <PrimaryButton type="submit" disabled={savingToken || !tokenDraft.trim()}>Save</PrimaryButton>
                  {hasToken && <SecondaryButton disabled={savingToken} onClick={() => void saveToken('')}>Clear</SecondaryButton>}
                </div>
                <p className="min-h-4 text-[11.5px]">
                  {tokenState.kind === 'error' ? (
                    <span role="alert" className="text-block">{tokenState.message}</span>
                  ) : savingToken ? (
                    <span role="status" className="text-fg-secondary">Updating token…</span>
                  ) : tokenState.kind === 'saved' ? (
                    <span role="status" className="flex items-center gap-1 text-pass"><Check size={12} /> Token saved</span>
                  ) : tokenState.kind === 'cleared' ? (
                    <span role="status" className="text-fg-secondary">Token cleared</span>
                  ) : (
                    <span className="text-fg-muted">
                      {usesKeychain ? 'Saved in macOS Keychain. macOS may ask to allow access.' : 'Stored for this browser session.'}
                    </span>
                  )}
                </p>
              </form>
            )}
          </Section>

          {/* Coordinator */}
          <Section
            icon={<Server size={14} />}
            title="Coordinator"
            description={isDesktop ? 'Where the desktop app connects for runs, fleet, and events.' : undefined}
          >
            {isDesktop ? (
              coordinatorSection
            ) : (
              <details className="group">
                <summary className="flex cursor-pointer list-none items-center justify-between rounded-md text-[12.5px] text-fg-secondary hover:text-fg [&::-webkit-details-marker]:hidden">
                  <span>
                    Advanced
                    <span className="ml-2 text-fg-muted">
                      {coordinatorUrl ? <span className="metric">{coordinatorUrl}</span> : 'Same origin'}
                    </span>
                  </span>
                  <span className="text-[11px] text-fg-faint group-open:hidden">Show</span>
                  <span className="hidden text-[11px] text-fg-faint group-open:inline">Hide</span>
                </summary>
                <div className="pt-3">{coordinatorSection}</div>
              </details>
            )}
            <div className="mt-4 flex flex-wrap items-center justify-between gap-3 border-t border-line-subtle pt-3">
              <div>
                <p className="text-[12.5px] text-fg">Coordinator build</p>
                <p className="metric text-[11.5px] text-fg-muted" title={coordinatorBuild ?? undefined}>
                  {coordinatorBuild ? coordinatorBuild.slice(0, 7) : 'Unknown'}
                  {updateNotice ? ` · ${updateNotice}` : ''}
                </p>
              </div>
              <button
                type="button"
                aria-busy={checkingUpdate}
                onClick={handleCheckUpdate}
                className={`inline-flex h-7 items-center gap-1.5 rounded-md border border-line-subtle bg-input px-2.5 text-[11.5px] font-medium text-fg-secondary transition-colors hover:border-line hover:bg-hover hover:text-fg ${checkingUpdate ? 'pointer-events-none opacity-60' : ''}`}
              >
                <RotateCw
                  size={12}
                  aria-hidden="true"
                  className={checkingUpdate ? 'animate-spin [animation-duration:700ms]' : ''}
                />
                {health?.update_trigger_supported ? 'Check for update' : 'Refresh'}
              </button>
            </div>
          </Section>

          {/* Workspace */}
          <Section icon={<Monitor size={14} />} title="Workspace">
            <div className="space-y-4">
              <div className="flex flex-wrap items-center justify-between gap-3">
                <div>
                  <p className="text-[12.5px] text-fg">Appearance</p>
                  <p className="text-[11.5px] text-fg-muted">Switch between dark, light, or system theme.</p>
                </div>
                <div
                  role="radiogroup"
                  aria-label="Theme preference"
                  className="inline-flex items-center gap-0.5 rounded-lg border border-line-subtle bg-canvas p-0.5"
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
                        className={`inline-flex h-7 items-center gap-1.5 rounded-md px-2 text-[11.5px] font-medium transition-colors ${
                          selected ? 'bg-active text-fg' : 'text-fg-muted hover:text-fg-secondary'
                        }`}
                      >
                        <Icon size={12} aria-hidden="true" />
                        {label}
                      </button>
                    );
                  })}
                </div>
              </div>
            </div>
            {isDesktop && env && (
              <p className="metric mt-3 text-[11px] text-fg-faint">
                Factory Desktop v{env.version} · {env.os}/{env.arch}
              </p>
            )}
          </Section>
        </div>
      </div>
    </div>
  );
}

function Section({
  icon, title, description, children,
}: { icon: ReactNode; title: string; description?: string; children: ReactNode }) {
  return (
    <section className="px-5 py-4">
      <div className="mb-3 flex items-start gap-2.5">
        <span className="mt-px text-fg-muted">{icon}</span>
        <div>
          <h3 className="text-[13px] font-medium text-fg">{title}</h3>
          {description && <p className="mt-0.5 text-[11.5px] text-fg-muted">{description}</p>}
        </div>
      </div>
      <div className="pl-[24px]">{children}</div>
    </section>
  );
}

function FieldLabel({ htmlFor, hint, children }: { htmlFor: string; hint?: ReactNode; children: ReactNode }) {
  return (
    <div className="flex items-center justify-between gap-2">
      <label htmlFor={htmlFor} className="text-[12px] font-medium text-fg-secondary">{children}</label>
      {hint && <span className="text-[11px] text-fg-muted">{hint}</span>}
    </div>
  );
}

function PrimaryButton({ children, type = 'button', disabled }: { children: ReactNode; type?: 'button' | 'submit'; disabled?: boolean }) {
  return (
    <button
      type={type}
      disabled={disabled}
      className="h-8 shrink-0 rounded-md bg-accent px-3 text-[12.5px] font-medium text-accent-fg transition-opacity hover:opacity-90 disabled:opacity-35"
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
      className="h-8 shrink-0 rounded-md border border-line-subtle px-3 text-[12.5px] font-medium text-fg-secondary transition-colors hover:border-line hover:bg-hover hover:text-fg disabled:opacity-35"
    >
      {children}
    </button>
  );
}
