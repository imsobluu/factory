import { useEffect, useRef, useState } from 'react';
import type { CSSProperties, ReactNode } from 'react';
import { clampPaneWidth, loadPaneWidth, paneWidths, savePaneWidth } from '../lib/paneWidth';
import type { Pane } from '../lib/paneWidth';

interface ResizablePaneProps {
  pane: Pane;
  label: string;
  className: string;
  collapsed?: boolean;
  children: ReactNode;
}

export function ResizablePane({ pane, label, className, collapsed, children }: ResizablePaneProps) {
  const { min, max, initial, direction } = paneWidths[pane];
  const [width, setWidth] = useState(() => loadPaneWidth(pane));
  const [dragging, setDragging] = useState(false);
  const drag = useRef<{ pointerId: number; x: number; width: number } | null>(null);
  const id = `pane-${pane}`;

  useEffect(() => savePaneWidth(pane, width), [pane, width]);

  function resize(nextWidth: number) {
    setWidth(clampPaneWidth(pane, nextWidth));
  }

  return (
    <aside
      id={id}
      aria-label={label}
      aria-hidden={collapsed || undefined}
      inert={collapsed}
      className={`resizable-pane ${className}`}
      style={{ '--pane-width': `${width}px` } as CSSProperties}
    >
      {children}
      <div
        className="pane-resize-handle"
        data-edge={direction === 1 ? 'right' : 'left'}
        data-dragging={dragging || undefined}
        role="separator"
        tabIndex={0}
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
          };
          setDragging(true);
        }}
        onPointerMove={(event) => {
          const start = drag.current;
          if (start?.pointerId === event.pointerId) {
            resize(start.width + (event.clientX - start.x) * direction);
          }
        }}
        onLostPointerCapture={(event) => {
          if (drag.current?.pointerId !== event.pointerId) return;
          drag.current = null;
          setDragging(false);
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
  );
}
