export const paneWidths = {
  sidebar: { min: 200, max: 420, initial: 260, direction: 1 },
  inspector: { min: 280, max: 560, initial: 360, direction: -1 },
  issueDetail: { min: 340, max: 960, initial: 540, direction: -1 },
} as const;

export type Pane = keyof typeof paneWidths;

export function clampPaneWidth(pane: Pane, width: number): number {
  const { min, max, initial } = paneWidths[pane];
  return Number.isFinite(width) ? Math.min(max, Math.max(min, Math.round(width))) : initial;
}

export function loadPaneWidth(pane: Pane): number {
  try {
    const saved = window.localStorage.getItem(`factory_${pane}_width`);
    if (saved?.trim()) return clampPaneWidth(pane, Number(saved));
  } catch {
    // Storage may be unavailable in restricted contexts.
  }
  return paneWidths[pane].initial;
}

export function savePaneWidth(pane: Pane, width: number): void {
  try {
    window.localStorage.setItem(`factory_${pane}_width`, String(width));
  } catch {
    // The pane still resizes when storage is unavailable.
  }
}
