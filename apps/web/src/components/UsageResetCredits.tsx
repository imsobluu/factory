import { useEffect, useId, useRef, useState } from 'react';
import type { FactoryClient } from '../api/client';
import { useFactory } from '../store/FactoryContext';
import type { ResetCredits, ResetResult } from '../types/factory';

export interface ResetChoice {
  instanceId: string;
  fingerprint: string;
  account: string;
  creditId: string;
  description: string;
}

export function availableCredits(credits: ResetCredits | null | undefined, now: number) {
  if (!credits?.available_count) return;
  if (credits.options?.length) {
    const options = credits.options.filter((o) => o.available_count > 0 && (o.expires_at == null || o.expires_at > now));
    if (options.length) return { ...credits, options, available_count: options.reduce((n, o) => n + o.available_count, 0) };
    return;
  }
  if (credits.next_expires_at == null || credits.next_expires_at > now) return credits;
}

export function creditLabel(count: number) {
  return `${count} reset ${count === 1 ? 'credit' : 'credits'} banked`;
}

function expiry(at: number | undefined, now: number) {
  if (at == null) return '';
  const remaining = at - now;
  const hours = Math.floor(remaining / 3600);
  const minutes = Math.floor(remaining / 60 % 60);
  const when = hours >= 24 ? `${Math.floor(hours / 24)}d ${hours % 24}h`
    : hours ? `${hours}h ${minutes}m` : minutes ? `${minutes}m` : 'less than a minute';
  return ` · expires in ${when}`;
}

const outcome: Record<ResetResult, string> = {
  reset: 'Reset applied.',
  nothing_to_reset: 'Nothing to reset right now.',
  no_credit: 'No reset credit left.',
  already_redeemed: 'That credit was already redeemed.',
  cooldown: 'This account is on cooldown. Try again later.',
  unavailable: 'Resets are unavailable right now.',
};

export function ResetOptions({ credits, now, onChoose }: {
  credits: ResetCredits;
  now: number;
  onChoose: (creditId: string, description: string) => void;
}) {
  const creditId = credits.next_credit_id;
  const action = 'h-6 shrink-0 rounded-md border border-line px-2 text-xs font-medium text-fg hover:bg-hover';
  return (
    <div className="flex flex-col gap-1.5 border-t border-line-subtle pt-2.5 text-fg-secondary">
      {credits.options?.length ? credits.options.map((o) => (
        <div key={o.credit_id} className="flex items-center justify-between gap-2">
          <span>{o.label} · {o.available_count} left{expiry(o.expires_at, now)}</span>
          <button type="button" title={o.description} className={action}
            onClick={() => onChoose(o.credit_id, `${o.label}: ${o.description} This cannot be undone.`)}>Use</button>
        </div>
      )) : (
        <div className="flex items-center justify-between gap-2">
          <span>{credits.available_count} banked{expiry(credits.next_expires_at, now)}</span>
          {creditId && (
            <button type="button" className={action}
              onClick={() => onChoose(creditId, 'This redeems one credit on your account and clears the current rate-limit windows. It cannot be undone.')}>
              Use reset
            </button>
          )}
        </div>
      )}
    </div>
  );
}

// Retain the same idempotency key across an ambiguous network failure, even
// if the user reopens the confirmation from another window on the same plan.
const pending = new Map<string, string>();

function newRequestId() {
  if (typeof globalThis.crypto?.randomUUID === 'function') return crypto.randomUUID();
  // randomUUID requires HTTPS, getRandomValues also works on a LAN coordinator.
  const bytes = crypto.getRandomValues(new Uint8Array(16));
  bytes[6] = (bytes[6] & 15) | 64;
  bytes[8] = (bytes[8] & 63) | 128;
  const hex = Array.from(bytes, (n) => n.toString(16).padStart(2, '0')).join('');
  return [hex.slice(0, 8), hex.slice(8, 12), hex.slice(12, 16), hex.slice(16, 20), hex.slice(20)].join('-');
}

export async function redeemCredit(client: Pick<FactoryClient, 'consumeResetCredit'>, choice: ResetChoice) {
  const { instanceId, fingerprint, creditId } = choice;
  const key = JSON.stringify([fingerprint, creditId]);
  const requestId = pending.get(key) ?? newRequestId();
  pending.set(key, requestId);
  const { code } = await client.consumeResetCredit(instanceId, fingerprint, creditId, requestId, AbortSignal.timeout(40_000));
  if (code !== 'unavailable' && code !== 'cooldown') pending.delete(key);
  return outcome[code] ?? outcome.unavailable;
}

export function ResetCreditDialog({ choice, onClose }: { choice: ResetChoice; onClose: () => void }) {
  const { configEditorClient: client, refreshLimits } = useFactory();
  const ref = useRef<HTMLDialogElement>(null);
  const titleId = useId();
  const [busy, setBusy] = useState(false);
  const [result, setResult] = useState('');
  useEffect(() => {
    const dialog = ref.current!;
    dialog.showModal();
    return () => dialog.close();
  }, []);

  async function confirm() {
    if (!client || busy || result) return;
    setBusy(true);
    let message;
    try {
      message = await redeemCredit(client, choice);
    } catch {
      message = 'Couldn’t confirm the reset. Check your limits before trying again.';
    }
    setResult(message);
    setBusy(false);
    void refreshLimits().catch(() => setResult(`${message} Refresh limits to check the latest balance.`));
  }

  return (
    <dialog ref={ref} aria-labelledby={titleId} onCancel={(e) => { e.preventDefault(); if (!busy) onClose(); }}
      onKeyDown={(e) => e.stopPropagation()}
      className="m-auto w-96 max-w-[calc(100vw-2rem)] rounded-xl border border-line bg-surface p-5 text-sm text-fg shadow-[var(--shadow-pop)] backdrop:bg-black/45">
      <h2 className="font-semibold" id={titleId}>{result ? 'Reset credit' : 'Use a reset credit?'}</h2>
      <p className="mt-2 break-words font-medium">{choice.account}</p>
      <p className="mt-1 text-fg-secondary" role="status">{result || (busy ? 'Using reset credit…' : choice.description)}</p>
      <div className="mt-5 flex justify-end gap-2">
        <button type="button" className="h-8 rounded-md border border-line px-3 hover:bg-hover disabled:opacity-50"
          disabled={busy} onClick={onClose}>{result ? 'Done' : 'Cancel'}</button>
        {!result && <button type="button" className="h-8 rounded-md bg-accent px-3 font-medium text-accent-fg hover:opacity-90 disabled:opacity-50"
          disabled={!client || busy} onClick={() => void confirm()}>{busy ? 'Using…' : 'Use credit'}</button>}
      </div>
    </dialog>
  );
}
