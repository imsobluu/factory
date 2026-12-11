import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { ApiError } from '../api/client';
import { configDiff, setConfigField, structuredConfig } from '../lib/configEditor';
import { useFactory } from '../store/FactoryContext';
import type { ConfigDiagnostic, ConfigValidation, EditableConfig } from '../types/factory';
import { WorkspacePageHeader } from './WorkspacePageHeader';

const secondaryBtn =
  'h-8 rounded-lg border border-sidebar-border px-3 text-xs font-medium text-fg-secondary transition-colors hover:border-line hover:bg-hover hover:text-fg disabled:cursor-not-allowed disabled:opacity-45';
const primaryBtn =
  'h-8 rounded-lg bg-accent px-3.5 text-xs font-semibold text-accent-fg transition-opacity hover:opacity-90 disabled:cursor-not-allowed disabled:opacity-40';
const fieldInput =
  'w-full rounded-lg border border-sidebar-border bg-input px-2.5 py-1.5 text-[13px] text-fg transition-colors hover:border-line focus:border-line-strong disabled:opacity-55';

interface StructuredEditorProps {
  draft: string;
  onChange: (value: string) => void;
}

function sectionAnchor(title: string) {
  return `config-section-${title.toLowerCase().replace(/[^a-z0-9]+/g, '-')}`;
}

export function StructuredEditor({ draft, onChange }: StructuredEditorProps) {
  const config = useMemo(() => structuredConfig(draft), [draft]);
  if (!config) {
    return (
      <p className="rounded-lg border border-line-subtle bg-surface px-4 py-3 text-sm text-queued">
        Use Raw TOML to correct the syntax before editing fields.
      </p>
    );
  }

  return (
    <div className="flex flex-col gap-6 lg:flex-row lg:items-start">
      <nav aria-label="Configuration sections" className="hidden w-48 shrink-0 flex-col gap-0.5 lg:sticky lg:top-6 lg:flex">
        {config.sections.map(({ title, groups }) => (
          <a
            key={title}
            href={`#${sectionAnchor(title)}`}
            className="flex h-8 items-center justify-between rounded-md px-2.5 text-[12.5px] font-medium text-fg-secondary transition-colors hover:bg-hover hover:text-fg"
          >
            <span className="truncate">{title}</span>
            <span className="tnum text-[11px] text-fg-faint">{groups.length}</span>
          </a>
        ))}
      </nav>
      <div className="min-w-0 flex-1 space-y-5">
        {config.sections.map(({ title, groups }, index) => (
          <details
            key={title}
            id={sectionAnchor(title)}
            open={index === 0}
            className="overflow-hidden rounded-xl border border-sidebar-border bg-surface"
          >
            <summary className="flex cursor-pointer list-none items-center justify-between px-4 py-3 text-[13.5px] font-semibold tracking-tight text-fg transition-colors hover:bg-hover [&::-webkit-details-marker]:hidden">
              <span>{title}</span>
              <span className="tnum text-xs font-normal text-fg-muted">
                {groups.length} {groups.length === 1 ? 'entry' : 'entries'}
              </span>
            </summary>
            <div className="divide-y divide-sidebar-border/70 border-t border-sidebar-border">
              {groups.map((group) => (
                <section key={group.id} className="p-4">
                  <h3 className="mb-3 break-all font-mono text-xs font-medium text-fg-secondary">{group.title}</h3>
                  <div className="grid gap-3 sm:grid-cols-2 xl:grid-cols-3">
                    {group.fields.map((field) => {
                      const update = (value: string | number | boolean | string[]) =>
                        onChange(setConfigField(draft, group, field, value));
                      const display =
                        typeof field.value === 'string' || typeof field.value === 'number' ? field.value : '';
                      return (
                        <label key={field.key} className="flex min-w-0 flex-col gap-1 text-xs text-fg-muted">
                          <span className="break-all font-medium text-fg-secondary">{field.key}</span>
                          {field.kind === 'boolean' ? (
                            <select
                              className={fieldInput}
                              value={field.value === undefined ? '' : String(field.value)}
                              disabled={!field.editable}
                              onChange={(event) => update(event.target.value === 'true')}
                            >
                              {field.value === undefined && (
                                <option value="" disabled>
                                  Default
                                </option>
                              )}
                              <option value="true">Enabled</option>
                              <option value="false">Disabled</option>
                            </select>
                          ) : field.kind === 'list' || field.kind === 'multiline' ? (
                            <textarea
                              className={fieldInput}
                              rows={3}
                              spellCheck={false}
                              disabled={!field.editable}
                              placeholder={field.kind === 'list' ? 'One item per line' : undefined}
                              value={Array.isArray(field.value) ? field.value.join('\n') : display}
                              onChange={(event) => {
                                const value = event.target.value;
                                update(field.kind === 'list' ? (value ? value.split('\n') : []) : value);
                              }}
                            />
                          ) : (
                            <input
                              className={fieldInput}
                              value={display}
                              spellCheck={false}
                              disabled={!field.editable}
                              inputMode={field.kind === 'number' ? 'numeric' : undefined}
                              placeholder={field.key === 'weight' ? '1 (default)' : undefined}
                              onChange={(event) => {
                                const value = event.target.value;
                                if (field.kind !== 'number') update(value);
                                else if (/^\d{0,10}$/.test(value)) update(Number(value));
                              }}
                            />
                          )}
                        </label>
                      );
                    })}
                  </div>
                </section>
              ))}
              {index === 0 && config.addRoute && (
                <div className="p-4">
                  <button
                    type="button"
                    className={secondaryBtn}
                    onClick={() => {
                      const newline = draft.includes('\r\n') ? '\r\n' : '\n';
                      onChange(draft + newline + '[[builder.routes]]' + newline);
                    }}
                  >
                    Add route
                  </button>
                </div>
              )}
              {!groups.length && <p className="p-4 text-xs text-fg-muted">No entries configured.</p>}
            </div>
          </details>
        ))}
      </div>
    </div>
  );
}

interface ValidationResult {
  draft: string;
  base: EditableConfig;
  result: ConfigValidation;
}

function Diagnostics({ errors }: { errors: ConfigDiagnostic[] }) {
  return (
    <ul
      className="list-inside list-disc space-y-1 rounded-lg border border-[var(--status-block-border)] bg-[var(--status-block-bg)] px-3.5 py-2.5 text-xs text-block"
      role="alert"
    >
      {errors.map(({ message, field, line, column }, index) => (
        <li key={index}>
          {line && (
            <span className="font-mono">
              Line {line}
              {column ? ', column ' + column : ''} ·{' '}
            </span>
          )}
          {field && <span className="font-mono">{field} · </span>}
          {message}
        </li>
      ))}
    </ul>
  );
}

export function ConfigView({ active, sidebarCollapsed = false }: { active: boolean; sidebarCollapsed?: boolean }) {
  const { configEditorClient: client, refresh } = useFactory();
  const [saved, setSaved] = useState<EditableConfig>();
  const [draft, setDraft] = useState('');
  const [mode, setMode] = useState<'structured' | 'raw'>('structured');
  const [showDiff, setShowDiff] = useState(false);
  const [operation, setOperation] = useState<'reload' | 'save'>();
  const [requestError, setRequestError] = useState<ConfigDiagnostic[]>();
  const [notice, setNotice] = useState('');
  const [validation, setValidation] = useState<ValidationResult>();
  const [validateClick, setValidateClick] = useState(0);
  const [confirmReload, setConfirmReload] = useState(false);
  const confirmReloadTimer = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);
  const lock = useRef(false);
  const attempted = useRef<typeof client>(null);

  const dirty = saved !== undefined && saved.toml !== draft;
  const busy = operation !== undefined;
  const currentValidation = validation?.draft === draft && validation.base === saved ? validation.result : undefined;
  const diff = useMemo(() => (showDiff && saved ? configDiff(saved.toml, draft) : []), [showDiff, saved, draft]);

  useEffect(() => () => clearTimeout(confirmReloadTimer.current), []);

  useEffect(() => {
    if (!dirty && confirmReload) {
      clearTimeout(confirmReloadTimer.current);
      setConfirmReload(false);
    }
  }, [dirty, confirmReload]);

  const run = useCallback(
    async (kind: 'reload' | 'save', candidate?: { draft: string; etag: string }) => {
      if (!client || lock.current) return;
      lock.current = true;
      setOperation(kind);
      setRequestError(undefined);
      setNotice('');
      try {
        const version = candidate
          ? await client.saveConfig(candidate.draft, candidate.etag)
          : await client.editableConfig();
        setSaved(version);
        setDraft(version.toml);
        setValidation(undefined);
        setValidateClick(0);
        if (kind === 'save') {
          setNotice('Configuration saved. Fleet workers will receive the catalog on their next poll.');
          refresh();
        }
      } catch (error) {
        setRequestError(
          error instanceof ApiError && error.errors?.length
            ? error.errors
            : [{ message: error instanceof Error ? error.message : 'Configuration request failed.' }],
        );
      } finally {
        lock.current = false;
        setOperation(undefined);
      }
    },
    [client, refresh],
  );

  useEffect(() => {
    if (!active || !client || saved || attempted.current === client || lock.current) return;
    attempted.current = client;
    void run('reload');
  }, [active, client, run, saved, busy]);

  useEffect(() => {
    if (!active || !client || !saved || busy || (!dirty && !validateClick)) return;
    const controller = new AbortController();
    const timer = setTimeout(async () => {
      try {
        const result = await client.validateConfig(draft, controller.signal);
        if (!controller.signal.aborted) setValidation({ draft, base: saved, result });
      } catch (error) {
        if (!controller.signal.aborted) {
          const message = error instanceof Error ? error.message : 'Configuration validation failed.';
          setValidation({ draft, base: saved, result: { valid: false, errors: [{ message }] } });
        }
      }
    }, validateClick ? 0 : 450);
    return () => {
      clearTimeout(timer);
      controller.abort();
    };
  }, [active, busy, client, dirty, draft, saved, validateClick]);

  function edit(value: string) {
    if (lock.current) return;
    setDraft(value);
    setValidateClick(0);
    setValidation(undefined);
    setRequestError(undefined);
    setNotice('');
  }

  function handleReloadClick() {
    if (dirty && !confirmReload) {
      setConfirmReload(true);
      clearTimeout(confirmReloadTimer.current);
      confirmReloadTimer.current = setTimeout(() => setConfirmReload(false), 3500);
      return;
    }
    clearTimeout(confirmReloadTimer.current);
    setConfirmReload(false);
    void run('reload');
  }

  return (
    <div hidden={!active} className={active ? 'flex h-full min-h-0 flex-col bg-canvas text-fg' : 'hidden'}>
      <WorkspacePageHeader
        title="Coordinator Config"
        subtitle="factory.toml"
        sidebarCollapsed={sidebarCollapsed}
        actions={
          client ? (
            <button
              type="button"
              aria-label={confirmReload ? 'Confirm reload from disk' : 'Reload from disk'}
              className={
                confirmReload
                  ? 'h-8 rounded-lg border border-[var(--status-block-border)] bg-[var(--status-block-bg)] px-3 text-xs font-medium text-block transition-colors disabled:cursor-not-allowed disabled:opacity-45'
                  : secondaryBtn
              }
              disabled={busy}
              onClick={handleReloadClick}
            >
              {operation === 'reload' ? 'Loading…' : confirmReload ? 'Confirm reload' : 'Reload from disk'}
            </button>
          ) : undefined
        }
      />
      <div className="sidebar-scroll-fade min-h-0 flex-1 overflow-y-auto">
      <section className="mx-auto max-w-5xl space-y-5 px-5 py-6 sm:px-8">
        {!client && (
          <p className="rounded-xl border border-sidebar-border bg-surface px-4 py-3 text-sm text-fg-secondary">
            Exit demo mode to open the Coordinator configuration.
          </p>
        )}
        {client && requestError && <Diagnostics errors={requestError} />}
        {client && notice && (
          <div
            role="status"
            className="rounded-lg border border-[var(--status-pass-border)] bg-[var(--status-pass-bg)] px-3.5 py-2.5 text-xs text-pass"
          >
            {notice}
          </div>
        )}
        {client && saved && (
          <>
            <div className="flex flex-wrap items-center gap-2 border-b border-line-subtle pb-3">
              <div className="inline-flex items-center gap-0.5 rounded-lg bg-input p-0.5">
                {(['structured', 'raw'] as const).map((item) => {
                  const selected = mode === item;
                  return (
                    <button
                      type="button"
                      key={item}
                      aria-pressed={selected}
                      onClick={() => setMode(item)}
                      className={`inline-flex h-7 cursor-pointer items-center rounded-md px-2.5 text-xs font-medium transition-colors ${
                        selected ? 'bg-active text-fg shadow-xs' : 'text-fg-muted hover:text-fg'
                      }`}
                    >
                      {item === 'raw' ? 'Raw TOML' : 'Structured'}
                    </button>
                  );
                })}
              </div>
              <button
                type="button"
                className={secondaryBtn}
                aria-pressed={showDiff}
                disabled={!dirty && !showDiff}
                onClick={() => setShowDiff(!showDiff)}
              >
                Diff preview
              </button>
              <span className="text-xs text-fg-muted">
                {!saved.writable ? 'Read-only file' : dirty ? 'Unsaved changes' : 'Saved'}
              </span>
              <div className="ml-auto flex flex-wrap gap-2">
                <button
                  type="button"
                  className={secondaryBtn}
                  disabled={busy}
                  onClick={() => {
                    setValidation(undefined);
                    setValidateClick((click) => click + 1);
                  }}
                >
                  Validate
                </button>
                <button
                  type="button"
                  className={primaryBtn}
                  disabled={!saved.etag || !saved.writable || !dirty || busy || currentValidation?.valid === false}
                  onClick={() => {
                    if (saved.etag) void run('save', { draft, etag: saved.etag });
                  }}
                >
                  {operation === 'save' ? 'Saving…' : 'Save & Sync to Fleet'}
                </button>
              </div>
            </div>
            {currentValidation &&
              (currentValidation.valid ? (
                <p role="status" className="text-xs text-pass">
                  Configuration is valid.
                </p>
              ) : (
                <Diagnostics errors={currentValidation.errors} />
              ))}
            {showDiff && (
              <pre
                aria-label="Diff preview"
                className="max-h-80 overflow-auto rounded-lg border border-line-subtle bg-surface p-3 font-mono text-xs"
              >
                {diff.length
                  ? diff.map(({ line, marker }, index) => (
                      <span className={marker === '+' ? 'block text-pass' : 'block text-block'} key={index}>
                        {marker} {line.replace(/\r?\n$/, '')}
                      </span>
                    ))
                  : 'No changes.'}
              </pre>
            )}
            <fieldset className="min-w-0" aria-label="Configuration editor" disabled={busy || !saved.writable}>
              {mode === 'structured' ? (
                <StructuredEditor draft={draft} onChange={edit} />
              ) : (
                <textarea
                  aria-label="Raw factory.toml"
                  className={`${fieldInput} min-h-[28rem] resize-y font-mono text-xs leading-relaxed`}
                  value={draft}
                  onChange={(event) => edit(event.target.value)}
                  spellCheck={false}
                />
              )}
            </fieldset>
          </>
        )}
      </section>
      </div>
    </div>
  );
}
