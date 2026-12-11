// Two-column Provider + Model + Docked Effort picker adapted from pingdotgg/t3code (MIT):
// ProviderModelPicker.tsx & ModelPickerContent.tsx.
import { Check, ChevronDown, Search, Sparkles } from 'lucide-react';
import { useEffect, useMemo, useRef, useState } from 'react';
import type { KeyboardEvent } from 'react';
import type { AgentCli } from '../../types/factory';
import { ProviderIcon } from '../ProviderIcon';

export interface EffortOption {
  readonly value: string;
  readonly label: string;
  readonly description: string;
}

export interface ModelOption {
  readonly provider: AgentCli;
  readonly model: string;
  readonly label: string;
  readonly subtitle?: string;
}

export const PROVIDER_META: Record<AgentCli, { label: string; subtitle: string }> = {
  codex: { label: 'Codex', subtitle: 'OpenAI Codex builder' },
  claude: { label: 'Claude', subtitle: 'Anthropic Claude builder' },
  antigravity: { label: 'Antigravity', subtitle: 'Google Antigravity builder' },
};

const DEFAULT_MODELS_BY_PROVIDER: Record<AgentCli, readonly ModelOption[]> = {
  codex: [
    { provider: 'codex', model: '', label: 'Provider default', subtitle: 'Use configured Codex default' },
    { provider: 'codex', model: 'gpt-5.4', label: 'GPT-5.4', subtitle: 'Flagship coding & reasoning' },
    { provider: 'codex', model: 'gpt-5.3-codex', label: 'GPT-5.3 Codex', subtitle: 'Optimized for agentic edits' },
    { provider: 'codex', model: 'gpt-5.4-mini', label: 'GPT-5.4 Mini', subtitle: 'Fast & low-cost iterations' },
  ],
  claude: [
    { provider: 'claude', model: '', label: 'Provider default', subtitle: 'Use configured Claude default' },
    { provider: 'claude', model: 'claude-opus-4-6', label: 'Claude Opus 4.6', subtitle: 'Deep architectural reasoning' },
    { provider: 'claude', model: 'claude-sonnet-4-6', label: 'Claude Sonnet 4.6', subtitle: 'Balanced speed & quality' },
    { provider: 'claude', model: 'claude-haiku-4-5', label: 'Claude Haiku 4.5', subtitle: 'Rapid lightweight changes' },
  ],
  antigravity: [
    { provider: 'antigravity', model: '', label: 'Provider default', subtitle: 'Use configured Antigravity default' },
    { provider: 'antigravity', model: 'gemini-3.1-pro', label: 'Gemini 3.1 Pro', subtitle: 'High-capability reasoning' },
    { provider: 'antigravity', model: 'gemini-2.5-pro', label: 'Gemini 2.5 Pro', subtitle: 'Balanced coding & analysis' },
    { provider: 'antigravity', model: 'gemini-2.5-flash', label: 'Gemini 2.5 Flash', subtitle: 'Fast low-latency turns' },
  ],
};

export const EFFORT_OPTIONS: readonly EffortOption[] = [
  { value: '', label: 'Default', description: 'Follow coordinator / route policy' },
  { value: 'low', label: 'Low', description: 'Fast turnaround, minimal thinking' },
  { value: 'medium', label: 'Medium', description: 'Balanced depth and latency' },
  { value: 'high', label: 'High', description: 'Thorough reasoning for complex work' },
  { value: 'xhigh', label: 'Extra high', description: 'Maximum reasoning budget' },
];

export function effortLabel(value: string | undefined): string {
  const normalized = (value ?? '').trim().toLowerCase();
  if (!normalized) return '';
  const match = EFFORT_OPTIONS.find((item) => item.value === normalized);
  return match ? match.label : normalized.charAt(0).toUpperCase() + normalized.slice(1);
}

/** Extract provider-scoped model IDs from factory.toml (`[builder.<cli>]` and `[[builder.routes]]`). */
export function extractCatalogModels(toml: string | null | undefined): Record<AgentCli, string[]> {
  const found: Record<AgentCli, Set<string>> = {
    codex: new Set(),
    claude: new Set(),
    antigravity: new Set(),
  };
  if (!toml) {
    return { codex: [], claude: [], antigravity: [] };
  }

  let currentSection: AgentCli | 'route' | null = null;
  let routeCli: AgentCli | null = null;
  let routeModel: string | null = null;

  const flushRoute = () => {
    if (routeCli && routeModel) {
      found[routeCli].add(routeModel);
    }
    routeCli = null;
    routeModel = null;
  };

  for (const rawLine of toml.split(/\r?\n/)) {
    const line = rawLine.replace(/#.*$/, '').trim();
    if (!line) continue;

    if (line.startsWith('[')) {
      if (currentSection === 'route') flushRoute();
      if (line === '[[builder.routes]]') {
        currentSection = 'route';
      } else {
        const match = /^\[builder\.(codex|claude|antigravity)\]$/.exec(line);
        currentSection = match ? (match[1] as AgentCli) : null;
      }
      continue;
    }

    const kv = /^([a-zA-Z0-9_]+)\s*=\s*["']([^"']+)["']/.exec(line);
    if (!kv || !currentSection) continue;
    const [, key, val] = kv;

    if (currentSection === 'route') {
      if ((key === 'cli' || key === 'builder') && (val === 'codex' || val === 'claude' || val === 'antigravity')) {
        routeCli = val;
      } else if (key === 'model') {
        routeModel = val;
      }
    } else if (key === 'model') {
      found[currentSection].add(val);
    }
  }
  if (currentSection === 'route') flushRoute();

  return {
    codex: [...found.codex],
    claude: [...found.claude],
    antigravity: [...found.antigravity],
  };
}

export function formatModelTriggerLabel(
  builder: AgentCli | '',
  model: string | undefined,
  effort: string | undefined,
): { readonly primary: string; readonly suffix: string | null } {
  const eLabel = effortLabel(effort);
  if (!builder) {
    return {
      primary: model?.trim() ? `Auto · ${model.trim()}` : 'Auto route',
      suffix: eLabel || null,
    };
  }
  const providerLabel = PROVIDER_META[builder].label;
  const cleanModel = model?.trim() ?? '';
  if (!cleanModel) {
    return {
      primary: providerLabel,
      suffix: eLabel || null,
    };
  }
  const known = DEFAULT_MODELS_BY_PROVIDER[builder].find((m) => m.model === cleanModel);
  return {
    primary: known ? known.label : cleanModel,
    suffix: eLabel || null,
  };
}

type ProviderTab = 'all' | AgentCli;

export function ModelEffortPicker({
  open,
  disabled,
  builder,
  model,
  effort,
  catalogToml,
  onToggleOpen,
  onClose,
  onChangeSelection,
}: {
  readonly open: boolean;
  readonly disabled?: boolean;
  readonly builder: AgentCli | '';
  readonly model?: string;
  readonly effort?: string;
  readonly catalogToml?: string | null;
  readonly onToggleOpen: () => void;
  readonly onClose: () => void;
  readonly onChangeSelection: (next: { builder: AgentCli | ''; model?: string; effort?: string }) => void;
}) {
  const [providerTab, setProviderTab] = useState<ProviderTab>(builder || 'all');
  const [search, setSearch] = useState('');
  const searchRef = useRef<HTMLInputElement | null>(null);
  const effortColRef = useRef<HTMLDivElement | null>(null);

  useEffect(() => {
    if (!open) return;
    setProviderTab(builder || 'all');
    setSearch('');
    const timer = setTimeout(() => searchRef.current?.focus(), 10);
    return () => clearTimeout(timer);
  }, [open, builder]);

  const catalogModels = useMemo(() => extractCatalogModels(catalogToml), [catalogToml]);

  const modelsByProvider = useMemo(() => {
    const out: Record<AgentCli, ModelOption[]> = { codex: [], claude: [], antigravity: [] };
    for (const cli of ['codex', 'claude', 'antigravity'] as const) {
      const seen = new Set<string>();
      const list: ModelOption[] = [];
      for (const base of DEFAULT_MODELS_BY_PROVIDER[cli]) {
        seen.add(base.model);
        list.push(base);
      }
      for (const extra of catalogModels[cli]) {
        if (!seen.has(extra)) {
          seen.add(extra);
          list.push({ provider: cli, model: extra, label: extra, subtitle: 'Configured in factory.toml' });
        }
      }
      if (builder === cli && model && !seen.has(model)) {
        list.push({ provider: cli, model, label: model, subtitle: 'Custom model ID' });
      }
      out[cli] = list;
    }
    return out;
  }, [builder, catalogModels, model]);

  const query = search.trim().toLowerCase();

  const visibleProviders: AgentCli[] = useMemo(() => {
    if (providerTab !== 'all') return [providerTab];
    return ['codex', 'claude', 'antigravity'];
  }, [providerTab]);

  const filteredGroups = useMemo(() => {
    return visibleProviders
      .map((cli) => {
        const items = modelsByProvider[cli].filter((opt) => {
          if (!query) return true;
          return (
            opt.label.toLowerCase().includes(query) ||
            opt.model.toLowerCase().includes(query) ||
            PROVIDER_META[cli].label.toLowerCase().includes(query) ||
            (opt.subtitle?.toLowerCase().includes(query) ?? false)
          );
        });
        return { cli, items };
      })
      .filter((group) => group.items.length > 0);
  }, [modelsByProvider, query, visibleProviders]);

  const showAutoRoute =
    providerTab === 'all' &&
    (!query || 'auto route coordinator policy'.includes(query));

  const customModelCandidate = useMemo(() => {
    const raw = search.trim();
    if (!raw || /\s/.test(raw) || raw.length < 3) return null;
    const allKnown = Object.values(modelsByProvider).flat();
    if (allKnown.some((item) => item.model.toLowerCase() === raw.toLowerCase())) return null;
    const targetCli: AgentCli =
      providerTab !== 'all'
        ? providerTab
        : raw.startsWith('claude')
          ? 'claude'
          : raw.startsWith('gemini')
            ? 'antigravity'
            : builder || 'codex';
    return { provider: targetCli, model: raw };
  }, [builder, modelsByProvider, providerTab, search]);

  const { primary, suffix } = formatModelTriggerLabel(builder, model, effort);

  function focusEffortColumn() {
    const col = effortColRef.current;
    if (!col) return;
    const target =
      col.querySelector<HTMLButtonElement>('[data-effort-level][aria-checked="true"]') ??
      col.querySelector<HTMLButtonElement>('[data-effort-level]');
    target?.focus();
  }

  function handleSelectModel(nextBuilder: AgentCli | '', nextModel: string) {
    onChangeSelection({
      builder: nextBuilder,
      model: nextModel || undefined,
      effort,
    });
    // Docked T3 Code behavior: keep popup open and move focus to Effort levels.
    window.requestAnimationFrame(() => focusEffortColumn());
  }

  function handleEffortKeyDown(event: KeyboardEvent<HTMLDivElement>) {
    if (event.key === 'ArrowLeft' && !event.altKey && !event.ctrlKey && !event.metaKey) {
      event.preventDefault();
      event.stopPropagation();
      searchRef.current?.focus();
    }
  }

  return (
    <div className="relative flex shrink-0 items-center" data-composer-popover>
      <button
        type="button"
        data-chat-provider-model-picker="true"
        aria-label={`Model: ${primary}${suffix ? `, ${suffix} effort` : ''}`}
        aria-haspopup="dialog"
        aria-expanded={open}
        disabled={disabled}
        onClick={onToggleOpen}
        className={`inline-flex h-7 max-w-56 cursor-pointer items-center gap-1.5 rounded-lg px-2 text-xs font-medium transition-colors outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-[var(--focus-ring)] ${
          open ? 'bg-active text-fg' : 'text-fg-muted hover:bg-hover hover:text-fg'
        }`}
      >
        {builder ? (
          <ProviderIcon provider={builder} className="size-3.5 shrink-0" />
        ) : (
          <Sparkles className="size-3.5 shrink-0 text-fg-muted" aria-hidden="true" />
        )}
        <span data-chat-provider-model-picker-label="true" className="min-w-0 truncate">
          {primary}
        </span>
        {suffix && (
          <span className="shrink-0 text-[11px] font-normal text-fg-faint">· {suffix}</span>
        )}
        <ChevronDown className="size-3 shrink-0 opacity-65" aria-hidden="true" />
      </button>

      {open && (
        <div
          role="dialog"
          aria-label="Model and reasoning effort"
          data-testid="model-effort-picker"
          className="animate-pop-in dropdown-glass absolute bottom-full right-0 z-50 mb-2 flex w-[27rem] max-w-[calc(100vw-2rem)] flex-col overflow-hidden rounded-xl shadow-xl shadow-black/30 max-sm:w-80"
        >
          <div className="flex h-80 min-h-0 max-sm:h-auto max-sm:flex-col">
            {/* Left column: Provider rail + Search + Model list */}
            <div className="flex min-h-0 min-w-0 flex-1 flex-col">
              {/* Search bar */}
              <div className="flex items-center gap-2 border-b border-sidebar-border px-2.5 py-2">
                <Search className="size-3.5 shrink-0 text-sidebar-muted" aria-hidden="true" />
                <input
                  ref={searchRef}
                  type="search"
                  value={search}
                  onChange={(event) => setSearch(event.target.value)}
                  onKeyDown={(event) => {
                    if (event.key === 'ArrowRight' && search.length === 0) {
                      event.preventDefault();
                      focusEffortColumn();
                    }
                  }}
                  placeholder="Search models or enter ID..."
                  aria-label="Search models"
                  spellCheck={false}
                  autoComplete="off"
                  className="min-w-0 flex-1 bg-transparent text-xs text-fg outline-none placeholder:text-sidebar-muted [&::-webkit-search-cancel-button]:hidden"
                />
              </div>

              {/* Provider filter pills */}
              <div className="flex items-center gap-1 border-b border-sidebar-border px-2 py-1.5">
                {(['all', 'codex', 'claude', 'antigravity'] as const).map((tab) => {
                  const active = providerTab === tab;
                  return (
                    <button
                      key={tab}
                      type="button"
                      onClick={() => setProviderTab(tab)}
                      className={`inline-flex h-6 cursor-pointer items-center gap-1 rounded-md px-1.5 text-[11px] font-medium transition-colors ${
                        active
                          ? 'bg-sidebar-row-active text-fg'
                          : 'text-sidebar-muted hover:bg-sidebar-row-hover hover:text-fg'
                      }`}
                    >
                      {tab === 'all' ? (
                        <span>All</span>
                      ) : (
                        <>
                          <ProviderIcon provider={tab} className="size-3 shrink-0" />
                          <span>{PROVIDER_META[tab].label}</span>
                        </>
                      )}
                    </button>
                  );
                })}
              </div>

              {/* Scrollable model list */}
              <div data-model-picker-content="" className="min-h-0 flex-1 overflow-y-auto p-1">
                {showAutoRoute && (
                  <button
                    type="button"
                    role="menuitemradio"
                    aria-checked={builder === '' && !model}
                    onClick={() => handleSelectModel('', '')}
                    className={`mb-1 flex w-full cursor-pointer items-center gap-2 rounded-lg px-2 py-1.5 text-left transition-colors ${
                      builder === '' && !model
                        ? 'bg-sidebar-row-active text-fg'
                        : 'text-fg hover:bg-sidebar-row-hover'
                    }`}
                  >
                    <Sparkles className="size-3.5 shrink-0 text-fg-muted" aria-hidden="true" />
                    <span className="flex min-w-0 flex-1 flex-col">
                      <span className="text-xs font-medium">Auto route</span>
                      <span className="truncate text-[10.5px] text-fg-muted">
                        Use coordinator routing policy
                      </span>
                    </span>
                    {builder === '' && !model && <Check className="size-3.5 shrink-0" />}
                  </button>
                )}

                {filteredGroups.map(({ cli, items }) => (
                  <div key={cli} className="mt-1 first:mt-0">
                    <div className="flex items-center gap-1.5 px-2 py-1 text-[10.5px] font-medium text-fg-faint">
                      <ProviderIcon provider={cli} className="size-3 shrink-0" />
                      <span>{PROVIDER_META[cli].label}</span>
                    </div>
                    {items.map((opt) => {
                      const selected = builder === cli && (model ?? '') === opt.model;
                      return (
                        <button
                          key={`${cli}:${opt.model || 'default'}`}
                          type="button"
                          role="menuitemradio"
                          aria-checked={selected}
                          onClick={() => handleSelectModel(cli, opt.model)}
                          className={`flex w-full cursor-pointer items-center gap-2 rounded-lg px-2 py-1.5 text-left transition-colors ${
                            selected
                              ? 'bg-sidebar-row-active text-fg'
                              : 'text-fg hover:bg-sidebar-row-hover'
                          }`}
                        >
                          <span className="flex min-w-0 flex-1 flex-col">
                            <span className="truncate text-xs font-medium">{opt.label}</span>
                            {opt.subtitle && (
                              <span className="truncate text-[10.5px] text-fg-muted">
                                {opt.subtitle}
                              </span>
                            )}
                          </span>
                          {selected && <Check className="size-3.5 shrink-0" />}
                        </button>
                      );
                    })}
                  </div>
                ))}

                {customModelCandidate && (
                  <button
                    type="button"
                    onClick={() =>
                      handleSelectModel(customModelCandidate.provider, customModelCandidate.model)
                    }
                    className="mt-1 flex w-full cursor-pointer items-center gap-2 rounded-lg border border-dashed border-sidebar-border px-2 py-1.5 text-left text-xs text-fg hover:bg-sidebar-row-hover"
                  >
                    <ProviderIcon provider={customModelCandidate.provider} className="size-3.5 shrink-0" />
                    <span className="min-w-0 flex-1 truncate">
                      Use <span className="font-mono font-medium">{customModelCandidate.model}</span>
                    </span>
                  </button>
                )}

                {filteredGroups.length === 0 && !showAutoRoute && !customModelCandidate && (
                  <p className="px-2 py-6 text-center text-xs text-sidebar-muted">
                    No matching models.
                  </p>
                )}
              </div>
            </div>

            {/* Right column: Docked Reasoning Effort column (exact T3 Code layout) */}
            <div
              ref={effortColRef}
              data-model-picker-effort=""
              onKeyDown={handleEffortKeyDown}
              className="flex min-h-0 w-44 shrink-0 flex-col border-l border-sidebar-border bg-input/40 p-1.5 max-sm:h-auto max-sm:w-full max-sm:border-l-0 max-sm:border-t"
            >
              <div className="px-2 py-1 text-[10.5px] font-medium uppercase tracking-wider text-fg-faint">
                Reasoning Effort
              </div>
              <div role="radiogroup" aria-label="Reasoning effort" className="flex flex-col gap-0.5">
                {EFFORT_OPTIONS.map((opt) => {
                  const selected = (effort ?? '') === opt.value;
                  return (
                    <button
                      key={opt.label}
                      type="button"
                      role="radio"
                      data-effort-level=""
                      aria-checked={selected}
                      onClick={() => {
                        onChangeSelection({
                          builder,
                          model,
                          effort: opt.value || undefined,
                        });
                        onClose();
                      }}
                      className={`flex w-full cursor-pointer items-start gap-2 rounded-lg px-2 py-1.5 text-left transition-colors outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-[var(--focus-ring)] ${
                        selected
                          ? 'bg-sidebar-row-active text-fg'
                          : 'text-fg hover:bg-sidebar-row-hover'
                      }`}
                    >
                      <span className="flex min-w-0 flex-1 flex-col">
                        <span className="text-xs font-medium">{opt.label}</span>
                        <span className="text-[10.5px] leading-snug text-fg-muted">
                          {opt.description}
                        </span>
                      </span>
                      {selected && <Check className="mt-0.5 size-3.5 shrink-0" />}
                    </button>
                  );
                })}
              </div>
            </div>
          </div>
        </div>
      )}
    </div>
  );
}
