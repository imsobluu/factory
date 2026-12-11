// Two-column Provider + Model + Docked Effort picker adapted from pingdotgg/t3code (MIT):
// ProviderModelPicker.tsx & ModelPickerContent.tsx.
import { Check, Search, Sparkles } from 'lucide-react';
import { useEffect, useMemo, useRef, useState } from 'react';
import type { KeyboardEvent } from 'react';
import type { AgentCli, ProviderModelCatalog } from '../../types/factory';
import { ProviderIcon } from '../ProviderIcon';

export interface EffortOption {
  readonly value: string;
  readonly label: string;
  readonly description: string;
}

export interface ResolvedEffortOption extends EffortOption {
  readonly isModelDefault?: boolean;
}

export interface ModelOption {
  readonly provider: AgentCli;
  readonly model: string;
  readonly label: string;
  readonly subtitle?: string;
  readonly badge?: 'Live' | 'Default';
  readonly supportedEfforts?: readonly string[];
  readonly defaultEffort?: string | null;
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

const EXTRA_EFFORT_DESCRIPTIONS: Record<string, string> = {
  none: 'No extra reasoning tokens',
  minimal: 'Minimal reasoning overhead',
  max: 'Maximum reasoning depth',
};

export function effortLabel(value: string | undefined): string {
  const normalized = (value ?? '').trim().toLowerCase();
  if (!normalized) return '';
  const match = EFFORT_OPTIONS.find((item) => item.value === normalized);
  return match ? match.label : normalized.charAt(0).toUpperCase() + normalized.slice(1);
}

export function buildModelsByProvider({
  providerModels,
  catalogToml,
  builder,
  model,
}: {
  readonly providerModels?: readonly ProviderModelCatalog[];
  readonly catalogToml?: string | null;
  readonly builder?: AgentCli | '';
  readonly model?: string;
}): Record<AgentCli, ModelOption[]> {
  const catalogModels = extractCatalogModels(catalogToml);
  const out: Record<AgentCli, ModelOption[]> = { codex: [], claude: [], antigravity: [] };

  for (const cli of ['codex', 'claude', 'antigravity'] as const) {
    const seen = new Set<string>();
    const list: ModelOption[] = [];
    const fallbacks = DEFAULT_MODELS_BY_PROVIDER[cli];
    const fallbackById = new Map(fallbacks.map((entry) => [entry.model, entry]));
    const fallbackDefault = fallbacks[0];

    const liveCatalog = providerModels?.find((entry) => entry.provider === cli);
    const liveModels = liveCatalog?.models ?? [];
    const liveDefault = liveModels.find((entry) => entry.is_default) ?? null;

    // 1. Provider default entry (always first; shows live default model ID when advertised).
    seen.add('');
    list.push({
      provider: cli,
      model: '',
      label: 'Provider default',
      subtitle: liveDefault ? `Live default: ${liveDefault.id}` : fallbackDefault.subtitle,
      supportedEfforts: liveDefault?.supported_efforts?.length ? liveDefault.supported_efforts : undefined,
      defaultEffort: liveDefault?.default_effort ?? null,
    });

    // 2. Live fleet catalog models.
    for (const entry of liveModels) {
      const id = entry.id?.trim();
      if (!id || seen.has(id)) continue;
      seen.add(id);
      const displayName = entry.display_name?.trim() || id;
      const fallback = fallbackById.get(id);
      const subtitle = fallback?.subtitle ?? (displayName !== id ? id : 'Live fleet model');
      list.push({
        provider: cli,
        model: id,
        label: displayName,
        subtitle,
        badge: entry.is_default ? 'Default' : 'Live',
        supportedEfforts: entry.supported_efforts?.length ? entry.supported_efforts : undefined,
        defaultEffort: entry.default_effort ?? null,
      });
    }

    // 3. Extra models discovered from factory.toml not already in the live catalog.
    for (const extra of catalogModels[cli]) {
      if (!seen.has(extra)) {
        seen.add(extra);
        list.push({ provider: cli, model: extra, label: extra, subtitle: 'Configured in factory.toml' });
      }
    }

    // 4. Built-in fallbacks only for models not already present.
    for (const base of fallbacks) {
      if (!seen.has(base.model)) {
        seen.add(base.model);
        list.push(base);
      }
    }

    // 5. Preserve a custom model ID if currently selected.
    if (builder === cli && model && !seen.has(model)) {
      list.push({ provider: cli, model, label: model, subtitle: 'Custom model ID' });
    }

    out[cli] = list;
  }

  return out;
}

export function resolveEffortOptions(
  selectedOption: ModelOption | null | undefined,
): readonly ResolvedEffortOption[] {
  const rawSupported = selectedOption?.supportedEfforts;
  const defaultEffort = selectedOption?.defaultEffort?.trim().toLowerCase() || null;

  if (!rawSupported || rawSupported.length === 0) {
    if (!defaultEffort) return EFFORT_OPTIONS;
    return EFFORT_OPTIONS.map((opt) =>
      opt.value === ''
        ? { ...opt, description: `Model default (${effortLabel(defaultEffort)})` }
        : { ...opt, isModelDefault: opt.value === defaultEffort },
    );
  }

  const seen = new Set<string>();
  const dynamic: ResolvedEffortOption[] = [
    {
      value: '',
      label: 'Default',
      description: defaultEffort
        ? `Model default (${effortLabel(defaultEffort)})`
        : 'Follow coordinator / route policy',
    },
  ];

  for (const raw of rawSupported) {
    const val = raw.trim().toLowerCase();
    if (!val || seen.has(val)) continue;
    seen.add(val);
    const known = EFFORT_OPTIONS.find((opt) => opt.value === val);
    dynamic.push({
      value: val,
      label: known ? known.label : effortLabel(val),
      description: known ? known.description : (EXTRA_EFFORT_DESCRIPTIONS[val] ?? 'Model-supported effort level'),
      isModelDefault: defaultEffort === val,
    });
  }

  return dynamic.length > 1 ? dynamic : EFFORT_OPTIONS;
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
  providerModels?: readonly ProviderModelCatalog[],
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
  const liveMatch = providerModels
    ?.find((entry) => entry.provider === builder)
    ?.models.find((m) => m.id === cleanModel);
  if (liveMatch?.display_name?.trim()) {
    return {
      primary: liveMatch.display_name.trim(),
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

interface NavigableModelItem {
  readonly key: string;
  readonly builder: AgentCli | '';
  readonly model: string;
}

export function ModelEffortPicker({
  open,
  disabled,
  builder,
  model,
  effort,
  catalogToml,
  providerModels,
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
  readonly providerModels?: readonly ProviderModelCatalog[];
  readonly onToggleOpen: () => void;
  readonly onClose: () => void;
  readonly onChangeSelection: (next: { builder: AgentCli | ''; model?: string; effort?: string }) => void;
}) {
  const [providerTab, setProviderTab] = useState<ProviderTab>(builder || 'all');
  const [search, setSearch] = useState('');
  const [highlightedIndex, setHighlightedIndex] = useState(0);
  const wasOpenRef = useRef(false);
  const searchRef = useRef<HTMLInputElement | null>(null);
  const listRef = useRef<HTMLDivElement | null>(null);
  const effortColRef = useRef<HTMLDivElement | null>(null);

  // Only reset tab/search and focus search on initial open (false -> true),
  // never when builder changes while already open (which would steal focus from Effort).
  useEffect(() => {
    const wasOpen = wasOpenRef.current;
    wasOpenRef.current = open;
    if (open && !wasOpen) {
      setProviderTab(builder || 'all');
      setSearch('');
      setHighlightedIndex(0);
      const timer = setTimeout(() => searchRef.current?.focus(), 10);
      return () => clearTimeout(timer);
    }
    return undefined;
  }, [open, builder]);

  const modelsByProvider = useMemo(
    () => buildModelsByProvider({ providerModels, catalogToml, builder, model }),
    [builder, catalogToml, model, providerModels],
  );

  const selectedModelOption = useMemo(() => {
    if (!builder) return null;
    const cleanModel = model?.trim() ?? '';
    return modelsByProvider[builder].find((opt) => opt.model === cleanModel) ?? null;
  }, [builder, model, modelsByProvider]);

  const effortOptions = useMemo(
    () => resolveEffortOptions(selectedModelOption),
    [selectedModelOption],
  );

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

  const { flatModelItems, indexByKey } = useMemo(() => {
    const items: NavigableModelItem[] = [];
    const byKey = new Map<string, number>();
    const push = (item: NavigableModelItem) => {
      byKey.set(item.key, items.length);
      items.push(item);
    };
    if (showAutoRoute) {
      push({ key: 'auto', builder: '', model: '' });
    }
    for (const { cli, items: groupItems } of filteredGroups) {
      for (const opt of groupItems) {
        push({ key: `${cli}:${opt.model || 'default'}`, builder: cli, model: opt.model });
      }
    }
    if (customModelCandidate) {
      push({
        key: `custom:${customModelCandidate.provider}:${customModelCandidate.model}`,
        builder: customModelCandidate.provider,
        model: customModelCandidate.model,
      });
    }
    return { flatModelItems: items, indexByKey: byKey };
  }, [customModelCandidate, filteredGroups, showAutoRoute]);

  const safeHighlightedIndex =
    flatModelItems.length > 0 ? Math.min(highlightedIndex, flatModelItems.length - 1) : -1;

  useEffect(() => {
    if (!open || safeHighlightedIndex < 0) return;
    const activeRow = listRef.current?.querySelector<HTMLElement>('[data-highlighted="true"]');
    activeRow?.scrollIntoView({ block: 'nearest' });
  }, [open, safeHighlightedIndex]);

  const { primary, suffix } = formatModelTriggerLabel(builder, model, effort, providerModels);

  function focusEffortColumn() {
    const col = effortColRef.current;
    if (!col) return;
    const target =
      col.querySelector<HTMLButtonElement>('[data-effort-level][aria-checked="true"]') ??
      col.querySelector<HTMLButtonElement>('[data-effort-level]');
    target?.focus();
    target?.scrollIntoView({ block: 'nearest' });
  }

  function handleSelectModel(nextBuilder: AgentCli | '', nextModel: string) {
    let nextEffort = effort;
    if (nextBuilder && nextEffort) {
      const nextOpt = modelsByProvider[nextBuilder].find((opt) => opt.model === nextModel);
      const supported = nextOpt?.supportedEfforts
        ?.map((entry) => entry.trim().toLowerCase())
        .filter(Boolean);
      if (supported && supported.length > 0 && !supported.includes(nextEffort.trim().toLowerCase())) {
        nextEffort = undefined;
      }
    }
    onChangeSelection({
      builder: nextBuilder,
      model: nextModel || undefined,
      effort: nextEffort,
    });
    // Docked T3 Code behavior: keep popup open and move focus to Effort levels.
    window.requestAnimationFrame(() => focusEffortColumn());
  }

  function handleSelectEffort(nextEffort: string) {
    onChangeSelection({
      builder,
      model,
      effort: nextEffort || undefined,
    });
    onClose();
  }

  function handleSearchKeyDown(event: KeyboardEvent<HTMLInputElement>) {
    if (event.nativeEvent.isComposing) return;
    if (event.key === 'ArrowDown') {
      if (flatModelItems.length === 0) return;
      event.preventDefault();
      event.stopPropagation();
      setHighlightedIndex((prev) => (prev + 1) % flatModelItems.length);
      return;
    }
    if (event.key === 'ArrowUp') {
      if (flatModelItems.length === 0) return;
      event.preventDefault();
      event.stopPropagation();
      setHighlightedIndex((prev) => (prev - 1 + flatModelItems.length) % flatModelItems.length);
      return;
    }
    if (event.key === 'Enter') {
      event.preventDefault();
      event.stopPropagation();
      const chosen = safeHighlightedIndex >= 0 ? flatModelItems[safeHighlightedIndex] : undefined;
      if (chosen) {
        handleSelectModel(chosen.builder, chosen.model);
      }
      return;
    }
    if (
      event.key === 'ArrowRight' &&
      !event.altKey &&
      !event.ctrlKey &&
      !event.metaKey &&
      !event.shiftKey
    ) {
      const start = event.currentTarget.selectionStart ?? search.length;
      const end = event.currentTarget.selectionEnd ?? search.length;
      if (search.length === 0 || (start === search.length && end === search.length)) {
        event.preventDefault();
        event.stopPropagation();
        focusEffortColumn();
      }
    }
  }

  function handleEffortKeyDown(event: KeyboardEvent<HTMLDivElement>) {
    if (event.nativeEvent.isComposing) return;
    if (event.key === 'ArrowLeft' && !event.altKey && !event.ctrlKey && !event.metaKey) {
      event.preventDefault();
      event.stopPropagation();
      searchRef.current?.focus();
      return;
    }
    if (
      (event.key === 'ArrowDown' || event.key === 'ArrowUp') &&
      !event.altKey &&
      !event.ctrlKey &&
      !event.metaKey &&
      !event.shiftKey
    ) {
      const col = effortColRef.current;
      if (!col) return;
      const buttons = Array.from(col.querySelectorAll<HTMLButtonElement>('[data-effort-level]'));
      if (buttons.length === 0) return;
      event.preventDefault();
      event.stopPropagation();
      const currentIdx = buttons.findIndex((btn) => btn === document.activeElement);
      const offset = event.key === 'ArrowDown' ? 1 : -1;
      const baseIdx = currentIdx >= 0 ? currentIdx : offset === 1 ? -1 : 0;
      const nextBtn = buttons[(baseIdx + offset + buttons.length) % buttons.length];
      nextBtn?.focus();
      nextBtn?.scrollIntoView({ block: 'nearest' });
      return;
    }
    if (
      event.key === 'Enter' &&
      !event.altKey &&
      !event.ctrlKey &&
      !event.metaKey &&
      !event.shiftKey
    ) {
      event.preventDefault();
      event.stopPropagation();
      const col = effortColRef.current;
      const focused =
        document.activeElement instanceof HTMLButtonElement &&
        col?.contains(document.activeElement)
          ? document.activeElement
          : null;
      const value = focused?.dataset.effortValue;
      if (value !== undefined) {
        handleSelectEffort(value);
      }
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
      </button>

      {open && (
        <div
          role="dialog"
          aria-label="Model and reasoning effort"
          data-testid="model-effort-picker"
          className="animate-pop-in dropdown-glass absolute bottom-full right-0 z-50 mb-2 flex w-[28.5rem] max-w-[calc(100vw-2rem)] flex-col overflow-hidden rounded-xl shadow-xl shadow-black/30 max-sm:w-80"
        >
          <div className="flex h-86.5 min-h-0 max-sm:h-auto max-sm:flex-col">
            {/* Left column: Provider rail + Search + Model list */}
            <div className="flex min-h-0 min-w-0 flex-1 flex-col">
              {/* Search bar */}
              <div className="flex items-center gap-2 border-b border-sidebar-border px-2.5 py-2">
                <Search className="size-3.5 shrink-0 text-sidebar-muted" aria-hidden="true" />
                <input
                  ref={searchRef}
                  type="search"
                  value={search}
                  onChange={(event) => {
                    setSearch(event.target.value);
                    setHighlightedIndex(0);
                  }}
                  onKeyDown={handleSearchKeyDown}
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
                      onClick={() => {
                        setProviderTab(tab);
                        setHighlightedIndex(0);
                      }}
                      className={`inline-flex h-6 cursor-pointer items-center gap-1 rounded-md px-1.5 text-[11px] font-medium transition-colors ${
                        active
                          ? 'bg-active text-fg ring-1 ring-inset ring-line-subtle'
                          : 'text-sidebar-muted hover:bg-hover hover:text-fg'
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
              <div
                ref={listRef}
                data-model-picker-content=""
                className="min-h-0 flex-1 overflow-y-auto p-1"
              >
                {showAutoRoute && (() => {
                  const idx = indexByKey.get('auto') ?? -1;
                  const selected = builder === '' && !model;
                  const highlighted = idx === safeHighlightedIndex;
                  return (
                    <button
                      type="button"
                      role="menuitemradio"
                      aria-checked={selected}
                      data-highlighted={highlighted ? 'true' : undefined}
                      onMouseMove={() => {
                        if (idx >= 0 && highlightedIndex !== idx) setHighlightedIndex(idx);
                      }}
                      onClick={() => handleSelectModel('', '')}
                      className={`mb-1 flex w-full cursor-pointer items-center gap-2 rounded-lg px-2 py-1.5 text-left transition-colors ${
                        highlighted
                          ? 'bg-active text-fg ring-1 ring-inset ring-line-subtle'
                          : selected
                            ? 'bg-active/70 text-fg'
                            : 'text-fg hover:bg-hover'
                      }`}
                    >
                      <Sparkles className="size-3.5 shrink-0 text-fg-muted" aria-hidden="true" />
                      <span className="flex min-w-0 flex-1 flex-col">
                        <span className="text-xs font-medium">Auto route</span>
                        <span className="truncate text-[10.5px] text-fg-muted">
                          Use coordinator routing policy
                        </span>
                      </span>
                      {selected && <Check className="size-3.5 shrink-0" />}
                    </button>
                  );
                })()}

                {filteredGroups.map(({ cli, items }) => (
                  <div key={cli} className="mt-1 first:mt-0">
                    <div className="flex items-center gap-1.5 px-2 py-1 text-[10.5px] font-medium text-fg-faint">
                      <ProviderIcon provider={cli} className="size-3 shrink-0" />
                      <span>{PROVIDER_META[cli].label}</span>
                    </div>
                    {items.map((opt) => {
                      const itemKey = `${cli}:${opt.model || 'default'}`;
                      const idx = indexByKey.get(itemKey) ?? -1;
                      const selected = builder === cli && (model ?? '') === opt.model;
                      const highlighted = idx === safeHighlightedIndex;
                      return (
                        <button
                          key={itemKey}
                          type="button"
                          role="menuitemradio"
                          aria-checked={selected}
                          data-highlighted={highlighted ? 'true' : undefined}
                          onMouseMove={() => {
                            if (idx >= 0 && highlightedIndex !== idx) setHighlightedIndex(idx);
                          }}
                          onClick={() => handleSelectModel(cli, opt.model)}
                          className={`flex w-full cursor-pointer items-center gap-2 rounded-lg px-2 py-1.5 text-left transition-colors ${
                            highlighted
                              ? 'bg-active text-fg ring-1 ring-inset ring-line-subtle'
                              : selected
                                ? 'bg-active/70 text-fg'
                                : 'text-fg hover:bg-hover'
                          }`}
                        >
                          <span className="flex min-w-0 flex-1 flex-col">
                            <span className="flex min-w-0 items-center gap-1.5">
                              <span className="truncate text-xs font-medium">{opt.label}</span>
                              {opt.badge && (
                                <span
                                  data-model-badge={opt.badge.toLowerCase()}
                                  className={`shrink-0 rounded px-1 py-0.5 text-[9.5px] font-medium leading-none ${
                                    opt.badge === 'Default'
                                      ? 'bg-input text-fg-muted ring-1 ring-inset ring-sidebar-border'
                                      : 'bg-input text-fg-faint'
                                  }`}
                                >
                                  {opt.badge}
                                </span>
                              )}
                            </span>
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

                {customModelCandidate && (() => {
                  const customKey = `custom:${customModelCandidate.provider}:${customModelCandidate.model}`;
                  const idx = indexByKey.get(customKey) ?? -1;
                  const highlighted = idx === safeHighlightedIndex;
                  return (
                    <button
                      type="button"
                      data-highlighted={highlighted ? 'true' : undefined}
                      onMouseMove={() => {
                        if (idx >= 0 && highlightedIndex !== idx) setHighlightedIndex(idx);
                      }}
                      onClick={() =>
                        handleSelectModel(customModelCandidate.provider, customModelCandidate.model)
                      }
                      className={`mt-1 flex w-full cursor-pointer items-center gap-2 rounded-lg border border-dashed border-sidebar-border px-2 py-1.5 text-left text-xs text-fg transition-colors ${
                        highlighted ? 'bg-active' : 'hover:bg-hover'
                      }`}
                    >
                      <ProviderIcon provider={customModelCandidate.provider} className="size-3.5 shrink-0" />
                      <span className="min-w-0 flex-1 truncate">
                        Use <span className="font-mono font-medium">{customModelCandidate.model}</span>
                      </span>
                    </button>
                  );
                })()}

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
              className="flex min-h-0 w-48 shrink-0 flex-col border-l border-sidebar-border bg-input/40 p-1.5 max-sm:h-auto max-sm:w-full max-sm:border-l-0 max-sm:border-t"
            >
              <div className="px-2 py-1 text-[10.5px] font-medium uppercase tracking-wider text-fg-faint">
                Reasoning Effort
              </div>
              <div role="radiogroup" aria-label="Reasoning effort" className="flex flex-col gap-0.5">
                {effortOptions.map((opt) => {
                  const selected = (effort ?? '') === opt.value;
                  return (
                    <button
                      key={opt.value || 'default'}
                      type="button"
                      role="radio"
                      data-effort-level=""
                      data-effort-value={opt.value}
                      aria-checked={selected}
                      onClick={() => handleSelectEffort(opt.value)}
                      className={`flex w-full cursor-pointer items-start gap-2 rounded-lg px-2 py-1.5 text-left transition-colors outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-[var(--focus-ring)] ${
                        selected
                          ? 'bg-active text-fg ring-1 ring-inset ring-line-subtle'
                          : 'text-fg hover:bg-hover'
                      }`}
                    >
                      <span className="flex min-w-0 flex-1 flex-col">
                        <span className="flex min-w-0 items-center gap-1.5">
                          <span className="text-xs font-medium">{opt.label}</span>
                          {opt.isModelDefault && (
                            <span
                              data-default-effort="true"
                              className="shrink-0 rounded bg-input px-1 py-0.5 text-[9.5px] font-medium leading-none text-fg-muted ring-1 ring-inset ring-sidebar-border"
                            >
                              Default
                            </span>
                          )}
                        </span>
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
