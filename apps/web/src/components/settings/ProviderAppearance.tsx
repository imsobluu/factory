import { Plus, X } from 'lucide-react';
import { useId, useLayoutEffect, useRef, useState } from 'react';
import type { KeyboardEvent, PointerEvent } from 'react';
import type { FactoryClient } from '../../api/client';
import { hexToHsv, hsvToHex, providerAccent, providerName, type Hsv } from '../../lib/providerAppearance';
import type { ProviderInstanceSummary, UpdateProviderPayload } from '../../types/factory';

const defaultColor = '#2563eb';
const field = 'min-w-0 rounded-lg border border-line bg-input px-2.5 text-sm text-fg placeholder:text-fg-muted focus:border-line-strong';
const clamp = (x: number) => Math.min(1, Math.max(0, x));

function AccentColor({ name, value, onCommit, disabled }: {
  name: string;
  value?: string;
  onCommit: (hex: string) => void;
  disabled: boolean;
}) {
  const id = useId();
  const button = useRef<HTMLButtonElement>(null);
  const panel = useRef<HTMLDivElement>(null);
  const [open, setOpen] = useState(false);
  const [hsv, setHsv] = useState(() => hexToHsv(value ?? defaultColor));
  const [draft, setDraft] = useState<string | null>(null);
  const drag = useRef<{ pointer: number; color: string } | null>(null);
  const hex = hsvToHex(hsv);
  const invalid = draft !== null && !providerAccent(draft);
  const swatch = open && drag.current ? hex : value;

  // The native popover handles light dismissal, Escape and focus return. Keep
  // it aligned with the trigger when the settings pane moves or scrolls.
  useLayoutEffect(() => {
    const anchor = button.current;
    const popup = panel.current;
    if (!open || !anchor || !popup) return;
    function place() {
      if (!anchor || !popup) return;
      const rect = anchor.getBoundingClientRect();
      const { width, height } = popup.getBoundingClientRect();
      const top = rect.bottom + 6 + height <= window.innerHeight - 8
        ? rect.bottom + 6 : rect.top - height - 6;
      popup.style.left = Math.max(8, Math.min(rect.left, window.innerWidth - width - 8)) + 'px';
      popup.style.top = Math.max(8, top) + 'px';
    }
    place();
    window.addEventListener('scroll', place, true);
    window.addEventListener('resize', place);
    return () => {
      window.removeEventListener('scroll', place, true);
      window.removeEventListener('resize', place);
    };
  }, [open, Boolean(value), invalid]);

  function commit(color: string) {
    if (color !== (value ?? '')) onCommit(color);
  }

  function finishDrag() {
    if (!drag.current) return;
    const { color } = drag.current;
    drag.current = null;
    commit(color);
  }

  function adjust(event: KeyboardEvent, key: keyof Hsv) {
    const max = key === 'h' ? 360 : 1;
    const step = key === 'h' ? (event.shiftKey ? 10 : 1) : (event.shiftKey ? 0.1 : 0.02);
    let x: number;
    if (event.key === 'Home') x = 0;
    else if (event.key === 'End') x = max;
    else {
      const sign = { ArrowUp: 1, ArrowRight: 1, ArrowDown: -1, ArrowLeft: -1 }[event.key];
      if (!sign) return;
      const change = hsv[key] + sign * step;
      x = key === 'h' ? (change + 360) % 360 : clamp(change);
    }
    event.preventDefault();
    setDraft(null);
    const next = { ...hsv, [key]: x };
    setHsv(next);
    commit(hsvToHex(next));
  }

  function pointerControls(hue: boolean) {
    const move = (event: PointerEvent<HTMLDivElement>) => {
      if (drag.current?.pointer !== event.pointerId) return;
      const rect = event.currentTarget.getBoundingClientRect();
      const x = event.clientX - rect.left;
      const next = hue
        ? { ...hsv, h: 360 * clamp((x - 8) / Math.max(1, rect.width - 16)) }
        : { ...hsv, s: clamp(x / rect.width), v: clamp(1 - (event.clientY - rect.top) / rect.height) };
      drag.current.color = hsvToHex(next);
      setHsv(next);
    };
    return {
      onPointerDown(event: PointerEvent<HTMLDivElement>) {
        if (event.button !== 0 || drag.current) return;
        setDraft(null);
        event.currentTarget.setPointerCapture(event.pointerId);
        drag.current = { pointer: event.pointerId, color: hex };
        move(event);
      },
      onPointerMove: move,
      onPointerUp: finishDrag,
      onLostPointerCapture: finishDrag,
    };
  }

  return (
    <>
      <button
        ref={button}
        type="button"
        disabled={disabled}
        popoverTarget={id}
        aria-label={`${swatch ? 'Change' : 'Add'} accent color for ${name}`}
        className="grid size-8 shrink-0 place-items-center rounded-[var(--control-radius)] text-fg-muted hover:bg-hover hover:text-fg disabled:opacity-50 sm:size-7"
        style={{ backgroundColor: swatch }}
      >
        {swatch ? <span className="sr-only">Change accent color</span> : <Plus className="size-[18px] sm:size-4" aria-hidden="true" />}
      </button>
      <div
        ref={panel}
        id={id}
        popover="auto"
        role="dialog"
        aria-label="Accent color"
        onToggle={(e) => {
          const show = e.newState === 'open';
          if (show) setHsv(hexToHsv(value ?? defaultColor));
          else finishDrag();
          setDraft(null);
          setOpen(show);
        }}
        className="fixed inset-auto m-0 max-h-[calc(100dvh-1rem)] w-56 max-w-[calc(100vw-1rem)] overflow-auto rounded-xl border-0 bg-surface p-0 text-fg shadow-[var(--shadow-pop)]"
      >
        {open && <>
          <div
            role="group"
            aria-label="Accent color saturation and brightness"
            {...pointerControls(false)}
            className="relative h-36 cursor-crosshair touch-none overflow-hidden bg-[linear-gradient(to_top,#000,transparent),linear-gradient(to_right,#fff,transparent)] has-[:focus-visible]:ring-2 has-[:focus-visible]:ring-inset has-[:focus-visible]:ring-[var(--focus-ring)]"
            style={{ backgroundColor: `hsl(${hsv.h} 100% 50%)` }}
          >
            {(['s', 'v'] as const).map((key) => (
              <span
                key={key}
                role="slider"
                tabIndex={0}
                aria-label={key === 's' ? 'Accent color saturation' : 'Accent color brightness'}
                aria-valuemin={0}
                aria-valuemax={100}
                aria-valuenow={Math.round(hsv[key] * 100)}
                onKeyDown={(e) => adjust(e, key)}
                className="sr-only"
              />
            ))}
            <span
              aria-hidden="true"
              className="pointer-events-none absolute size-3 -translate-1/2 rounded-full border-2 border-white shadow-[0_0_0_1px_#0005,0_1px_3px_#0005]"
              style={{ left: `${hsv.s * 100}%`, top: `${(1 - hsv.v) * 100}%`, backgroundColor: hex }}
            />
          </div>
          <div className="grid gap-3 p-3">
            <div
              role="slider"
              tabIndex={0}
              aria-label="Accent color hue"
              aria-valuemin={0}
              aria-valuemax={360}
              aria-valuenow={Math.round(hsv.h)}
              onKeyDown={(e) => adjust(e, 'h')}
              {...pointerControls(true)}
              className="relative flex h-6 cursor-pointer touch-none items-center rounded-full"
            >
              <span aria-hidden="true" className="h-2.5 w-full rounded-full bg-[linear-gradient(to_right,#f00,#ff0,#0f0,#0ff,#00f,#f0f,#f00)] shadow-[inset_0_0_0_1px_#0002]" />
              <span
                aria-hidden="true"
                className="pointer-events-none absolute size-4 -translate-x-1/2 rounded-full border-2 border-white shadow-[0_0_0_1px_#0003,0_1px_3px_#0003]"
                style={{ left: `calc(${hsv.h / 360} * (100% - 1rem) + 0.5rem)`, backgroundColor: `hsl(${hsv.h} 100% 50%)` }}
              />
            </div>
            <input
              aria-label="Custom hex accent color"
              aria-invalid={invalid}
              spellCheck={false}
              className={`${field} h-7 w-full font-mono text-xs`}
              value={draft ?? hex}
              onChange={(e) => {
                setDraft(e.currentTarget.value);
                const next = providerAccent(e.currentTarget.value);
                if (next) {
                  setHsv(hexToHsv(next));
                  commit(next);
                }
              }}
              onBlur={() => { if (!invalid) setDraft(null); }}
            />
            {invalid && <span className="text-xs text-block" role="alert">Enter a color like #2563eb.</span>}
            {!value && (
              <button type="button" disabled={invalid} className="h-7 rounded-md bg-accent text-xs font-medium text-accent-fg hover:opacity-90 disabled:opacity-50"
                onClick={() => { commit(hex); panel.current?.hidePopover(); }}>
                Add color
              </button>
            )}
          </div>
          {value && (
            <div className="border-t border-line-subtle p-1">
              <button type="button" className="flex h-7 w-full items-center gap-1.5 rounded-md px-2 text-xs text-fg-secondary hover:bg-hover hover:text-fg"
                onClick={() => { commit(''); panel.current?.hidePopover(); }}>
                <X size={14} aria-hidden="true" /> Clear color
              </button>
            </div>
          )}
        </>}
      </div>
    </>
  );
}

type Appearance = Pick<UpdateProviderPayload, 'display_name' | 'accent_color'>;

export function ProviderAppearance({ instance, placeholder, client, onSaved, disabled }: {
  instance: ProviderInstanceSummary;
  placeholder: string;
  client: FactoryClient | null;
  onSaved: (provider: ProviderInstanceSummary) => void;
  disabled: boolean;
}) {
  const id = `provider-instance-${instance.id}-display-name`;
  const [edit, setEdit] = useState<{ initial: string; text: string } | null>(null);
  const [optimistic, setOptimistic] = useState<Appearance>({});
  const [error, setError] = useState(false);
  const pending = useRef<Appearance | null>(null);
  const saving = useRef(false);
  const name = optimistic.display_name ?? instance.display_name ?? '';
  const color = providerAccent(optimistic.accent_color ?? instance.accent_color);

  // Serialize updates per connection. A drag or rapid keyboard changes should
  // not let an older PATCH overwrite a more recent choice.
  async function save(change: Appearance) {
    if (!client) return;
    pending.current = { ...pending.current, ...change };
    setOptimistic((previous) => ({ ...previous, ...change }));
    if (saving.current) return;
    saving.current = true;
    const failed = new Set<string>();
    setError(false);
    while (pending.current) {
      const patch = pending.current;
      pending.current = null;
      try {
        const response = await client.updateProvider(instance.id, patch);
        onSaved(response.provider);
        for (const field of Object.keys(patch)) failed.delete(field);
      } catch {
        for (const field of Object.keys(patch)) failed.add(field);
      }
    }
    setError(failed.size > 0);
    setOptimistic({});
    saving.current = false;
  }

  return (
    <div className="@container/settings-row">
      <div className="grid gap-3 pt-3 @min-[32rem]/settings-row:grid-cols-[minmax(0,1fr)_auto] @min-[32rem]/settings-row:items-center @min-[32rem]/settings-row:gap-8">
        <label htmlFor={id} className="text-sm font-medium text-fg">Display name</label>
        <div className="flex w-full min-w-0 items-center justify-end gap-2 @min-[32rem]/settings-row:w-auto">
          <AccentColor
            name={providerName({ ...instance, display_name: name })}
            value={color}
            disabled={disabled || !client}
            onCommit={(accent_color) => void save({ accent_color })}
          />
          <input
            id={id}
            className={`${field} h-8 flex-1 sm:h-7 @min-[32rem]/settings-row:w-56`}
            spellCheck={false}
            maxLength={128}
            placeholder={placeholder}
            disabled={disabled || !client}
            value={edit?.text ?? name}
            onFocus={() => setEdit({ initial: name, text: name })}
            onChange={(event) => setEdit({ initial: edit?.initial ?? name, text: event.currentTarget.value })}
            onBlur={() => {
              setEdit(null);
              if (!edit || edit.text === edit.initial) return;
              const display_name = edit.text.trim();
              if (display_name !== name) void save({ display_name });
            }}
            onKeyDown={(event) => {
              if (event.key === 'Enter' && !event.nativeEvent.isComposing && event.nativeEvent.keyCode !== 229) {
                event.preventDefault();
                event.currentTarget.blur();
              }
            }}
          />
        </div>
      </div>
      {error && <p role="alert" className="mt-1 text-xs text-block">Couldn’t save the display name or accent color. Try again.</p>}
    </div>
  );
}
