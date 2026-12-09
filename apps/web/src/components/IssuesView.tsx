import {
  ArrowDownUp,
  Bookmark,
  CalendarArrowDown,
  Check,
  CheckCircle2,
  ChevronDown,
  ChevronRight,
  CircleDot,
  Clock,
  Copy,
  ExternalLink,
  FolderGit2,
  Layers,
  Link2,
  ListFilter,
  Loader2,
  MessageSquare,
  PanelLeftOpen,
  PanelRightClose,
  PanelRightOpen,
  Play,
  Plug2,
  Plus,
  RefreshCw,
  Search,
  Tag,
  Terminal,
  User,
  Users,
  X,
} from 'lucide-react';
import { useCallback, useEffect, useMemo, useRef, useState, type ReactNode } from 'react';
import {
  formatDurationMs, formatRelativeTime, formatUsd, parseTimestampMs, shortId, statusMeta,
} from '../lib/format';
import { safeUrl } from '../lib/safeUrl';
import { useFactory } from '../store/FactoryContext';
import { ProviderIcon } from './ProviderIcon';
import { ResizablePane } from './ResizablePane';
import type {
  BlueprintKind,
  IssueActor,
  IssueDetail,
  IssueItem,
  IssueLabel,
  IssueListSort,
  IssueListState,
  IssuesResponse,
  IssueTrackerKind,
  RunSummary,
} from '../types/factory';

const SAVED_VIEWS_KEY = 'factory.issues.savedViews';

interface IssuePreferences {
  state: IssueListState;
  sort: IssueListSort;
  hiddenRepos: string[];
  host: string;
  labels: string[];
  assignee: string;
  author: string;
  query: string;
}

interface SavedIssueView {
  id: string;
  name: string;
  preferences: IssuePreferences;
}

function normalizePreferences(prefs: Partial<IssuePreferences>): IssuePreferences {
  return {
    state: prefs.state === 'closed' || prefs.state === 'all' ? prefs.state : 'open',
    sort: prefs.sort === 'created' ? 'created' : 'updated',
    hiddenRepos: [...new Set(prefs.hiddenRepos ?? [])].sort(),
    host: prefs.host ?? '',
    labels: [...new Set(prefs.labels ?? [])].sort(),
    assignee: prefs.assignee ?? '',
    author: prefs.author ?? '',
    query: prefs.query ?? '',
  };
}

function preferencesMatch(a: IssuePreferences, b: IssuePreferences): boolean {
  return JSON.stringify(normalizePreferences(a)) === JSON.stringify(normalizePreferences(b));
}

function loadSavedViews(): SavedIssueView[] {
  try {
    const raw = globalThis.localStorage?.getItem(SAVED_VIEWS_KEY);
    if (!raw) return [];
    const parsed = JSON.parse(raw);
    if (!Array.isArray(parsed)) return [];
    return parsed
      .filter((v): v is Record<string, unknown> => Boolean(v && typeof v === 'object' && typeof v.name === 'string'))
      .map((v) => ({
        id: typeof v.id === 'string' ? v.id : `${Date.now()}-${Math.random()}`,
        name: v.name as string,
        preferences: normalizePreferences(
          (v.preferences && typeof v.preferences === 'object'
            ? (v.preferences as Partial<IssuePreferences>)
            : (v as Partial<IssuePreferences>)),
        ),
      }));
  } catch {
    return [];
  }
}

function saveSavedViews(views: SavedIssueView[]) {
  try {
    globalThis.localStorage?.setItem(SAVED_VIEWS_KEY, JSON.stringify(views));
  } catch {
    // Ignore storage errors in restricted environments.
  }
}

const STATE_OPTIONS: { value: IssueListState; label: string; Icon: typeof CircleDot }[] = [
  { value: 'open', label: 'Open', Icon: CircleDot },
  { value: 'closed', label: 'Closed', Icon: CheckCircle2 },
  { value: 'all', label: 'All', Icon: Layers },
];

const SORT_OPTIONS: { value: IssueListSort; label: string; Icon: typeof Clock }[] = [
  { value: 'updated', label: 'Recently updated', Icon: Clock },
  { value: 'created', label: 'Newest', Icon: CalendarArrowDown },
];

function inferBlueprint(issue: IssueItem): BlueprintKind {
  const names = issue.labels.map((l) => l.name.toLowerCase());
  if (names.some((n) => n.includes('security') || n.includes('vuln') || n.includes('cve'))) {
    return 'security';
  }
  if (names.some((n) => n.includes('feature') || n.includes('enhancement'))) {
    return 'feature';
  }
  return 'bugfix';
}

function IssueStateGlyph({ state, className = 'size-4' }: { state: 'open' | 'closed'; className?: string }) {
  if (state === 'closed') {
    return <CheckCircle2 aria-label="Closed" className={`${className} shrink-0 text-[#a855f7]`} />;
  }
  return <CircleDot aria-label="Open" className={`${className} shrink-0 text-[#3fb950]`} />;
}

function TrackerIcon({ tracker, className = 'size-3.5' }: { tracker: IssueTrackerKind; className?: string }) {
  if (tracker === 'gitlab') {
    return (
      <svg viewBox="0 0 24 24" fill="none" aria-hidden="true" className={`${className} shrink-0`}>
        <path fill="#E24329" d="m12 22.13 4.05-12.46H7.95L12 22.13Z" />
        <path fill="#FC6D26" d="M12 22.13 7.95 9.67H2.28L12 22.13Z" />
        <path fill="#FCA326" d="M2.28 9.67 1.05 13.45a.84.84 0 0 0 .3.94L12 22.13 2.28 9.67Z" />
        <path fill="#E24329" d="M2.28 9.67h5.67L5.51 2.18a.42.42 0 0 0-.8 0L2.28 9.67Z" />
        <path fill="#FC6D26" d="m12 22.13 4.05-12.46h5.67L12 22.13Z" />
        <path fill="#FCA326" d="m21.72 9.67 1.23 3.78a.84.84 0 0 1-.3.94L12 22.13l9.72-12.46Z" />
        <path fill="#E24329" d="M21.72 9.67h-5.67l2.44-7.49a.42.42 0 0 1 .8 0l2.43 7.49Z" />
      </svg>
    );
  }
  return (
    <svg viewBox="0 0 24 24" fill="currentColor" aria-hidden="true" className={`${className} shrink-0 text-fg`}>
      <path d="M12 2C6.475 2 2 6.475 2 12a9.994 9.994 0 0 0 6.838 9.488c.5.087.687-.213.687-.476 0-.237-.013-1.024-.013-1.862-2.512.463-3.162-.612-3.362-1.175-.113-.288-.6-1.175-1.025-1.413-.35-.187-.85-.65-.013-.662.788-.013 1.35.725 1.538 1.025.9 1.512 2.338 1.087 2.912.825.088-.65.35-1.087.638-1.337-2.225-.25-4.55-1.113-4.55-4.938 0-1.088.387-1.987 1.025-2.688-.1-.25-.45-1.275.1-2.65 0 0 .837-.262 2.75 1.026a9.28 9.28 0 0 1 2.5-.338c.85 0 1.7.112 2.5.337 1.912-1.3 2.75-1.024 2.75-1.024.55 1.375.2 2.4.1 2.65.637.7 1.025 1.587 1.025 2.687 0 3.838-2.337 4.688-4.562 4.938.362.312.675.912.675 1.85 0 1.337-.013 2.412-.013 2.75 0 .262.188.574.688.474A10.016 10.016 0 0 0 22 12c0-5.525-4.475-10-10-10Z" />
    </svg>
  );
}

function ActorAvatar({ actor, size = 'size-4' }: { actor: IssueActor; size?: string }) {
  const safeAvatar = actor.avatar_url ? safeUrl(actor.avatar_url) : null;
  if (safeAvatar) {
    return (
      <img
        src={safeAvatar}
        alt={actor.login}
        title={actor.login}
        className={`${size} rounded-full object-cover ring-1 ring-canvas`}
        loading="lazy"
      />
    );
  }
  return (
    <span
      title={actor.login}
      className={`${size} inline-flex items-center justify-center rounded-full bg-elevated text-[9px] font-semibold uppercase text-fg-secondary ring-1 ring-canvas`}
    >
      {actor.login.slice(0, 1)}
    </span>
  );
}

function runDotClass(status: unknown): string {
  const meta = statusMeta(status);
  if (meta.key === 'running') return 'dot-running';
  if (meta.key === 'queued') return 'dot-queued';
  if (meta.group === 'pass') return 'dot-pass';
  if (meta.group === 'block') return 'dot-block';
  if (meta.cls === 'badge-fail') return 'dot-fail';
  return 'dot-muted';
}

function RunAvatar({
  run,
  ringClass = 'ring-canvas',
  stacked = false,
  showDot = true,
  zIndex,
  totalRuns = 1,
  onHover,
}: {
  run: RunSummary;
  ringClass?: string;
  stacked?: boolean;
  showDot?: boolean;
  zIndex?: number;
  totalRuns?: number;
  onHover?: (run: RunSummary | null) => void;
}) {
  const meta = statusMeta(run.status);
  const dot = runDotClass(run.status);

  return (
    <span
      onMouseEnter={onHover ? () => onHover(run) : undefined}
      onMouseLeave={onHover ? () => onHover(null) : undefined}
      style={zIndex != null ? { zIndex } : undefined}
      className={`relative inline-flex shrink-0 items-center justify-center ${
        stacked
          ? `size-4.5 rounded-full bg-canvas ring-[1.5px] ${ringClass}`
          : 'size-4.5'
      }`}
      aria-label={`${run.builder} · ${meta.label}${totalRuns > 1 ? ` (${totalRuns} runs)` : ''}`}
      role="img"
    >
      <ProviderIcon provider={run.builder} className={stacked ? 'size-3.5' : 'size-4'} />
      {showDot && (
        <span
          aria-hidden="true"
          className={`dot ${dot} absolute -right-0.5 -top-0.5 size-1.5! ring-[1.5px] ${ringClass}`}
        />
      )}
    </span>
  );
}

function RunTooltipCard({
  run,
  flipUp,
  totalRuns,
}: {
  run: RunSummary;
  flipUp: boolean;
  totalRuns: number;
}) {
  const meta = statusMeta(run.status);
  const dot = runDotClass(run.status);
  const title = run.task?.trim().split('\n')[0] || run.branch || run.run_id;
  const branch = run.branch ?? run.proof_packet?.branch;
  const cost = Number.isFinite(Number(run.cost_usd)) ? run.cost_usd : run.usage?.cost_usd;
  const started = parseTimestampMs(run.created_at);
  const ended = parseTimestampMs(run.updated_at);
  const duration = started && ended && ended >= started ? formatDurationMs(ended - started) : null;
  const statusTone =
    meta.group === 'pass'
      ? 'text-[#34d399]'
      : meta.key === 'running'
        ? 'text-[#38bdf8]'
        : meta.key === 'queued'
          ? 'text-[#fbbf24]'
          : meta.group === 'block' || meta.cls === 'badge-fail'
            ? 'text-[#f87171]'
            : 'text-fg-muted';

  return (
    <div
      role="tooltip"
      className={`animate-pop-in pointer-events-none absolute right-0 z-50 w-76 rounded-xl border border-line bg-surface p-3.5 text-left text-xs shadow-[var(--shadow-pop)] ${
        flipUp ? 'bottom-full mb-2' : 'top-full mt-2'
      }`}
    >
      <p className="line-clamp-2 text-[13px] font-medium leading-snug text-fg">{title}</p>
      <div className="mt-2 flex items-center gap-1.5 text-[12px] text-fg-muted">
        <ProviderIcon provider={run.builder} className="size-3.5 shrink-0" />
        <span className="capitalize text-fg-secondary">{run.builder}</span>
        {run.blueprint && (
          <>
            <span className="text-fg-faint">·</span>
            <span className="capitalize">{run.blueprint}</span>
          </>
        )}
        {cost != null && Number.isFinite(cost) && cost > 0 && (
          <>
            <span className="text-fg-faint">·</span>
            <span className="tnum">{formatUsd(cost)}</span>
          </>
        )}
      </div>
      <div className="mt-2.5 flex items-center justify-between gap-2 text-[12.5px]">
        <span className={`inline-flex items-center gap-1.5 font-medium ${statusTone}`}>
          {meta.group === 'pass' ? (
            <Check size={13} aria-hidden="true" />
          ) : meta.key === 'running' ? (
            <Loader2 size={13} className="animate-spin" aria-hidden="true" />
          ) : meta.key === 'queued' ? (
            <Clock size={13} aria-hidden="true" />
          ) : meta.group === 'block' || meta.cls === 'badge-fail' ? (
            <X size={13} aria-hidden="true" />
          ) : (
            <span className={`dot ${dot}`} aria-hidden="true" />
          )}
          <span>{meta.label}</span>
        </span>
        <span className="tnum text-[12px] text-fg-muted">
          {duration ?? formatRelativeTime(run.updated_at ?? run.created_at)}
        </span>
      </div>
      <div className="mt-2 flex items-center justify-between gap-2 text-[11.5px] text-fg-faint">
        <span className="inline-flex min-w-0 items-center gap-1.5">
          <Terminal size={12} className="shrink-0" aria-hidden="true" />
          <span className="truncate font-mono">{branch || shortId(run.run_id)}</span>
        </span>
        {totalRuns > 1 && (
          <span className="tnum shrink-0 text-[11px] text-fg-muted">
            +{totalRuns - 1} more
          </span>
        )}
      </div>
    </div>
  );
}

function RunStatusChip({ runs }: { runs: RunSummary[] }) {
  const [hovered, setHovered] = useState<RunSummary | null>(null);
  const [flipUp, setFlipUp] = useState(false);
  const ref = useRef<HTMLSpanElement>(null);

  if (runs.length === 0) return null;
  // Cap the entire stack at 3 circles total (3 avatars, or 2 avatars + "+N" pill).
  const maxAvatars = runs.length > 3 ? 2 : 3;
  const visible = runs.slice(0, maxAvatars).reverse();
  const extra = runs.length - visible.length;

  const handleHover = (run: RunSummary | null) => {
    if (run) {
      const rect = ref.current?.getBoundingClientRect();
      if (rect && typeof window !== 'undefined') {
        const spaceBelow = window.innerHeight - rect.bottom;
        setFlipUp(spaceBelow < 180 && rect.top > spaceBelow);
      }
    }
    setHovered(run);
  };

  return (
    <span ref={ref} className="relative inline-flex items-center">
      <span className="inline-flex items-center -space-x-2.5">
        {visible.map((run, idx) => {
          const isFront = idx === visible.length - 1;
          return (
            <RunAvatar
              key={run.run_id}
              run={run}
              stacked
              showDot={isFront && extra === 0}
              zIndex={idx + 1}
              totalRuns={runs.length}
              onHover={handleHover}
            />
          );
        })}
        {extra > 0 && (
          <span
            style={{ zIndex: visible.length + 1 }}
            className="tnum relative inline-flex h-4.5 min-w-4.5 items-center justify-center rounded-full bg-elevated px-1 text-[9px] font-medium text-fg-secondary ring-[1.5px] ring-canvas"
          >
            +{extra}
          </span>
        )}
      </span>
      {hovered && <RunTooltipCard run={hovered} flipUp={flipUp} totalRuns={runs.length} />}
    </span>
  );
}

function LabelChip({ label, size = 'sm' }: { label: IssueLabel; size?: 'sm' | 'default' }) {
  const accent = label.color && /^#[0-9a-f]{6}$/i.test(label.color) ? label.color : null;
  const sizing =
    size === 'default'
      ? 'h-5 min-w-5 rounded-sm px-1.5 text-xs leading-none'
      : 'h-4 min-w-4 rounded-[.25rem] px-1 text-[10px] leading-none';
  return (
    <span
      className={`inline-flex max-w-40 shrink items-center justify-start gap-1 whitespace-nowrap font-medium ${sizing} ${
        accent ? '' : 'bg-input text-fg-secondary'
      }`}
      style={
        accent
          ? {
              backgroundColor: `color-mix(in srgb, ${accent} 12%, transparent)`,
              color: `color-mix(in srgb, ${accent} 45%, var(--text-primary))`,
            }
          : undefined
      }
    >
      <span className="truncate">{label.name}</span>
    </span>
  );
}

function CodeBlockCard({ lang, code }: { lang: string; code: string }) {
  const [copied, setCopied] = useState(false);

  const handleCopy = () => {
    void navigator.clipboard?.writeText(code).then(() => {
      setCopied(true);
      window.setTimeout(() => setCopied(false), 1500);
    });
  };

  return (
    <div className="overflow-hidden rounded-lg border border-line-subtle bg-[#0d0d0d]">
      <div className="flex items-center justify-between px-3.5 py-2 text-[11px] text-fg-faint">
        <span className="font-mono">{lang || 'text'}</span>
        <button
          type="button"
          onClick={handleCopy}
          aria-label="Copy code"
          className="grid size-6 place-items-center rounded text-fg-faint transition-colors hover:bg-hover hover:text-fg"
        >
          {copied ? <Check className="size-3.5 text-pass" /> : <Copy className="size-3.5" />}
        </button>
      </div>
      <pre className="overflow-x-auto px-3.5 pb-3 pt-0.5 font-mono text-[12.5px] leading-relaxed text-fg-secondary">
        <code>{code}</code>
      </pre>
    </div>
  );
}

function renderInlineMarkdown(text: string): ReactNode[] {
  const nodes: ReactNode[] = [];
  const pattern = /(`[^`]+`|\*\*[^*]+\*\*|\[[^\]]+\]\([^)]+\))/g;
  let lastIndex = 0;
  let match: RegExpExecArray | null;
  let key = 0;

  while ((match = pattern.exec(text)) !== null) {
    if (match.index > lastIndex) {
      nodes.push(text.slice(lastIndex, match.index));
    }
    const token = match[0];
    if (token.startsWith('`') && token.endsWith('`')) {
      nodes.push(
        <code
          key={key++}
          className="rounded bg-white/[0.08] px-1.5 py-0.5 font-mono text-[12px] text-fg"
        >
          {token.slice(1, -1)}
        </code>,
      );
    } else if (token.startsWith('**') && token.endsWith('**')) {
      nodes.push(
        <strong key={key++} className="font-semibold text-fg">
          {token.slice(2, -2)}
        </strong>,
      );
    } else if (token.startsWith('[')) {
      const linkMatch = /^\[([^\]]+)\]\(([^)]+)\)$/.exec(token);
      if (linkMatch) {
        const href = safeUrl(linkMatch[2]);
        if (href) {
          nodes.push(
            <a
              key={key++}
              href={href}
              target="_blank"
              rel="noopener noreferrer"
              className="text-fg underline decoration-line-strong underline-offset-2 hover:decoration-fg"
            >
              {linkMatch[1]}
            </a>,
          );
        } else {
          nodes.push(linkMatch[1]);
        }
      }
    }
    lastIndex = match.index + token.length;
  }

  if (lastIndex < text.length) {
    nodes.push(text.slice(lastIndex));
  }
  return nodes;
}

function MarkdownBody({ text }: { text: string }) {
  const lines = text.replace(/\r\n/g, '\n').split('\n');
  const blocks: ReactNode[] = [];
  let i = 0;
  let key = 0;

  while (i < lines.length) {
    const line = lines[i];

    // Fenced code block
    const fenceMatch = /^\s*```(\S*)/.exec(line);
    if (fenceMatch) {
      const lang = fenceMatch[1] || 'text';
      const codeLines: string[] = [];
      i++;
      while (i < lines.length && !/^\s*```/.test(lines[i])) {
        codeLines.push(lines[i]);
        i++;
      }
      if (i < lines.length) i++;
      blocks.push(<CodeBlockCard key={key++} lang={lang} code={codeLines.join('\n')} />);
      continue;
    }

    // Blank line
    if (!line.trim()) {
      i++;
      continue;
    }

    // Heading
    const heading = /^(#{1,4})\s+(.+)$/.exec(line);
    if (heading) {
      const level = heading[1].length;
      const cls =
        level === 1
          ? 'text-[17px] font-semibold leading-snug text-fg pt-2'
          : level === 2
            ? 'text-[15.5px] font-semibold leading-snug text-fg pt-2'
            : 'text-[14px] font-semibold leading-snug text-fg pt-1';
      blocks.push(
        <p key={key++} className={cls}>
          {renderInlineMarkdown(heading[2])}
        </p>,
      );
      i++;
      continue;
    }

    // Blockquote
    if (/^\s*>\s?/.test(line)) {
      const quoteLines: string[] = [];
      while (i < lines.length && /^\s*>\s?/.test(lines[i])) {
        quoteLines.push(lines[i].replace(/^\s*>\s?/, ''));
        i++;
      }
      blocks.push(
        <blockquote
          key={key++}
          className="border-l-2 border-line-strong pl-3 text-[13.5px] leading-[1.6] text-fg-muted"
        >
          {renderInlineMarkdown(quoteLines.join(' '))}
        </blockquote>,
      );
      continue;
    }

    // Unordered or checklist list
    if (/^\s*[-*]\s+/.test(line)) {
      const items: ReactNode[] = [];
      while (i < lines.length && /^\s*[-*]\s+/.test(lines[i])) {
        const rawItem = lines[i].replace(/^\s*[-*]\s+/, '');
        const checkMatch = /^\[( |x|X)\]\s+(.*)$/.exec(rawItem);
        if (checkMatch) {
          const checked = checkMatch[1].toLowerCase() === 'x';
          items.push(
            <li key={items.length} className="flex items-start gap-2">
              <span
                className={`mt-1 inline-flex size-3.5 shrink-0 items-center justify-center rounded-[3px] border text-[9px] ${
                  checked
                    ? 'border-pass/50 bg-[var(--status-pass-bg)] text-pass'
                    : 'border-line-strong bg-input/60 text-transparent'
                }`}
                aria-hidden="true"
              >
                {checked ? '✓' : ''}
              </span>
              <span className={checked ? 'text-fg-muted line-through' : ''}>
                {renderInlineMarkdown(checkMatch[2])}
              </span>
            </li>,
          );
        } else {
          items.push(
            <li key={items.length} className="flex items-start gap-2.5">
              <span className="mt-2 size-1 shrink-0 rounded-full bg-fg-muted" aria-hidden="true" />
              <span className="min-w-0 flex-1">{renderInlineMarkdown(rawItem)}</span>
            </li>,
          );
        }
        i++;
      }
      blocks.push(
        <ul key={key++} className="space-y-2 text-[13.5px] leading-[1.6] text-fg-secondary">
          {items}
        </ul>,
      );
      continue;
    }

    // Ordered list
    if (/^\s*\d+\.\s+/.test(line)) {
      const items: ReactNode[] = [];
      while (i < lines.length && /^\s*\d+\.\s+/.test(lines[i])) {
        const numMatch = /^\s*(\d+)\.\s+(.*)$/.exec(lines[i]);
        if (numMatch) {
          items.push(
            <li key={items.length} className="flex items-start gap-2">
              <span className="tnum shrink-0 text-fg-faint">{numMatch[1]}.</span>
              <span className="min-w-0 flex-1">{renderInlineMarkdown(numMatch[2])}</span>
            </li>,
          );
        }
        i++;
      }
      blocks.push(
        <ol key={key++} className="space-y-2 text-[13.5px] leading-[1.6] text-fg-secondary">
          {items}
        </ol>,
      );
      continue;
    }

    // Paragraph
    const paraLines: string[] = [];
    while (
      i < lines.length &&
      lines[i].trim() &&
      !/^\s*(```|#{1,4}\s|>\s?|[-*]\s+|\d+\.\s+)/.test(lines[i])
    ) {
      paraLines.push(lines[i]);
      i++;
    }
    blocks.push(
      <p key={key++} className="break-words text-[13.5px] leading-[1.6] text-fg-secondary">
        {renderInlineMarkdown(paraLines.join('\n'))}
      </p>,
    );
  }

  return <div className="space-y-3">{blocks}</div>;
}

function issueKey(issue: Pick<IssueItem, 'repo' | 'number'>): string {
  return `${issue.repo}#${issue.number}`;
}

export interface IssuesViewProps {
  onRunIssue: (draft: { repo: string; issue: number; blueprint: BlueprintKind; task: string }) => void;
  onSelectRun: (runId: string) => void;
  sidebarCollapsed?: boolean;
  onToggleSidebar?: () => void;
  isDesktop?: boolean;
}

type FilterSubmenu = 'state' | 'projects' | 'labels' | 'assignee' | 'author';

export function IssuesView({
  onRunIssue,
  onSelectRun,
  sidebarCollapsed = false,
  onToggleSidebar,
  isDesktop = false,
}: IssuesViewProps) {
  const { loadIssues, loadIssueDetail, runs, status, usageRevision } = useFactory();
  const [state, setState] = useState<IssueListState>('open');
  const [sort, setSort] = useState<IssueListSort>('updated');
  const [hiddenRepos, setHiddenRepos] = useState<ReadonlySet<string>>(() => new Set());
  const [hostFilter, setHostFilter] = useState('');
  const [selectedLabels, setSelectedLabels] = useState<ReadonlySet<string>>(() => new Set());
  const [assigneeFilter, setAssigneeFilter] = useState('');
  const [authorFilter, setAuthorFilter] = useState('');
  const [query, setQuery] = useState('');
  const [refreshTick, setRefreshTick] = useState(0);
  const [forceRefresh, setForceRefresh] = useState(false);

  const [data, setData] = useState<IssuesResponse | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);

  const [selected, setSelected] = useState<IssueItem | null>(null);
  const [panelOpen, setPanelOpen] = useState(false);
  const [detail, setDetail] = useState<IssueDetail | null>(null);
  const [detailLoading, setDetailLoading] = useState(false);
  const [detailError, setDetailError] = useState<string | null>(null);
  const [detailRefreshTick, setDetailRefreshTick] = useState(0);
  const [descriptionOpen, setDescriptionOpen] = useState(true);
  const [runsOpen, setRunsOpen] = useState(true);
  const [activityOpen, setActivityOpen] = useState(true);
  const [copiedLink, setCopiedLink] = useState(false);

  const [savedViews, setSavedViews] = useState<SavedIssueView[]>(loadSavedViews);
  const [selectedViewId, setSelectedViewId] = useState<string | null>(null);
  const [viewEditor, setViewEditor] = useState<{ id?: string; name: string } | null>(null);

  const [openMenu, setOpenMenu] = useState<'sort' | 'filters' | 'views' | 'host' | null>(null);
  const [activeSubmenu, setActiveSubmenu] = useState<FilterSubmenu | null>(null);
  const [submenuQuery, setSubmenuQuery] = useState('');
  const searchRef = useRef<HTMLInputElement>(null);
  const toolbarRef = useRef<HTMLDivElement>(null);
  const viewNameInputRef = useRef<HTMLInputElement>(null);

  const currentPreferences = useMemo<IssuePreferences>(
    () =>
      normalizePreferences({
        state,
        sort,
        hiddenRepos: [...hiddenRepos],
        host: hostFilter,
        labels: [...selectedLabels],
        assignee: assigneeFilter,
        author: authorFilter,
        query,
      }),
    [state, sort, hiddenRepos, hostFilter, selectedLabels, assigneeFilter, authorFilter, query],
  );

  const selectedView =
    savedViews.find((v) => v.id === selectedViewId) ??
    savedViews.find((v) => preferencesMatch(v.preferences, currentPreferences));
  const viewModified = selectedView !== undefined && !preferencesMatch(selectedView.preferences, currentPreferences);

  useEffect(() => {
    const controller = new AbortController();
    setLoading(true);
    setError(null);
    void loadIssues(
      {
        state,
        sort,
        refresh: forceRefresh || undefined,
      },
      controller.signal,
    ).then(
      (res) => {
        if (controller.signal.aborted) return;
        setData(res);
        setLoading(false);
        setForceRefresh(false);
      },
      (err: unknown) => {
        if (controller.signal.aborted) return;
        setError(err instanceof Error ? err.message : String(err));
        setLoading(false);
        setForceRefresh(false);
      },
    );
    return () => controller.abort();
  }, [loadIssues, state, sort, refreshTick, forceRefresh, usageRevision]);

  useEffect(() => {
    if (!selected || !panelOpen) {
      setDetail(null);
      setDetailError(null);
      return;
    }
    const controller = new AbortController();
    setDetailLoading(true);
    setDetailError(null);
    void loadIssueDetail(selected.repo, selected.number, controller.signal).then(
      (res) => {
        if (controller.signal.aborted) return;
        setDetail(res);
        setDetailLoading(false);
      },
      (err: unknown) => {
        if (controller.signal.aborted) return;
        setDetailError(err instanceof Error ? err.message : String(err));
        setDetailLoading(false);
      },
    );
    return () => controller.abort();
  }, [loadIssueDetail, selected, panelOpen, detailRefreshTick, usageRevision]);

  useEffect(() => {
    if (!openMenu) return;
    const onDown = (e: MouseEvent) => {
      if (toolbarRef.current && !toolbarRef.current.contains(e.target as Node)) {
        setOpenMenu(null);
        setActiveSubmenu(null);
      }
    };
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') {
        setOpenMenu(null);
        setActiveSubmenu(null);
      }
    };
    window.addEventListener('mousedown', onDown);
    window.addEventListener('keydown', onKey);
    return () => {
      window.removeEventListener('mousedown', onDown);
      window.removeEventListener('keydown', onKey);
    };
  }, [openMenu]);

  useEffect(() => {
    if (viewEditor) {
      globalThis.requestAnimationFrame?.(() => viewNameInputRef.current?.focus());
    }
  }, [viewEditor]);

  const runsByIssue = useMemo(() => {
    const map = new Map<string, RunSummary[]>();
    for (const run of runs) {
      const num = typeof run.issue === 'number' ? run.issue : Number(run.issue);
      if (!Number.isFinite(num) || num <= 0 || !run.repo) continue;
      const key = `${run.repo}#${num}`;
      const list = map.get(key);
      if (list) list.push(run);
      else map.set(key, [run]);
    }
    return map;
  }, [runs]);

  const allRepos = useMemo(() => {
    const set = new Set<string>();
    for (const r of status?.repos ?? []) set.add(r.name);
    for (const i of data?.issues ?? []) set.add(i.repo);
    return [...set].sort();
  }, [status, data]);

  const allLabels = useMemo(() => {
    const map = new Map<string, IssueLabel>();
    for (const i of data?.issues ?? []) {
      for (const l of i.labels) {
        if (!map.has(l.name)) map.set(l.name, l);
      }
    }
    return [...map.values()].sort((a, b) => a.name.localeCompare(b.name));
  }, [data]);

  const allAssignees = useMemo(() => {
    const map = new Map<string, IssueActor>();
    for (const i of data?.issues ?? []) {
      for (const a of i.assignees) {
        if (!map.has(a.login)) map.set(a.login, a);
      }
    }
    return [...map.values()].sort((a, b) => a.login.localeCompare(b.login));
  }, [data]);

  const allAuthors = useMemo(() => {
    const map = new Map<string, IssueActor>();
    for (const i of data?.issues ?? []) {
      if (i.author && !map.has(i.author.login)) map.set(i.author.login, i.author);
    }
    return [...map.values()].sort((a, b) => a.login.localeCompare(b.login));
  }, [data]);

  const hostOptions = useMemo(() => {
    const seen = new Map<string, { host: string; tracker: IssueTrackerKind }>();
    for (const t of data?.trackers ?? []) {
      if (!seen.has(t.host)) seen.set(t.host, { host: t.host, tracker: t.tracker });
    }
    for (const i of data?.issues ?? []) {
      if (!seen.has(i.host)) seen.set(i.host, { host: i.host, tracker: i.tracker });
    }
    return [...seen.values()].sort((a, b) => a.host.localeCompare(b.host));
  }, [data]);

  const filteredIssues = useMemo(() => {
    const q = query.trim().toLowerCase();
    return (data?.issues ?? []).filter((item) => {
      if (hiddenRepos.has(item.repo)) return false;
      if (hostFilter && item.host !== hostFilter) return false;
      if (selectedLabels.size > 0 && ![...selectedLabels].every((l) => item.labels.some((il) => il.name === l))) {
        return false;
      }
      if (assigneeFilter === '__unassigned__') {
        if (item.assignees.length > 0) return false;
      } else if (assigneeFilter && !item.assignees.some((a) => a.login === assigneeFilter)) {
        return false;
      }
      if (authorFilter && item.author?.login !== authorFilter) return false;
      if (q) {
        const hay = [
          item.display_key,
          item.title,
          item.repo,
          item.scope,
          item.author?.login ?? '',
          ...item.labels.map((l) => l.name),
          ...item.assignees.map((a) => a.login),
        ]
          .join(' ')
          .toLowerCase();
        if (!hay.includes(q)) return false;
      }
      return true;
    });
  }, [data, hiddenRepos, hostFilter, selectedLabels, assigneeFilter, authorFilter, query]);

  const groupedByTracker = useMemo(() => {
    const groups = new Map<
      string,
      {
        key: string;
        tracker: IssueTrackerKind;
        host: string;
        repoCount: number;
        rows: IssueItem[];
        errors: { repo: string; message: string }[];
      }
    >();
    for (const t of data?.trackers ?? []) {
      if (hostFilter && t.host !== hostFilter) continue;
      const key = `${t.tracker}:${t.host}`;
      groups.set(key, {
        key,
        tracker: t.tracker,
        host: t.host,
        repoCount: t.repo_count,
        rows: [],
        errors: [],
      });
    }
    for (const row of filteredIssues) {
      const key = `${row.tracker}:${row.host}`;
      const group = groups.get(key) ?? {
        key,
        tracker: row.tracker,
        host: row.host,
        repoCount: 1,
        rows: [],
        errors: [],
      };
      group.rows.push(row);
      groups.set(key, group);
    }
    for (const err of data?.errors ?? []) {
      if (hostFilter && err.host !== hostFilter) continue;
      if (hiddenRepos.has(err.repo)) continue;
      const key = `${err.tracker}:${err.host}`;
      const group = groups.get(key);
      if (group) group.errors.push({ repo: err.repo, message: err.message });
    }
    return [...groups.values()];
  }, [data, filteredIssues, hostFilter, hiddenRepos]);

  const activeFilterCount =
    (state !== 'open' ? 1 : 0) +
    (hiddenRepos.size > 0 ? 1 : 0) +
    selectedLabels.size +
    (assigneeFilter ? 1 : 0) +
    (authorFilter ? 1 : 0);

  const selectIssue = useCallback((row: IssueItem) => {
    setSelected(row);
    setPanelOpen(true);
  }, []);

  const handleRefresh = useCallback(() => {
    setForceRefresh(true);
    setRefreshTick((n) => n + 1);
  }, []);

  const applyPreferences = useCallback((prefs: IssuePreferences) => {
    const norm = normalizePreferences(prefs);
    setState(norm.state);
    setSort(norm.sort);
    setHiddenRepos(new Set(norm.hiddenRepos));
    setHostFilter(norm.host);
    setSelectedLabels(new Set(norm.labels));
    setAssigneeFilter(norm.assignee);
    setAuthorFilter(norm.author);
    setQuery(norm.query);
  }, []);

  const viewNameError = useMemo(() => {
    if (!viewEditor) return null;
    const trimmed = viewEditor.name.trim();
    if (!trimmed) return 'Enter a name for this view.';
    if (trimmed.length > 60) return 'Name must be 60 characters or fewer.';
    if (savedViews.some((v) => v.id !== viewEditor.id && v.name.toLowerCase() === trimmed.toLowerCase())) {
      return 'A saved view with that name already exists.';
    }
    return null;
  }, [viewEditor, savedViews]);

  const commitViewEditor = useCallback(() => {
    if (!viewEditor || viewNameError) return;
    const name = viewEditor.name.trim();
    const editingId = viewEditor.id;
    const id = editingId ?? `${Date.now()}-${Math.random().toString(36).slice(2, 8)}`;
    const next = editingId
      ? savedViews.map((v) => (v.id === editingId ? { ...v, name } : v))
      : [...savedViews, { id, name, preferences: currentPreferences }];
    setSavedViews(next);
    saveSavedViews(next);
    setSelectedViewId(id);
    setViewEditor(null);
  }, [viewEditor, viewNameError, savedViews, currentPreferences]);

  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      if (viewEditor) {
        if (event.key === 'Escape') setViewEditor(null);
        return;
      }
      const target = event.target;
      const editable =
        target instanceof HTMLElement &&
        (target.tagName === 'INPUT' || target.tagName === 'TEXTAREA' || target.tagName === 'SELECT' || target.isContentEditable);
      if (event.key === 'Escape' && panelOpen) {
        setPanelOpen(false);
        return;
      }
      if (editable) return;
      if (event.key === '/') {
        event.preventDefault();
        searchRef.current?.focus();
        return;
      }
      if ((event.key === 'j' || event.key === 'ArrowDown') && filteredIssues.length > 0) {
        event.preventDefault();
        const idx = selected ? filteredIssues.findIndex((i) => issueKey(i) === issueKey(selected)) : -1;
        selectIssue(filteredIssues[Math.min(filteredIssues.length - 1, idx + 1)]);
      } else if ((event.key === 'k' || event.key === 'ArrowUp') && filteredIssues.length > 0) {
        event.preventDefault();
        const idx = selected ? filteredIssues.findIndex((i) => issueKey(i) === issueKey(selected)) : 0;
        selectIssue(filteredIssues[Math.max(0, idx - 1)]);
      }
    };
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, [filteredIssues, selected, panelOpen, selectIssue, viewEditor]);

  const activeIssue = panelOpen ? (detail ?? selected) : null;
  const activeLinkedRuns = activeIssue ? (runsByIssue.get(issueKey(activeIssue)) ?? []) : [];
  const insetLeft = isDesktop && sidebarCollapsed;
  const everyRepoHidden = allRepos.length > 0 && allRepos.every((r) => hiddenRepos.has(r));

  const openSubmenu = (sub: FilterSubmenu) => {
    if (activeSubmenu !== sub) {
      setActiveSubmenu(sub);
      setSubmenuQuery('');
    }
  };

  return (
    <div className="flex min-h-0 flex-1 overflow-hidden">
      {/* Main Issues column (T3 Code WorkspacePageHeader + WorkspacePageContainer) */}
      <div className="flex min-h-0 min-w-0 flex-1 flex-col overflow-hidden bg-canvas">
        <header
          data-tauri-drag-region
          className={`flex h-[var(--topbar-height)] shrink-0 items-center justify-between gap-2 border-b border-line-subtle bg-canvas pr-2 ${
            insetLeft ? 'pl-[var(--traffic-light-inset)]' : 'pl-4'
          }`}
        >
          <div className="flex min-w-0 items-center gap-1.5">
            {sidebarCollapsed && onToggleSidebar && (
              <button
                type="button"
                aria-label="Expand sidebar"
                title="Expand sidebar"
                onClick={onToggleSidebar}
                className="grid size-7 shrink-0 place-items-center rounded-md text-fg-muted transition-colors hover:bg-hover hover:text-fg"
              >
                <PanelLeftOpen size={15} />
              </button>
            )}
            <nav aria-label="Issues breadcrumb" className="flex min-w-0 items-center text-sm">
              <h1 className="truncate font-semibold tracking-tight text-fg">Issues</h1>
            </nav>
          </div>
          <div className="flex shrink-0 items-center gap-1">
            <button
              type="button"
              aria-label={panelOpen ? 'Close issue panel' : 'Open issue panel'}
              title={selected ? (panelOpen ? 'Hide detail panel' : 'Show detail panel') : 'Select an issue first'}
              onClick={() => {
                if (selected) setPanelOpen((v) => !v);
              }}
              className={`grid size-7 place-items-center rounded-md transition-colors ${
                !selected
                  ? 'cursor-default text-fg-faint/50'
                  : panelOpen
                    ? 'bg-active text-fg'
                    : 'text-fg-muted hover:bg-hover hover:text-fg'
              }`}
            >
              {panelOpen ? <PanelRightClose size={15} /> : <PanelRightOpen size={15} />}
            </button>
          </div>
        </header>

        <div className="min-h-0 flex-1 overflow-y-auto">
          <div className="mx-auto flex w-full max-w-5xl flex-col gap-4 px-4 py-5 sm:px-8 sm:py-6">
            {/* T3 Code single toolbar row: Search + Sort + Filters + Views + Remote + Refresh */}
            <div ref={toolbarRef} className="flex flex-wrap items-center gap-2">
              <label className="flex h-8 min-w-[12rem] flex-1 items-center gap-2 rounded-lg border border-line-subtle bg-input/40 px-2.5 text-sm text-fg-muted transition-colors focus-within:border-line-strong focus-within:text-fg">
                <Search className="size-3.5 shrink-0" aria-hidden="true" />
                <input
                  ref={searchRef}
                  type="search"
                  aria-label="Search issues"
                  value={query}
                  onChange={(e) => setQuery(e.target.value)}
                  placeholder="Search issues"
                  className="w-full bg-transparent text-xs text-fg outline-none placeholder:text-fg-faint"
                />
                {query && (
                  <button
                    type="button"
                    aria-label="Clear search"
                    onClick={() => setQuery('')}
                    className="text-fg-faint hover:text-fg"
                  >
                    <X className="size-3.5" />
                  </button>
                )}
              </label>

              {/* Sort menu */}
              <div className="relative">
                <button
                  type="button"
                  aria-haspopup="menu"
                  aria-expanded={openMenu === 'sort'}
                  onClick={() => {
                    setOpenMenu((m) => (m === 'sort' ? null : 'sort'));
                    setActiveSubmenu(null);
                  }}
                  className="inline-flex h-8 items-center gap-1.5 rounded-lg border border-line-subtle bg-transparent px-2.5 text-xs font-medium text-fg-secondary transition-colors hover:bg-hover hover:text-fg"
                >
                  <ArrowDownUp className="size-3.5 text-fg-muted" aria-hidden="true" />
                  <span>Sort</span>
                </button>
                {openMenu === 'sort' && (
                  <div
                    role="menu"
                    className="animate-pop-in absolute right-0 top-full z-30 mt-1.5 w-48 rounded-lg border border-line bg-surface p-1 shadow-[var(--shadow-pop)]"
                  >
                    {SORT_OPTIONS.map(({ value, label, Icon }) => {
                      const active = sort === value;
                      return (
                        <button
                          key={value}
                          type="button"
                          role="menuitemradio"
                          aria-checked={active}
                          onClick={() => {
                            setSort(value);
                            setOpenMenu(null);
                          }}
                          className={`flex w-full items-center gap-2 rounded-md px-2 py-1.5 text-left text-xs transition-colors ${
                            active ? 'bg-active text-fg' : 'text-fg-secondary hover:bg-hover hover:text-fg'
                          }`}
                        >
                          <Icon className="size-3.5 text-fg-muted" aria-hidden="true" />
                          <span className="flex-1">{label}</span>
                          {active && <Check className="size-3.5 text-fg" aria-hidden="true" />}
                        </button>
                      );
                    })}
                  </div>
                )}
              </div>

              {/* Rich T3 Code Filters menu with cascading submenus */}
              <div className="relative">
                <button
                  type="button"
                  aria-haspopup="menu"
                  aria-expanded={openMenu === 'filters'}
                  onClick={() => {
                    setOpenMenu((m) => (m === 'filters' ? null : 'filters'));
                    setActiveSubmenu(null);
                  }}
                  className={`inline-flex h-8 items-center gap-1.5 rounded-lg border px-2.5 text-xs font-medium transition-colors ${
                    activeFilterCount > 0
                      ? 'border-line bg-active text-fg'
                      : 'border-line-subtle bg-transparent text-fg-secondary hover:bg-hover hover:text-fg'
                  }`}
                >
                  <ListFilter className="size-3.5 text-fg-muted" aria-hidden="true" />
                  <span>Filters</span>
                  {activeFilterCount > 0 && (
                    <span className="tnum rounded-full bg-fg/15 px-1.5 text-[11px] font-medium text-fg">
                      {activeFilterCount}
                    </span>
                  )}
                </button>
                {openMenu === 'filters' && (
                  <div
                    role="menu"
                    className="animate-pop-in absolute right-0 top-full z-30 mt-1.5 w-60 rounded-lg border border-line bg-surface p-1 text-xs shadow-[var(--shadow-pop)]"
                  >
                    {/* State submenu */}
                    <div className="relative" onMouseEnter={() => openSubmenu('state')}>
                      <button
                        type="button"
                        onClick={() => openSubmenu('state')}
                        className={`flex w-full items-center gap-2 rounded-md px-2 py-1.5 text-left transition-colors ${
                          activeSubmenu === 'state' ? 'bg-hover text-fg' : 'text-fg-secondary hover:bg-hover hover:text-fg'
                        }`}
                      >
                        <CircleDot className="size-3.5 text-fg-muted" aria-hidden="true" />
                        <span className="flex-1">State</span>
                        <span className="capitalize text-fg-faint">{state}</span>
                        <ChevronRight className="size-3 text-fg-faint" aria-hidden="true" />
                      </button>
                      {activeSubmenu === 'state' && (
                        <div className="animate-pop-in absolute right-full top-0 z-40 mr-1 w-44 rounded-lg border border-line bg-surface p-1 shadow-[var(--shadow-pop)]">
                          {STATE_OPTIONS.map(({ value, label, Icon }) => {
                            const active = state === value;
                            return (
                              <button
                                key={value}
                                type="button"
                                role="menuitemradio"
                                aria-checked={active}
                                onClick={() => setState(value)}
                                className={`flex w-full items-center gap-2 rounded-md px-2 py-1.5 text-left text-xs transition-colors ${
                                  active ? 'bg-active text-fg' : 'text-fg-secondary hover:bg-hover hover:text-fg'
                                }`}
                              >
                                <Icon className="size-3.5 text-fg-muted" aria-hidden="true" />
                                <span className="flex-1">{label}</span>
                                {active && <Check className="size-3.5 text-fg" aria-hidden="true" />}
                              </button>
                            );
                          })}
                        </div>
                      )}
                    </div>

                    {/* Projects submenu */}
                    {allRepos.length > 0 && (
                      <div className="relative" onMouseEnter={() => openSubmenu('projects')}>
                        <button
                          type="button"
                          onClick={() => openSubmenu('projects')}
                          className={`flex w-full items-center gap-2 rounded-md px-2 py-1.5 text-left transition-colors ${
                            activeSubmenu === 'projects' ? 'bg-hover text-fg' : 'text-fg-secondary hover:bg-hover hover:text-fg'
                          }`}
                        >
                          <FolderGit2 className="size-3.5 text-fg-muted" aria-hidden="true" />
                          <span className="flex-1">Projects</span>
                          <span className="max-w-24 truncate text-fg-faint">
                            {hiddenRepos.size === 0 ? 'All projects' : `${hiddenRepos.size} hidden`}
                          </span>
                          <ChevronRight className="size-3 text-fg-faint" aria-hidden="true" />
                        </button>
                        {activeSubmenu === 'projects' && (
                          <div className="animate-pop-in absolute right-full top-0 z-40 mr-1 w-56 rounded-lg border border-line bg-surface p-1 shadow-[var(--shadow-pop)]">
                            {allRepos.length > 6 && (
                              <div className="mb-1 px-1 pt-0.5">
                                <input
                                  type="search"
                                  value={submenuQuery}
                                  onChange={(e) => setSubmenuQuery(e.target.value)}
                                  placeholder="Search projects…"
                                  className="h-7 w-full rounded-md border border-line-subtle bg-input px-2 text-xs text-fg outline-none placeholder:text-fg-faint"
                                />
                              </div>
                            )}
                            <button
                              type="button"
                              role="menuitemcheckbox"
                              aria-checked={hiddenRepos.size === 0}
                              onClick={() =>
                                setHiddenRepos(hiddenRepos.size === 0 ? new Set(allRepos) : new Set())
                              }
                              className="flex w-full items-center gap-2 rounded-md px-2 py-1.5 text-left text-xs text-fg-secondary hover:bg-hover hover:text-fg"
                            >
                              <span className="flex-1 font-medium">All projects</span>
                              {hiddenRepos.size === 0 && <Check className="size-3.5 text-fg" aria-hidden="true" />}
                            </button>
                            <div className="my-1 border-t border-line-subtle" />
                            <div className="max-h-56 overflow-y-auto">
                              {allRepos
                                .filter((r) => !submenuQuery || r.toLowerCase().includes(submenuQuery.toLowerCase()))
                                .map((repo) => {
                                  const visible = !hiddenRepos.has(repo);
                                  return (
                                    <button
                                      key={repo}
                                      type="button"
                                      role="menuitemcheckbox"
                                      aria-checked={visible}
                                      onClick={() => {
                                        const next = new Set(hiddenRepos);
                                        if (visible) next.add(repo);
                                        else next.delete(repo);
                                        setHiddenRepos(next);
                                      }}
                                      className="flex w-full items-center gap-2 rounded-md px-2 py-1.5 text-left text-xs text-fg-secondary hover:bg-hover hover:text-fg"
                                    >
                                      <span className="min-w-0 flex-1 truncate">{repo}</span>
                                      {visible && <Check className="size-3.5 shrink-0 text-fg" aria-hidden="true" />}
                                    </button>
                                  );
                                })}
                            </div>
                          </div>
                        )}
                      </div>
                    )}

                    <div className="my-1 border-t border-line-subtle" />

                    {/* Labels submenu */}
                    <div className="relative" onMouseEnter={() => openSubmenu('labels')}>
                      <button
                        type="button"
                        onClick={() => openSubmenu('labels')}
                        className={`flex w-full items-center gap-2 rounded-md px-2 py-1.5 text-left transition-colors ${
                          activeSubmenu === 'labels' ? 'bg-hover text-fg' : 'text-fg-secondary hover:bg-hover hover:text-fg'
                        }`}
                      >
                        <Tag className="size-3.5 text-fg-muted" aria-hidden="true" />
                        <span className="flex-1">Labels</span>
                        <span className="max-w-24 truncate text-fg-faint">
                          {selectedLabels.size === 0
                            ? 'Any'
                            : selectedLabels.size === 1
                              ? [...selectedLabels][0]
                              : `${selectedLabels.size} labels`}
                        </span>
                        <ChevronRight className="size-3 text-fg-faint" aria-hidden="true" />
                      </button>
                      {activeSubmenu === 'labels' && (
                        <div className="animate-pop-in absolute right-full top-0 z-40 mr-1 w-56 rounded-lg border border-line bg-surface p-1 shadow-[var(--shadow-pop)]">
                          <div className="mb-1 px-1 pt-0.5">
                            <input
                              type="search"
                              value={submenuQuery}
                              onChange={(e) => setSubmenuQuery(e.target.value)}
                              placeholder="Search labels…"
                              className="h-7 w-full rounded-md border border-line-subtle bg-input px-2 text-xs text-fg outline-none placeholder:text-fg-faint"
                            />
                          </div>
                          {selectedLabels.size > 0 && (
                            <button
                              type="button"
                              onClick={() => setSelectedLabels(new Set())}
                              className="mb-1 flex w-full items-center rounded-md px-2 py-1 text-left text-xs text-fg-muted hover:bg-hover hover:text-fg"
                            >
                              Clear labels
                            </button>
                          )}
                          <div className="max-h-56 overflow-y-auto">
                            {allLabels.length === 0 ? (
                              <p className="px-2 py-2 text-xs text-fg-faint">No labels found.</p>
                            ) : (
                              allLabels
                                .filter((l) => !submenuQuery || l.name.toLowerCase().includes(submenuQuery.toLowerCase()))
                                .map((label) => {
                                  const checked = selectedLabels.has(label.name);
                                  const dotColor = label.color && /^#[0-9a-f]{6}$/i.test(label.color) ? label.color : null;
                                  return (
                                    <button
                                      key={label.name}
                                      type="button"
                                      role="menuitemcheckbox"
                                      aria-checked={checked}
                                      onClick={() => {
                                        const next = new Set(selectedLabels);
                                        if (checked) next.delete(label.name);
                                        else next.add(label.name);
                                        setSelectedLabels(next);
                                      }}
                                      className="flex w-full items-center gap-2 rounded-md px-2 py-1.5 text-left text-xs text-fg-secondary hover:bg-hover hover:text-fg"
                                    >
                                      <span
                                        aria-hidden="true"
                                        className="size-2 shrink-0 rounded-full"
                                        style={{ backgroundColor: dotColor ?? 'var(--text-muted)' }}
                                      />
                                      <span className="min-w-0 flex-1 truncate">{label.name}</span>
                                      {checked && <Check className="size-3.5 shrink-0 text-fg" aria-hidden="true" />}
                                    </button>
                                  );
                                })
                            )}
                          </div>
                        </div>
                      )}
                    </div>

                    {/* Assignee submenu */}
                    <div className="relative" onMouseEnter={() => openSubmenu('assignee')}>
                      <button
                        type="button"
                        onClick={() => openSubmenu('assignee')}
                        className={`flex w-full items-center gap-2 rounded-md px-2 py-1.5 text-left transition-colors ${
                          activeSubmenu === 'assignee' ? 'bg-hover text-fg' : 'text-fg-secondary hover:bg-hover hover:text-fg'
                        }`}
                      >
                        <User className="size-3.5 text-fg-muted" aria-hidden="true" />
                        <span className="flex-1">Assignee</span>
                        <span className="max-w-24 truncate text-fg-faint">
                          {assigneeFilter === '__unassigned__' ? 'Unassigned' : assigneeFilter || 'Anyone'}
                        </span>
                        <ChevronRight className="size-3 text-fg-faint" aria-hidden="true" />
                      </button>
                      {activeSubmenu === 'assignee' && (
                        <div className="animate-pop-in absolute right-full top-0 z-40 mr-1 w-56 rounded-lg border border-line bg-surface p-1 shadow-[var(--shadow-pop)]">
                          <div className="mb-1 px-1 pt-0.5">
                            <input
                              type="search"
                              value={submenuQuery}
                              onChange={(e) => setSubmenuQuery(e.target.value)}
                              placeholder="Search assignees…"
                              className="h-7 w-full rounded-md border border-line-subtle bg-input px-2 text-xs text-fg outline-none placeholder:text-fg-faint"
                            />
                          </div>
                          <button
                            type="button"
                            role="menuitemradio"
                            aria-checked={assigneeFilter === ''}
                            onClick={() => setAssigneeFilter('')}
                            className="flex w-full items-center gap-2 rounded-md px-2 py-1.5 text-left text-xs text-fg-secondary hover:bg-hover hover:text-fg"
                          >
                            <span className="flex-1">Anyone</span>
                            {assigneeFilter === '' && <Check className="size-3.5 text-fg" aria-hidden="true" />}
                          </button>
                          <button
                            type="button"
                            role="menuitemradio"
                            aria-checked={assigneeFilter === '__unassigned__'}
                            onClick={() => setAssigneeFilter('__unassigned__')}
                            className="flex w-full items-center gap-2 rounded-md px-2 py-1.5 text-left text-xs text-fg-secondary hover:bg-hover hover:text-fg"
                          >
                            <span className="flex-1">Unassigned</span>
                            {assigneeFilter === '__unassigned__' && <Check className="size-3.5 text-fg" aria-hidden="true" />}
                          </button>
                          {allAssignees.length > 0 && <div className="my-1 border-t border-line-subtle" />}
                          <div className="max-h-56 overflow-y-auto">
                            {allAssignees
                              .filter((a) => !submenuQuery || a.login.toLowerCase().includes(submenuQuery.toLowerCase()))
                              .map((actor) => {
                                const active = assigneeFilter === actor.login;
                                return (
                                  <button
                                    key={actor.login}
                                    type="button"
                                    role="menuitemradio"
                                    aria-checked={active}
                                    onClick={() => setAssigneeFilter(actor.login)}
                                    className="flex w-full items-center gap-2 rounded-md px-2 py-1.5 text-left text-xs text-fg-secondary hover:bg-hover hover:text-fg"
                                  >
                                    <ActorAvatar actor={actor} size="size-4" />
                                    <span className="min-w-0 flex-1 truncate">{actor.login}</span>
                                    {active && <Check className="size-3.5 shrink-0 text-fg" aria-hidden="true" />}
                                  </button>
                                );
                              })}
                          </div>
                        </div>
                      )}
                    </div>

                    {/* Author submenu */}
                    <div className="relative" onMouseEnter={() => openSubmenu('author')}>
                      <button
                        type="button"
                        onClick={() => openSubmenu('author')}
                        className={`flex w-full items-center gap-2 rounded-md px-2 py-1.5 text-left transition-colors ${
                          activeSubmenu === 'author' ? 'bg-hover text-fg' : 'text-fg-secondary hover:bg-hover hover:text-fg'
                        }`}
                      >
                        <Users className="size-3.5 text-fg-muted" aria-hidden="true" />
                        <span className="flex-1">Author</span>
                        <span className="max-w-24 truncate text-fg-faint">{authorFilter || 'Anyone'}</span>
                        <ChevronRight className="size-3 text-fg-faint" aria-hidden="true" />
                      </button>
                      {activeSubmenu === 'author' && (
                        <div className="animate-pop-in absolute right-full top-0 z-40 mr-1 w-56 rounded-lg border border-line bg-surface p-1 shadow-[var(--shadow-pop)]">
                          <div className="mb-1 px-1 pt-0.5">
                            <input
                              type="search"
                              value={submenuQuery}
                              onChange={(e) => setSubmenuQuery(e.target.value)}
                              placeholder="Search authors…"
                              className="h-7 w-full rounded-md border border-line-subtle bg-input px-2 text-xs text-fg outline-none placeholder:text-fg-faint"
                            />
                          </div>
                          <button
                            type="button"
                            role="menuitemradio"
                            aria-checked={authorFilter === ''}
                            onClick={() => setAuthorFilter('')}
                            className="flex w-full items-center gap-2 rounded-md px-2 py-1.5 text-left text-xs text-fg-secondary hover:bg-hover hover:text-fg"
                          >
                            <span className="flex-1">Anyone</span>
                            {authorFilter === '' && <Check className="size-3.5 text-fg" aria-hidden="true" />}
                          </button>
                          {allAuthors.length > 0 && <div className="my-1 border-t border-line-subtle" />}
                          <div className="max-h-56 overflow-y-auto">
                            {allAuthors
                              .filter((a) => !submenuQuery || a.login.toLowerCase().includes(submenuQuery.toLowerCase()))
                              .map((actor) => {
                                const active = authorFilter === actor.login;
                                return (
                                  <button
                                    key={actor.login}
                                    type="button"
                                    role="menuitemradio"
                                    aria-checked={active}
                                    onClick={() => setAuthorFilter(actor.login)}
                                    className="flex w-full items-center gap-2 rounded-md px-2 py-1.5 text-left text-xs text-fg-secondary hover:bg-hover hover:text-fg"
                                  >
                                    <ActorAvatar actor={actor} size="size-4" />
                                    <span className="min-w-0 flex-1 truncate">{actor.login}</span>
                                    {active && <Check className="size-3.5 shrink-0 text-fg" aria-hidden="true" />}
                                  </button>
                                );
                              })}
                          </div>
                        </div>
                      )}
                    </div>

                    {activeFilterCount > 0 && (
                      <>
                        <div className="my-1 border-t border-line-subtle" />
                        <button
                          type="button"
                          onClick={() => {
                            setState('open');
                            setHiddenRepos(new Set());
                            setSelectedLabels(new Set());
                            setAssigneeFilter('');
                            setAuthorFilter('');
                          }}
                          className="flex w-full items-center justify-center rounded-md px-2 py-1.5 text-xs font-medium text-fg-muted hover:bg-hover hover:text-fg"
                        >
                          Reset filters
                        </button>
                      </>
                    )}
                  </div>
                )}
              </div>

              {/* T3 Code SavedViewsMenu (with Save/Rename modal dialog) */}
              <div className="relative">
                <button
                  type="button"
                  aria-label="Saved issue views"
                  title={selectedView?.name ?? 'Saved issue views'}
                  aria-haspopup="menu"
                  aria-expanded={openMenu === 'views'}
                  onClick={() => {
                    setOpenMenu((m) => (m === 'views' ? null : 'views'));
                    setActiveSubmenu(null);
                  }}
                  className="inline-flex h-8 items-center gap-1.5 rounded-lg border border-line-subtle bg-transparent px-2.5 text-xs font-medium text-fg-secondary transition-colors hover:bg-hover hover:text-fg"
                >
                  <Bookmark className="size-3.5 text-fg-muted" aria-hidden="true" />
                  <span className="max-w-36 truncate">{selectedView?.name ?? 'Views'}</span>
                  {viewModified && <span aria-label="Modified view">*</span>}
                  <ChevronDown className="size-3 shrink-0 text-fg-faint" aria-hidden="true" />
                </button>
                {openMenu === 'views' && (
                  <div
                    role="menu"
                    className="animate-pop-in absolute right-0 top-full z-30 mt-1.5 w-56 rounded-lg border border-line bg-surface p-1 text-xs shadow-[var(--shadow-pop)]"
                  >
                    {savedViews.map((view) => {
                      const isActive = selectedView?.id === view.id && !viewModified;
                      return (
                        <button
                          key={view.id}
                          type="button"
                          role="menuitem"
                          onClick={() => {
                            setSelectedViewId(view.id);
                            applyPreferences(view.preferences);
                            setOpenMenu(null);
                          }}
                          className={`flex w-full items-center gap-2 rounded-md px-2 py-1.5 text-left transition-colors ${
                            isActive ? 'bg-active text-fg' : 'text-fg-secondary hover:bg-hover hover:text-fg'
                          }`}
                        >
                          {isActive ? (
                            <Check className="size-3.5 shrink-0 text-fg" aria-hidden="true" />
                          ) : (
                            <Bookmark className="size-3.5 shrink-0 text-fg-muted" aria-hidden="true" />
                          )}
                          <span className="min-w-0 flex-1 truncate">{view.name}</span>
                        </button>
                      );
                    })}
                    {savedViews.length > 0 && <div className="my-1 border-t border-line-subtle" />}
                    <button
                      type="button"
                      role="menuitem"
                      onClick={() => {
                        setOpenMenu(null);
                        setViewEditor({ name: '' });
                      }}
                      className="flex w-full items-center gap-2 rounded-md px-2 py-1.5 text-left text-fg-secondary hover:bg-hover hover:text-fg"
                    >
                      <Plus className="size-3.5 shrink-0 text-fg-muted" aria-hidden="true" />
                      <span>Save current view…</span>
                    </button>
                    {selectedView && (
                      <>
                        {viewModified && (
                          <button
                            type="button"
                            role="menuitem"
                            onClick={() => {
                              const next = savedViews.map((v) =>
                                v.id === selectedView.id ? { ...v, preferences: currentPreferences } : v,
                              );
                              setSavedViews(next);
                              saveSavedViews(next);
                              setOpenMenu(null);
                            }}
                            className="flex w-full items-center gap-2 rounded-md px-2 py-1.5 text-left text-fg-secondary hover:bg-hover hover:text-fg"
                          >
                            <span>Update saved view</span>
                          </button>
                        )}
                        <button
                          type="button"
                          role="menuitem"
                          onClick={() => {
                            setOpenMenu(null);
                            setViewEditor({ id: selectedView.id, name: selectedView.name });
                          }}
                          className="flex w-full items-center gap-2 rounded-md px-2 py-1.5 text-left text-fg-secondary hover:bg-hover hover:text-fg"
                        >
                          <span>Rename view…</span>
                        </button>
                        <button
                          type="button"
                          role="menuitem"
                          onClick={() => {
                            const next = savedViews.filter((v) => v.id !== selectedView.id);
                            setSavedViews(next);
                            saveSavedViews(next);
                            setSelectedViewId(null);
                            setOpenMenu(null);
                          }}
                          className="flex w-full items-center gap-2 rounded-md px-2 py-1.5 text-left text-block hover:bg-hover"
                        >
                          <span>Delete view</span>
                        </button>
                      </>
                    )}
                  </div>
                )}
              </div>

              {/* Remote / Tracker filter menu (matching T3 Code) */}
              {hostOptions.length > 1 && (
                <div className="relative">
                  {(() => {
                    const selectedHost = hostOptions.find((h) => h.host === hostFilter);
                    return (
                      <button
                        type="button"
                        aria-label="Filter by remote"
                        aria-haspopup="menu"
                        aria-expanded={openMenu === 'host'}
                        onClick={() => {
                          setOpenMenu((m) => (m === 'host' ? null : 'host'));
                          setActiveSubmenu(null);
                        }}
                        className={`inline-flex h-8 items-center gap-1.5 rounded-lg border px-2.5 text-xs font-medium transition-colors ${
                          selectedHost
                            ? 'border-line bg-active text-fg'
                            : 'border-line-subtle bg-transparent text-fg-secondary hover:bg-hover hover:text-fg'
                        }`}
                      >
                        {selectedHost ? (
                          <TrackerIcon tracker={selectedHost.tracker} className="size-3.5" />
                        ) : (
                          <Plug2 className="size-3.5 text-fg-muted" aria-hidden="true" />
                        )}
                        <span className="max-w-36 truncate">
                          {selectedHost
                            ? `${selectedHost.tracker === 'gitlab' ? 'GitLab' : 'GitHub'} (${selectedHost.host})`
                            : 'All'}
                        </span>
                      </button>
                    );
                  })()}
                  {openMenu === 'host' && (
                    <div
                      role="menu"
                      className="animate-pop-in absolute right-0 top-full z-30 mt-1.5 w-64 rounded-lg border border-line bg-surface p-1 shadow-[var(--shadow-pop)]"
                    >
                      <button
                        type="button"
                        role="menuitemradio"
                        aria-checked={hostFilter === ''}
                        onClick={() => {
                          setHostFilter('');
                          setOpenMenu(null);
                        }}
                        className={`flex w-full items-center gap-2 rounded-md px-2 py-1.5 text-left text-xs transition-colors ${
                          hostFilter === '' ? 'bg-active text-fg' : 'text-fg-secondary hover:bg-hover hover:text-fg'
                        }`}
                      >
                        <Plug2 className="size-3.5 text-fg-muted" aria-hidden="true" />
                        <span className="flex-1">All</span>
                        {hostFilter === '' && <Check className="size-3.5 text-fg" aria-hidden="true" />}
                      </button>
                      {hostOptions.map((opt) => {
                        const active = hostFilter === opt.host;
                        const providerName = opt.tracker === 'gitlab' ? 'GitLab' : 'GitHub';
                        return (
                          <button
                            key={opt.host}
                            type="button"
                            role="menuitemradio"
                            aria-checked={active}
                            onClick={() => {
                              setHostFilter(opt.host);
                              setOpenMenu(null);
                            }}
                            className={`flex w-full items-center gap-2 rounded-md px-2 py-1.5 text-left text-xs transition-colors ${
                              active ? 'bg-active text-fg' : 'text-fg-secondary hover:bg-hover hover:text-fg'
                            }`}
                          >
                            <TrackerIcon tracker={opt.tracker} className="size-3.5" />
                            <span className="min-w-0 flex-1 truncate">
                              {providerName} ({opt.host})
                            </span>
                            {active && <Check className="size-3.5 shrink-0 text-fg" aria-hidden="true" />}
                          </button>
                        );
                      })}
                    </div>
                  )}
                </div>
              )}

              {/* Outlined icon-only Refresh button (matching T3 Code) */}
              <button
                type="button"
                aria-label="Refresh issues"
                aria-busy={loading}
                title="Refresh issues"
                onClick={handleRefresh}
                className={`grid size-8 shrink-0 place-items-center rounded-lg border border-line-subtle text-fg-muted transition-colors hover:bg-hover hover:text-fg ${
                  loading ? 'pointer-events-none opacity-60' : ''
                }`}
              >
                <RefreshCw className={`size-3.5 ${loading ? 'animate-spin' : ''}`} aria-hidden="true" />
              </button>
            </div>

            {/* Active filter chips */}
            {(activeFilterCount > 0 || hostFilter) && (
              <div className="flex flex-wrap items-center gap-1.5 text-xs">
                {state !== 'open' && (
                  <button
                    type="button"
                    onClick={() => setState('open')}
                    className="inline-flex items-center gap-1 rounded-md border border-line-subtle bg-input/60 px-2 py-0.5 text-fg-secondary hover:bg-hover hover:text-fg"
                  >
                    <span className="capitalize">{state}</span>
                    <X className="size-3 text-fg-faint" />
                  </button>
                )}
                {hiddenRepos.size > 0 && (
                  <button
                    type="button"
                    onClick={() => setHiddenRepos(new Set())}
                    className="inline-flex items-center gap-1 rounded-md border border-line-subtle bg-input/60 px-2 py-0.5 text-fg-secondary hover:bg-hover hover:text-fg"
                  >
                    <span>{hiddenRepos.size} {hiddenRepos.size === 1 ? 'project' : 'projects'} hidden</span>
                    <X className="size-3 text-fg-faint" />
                  </button>
                )}
                {hostFilter && (
                  <button
                    type="button"
                    onClick={() => setHostFilter('')}
                    className="inline-flex items-center gap-1 rounded-md border border-line-subtle bg-input/60 px-2 py-0.5 text-fg-secondary hover:bg-hover hover:text-fg"
                  >
                    <span>{hostFilter}</span>
                    <X className="size-3 text-fg-faint" />
                  </button>
                )}
                {[...selectedLabels].map((label) => (
                  <button
                    key={label}
                    type="button"
                    onClick={() => {
                      const next = new Set(selectedLabels);
                      next.delete(label);
                      setSelectedLabels(next);
                    }}
                    className="inline-flex items-center gap-1 rounded-md border border-line-subtle bg-input/60 px-2 py-0.5 text-fg-secondary hover:bg-hover hover:text-fg"
                  >
                    <span>label: {label}</span>
                    <X className="size-3 text-fg-faint" />
                  </button>
                ))}
                {assigneeFilter && (
                  <button
                    type="button"
                    onClick={() => setAssigneeFilter('')}
                    className="inline-flex items-center gap-1 rounded-md border border-line-subtle bg-input/60 px-2 py-0.5 text-fg-secondary hover:bg-hover hover:text-fg"
                  >
                    <span>assignee: {assigneeFilter === '__unassigned__' ? 'unassigned' : assigneeFilter}</span>
                    <X className="size-3 text-fg-faint" />
                  </button>
                )}
                {authorFilter && (
                  <button
                    type="button"
                    onClick={() => setAuthorFilter('')}
                    className="inline-flex items-center gap-1 rounded-md border border-line-subtle bg-input/60 px-2 py-0.5 text-fg-secondary hover:bg-hover hover:text-fg"
                  >
                    <span>author: {authorFilter}</span>
                    <X className="size-3 text-fg-faint" />
                  </button>
                )}
              </div>
            )}

            {/* Body */}
            {error && (
              <div role="alert" className="flex items-center justify-between gap-3 rounded-lg border border-block/30 bg-[var(--status-block-bg)] px-3 py-2 text-xs text-block">
                <span>{error}</span>
                <button
                  type="button"
                  onClick={handleRefresh}
                  className="rounded-md border border-line bg-surface px-2.5 py-1 text-xs font-medium text-fg hover:bg-hover"
                >
                  Retry
                </button>
              </div>
            )}

            {loading && !data ? (
              <div role="status" className="space-y-1.5 py-2">
                {[0, 1, 2, 3, 4].map((n) => (
                  <div key={n} className="h-14 animate-pulse rounded-md bg-input/40" />
                ))}
              </div>
            ) : everyRepoHidden ? (
              <div className="flex flex-col items-center justify-center gap-3 py-20 text-center">
                <CircleDot className="size-6 text-fg-faint" aria-hidden="true" />
                <p className="text-sm font-medium text-fg">Every project is hidden</p>
                <button
                  type="button"
                  onClick={() => setHiddenRepos(new Set())}
                  className="rounded-md border border-line bg-surface px-3 py-1.5 text-xs font-medium text-fg hover:bg-hover"
                >
                  Show all projects
                </button>
              </div>
            ) : groupedByTracker.length === 0 ? (
              <div className="flex flex-col items-center justify-center gap-2 py-20 text-center">
                <CircleDot className="size-6 text-fg-faint" aria-hidden="true" />
                <p className="text-sm font-medium text-fg">No trackers to read</p>
                <p className="max-w-sm text-xs text-fg-muted">
                  Add a repository with a GitHub or GitLab remote in Coordinator Config to browse issues.
                </p>
              </div>
            ) : (
              <div className="flex min-w-0 flex-col gap-6">
                {groupedByTracker.map((group) => {
                  const providerName = group.tracker === 'gitlab' ? 'GitLab' : 'GitHub';
                  return (
                    <section key={group.key} className="flex min-w-0 flex-col gap-1">
                      <h2 className="flex min-w-0 items-center gap-1.5 whitespace-nowrap px-3 text-xs font-medium text-fg-muted">
                        <TrackerIcon tracker={group.tracker} />
                        <span className="shrink-0">{providerName}</span>
                        <span className="min-w-0 truncate font-normal text-fg-faint">
                          {group.host !== 'github.com' && group.host !== 'gitlab.com' ? `· ${group.host} ` : ''}
                          · {group.repoCount} {group.repoCount === 1 ? 'project' : 'projects'}
                        </span>
                      </h2>

                      {group.errors.map((err) => (
                        <p key={err.repo} className="px-3 text-xs text-block">
                          {err.repo}: {err.message}
                        </p>
                      ))}

                      {group.rows.length === 0 && group.errors.length === 0 ? (
                        <p className="px-3 py-1 text-sm text-fg-muted">
                          {query.trim() ? 'Nothing matches that.' : 'No issues under these filters.'}
                        </p>
                      ) : (
                        <div className="flex min-w-0 flex-col">
                          {group.rows.map((row) => {
                            const isSelected = panelOpen && selected !== null && issueKey(selected) === issueKey(row);
                            const linked = runsByIssue.get(issueKey(row)) ?? [];
                            const latestRun = linked[0];
                            return (
                              <div
                                key={issueKey(row)}
                                className={`flex min-w-0 items-center rounded-md ${
                                  isSelected ? 'bg-active' : 'hover:bg-hover/60'
                                }`}
                              >
                                <button
                                  type="button"
                                  aria-current={isSelected ? 'true' : undefined}
                                  onClick={() => selectIssue(row)}
                                  className="flex min-w-0 flex-1 cursor-pointer items-center gap-2.5 rounded-md px-3 py-2.5 text-left focus-visible:outline-none focus-visible:ring-1 focus-visible:ring-inset focus-visible:ring-line-strong"
                                >
                                  <IssueStateGlyph state={row.state} />
                                  <span className="min-w-0 flex-1">
                                    <span className="flex min-w-0 items-center gap-1.5">
                                      <span className="tnum shrink-0 font-mono text-xs text-fg-muted">
                                        {row.display_key}
                                      </span>
                                      <span className="min-w-0 flex-1 truncate text-sm text-fg" title={row.title}>
                                        {row.title}
                                      </span>
                                      <span className="ml-auto flex shrink-0 items-center gap-2 text-[11px] text-fg-faint">
                                        {row.assignees.length > 0 && (
                                          <span className="flex items-center -space-x-1">
                                            {row.assignees.slice(0, 3).map((a) => (
                                              <ActorAvatar key={a.login} actor={a} />
                                            ))}
                                          </span>
                                        )}
                                        <span className="tnum">
                                          {formatRelativeTime(row.updated_at).replace(' ago', '').replace('just now', 'now')}
                                        </span>
                                      </span>
                                    </span>
                                    <span className="mt-1.5 flex min-w-0 items-center gap-2 text-xs text-fg-muted">
                                      {row.author && (
                                        <span className="inline-flex min-w-0 max-w-36 shrink-0 items-center gap-1">
                                          <ActorAvatar actor={row.author} size="size-3.5" />
                                          <span className="truncate">{row.author.login}</span>
                                        </span>
                                      )}
                                      {row.scope && <span className="min-w-0 truncate text-fg-faint">{row.scope}</span>}
                                      {row.comment_count > 0 && (
                                        <span className="tnum inline-flex shrink-0 items-center gap-0.5 text-[11px] text-fg-muted">
                                          <MessageSquare className="size-3" aria-hidden="true" />
                                          {row.comment_count}
                                        </span>
                                      )}
                                      {row.labels.length > 0 && (
                                        <span className="hidden min-w-0 items-center gap-1 overflow-hidden sm:flex">
                                          {row.labels.slice(0, 3).map((label) => (
                                            <LabelChip key={label.name} label={label} />
                                          ))}
                                          {row.labels.length > 3 && (
                                            <span className="shrink-0 text-[10.5px] text-fg-faint">
                                              +{row.labels.length - 3}
                                            </span>
                                          )}
                                        </span>
                                      )}
                                      {latestRun && (
                                        <span className="ml-auto flex shrink-0 items-center">
                                          <RunStatusChip runs={linked} />
                                        </span>
                                      )}
                                    </span>
                                  </span>
                                </button>
                              </div>
                            );
                          })}
                        </div>
                      )}
                    </section>
                  );
                })}
              </div>
            )}
          </div>
        </div>
      </div>

      {/* Right-hand Issue Detail Panel (resizable T3 Code RightPanelSurface style) */}
      {activeIssue && (() => {
        const externalHref = activeIssue.url ? safeUrl(activeIssue.url) : null;
        const providerLabel = activeIssue.tracker === 'gitlab' ? 'GitLab' : 'GitHub';

        const handleCopyIssueLink = () => {
          if (!externalHref) return;
          void navigator.clipboard?.writeText(externalHref).then(() => {
            setCopiedLink(true);
            window.setTimeout(() => setCopiedLink(false), 1500);
          });
        };

        return (
          <ResizablePane
            pane="issueDetail"
            label="Issue details"
            className="flex max-w-[70vw] shrink-0 flex-col border-l border-line-subtle bg-canvas"
          >
            {/* Minimal T3 Code Header: state glyph + #number */}
            <div className="flex h-[var(--topbar-height)] shrink-0 items-center justify-between gap-2 border-b border-line-subtle px-5">
              <div className="flex min-w-0 items-center gap-2 text-xs font-medium text-fg">
                <IssueStateGlyph state={activeIssue.state} />
                <span className="tnum font-mono">{activeIssue.display_key}</span>
              </div>
            </div>

            <div className="flex-1 overflow-y-auto px-6 py-5">
              {/* Repo link + right action bar */}
              <div className="flex items-center justify-between gap-3">
                {externalHref ? (
                  <a
                    href={externalHref}
                    target="_blank"
                    rel="noopener noreferrer"
                    className="inline-flex min-w-0 items-center gap-1.5 text-xs text-fg-muted transition-colors hover:text-fg"
                    title={`Open on ${providerLabel}`}
                  >
                    <span className="truncate">{activeIssue.scope}</span>
                    <span className="tnum shrink-0 text-fg-faint">{activeIssue.display_key}</span>
                    <ExternalLink className="size-3 shrink-0 text-fg-faint" aria-hidden="true" />
                  </a>
                ) : (
                  <span className="inline-flex min-w-0 items-center gap-1.5 text-xs text-fg-muted">
                    <span className="truncate">{activeIssue.scope}</span>
                    <span className="tnum shrink-0 text-fg-faint">{activeIssue.display_key}</span>
                  </span>
                )}

                <div className="flex shrink-0 items-center gap-1">
                  <button
                    type="button"
                    onClick={() =>
                      onRunIssue({
                        repo: activeIssue.repo,
                        issue: activeIssue.number,
                        blueprint: inferBlueprint(activeIssue),
                        task: `Resolve ${activeIssue.display_key}: ${activeIssue.title}`,
                      })
                    }
                    className="inline-flex h-7 items-center gap-1.5 rounded-full border border-line bg-input/40 px-2.5 text-xs font-medium text-fg-secondary transition-colors hover:bg-hover hover:text-fg"
                  >
                    <Play className="size-3" aria-hidden="true" />
                    <span>Run</span>
                  </button>
                  {externalHref && (
                    <button
                      type="button"
                      onClick={handleCopyIssueLink}
                      aria-label="Copy issue link"
                      title={copiedLink ? 'Copied' : 'Copy link'}
                      className="grid size-7 place-items-center rounded-md text-fg-muted transition-colors hover:bg-hover hover:text-fg"
                    >
                      {copiedLink ? (
                        <Check className="size-3.5 text-pass" aria-hidden="true" />
                      ) : (
                        <Link2 className="size-3.5" aria-hidden="true" />
                      )}
                    </button>
                  )}
                  <button
                    type="button"
                    onClick={() => {
                      handleRefresh();
                      setDetailRefreshTick((t) => t + 1);
                    }}
                    aria-label="Refresh issue"
                    title="Refresh issue"
                    className="grid size-7 place-items-center rounded-md text-fg-muted transition-colors hover:bg-hover hover:text-fg"
                  >
                    <RefreshCw
                      className={`size-3.5 ${detailLoading ? 'animate-spin' : ''}`}
                      aria-hidden="true"
                    />
                  </button>
                </div>
              </div>

              {/* Title */}
              <h2 className="mt-3 text-[17px] font-semibold leading-snug tracking-[-0.01em] text-fg">
                {activeIssue.title}
              </h2>

              {/* Author + opened time */}
              <div className="mt-2.5 flex items-center gap-1.5 text-xs text-fg-muted">
                {activeIssue.author && (
                  <>
                    <ActorAvatar actor={activeIssue.author} size="size-4" />
                    <span className="font-medium text-fg">{activeIssue.author.login}</span>
                    <span className="text-fg-faint">·</span>
                  </>
                )}
                <span>opened {formatRelativeTime(activeIssue.created_at)}</span>
              </div>

              {/* Labels & Assignees metadata rows */}
              <dl className="mt-5 space-y-2.5 text-xs">
                <div className="flex items-start gap-2">
                  <dt className="flex w-24 shrink-0 items-center gap-2 pt-0.5 text-fg-muted">
                    <Tag className="size-3.5 text-fg-faint" aria-hidden="true" />
                    <span>Labels</span>
                  </dt>
                  <dd className="flex min-w-0 flex-1 flex-wrap items-center gap-1.5 pt-0.5">
                    {activeIssue.labels.length > 0 ? (
                      activeIssue.labels.map((label) => (
                        <LabelChip key={label.name} label={label} size="default" />
                      ))
                    ) : (
                      <span className="text-fg-faint">None</span>
                    )}
                  </dd>
                </div>
                <div className="flex items-start gap-2">
                  <dt className="flex w-24 shrink-0 items-center gap-2 pt-0.5 text-fg-muted">
                    <Users className="size-3.5 text-fg-faint" aria-hidden="true" />
                    <span>Assignees</span>
                  </dt>
                  <dd className="flex min-w-0 flex-1 flex-wrap items-center gap-1.5 pt-0.5">
                    {activeIssue.assignees.length > 0 ? (
                      activeIssue.assignees.map((a) => (
                        <span
                          key={a.login}
                          className="inline-flex items-center gap-1.5 text-fg-secondary"
                        >
                          <ActorAvatar actor={a} size="size-4" />
                          <span>{a.login}</span>
                        </span>
                      ))
                    ) : (
                      <span className="text-fg-faint">None</span>
                    )}
                  </dd>
                </div>
              </dl>

              {/* Collapsible Description */}
              <div className="mt-6">
                <button
                  type="button"
                  onClick={() => setDescriptionOpen((v) => !v)}
                  className="inline-flex items-center gap-1 text-xs font-medium text-fg-muted transition-colors hover:text-fg"
                >
                  <span>Description</span>
                  <ChevronDown
                    className={`size-3.5 transition-transform ${descriptionOpen ? '' : '-rotate-90'}`}
                    aria-hidden="true"
                  />
                </button>

                {descriptionOpen && (
                  <div className="mt-3">
                    {detailLoading && !detail ? (
                      <div className="space-y-2.5">
                        <div className="h-4 w-1/3 animate-pulse rounded bg-input/60" />
                        <div className="h-3.5 w-full animate-pulse rounded bg-input/60" />
                        <div className="h-3.5 w-5/6 animate-pulse rounded bg-input/60" />
                      </div>
                    ) : detailError ? (
                      <p className="text-xs text-block">{detailError}</p>
                    ) : (detail?.body ?? activeIssue.body)?.trim() ? (
                      <MarkdownBody text={(detail?.body ?? activeIssue.body) as string} />
                    ) : (
                      <p className="text-xs italic text-fg-faint">No description provided.</p>
                    )}
                  </div>
                )}
              </div>

              {/* Linked Factory Runs (matching T3 Code "Linked pull requests ⌄" section) */}
              {activeLinkedRuns.length > 0 && (
                <div className="mt-6 border-t border-line-subtle pt-4">
                  <button
                    type="button"
                    onClick={() => setRunsOpen((v) => !v)}
                    className="inline-flex items-center gap-1 text-xs font-medium text-fg-muted transition-colors hover:text-fg"
                  >
                    <span>Linked runs</span>
                    <span className="tnum text-fg-faint">({activeLinkedRuns.length})</span>
                    <ChevronDown
                      className={`size-3.5 transition-transform ${runsOpen ? '' : '-rotate-90'}`}
                      aria-hidden="true"
                    />
                  </button>
                  {runsOpen && (
                    <div className="-mx-2 mt-2 flex flex-col">
                      {activeLinkedRuns.map((run) => {
                        const meta = statusMeta(run.status);
                        const rel = formatRelativeTime(run.updated_at ?? run.created_at);
                        const compactRel = rel === 'just now' ? 'now' : rel.replace(' ago', '');
                        return (
                          <button
                            key={run.run_id}
                            type="button"
                            onClick={() => onSelectRun(run.run_id)}
                            className="flex h-8 items-center gap-2 rounded-md px-2 text-left text-xs text-fg-secondary transition-colors hover:bg-hover hover:text-fg"
                          >
                            <RunAvatar run={run} ringClass="ring-canvas" />
                            <span className="min-w-0 flex-1 truncate text-[12.5px] text-fg">
                              {run.task?.trim().split('\n')[0] || run.branch || run.run_id}
                            </span>
                            <span className="shrink-0 text-[11px] text-fg-faint">
                              {meta.label}
                            </span>
                            <span className="text-fg-faint">·</span>
                            <span className="tnum shrink-0 text-[11px] text-fg-faint">
                              {compactRel}
                            </span>
                          </button>
                        );
                      })}
                    </div>
                  )}
                </div>
              )}

              {/* Activity section (matching T3 Code "Activity (N) ⌄" ordered chronologically) */}
              {(() => {
                const comments = detail?.comments ?? [];
                const forgeEvents = detail?.events ?? [];
                const hasForgeClosedEvent = forgeEvents.some((e) => e.kind === 'closed');
                type ActivityItem =
                  | { kind: 'opened'; key: string; ts: number; order: number }
                  | { kind: 'comment'; key: string; ts: number; order: number; comment: (typeof comments)[number] }
                  | { kind: 'event'; key: string; ts: number; order: number; event: (typeof forgeEvents)[number] }
                  | { kind: 'run'; key: string; ts: number; order: number; run: RunSummary }
                  | { kind: 'closed'; key: string; ts: number; order: number };

                const items: ActivityItem[] = [];
                if (activeIssue.author) {
                  items.push({
                    kind: 'opened',
                    key: 'opened',
                    ts: parseTimestampMs(activeIssue.created_at) ?? 0,
                    order: 0,
                  });
                }
                for (const comment of comments) {
                  items.push({
                    kind: 'comment',
                    key: `comment:${comment.id}`,
                    ts: parseTimestampMs(comment.created_at) ?? 0,
                    order: 1,
                    comment,
                  });
                }
                for (const event of forgeEvents) {
                  items.push({
                    kind: 'event',
                    key: `event:${event.id}`,
                    ts: parseTimestampMs(event.created_at) ?? 0,
                    order: event.kind === 'closed' ? 2 : 1,
                    event,
                  });
                }
                for (const run of activeLinkedRuns) {
                  items.push({
                    kind: 'run',
                    key: `run:${run.run_id}`,
                    ts: parseTimestampMs(run.created_at ?? run.updated_at) ?? 0,
                    order: 1,
                    run,
                  });
                }
                if (activeIssue.state === 'closed' && !hasForgeClosedEvent) {
                  items.push({
                    kind: 'closed',
                    key: 'closed',
                    ts: parseTimestampMs(activeIssue.updated_at) ?? Number.MAX_SAFE_INTEGER,
                    order: 2,
                  });
                }
                items.sort((a, b) => a.ts - b.ts || a.order - b.order);

                const activityCount = items.length;
                return (
                  <div className="mt-6 border-t border-line-subtle pt-4">
                    <button
                      type="button"
                      onClick={() => setActivityOpen((v) => !v)}
                      className="inline-flex items-center gap-1 text-xs font-medium text-fg-muted transition-colors hover:text-fg"
                    >
                      <span>Activity</span>
                      <span className="tnum text-fg-faint">({activityCount})</span>
                      <ChevronDown
                        className={`size-3.5 transition-transform ${activityOpen ? '' : '-rotate-90'}`}
                        aria-hidden="true"
                      />
                    </button>

                    {activityOpen && (
                      <div className="mt-3 space-y-2.5 text-xs text-fg-muted">
                        {items.map((item) => {
                          if (item.kind === 'opened' && activeIssue.author) {
                            return (
                              <div key={item.key} className="flex items-center gap-2">
                                <ActorAvatar actor={activeIssue.author} size="size-4" />
                                <span className="font-medium text-fg">{activeIssue.author.login}</span>
                                <span>opened this</span>
                                <span className="text-fg-faint">·</span>
                                <span className="tnum text-fg-faint">
                                  {formatRelativeTime(activeIssue.created_at)}
                                </span>
                              </div>
                            );
                          }
                          if (item.kind === 'comment') {
                            const { comment } = item;
                            return (
                              <div
                                key={item.key}
                                className="rounded-lg border border-line-subtle bg-[#0a0a0a] p-4"
                              >
                                <div className="mb-2.5 flex items-center gap-1.5 text-xs text-fg-muted">
                                  {comment.author && <ActorAvatar actor={comment.author} size="size-4" />}
                                  <span className="font-medium text-fg">
                                    {comment.author ? comment.author.login : 'Comment'}
                                  </span>
                                  <span className="text-fg-faint">·</span>
                                  <span className="tnum text-fg-faint">
                                    {formatRelativeTime(comment.created_at)}
                                  </span>
                                </div>
                                <MarkdownBody text={comment.body} />
                              </div>
                            );
                          }
                          if (item.kind === 'event') {
                            const { event } = item;
                            const linkHref = event.link_url ? safeUrl(event.link_url) : null;
                            return (
                              <div key={item.key} className="flex flex-wrap items-center gap-1.5">
                                {event.actor ? (
                                  <>
                                    <ActorAvatar actor={event.actor} size="size-4" />
                                    <span className="font-medium text-fg">{event.actor.login}</span>
                                    <span className="text-fg-faint">·</span>
                                  </>
                                ) : event.kind === 'closed' ? (
                                  <IssueStateGlyph state="closed" />
                                ) : null}
                                <span>{event.text}</span>
                                {event.link_label &&
                                  (linkHref ? (
                                    <a
                                      href={linkHref}
                                      target="_blank"
                                      rel="noopener noreferrer"
                                      className="font-medium text-fg-secondary underline decoration-line-strong underline-offset-2 transition-colors hover:text-fg hover:decoration-fg"
                                    >
                                      {event.link_label}
                                    </a>
                                  ) : (
                                    <span className="font-medium text-fg-secondary">{event.link_label}</span>
                                  ))}
                                <span className="text-fg-faint">·</span>
                                <span className="tnum text-fg-faint">
                                  {formatRelativeTime(event.created_at)}
                                </span>
                              </div>
                            );
                          }
                          if (item.kind === 'run') {
                            const { run } = item;
                            const meta = statusMeta(run.status);
                            return (
                              <button
                                key={item.key}
                                type="button"
                                onClick={() => onSelectRun(run.run_id)}
                                className="flex w-full items-center gap-2 text-left transition-colors hover:text-fg"
                              >
                                <RunAvatar run={run} ringClass="ring-canvas" />
                                <span className="font-medium capitalize text-fg">{run.builder}</span>
                                <span className="truncate">
                                  ran {run.blueprint || 'pipeline'} ({meta.label})
                                </span>
                                <span className="text-fg-faint">·</span>
                                <span className="tnum shrink-0 text-fg-faint">
                                  {formatRelativeTime(run.created_at ?? run.updated_at)}
                                </span>
                              </button>
                            );
                          }
                          if (item.kind === 'closed') {
                            return (
                              <div key={item.key} className="flex items-center gap-2">
                                <IssueStateGlyph state="closed" />
                                <span>closed this</span>
                                <span className="text-fg-faint">·</span>
                                <span className="tnum text-fg-faint">
                                  {formatRelativeTime(activeIssue.updated_at)}
                                </span>
                              </div>
                            );
                          }
                          return null;
                        })}

                        {comments.length === 0 && activeIssue.comment_count > 0 && externalHref && (
                          <a
                            href={externalHref}
                            target="_blank"
                            rel="noopener noreferrer"
                            className="inline-flex items-center gap-1.5 text-xs text-fg-muted transition-colors hover:text-fg"
                          >
                            <MessageSquare className="size-3.5 text-fg-faint" aria-hidden="true" />
                            <span>
                              View {activeIssue.comment_count}{' '}
                              {activeIssue.comment_count === 1 ? 'comment' : 'comments'} on {providerLabel}
                            </span>
                            <ExternalLink className="size-3 text-fg-faint" aria-hidden="true" />
                          </a>
                        )}
                      </div>
                    )}
                  </div>
                );
              })()}
            </div>
          </ResizablePane>
        );
      })()}

      {/* Save / Rename View Modal Dialog (matching T3 Code SavedViewsMenu) */}
      {viewEditor && (
        <div
          role="dialog"
          aria-modal="true"
          aria-label={viewEditor.id ? 'Rename issue view' : 'Save issue view'}
          className="fixed inset-0 z-50 flex items-center justify-center bg-black/50 p-4 backdrop-blur-[2px]"
          onMouseDown={(e) => {
            if (e.target === e.currentTarget) setViewEditor(null);
          }}
        >
          <form
            onSubmit={(e) => {
              e.preventDefault();
              commitViewEditor();
            }}
            className="animate-pop-in w-full max-w-sm rounded-xl border border-line bg-surface shadow-[var(--shadow-pop)]"
          >
            <div className="border-b border-line-subtle px-5 py-4">
              <h2 className="text-sm font-semibold text-fg">
                {viewEditor.id ? 'Rename issue view' : 'Save issue view'}
              </h2>
              <p className="mt-0.5 text-xs text-fg-muted">
                {viewEditor.id
                  ? 'Update the name of this saved filter view.'
                  : 'Save the current search, filters, and sort order for quick access.'}
              </p>
            </div>
            <div className="space-y-2 px-5 py-4">
              <label className="block space-y-1.5">
                <span className="text-xs font-medium text-fg-secondary">View name</span>
                <input
                  ref={viewNameInputRef}
                  type="text"
                  value={viewEditor.name}
                  maxLength={60}
                  onChange={(e) => setViewEditor((prev) => (prev ? { ...prev, name: e.target.value } : null))}
                  placeholder="Issues Assigned to Me"
                  className="h-8 w-full rounded-md border border-line-subtle bg-input px-2.5 text-xs text-fg outline-none placeholder:text-fg-faint focus:border-line-strong"
                />
              </label>
              {viewNameError && viewEditor.name.length > 0 && (
                <p role="alert" className="text-[11.5px] text-block">
                  {viewNameError}
                </p>
              )}
            </div>
            <div className="flex items-center justify-end gap-2 border-t border-line-subtle px-5 py-3">
              <button
                type="button"
                onClick={() => setViewEditor(null)}
                className="h-7 rounded-md border border-line-subtle px-3 text-xs font-medium text-fg-secondary hover:bg-hover hover:text-fg"
              >
                Cancel
              </button>
              <button
                type="submit"
                disabled={Boolean(viewNameError)}
                className="h-7 rounded-md bg-fg px-3 text-xs font-medium text-canvas transition-opacity hover:opacity-90 disabled:opacity-40"
              >
                {viewEditor.id ? 'Rename' : 'Save view'}
              </button>
            </div>
          </form>
        </div>
      )}
    </div>
  );
}
