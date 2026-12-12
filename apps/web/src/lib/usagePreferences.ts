import type { AgentCli, UsageTab, UsageWindow } from '../types/factory';

const key = 'factory_usage';

export function usagePreferences(): { tab: UsageTab; window: UsageWindow; hidden: Set<AgentCli> } {
  try {
    const data = JSON.parse(localStorage.getItem(key) || '{}');
    return {
      tab: data.tab === 'cost' || data.tab === 'tokens' ? data.tab : 'limits',
      window: ['24h', '7d', '90d'].includes(data.window) ? data.window : '30d',
      hidden: new Set(Array.isArray(data.hidden)
        ? data.hidden.filter((id: unknown) => id === 'codex' || id === 'claude' || id === 'antigravity')
        : []),
    };
  } catch {
    return { tab: 'limits', window: '30d', hidden: new Set() };
  }
}

export function saveUsagePreferences(tab: UsageTab, window: UsageWindow, hidden: ReadonlySet<AgentCli>) {
  try {
    localStorage.setItem(key, JSON.stringify({ tab, window, hidden: [...hidden] }));
  } catch {
    // Filters still work when storage is unavailable.
  }
}
