import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { ApiError } from '../api/client';
import { configDiff, setConfigField, structuredConfig } from '../lib/configEditor';
import { useFactory } from '../store/FactoryContext';
import type { ConfigDiagnostic, ConfigValidation, EditableConfig } from '../types/factory';

const button = 'rounded-md border border-line px-3 py-1.5 text-xs font-medium hover:bg-hover disabled:cursor-not-allowed disabled:opacity-50';
const input = 'w-full rounded-md border border-line-subtle bg-canvas px-2 py-1.5 text-sm text-fg disabled:opacity-60';

interface StructuredEditorProps {
  draft: string;
  onChange: (value: string) => void;
}

export function StructuredEditor({ draft, onChange }: StructuredEditorProps) {
  const config = useMemo(() => structuredConfig(draft), [draft]);
  if (!config) return <p className="text-sm text-queued">Use Raw TOML to correct the syntax before editing fields.</p>;

  return (
    <div className="space-y-3">
      {config.sections.map(({ title, groups }, index) => (
        <details key={title} className="rounded-lg border border-line-subtle bg-surface p-3">
          <summary className="cursor-pointer text-sm font-semibold">{title}</summary>
          <div className="mt-3 space-y-4">
            {groups.map((group) => (
              <section key={group.id} className="rounded-md border border-line-subtle p-3">
                <h3 className="mb-2 break-all font-mono text-xs text-fg-secondary">{group.title}</h3>
                <div className="grid gap-3 sm:grid-cols-2 xl:grid-cols-3">
                  {group.fields.map((field) => {
                    const update = (value: string | number | boolean | string[]) =>
                      onChange(setConfigField(draft, group, field, value));
                    const display = typeof field.value === 'string' || typeof field.value === 'number' ? field.value : '';
                    return (
                      <label key={field.key} className="flex min-w-0 flex-col gap-1 text-xs text-fg-secondary">
                        <span className="break-all">{field.key}</span>
                        {field.kind === 'boolean' ? (
                          <select className={input} value={field.value === undefined ? '' : String(field.value)}
                            disabled={!field.editable} onChange={(event) => update(event.target.value === 'true')}>
                            {field.value === undefined && <option value="" disabled>Default</option>}
                            <option value="true">Enabled</option>
                            <option value="false">Disabled</option>
                          </select>
                        ) : field.kind === 'list' || field.kind === 'multiline' ? (
                          <textarea className={input} rows={3} spellCheck={false} disabled={!field.editable}
                            placeholder={field.kind === 'list' ? 'One item per line' : undefined}
                            value={Array.isArray(field.value) ? field.value.join('\n') : display}
                            onChange={(event) => {
                              const value = event.target.value;
                              update(field.kind === 'list' ? (value ? value.split('\n') : []) : value);
                            }} />
                        ) : (
                          <input className={input} value={display} spellCheck={false} disabled={!field.editable}
                            inputMode={field.kind === 'number' ? 'numeric' : undefined}
                            placeholder={field.key === 'weight' ? '1 (default)' : undefined}
                            onChange={(event) => {
                              const value = event.target.value;
                              if (field.kind !== 'number') update(value);
                              else if (/^\d{0,10}$/.test(value)) update(Number(value));
                            }} />
                        )}
                      </label>
                    );
                  })}
                </div>
              </section>
            ))}
            {index === 0 && config.addRoute && (
              <button type="button" className={button} onClick={() => {
                const newline = draft.includes('\r\n') ? '\r\n' : '\n';
                onChange(draft + newline + '[[builder.routes]]' + newline);
              }}>Add route</button>
            )}
            {!groups.length && <p className="text-xs text-fg-muted">No entries configured.</p>}
          </div>
        </details>
      ))}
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
    <ul className="list-inside list-disc space-y-1 text-sm text-block" role="alert">
      {errors.map(({ message, field, line, column }, index) => (
        <li key={index}>
          {line && <span className="font-mono">Line {line}{column ? ', column ' + column : ''} · </span>}
          {field && <span className="font-mono">{field} · </span>}
          {message}
        </li>
      ))}
    </ul>
  );
}

export function ConfigView({ active }: { active: boolean }) {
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
  const lock = useRef(false);
  const attempted = useRef<typeof client>(null);

  const dirty = saved !== undefined && saved.toml !== draft;
  const busy = operation !== undefined;
  const currentValidation = validation?.draft === draft && validation.base === saved ? validation.result : undefined;
  const diff = useMemo(() => showDiff && saved ? configDiff(saved.toml, draft) : [], [showDiff, saved, draft]);

  const run = useCallback(async (kind: 'reload' | 'save', candidate?: { draft: string; etag: string }) => {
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
      setRequestError(error instanceof ApiError && error.errors?.length ? error.errors : [
        { message: error instanceof Error ? error.message : 'Configuration request failed.' },
      ]);
    } finally {
      lock.current = false;
      setOperation(undefined);
    }
  }, [client, refresh]);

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

  return (
    <div hidden={!active}>
      <section className="mx-auto max-w-6xl space-y-4 px-4 py-6 sm:px-6">
        <div className="flex flex-wrap items-center justify-between gap-3">
          <div>
            <h1 className="text-xl font-semibold">Coordinator Config</h1>
            <p className="mt-1 font-mono text-xs text-fg-muted">factory.toml</p>
          </div>
          {client && <button type="button" className={button} disabled={busy} onClick={() => {
            if (!dirty || window.confirm('Discard unsaved configuration changes and reload?')) void run('reload');
          }}>{operation === 'reload' ? 'Loading…' : 'Reload from disk'}</button>}
        </div>
        {!client && <p className="text-sm text-fg-secondary">Exit demo mode to open the Coordinator configuration.</p>}
        {client && requestError && <Diagnostics errors={requestError} />}
        {client && notice && (
          <div role="status" className="rounded-md border border-line bg-surface px-3 py-2 text-sm text-pass">{notice}</div>
        )}
        {client && saved && (
          <>
            <div className="flex flex-wrap items-center gap-2">
              {(['structured', 'raw'] as const).map((item) => (
                <button type="button" className={button} key={item} aria-pressed={mode === item}
                  onClick={() => setMode(item)}>{item === 'raw' ? 'Raw TOML' : 'Structured'}</button>
              ))}
              <button type="button" className={button} aria-pressed={showDiff} disabled={!dirty && !showDiff}
                onClick={() => setShowDiff(!showDiff)}>Diff preview</button>
              <span className="text-xs text-fg-muted">
                {!saved.writable ? 'Read-only file' : dirty ? 'Unsaved changes' : 'Saved'}
              </span>
              <div className="ml-auto flex flex-wrap gap-2">
                <button type="button" className={button} disabled={busy} onClick={() => {
                  setValidation(undefined);
                  setValidateClick((click) => click + 1);
                }}>Validate</button>
                <button type="button" className={button + ' bg-elevated text-fg'}
                  disabled={!saved.etag || !saved.writable || !dirty || busy || currentValidation?.valid === false}
                  onClick={() => {
                    if (saved.etag) void run('save', { draft, etag: saved.etag });
                  }}>{operation === 'save' ? 'Saving…' : 'Save & Sync to Fleet'}</button>
              </div>
            </div>
            {currentValidation && (currentValidation.valid ?
              <p role="status" className="text-sm text-pass">Configuration is valid.</p> :
              <Diagnostics errors={currentValidation.errors} />)}
            {showDiff && (
              <pre aria-label="Diff preview" className="max-h-80 overflow-auto rounded-md border border-line-subtle bg-surface p-3 text-xs">
                {diff.length ? diff.map(({ line, marker }, index) => (
                  <span className={marker === '+' ? 'block text-pass' : 'block text-block'} key={index}>
                    {marker} {line.replace(/\r?\n$/, '')}
                  </span>
                )) : 'No changes.'}
              </pre>
            )}
            <fieldset className="min-w-0" aria-label="Configuration editor" disabled={busy || !saved.writable}>
              {mode === 'structured' ? <StructuredEditor draft={draft} onChange={edit} /> : (
                <textarea aria-label="Raw factory.toml" className={input + ' min-h-96 resize-y font-mono'}
                  value={draft} onChange={(event) => edit(event.target.value)} spellCheck={false} />
              )}
            </fieldset>
          </>
        )}
      </section>
    </div>
  );
}
