import { Plus, RefreshCw, RotateCcw, Undo2, X } from 'lucide-react';
import { useEffect, useRef, useState } from 'react';
import { newPriceRow, parsePriceRows, priceFields, priceRows, type PriceRow } from '../lib/usagePricing';
import type { UsagePricing, UsagePricingSettings } from '../types/factory';

const input = 'h-7 w-full min-w-0 rounded-md border border-line bg-input px-2 text-xs text-fg outline-none focus:border-fg-secondary';
const icon = 'grid size-7 shrink-0 place-items-center rounded-md text-fg-secondary hover:bg-hover hover:text-fg disabled:opacity-40';

// Adapted from T3 Code's custom model prices dialog (MIT). One Factory
// coordinator owns the price settings for all its workers and synced records.
export function UsagePricingDialog({ pricing, models, model, onClose, onRefresh, onSave }: {
  pricing: UsagePricing;
  models: string[];
  model?: string;
  onClose: () => void;
  onRefresh: () => Promise<UsagePricing>;
  onSave: (settings: UsagePricingSettings) => Promise<UsagePricing>;
}) {
  const dialog = useRef<HTMLDialogElement>(null);
  const [initial] = useState(() => priceRows(pricing.settings));
  const [rows, setRows] = useState(() => priceRows(pricing.settings, model));
  const nextId = useRef(rows.length);
  const [pending, setPending] = useState<'refresh' | 'save'>();
  const [error, setError] = useState('');
  const parsed = parsePriceRows(rows);
  const dirty = JSON.stringify(rows) !== JSON.stringify(initial);
  const outdated = JSON.stringify(priceRows(pricing.settings)) !== JSON.stringify(initial);
  const choices = new Set([...models, ...rows.map((row) => row.model), ...rows.map((row) => row.alias)]);
  useEffect(() => {
    const node = dialog.current!;
    node.showModal();
    return () => node.close();
  }, []);

  function change(row: PriceRow, patch: Partial<PriceRow>) {
    setRows(rows.map((r) => r.id === row.id ? { ...r, ...patch } : r));
    setError('');
  }

  async function submit(action: 'refresh' | 'save') {
    if (pending) return;
    setError('');
    setPending(action);
    try {
      if (action === 'refresh') {
        const updated = await onRefresh();
        if (updated.status !== 'fresh') setError('Could not refresh model prices. Try again.');
      } else if ('settings' in parsed && !outdated) {
        await onSave(parsed.settings);
        onClose();
      }
    } catch (reason) {
      setError(reason instanceof Error ? reason.message : 'Could not update model prices. Try again.');
    } finally {
      setPending(undefined);
    }
  }

  return (
    <dialog ref={dialog} aria-labelledby="model-prices-title"
      className="m-auto max-h-[calc(100dvh-2rem)] w-[calc(100vw-2rem)] max-w-4xl overflow-y-auto rounded-xl border border-line bg-surface p-0 text-sm text-fg shadow-[var(--shadow-pop)] backdrop:bg-black/45 backdrop:backdrop-blur-xs"
      onCancel={(event) => { event.preventDefault(); if (!pending) onClose(); }}>
      <form className="animate-pop-in flex flex-col gap-5 p-4 sm:p-6" onSubmit={(event) => { event.preventDefault(); void submit('save'); }}>
        <header className="flex items-start justify-between gap-4">
          <div>
            <h2 id="model-prices-title" className="text-base font-semibold">Custom model prices</h2>
            <p className="mt-1 text-sm text-fg-secondary">Prices and mappings apply to all past and future usage on this coordinator.</p>
          </div>
          <button type="button" aria-label="Close model prices" className={icon} disabled={!!pending} onClick={onClose}><X size={15} /></button>
        </header>

        <div className="flex flex-wrap items-center justify-between gap-2 text-xs text-fg-secondary">
          <div className="flex items-center gap-2">
            <span title={pricing.source}>
              LiteLLM · {pricing.status === 'unavailable' ? 'Prices unavailable' :
                <>{pricing.known_models.toLocaleString()} models{pricing.status === 'stale' ? ' · Stale' : ''}
                  {pricing.fetched_at != null && ' · ' + new Date(pricing.fetched_at * 1000).toLocaleString()}</>}
            </span>
            <button type="button" className={icon} aria-label="Refresh model prices" title="Refresh model prices"
              disabled={!!pending} onClick={() => void submit('refresh')}>
              <RefreshCw size={13} className={pending === 'refresh' ? 'animate-spin' : ''} />
            </button>
          </div>
          <span>USD / million tokens</span>
        </div>

        <fieldset className="min-w-0 overflow-x-auto rounded-lg border border-line" disabled={!!pending}>
          <datalist id="usage-price-models">
            {[...choices].filter(Boolean).sort().map((name) => <option key={name} value={name} />)}
          </datalist>
          <table className="w-full min-w-180 table-fixed text-left text-[13px]" aria-label="Custom model prices">
            <colgroup><col className="w-[22%]" /><col className="w-[18%]" />{priceFields.map(({ key }) => <col key={key} />)}<col className="w-10" /></colgroup>
            <thead>
              <tr className="text-xs text-fg-secondary">
                {['Model ID', 'Map to', ...priceFields.map(({ label }) => label)].map((label) => (
                  <th key={label} className="p-2 font-medium">{label}</th>
                ))}
                <th className="p-1.5">
                  <button type="button" className={icon} aria-label="Add model price" title="Add model price" onClick={() => {
                    setRows([newPriceRow(nextId.current++), ...rows]);
                    setError('');
                  }}><Plus size={15} /></button>
                </th>
              </tr>
            </thead>
            <tbody>
              {rows.length === 0 && <tr className="border-t border-line"><td colSpan={7} className="p-6 text-center text-fg-secondary">
                No custom prices or mappings. Add a row to set one.
              </td></tr>}
              {rows.map((row) => {
                const label = row.model || 'new model';
                const issue = 'error' in parsed && parsed.id === row.id ? parsed.error : null;
                const reset = row.added ? 'Remove new model' : row.removed ? 'Undo reset for ' + label : 'Reset price for ' + label + ' to automatic';
                return (
                  <tr key={row.id} className="border-t border-line">
                    <td className="p-2">
                      {row.added ? (
                        <input className={input} aria-label="New model ID" placeholder="Model ID" list="usage-price-models"
                          autoFocus={!row.model} autoComplete="off" spellCheck={false} value={row.model} aria-invalid={!!issue}
                          onChange={(event) => change(row, { model: event.target.value })} />
                      ) : <span className={'block break-all ' + (row.removed ? 'text-fg-secondary line-through' : '')}>{row.model}</span>}
                      {issue && <p role="alert" className="mt-1 text-xs text-block">{issue}</p>}
                    </td>
                    {row.removed ? <td colSpan={5} className="p-2 text-fg-secondary">Automatic pricing after saving</td> : <>
                      <td className="p-2">
                        <input className={input} aria-label={'Map ' + label + ' to model'} placeholder="Optional" list="usage-price-models"
                          autoComplete="off" spellCheck={false} value={row.alias}
                          onChange={(event) => change(row, { alias: event.target.value })} />
                      </td>
                      {row.alias.trim() ? <td colSpan={4} className="break-all p-2 text-fg-secondary">Counted as {row.alias.trim()}</td> :
                        priceFields.map(({ key, label: field }) => (
                          <td key={key} className="p-2">
                            <input className={input + ' tnum'} type="number" step="any" min={0} inputMode="decimal"
                              placeholder={key === 'read' || key === 'write' ? 'Input rate' : undefined}
                              aria-label={field + ' price for ' + label} value={row[key]}
                              onChange={(event) => change(row, { [key]: event.target.value })} />
                          </td>
                        ))}
                    </>}
                    <td className="p-1.5">
                      <button type="button" className={icon} aria-label={reset} title={reset} onClick={() => {
                        if (row.added) setRows(rows.filter((r) => r.id !== row.id));
                        else change(row, { removed: !row.removed });
                      }}>
                        {row.added ? <X size={14} /> : row.removed ? <Undo2 size={14} /> : <RotateCcw size={14} />}
                      </button>
                    </td>
                  </tr>
                );
              })}
            </tbody>
          </table>
        </fieldset>
        <p className="text-xs text-fg-secondary">Blank cache rates use the input price. Enter 0 for free tokens. A mapped model’s usage counts as the model it maps to.</p>
        <footer className="flex flex-wrap items-center justify-end gap-2">
          {(error || outdated) && <p role="alert" className="mr-auto text-xs text-block">{error || 'Prices changed on the coordinator. Reopen to edit the latest settings.'}</p>}
          {dirty && <button type="button" disabled={!!pending} className="h-8 rounded-md px-3 text-xs hover:bg-hover disabled:opacity-50"
            onClick={() => { setRows(initial); setError(''); }}>Discard changes</button>}
          <button type="submit" className="h-8 rounded-md bg-accent px-3 text-xs font-medium text-accent-fg hover:opacity-90 disabled:opacity-40"
            disabled={!dirty || outdated || !!pending || 'error' in parsed}>{pending === 'save' ? 'Saving…' : 'Save changes'}</button>
        </footer>
      </form>
    </dialog>
  );
}
