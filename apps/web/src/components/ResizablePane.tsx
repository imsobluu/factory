// Resizable pane with T3 Code-style drag-to-collapse rail and left-edge hover restore handle
// adapted from pingdotgg/t3code (MIT) ui/sidebar.tsx.
import { useEffect, useRef, useState } from 'react';
import type { CSSProperties, ReactNode } from 'react';
import { clampPaneWidth, loadPaneWidth, paneWidths, savePaneWidth } from '../lib/paneWidth';
import type { Pane } from '../lib/paneWidth';

const SIDEBAR_COLLAPSE_OVERSHOOT_PX = 40;
const SIDEBAR_RESTORE_DRAG_PX = 48;

interface ResizablePaneProps {
  pane: Pane;
  label: string;
  className: string;
  collapsed?: boolean;
  noSeam?: boolean;
  onCollapse?: () => void;
  onExpand?: () => void;
  children: ReactNode;
}

export function ResizablePane({
  pane,
  label,
  className,
  collapsed,
  noSeam = false,
  onCollapse,
  onExpand,
  children,
}: ResizablePaneProps) {
  const { min, max, initial, direction } = paneWidths[pane];
  const [width, setWidth] = useState(() => loadPaneWidth(pane));
  const [dragging, setDragging] = useState(false);
  const [collapsePending, setCollapsePending] = useState(false);
  const [restorePreviewWidth, setRestorePreviewWidth] = useState<number | null>(null);
  const asideRef = useRef<HTMLElement | null>(null);
  const drag = useRef<{ pointerId: number; x: number; width: number; collapsePending: boolean } | null>(null);
  const id = `pane-${pane}`;

  useEffect(() => {
    if (!dragging) {
      savePaneWidth(pane, width);
    }
  }, [dragging, pane, width]);

  // When a sidebar collapses while focus is inside it, move focus to the toggle button
  // so focus is never trapped inside an inert pane (matches T3 Code Sidebar.tsx).
  useEffect(() => {
    if (!collapsed || pane !== 'sidebar' || typeof document === 'undefined') return;
    const aside = asideRef.current;
    const active = document.activeElement;
    if (aside && active instanceof HTMLElement && aside.contains(active)) {
      const trigger = document.querySelector<HTMLElement>('[data-sidebar="trigger"]');
      trigger?.focus();
    }
  }, [collapsed, pane]);

  function resize(nextWidth: number) {
    setWidth(clampPaneWidth(pane, nextWidth));
  }

  const canDragCollapse = pane === 'sidebar' && Boolean(onCollapse);
  const showRestoreHandle = pane === 'sidebar' && Boolean(collapsed) && Boolean(onExpand);
  const isRestorePreviewOpen =
    Boolean(collapsed) && restorePreviewWidth !== null && restorePreviewWidth >= SIDEBAR_RESTORE_DRAG_PX;
  const previewPaneWidth = isRestorePreviewOpen
    ? clampPaneWidth(pane, restorePreviewWidth)
    : width;
  const isVisuallyCollapsed = Boolean(collapsed) && !isRestorePreviewOpen;

  const asideStyle: CSSProperties = {
    '--pane-width': `${previewPaneWidth}px`,
    ...(collapsePending ? { width: '0px', transitionDuration: '0ms' } : {}),
    ...(isRestorePreviewOpen ? { width: `${previewPaneWidth}px`, transitionDuration: '0ms' } : {}),
  } as CSSProperties;

  return (
    <>
      <aside
        ref={asideRef}
        id={id}
        aria-label={label}
        aria-hidden={isVisuallyCollapsed || undefined}
        inert={isVisuallyCollapsed || undefined}
        data-restore-preview={isRestorePreviewOpen ? 'true' : undefined}
        className={`resizable-pane ${className}`}
        style={asideStyle}
      >
        {children}
        <div
          className="pane-resize-handle"
          data-edge={direction === 1 ? 'right' : 'left'}
          data-dragging={dragging || undefined}
          data-no-seam={noSeam ? 'true' : undefined}
          role="separator"
          tabIndex={-1}
          aria-label={
            pane === 'sidebar'
              ? 'Resize sidebar'
              : pane === 'issueDetail'
                ? 'Resize issue details'
                : 'Resize run inspector'
          }
          aria-orientation="vertical"
          aria-controls={id}
          aria-valuemin={min}
          aria-valuemax={max}
          aria-valuenow={width}
          aria-valuetext={`${width} pixels`}
          onPointerDown={(event) => {
            if (!event.isPrimary || event.button !== 0 || drag.current) return;
            const handle = event.currentTarget;
            handle.setPointerCapture(event.pointerId);
            drag.current = {
              pointerId: event.pointerId,
              x: event.clientX,
              width: handle.parentElement?.getBoundingClientRect().width ?? width,
              collapsePending: false,
            };
            setDragging(true);
            setCollapsePending(false);
          }}
          onPointerMove={(event) => {
            const start = drag.current;
            if (start?.pointerId !== event.pointerId) return;
            const rawWidth = start.width + (event.clientX - start.x) * direction;
            if (canDragCollapse) {
              const shouldCollapse = rawWidth <= min - SIDEBAR_COLLAPSE_OVERSHOOT_PX;
              if (shouldCollapse !== start.collapsePending) {
                start.collapsePending = shouldCollapse;
                setCollapsePending(shouldCollapse);
              }
            }
            resize(rawWidth);
          }}
          onLostPointerCapture={(event) => {
            const start = drag.current;
            if (start?.pointerId !== event.pointerId) return;
            const shouldCollapse = start.collapsePending;
            drag.current = null;
            setDragging(false);
            setCollapsePending(false);
            if (shouldCollapse && onCollapse) {
              onCollapse();
            }
          }}
          onDoubleClick={() => resize(initial)}
          onKeyDown={(event) => {
            switch (event.key) {
              case 'ArrowLeft': resize(width - 10 * direction); break;
              case 'ArrowRight': resize(width + 10 * direction); break;
              case 'Home': resize(min); break;
              case 'End': resize(max); break;
              case 'Enter': resize(initial); break;
              default: return;
            }
            event.preventDefault();
          }}
        />
      </aside>
      {showRestoreHandle && onExpand && (
        <SidebarRestoreHandle
          minWidth={min}
          maxWidth={max}
          onPreviewWidth={setRestorePreviewWidth}
          onExpand={(nextWidth) => {
            setRestorePreviewWidth(null);
            if (nextWidth !== undefined) resize(nextWidth);
            onExpand();
          }}
        />
      )}
    </>
  );
}

/**
 * Left-edge hover pill handle matching T3 Code's `SidebarRestoreHandle`:
 * hovering the left edge reveals a subtle vertical grabber; click or drag right
 * with live sidebar preview to reopen.
 */
function SidebarRestoreHandle({
  minWidth,
  maxWidth,
  onPreviewWidth,
  onExpand,
}: {
  readonly minWidth: number;
  readonly maxWidth: number;
  readonly onPreviewWidth: (width: number | null) => void;
  readonly onExpand: (width?: number) => void;
}) {
  const [near, setNear] = useState(false);
  const [dragWidth, setDragWidth] = useState<number | null>(null);
  const dragRef = useRef<{ pointerId: number; startX: number; moved: boolean; lastWidth: number } | null>(null);
  const suppressClickRef = useRef(false);

  useEffect(() => () => onPreviewWidth(null), [onPreviewWidth]);

  return (
    <div
      data-slot="sidebar-restore-edge"
      className="fixed left-[8px] top-1/2 z-[41] hidden h-16 w-[16px] -translate-y-1/2 [-webkit-app-region:no-drag] md:block"
      onPointerEnter={(event) => {
        if (event.pointerType === 'mouse') setNear(true);
      }}
      onPointerLeave={() => {
        if (!dragRef.current) setNear(false);
      }}
    >
      <button
        type="button"
        tabIndex={-1}
        aria-label="Show sidebar"
        data-slot="sidebar-restore-handle"
        onPointerDown={(event) => {
          if (event.pointerType !== 'mouse' || event.button !== 0) return;
          event.currentTarget.setPointerCapture(event.pointerId);
          dragRef.current = { pointerId: event.pointerId, startX: event.clientX, moved: false, lastWidth: 0 };
          setDragWidth(0);
        }}
        onPointerMove={(event) => {
          const state = dragRef.current;
          if (!state || state.pointerId !== event.pointerId) return;
          const delta = event.clientX - state.startX;
          if (Math.abs(delta) > 4) state.moved = true;
          const next = Math.max(0, Math.min(maxWidth, delta));
          state.lastWidth = next;
          setDragWidth(next);
          onPreviewWidth(next >= SIDEBAR_RESTORE_DRAG_PX ? next : null);
        }}
        onLostPointerCapture={(event) => {
          const state = dragRef.current;
          if (!state || state.pointerId !== event.pointerId) return;
          dragRef.current = null;
          setDragWidth(null);
          onPreviewWidth(null);
          if (state.moved) {
            suppressClickRef.current = true;
            if (state.lastWidth >= SIDEBAR_RESTORE_DRAG_PX) {
              onExpand(Math.max(minWidth, state.lastWidth));
            }
          }
        }}
        onClick={(event) => {
          if (suppressClickRef.current) {
            suppressClickRef.current = false;
            return;
          }
          if (event.detail !== 0 && !near) return;
          onExpand();
        }}
        className={`absolute inset-0 cursor-e-resize transition-opacity before:absolute before:inset-y-0 before:left-0 before:w-1/2 before:rounded-md before:bg-sidebar-border ${
          near || dragWidth !== null ? 'opacity-100' : 'opacity-0'
        }`}
      />
    </div>
  );
}
