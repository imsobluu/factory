import { useCallback, useEffect, useLayoutEffect, useRef, useState } from 'react';
import type { ReactNode } from 'react';

export interface TooltipPosition {
  top: number;
  left: number;
  placement: 'top' | 'bottom' | 'right' | 'left';
}

const VIEWPORT_PADDING = 8;
const TOOLTIP_WARMUP_WINDOW_MS = 400;

let activeTooltipClose: (() => void) | null = null;
let lastTooltipActiveAt = 0;

function isTooltipWarm(): boolean {
  return activeTooltipClose !== null || Date.now() - lastTooltipActiveAt <= TOOLTIP_WARMUP_WINDOW_MS;
}

/**
 * Collision-aware styled tooltip mirroring pingdotgg/t3code's TooltipPopup (`default` and `glass`).
 * Automatically flips sides, clamps inside the viewport, supports instant warmup handoff between
 * adjacent tooltips within 400ms, and dismisses on Escape or window scroll.
 */
export function SidebarTooltip({
  label,
  side = 'top',
  delayMs = 280,
  children,
}: {
  readonly label: ReactNode;
  readonly side?: 'top' | 'bottom' | 'right' | 'left';
  readonly delayMs?: number;
  readonly children: ReactNode;
}) {
  const [pos, setPos] = useState<TooltipPosition | null>(null);
  const triggerRef = useRef<HTMLSpanElement | null>(null);
  const popupRef = useRef<HTMLSpanElement | null>(null);
  const timerRef = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);
  const closeRef = useRef<() => void>(() => {});

  const close = useCallback(() => {
    clearTimeout(timerRef.current);
    setPos((prev) => {
      if (prev !== null) {
        lastTooltipActiveAt = Date.now();
      }
      return null;
    });
    if (activeTooltipClose === closeRef.current) {
      activeTooltipClose = null;
      lastTooltipActiveAt = Date.now();
    }
  }, []);

  closeRef.current = close;

  useEffect(() => () => {
    clearTimeout(timerRef.current);
    if (activeTooltipClose === closeRef.current) {
      activeTooltipClose = null;
      lastTooltipActiveAt = Date.now();
    }
  }, []);

  useEffect(() => {
    if (!pos) return;
    function onKeyDown(event: KeyboardEvent) {
      if (event.key === 'Escape') {
        close();
      }
    }
    function onScroll() {
      close();
    }
    window.addEventListener('keydown', onKeyDown, true);
    window.addEventListener('scroll', onScroll, true);
    return () => {
      window.removeEventListener('keydown', onKeyDown, true);
      window.removeEventListener('scroll', onScroll, true);
    };
  }, [close, pos]);

  function computeInitial(): TooltipPosition | null {
    const rect = triggerRef.current?.getBoundingClientRect();
    if (!rect) return null;
    const vw = window.innerWidth;
    const vh = window.innerHeight;
    let placement = side;
    if (placement === 'top' && rect.top < 44) placement = 'bottom';
    else if (placement === 'bottom' && vh - rect.bottom < 44) placement = 'top';
    else if (placement === 'right' && vw - rect.right < 180) placement = 'left';
    else if (placement === 'left' && rect.left < 180) placement = 'right';

    if (placement === 'right') {
      return { top: rect.top + rect.height / 2, left: rect.right + 6, placement };
    }
    if (placement === 'left') {
      return { top: rect.top + rect.height / 2, left: rect.left - 6, placement };
    }
    if (placement === 'bottom') {
      return { top: rect.bottom + 6, left: rect.left + rect.width / 2, placement };
    }
    return { top: rect.top - 6, left: rect.left + rect.width / 2, placement };
  }

  useLayoutEffect(() => {
    if (!pos || !popupRef.current) return;
    const popupRect = popupRef.current.getBoundingClientRect();
    const vw = window.innerWidth;
    const vh = window.innerHeight;
    let nextLeft = pos.left;
    let nextTop = pos.top;

    if (pos.placement === 'top' || pos.placement === 'bottom') {
      const halfW = popupRect.width / 2;
      if (nextLeft - halfW < VIEWPORT_PADDING) nextLeft = VIEWPORT_PADDING + halfW;
      if (nextLeft + halfW > vw - VIEWPORT_PADDING) nextLeft = vw - VIEWPORT_PADDING - halfW;
    } else {
      const halfH = popupRect.height / 2;
      if (nextTop - halfH < VIEWPORT_PADDING) nextTop = VIEWPORT_PADDING + halfH;
      if (nextTop + halfH > vh - VIEWPORT_PADDING) nextTop = vh - VIEWPORT_PADDING - halfH;
    }

    if (nextLeft !== pos.left || nextTop !== pos.top) {
      setPos({ ...pos, left: nextLeft, top: nextTop });
    }
  }, [pos]);

  function showNow() {
    if (activeTooltipClose && activeTooltipClose !== closeRef.current) {
      activeTooltipClose();
    }
    const next = computeInitial();
    if (!next) return;
    activeTooltipClose = closeRef.current;
    lastTooltipActiveAt = Date.now();
    setPos(next);
  }

  function open() {
    clearTimeout(timerRef.current);
    const effectiveDelay = isTooltipWarm() ? 0 : delayMs;
    if (effectiveDelay <= 0) {
      showNow();
      return;
    }
    timerRef.current = setTimeout(showNow, effectiveDelay);
  }

  const transformClass =
    pos?.placement === 'top'
      ? '-translate-x-1/2 -translate-y-full'
      : pos?.placement === 'bottom'
        ? '-translate-x-1/2'
        : pos?.placement === 'left'
          ? '-translate-x-full -translate-y-1/2'
          : '-translate-y-1/2';

  return (
    <span
      ref={triggerRef}
      className="inline-flex"
      onMouseEnter={open}
      onMouseLeave={close}
      onFocus={open}
      onBlur={close}
      onPointerDown={close}
    >
      {children}
      {pos && (
        <span
          ref={popupRef}
          role="tooltip"
          style={{ top: pos.top, left: pos.left }}
          className={`animate-fade-in pointer-events-none fixed z-[140] max-w-64 rounded-md border border-sidebar-border bg-elevated px-2 py-1 text-xs leading-snug text-fg shadow-md ${transformClass}`}
        >
          {label}
        </span>
      )}
    </span>
  );
}
