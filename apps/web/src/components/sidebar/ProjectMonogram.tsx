// Deterministic project monogram tile adapted from pingdotgg/t3code (MIT) ProjectMonogram.tsx & projectIdentity.ts.

const PROJECT_ICON_COLOR_CLASSES = [
  'text-gray-400 light:text-gray-600',
  'text-red-400 light:text-red-600',
  'text-orange-400 light:text-orange-600',
  'text-amber-400 light:text-amber-600',
  'text-yellow-400 light:text-yellow-600',
  'text-lime-400 light:text-lime-600',
  'text-green-400 light:text-green-600',
  'text-emerald-400 light:text-emerald-600',
  'text-teal-400 light:text-teal-600',
  'text-cyan-400 light:text-cyan-600',
  'text-sky-400 light:text-sky-600',
  'text-blue-400 light:text-blue-600',
  'text-indigo-400 light:text-indigo-600',
  'text-violet-400 light:text-violet-600',
  'text-purple-400 light:text-purple-600',
  'text-fuchsia-400 light:text-fuchsia-600',
  'text-pink-400 light:text-pink-600',
  'text-rose-400 light:text-rose-600',
] as const;

const monogramSegmenter =
  typeof Intl !== 'undefined' && typeof Intl.Segmenter === 'function'
    ? new Intl.Segmenter(undefined, { granularity: 'grapheme' })
    : null;

function segmentGraphemes(text: string): string[] {
  if (monogramSegmenter) {
    return Array.from(monogramSegmenter.segment(text), (segment) => segment.segment);
  }
  return [...text];
}

function normalizeProjectName(projectName: string): string {
  return projectName.normalize('NFKC').trim();
}

export function deriveProjectMonogram(projectName: string): string {
  const cleaned = normalizeProjectName(projectName);
  if (!cleaned) return 'PR';
  const words = cleaned.split(/[-_./\s]+/).filter(Boolean);
  if (words.length >= 2) {
    const first = segmentGraphemes(words[0])[0] ?? '';
    const second = segmentGraphemes(words[1])[0] ?? '';
    return `${first}${second}`.toUpperCase();
  }
  const single = words[0] ?? cleaned;
  const chars = segmentGraphemes(single);
  return (chars.slice(0, 2).join('') || 'PR').toUpperCase();
}

export function deriveProjectColorClass(projectName: string): string {
  const seed = normalizeProjectName(projectName).toLocaleLowerCase('en-US') || 'project';
  let index = 0;
  for (const glyph of seed) {
    index = (index * 31 + (glyph.codePointAt(0) ?? 0)) % PROJECT_ICON_COLOR_CLASSES.length;
  }
  return PROJECT_ICON_COLOR_CLASSES[index] ?? 'text-blue-400 light:text-blue-600';
}

export function ProjectMonogram({
  name,
  className = 'size-4',
}: {
  readonly name: string;
  readonly className?: string;
}) {
  const text = deriveProjectMonogram(name);
  const colorClass = deriveProjectColorClass(name);
  const singleGlyph = segmentGraphemes(text).length === 1;

  return (
    <span
      aria-hidden="true"
      data-slot="project-monogram"
      className={`inline-flex shrink-0 items-center justify-center ${className}`}
    >
      <svg
        viewBox="0 0 16 16"
        className={`size-full overflow-hidden rounded-[25%] font-mono select-none ${colorClass}`}
        style={{
          backgroundColor: 'color-mix(in srgb, currentColor 14%, transparent)',
        }}
      >
        <text
          x="8"
          y="10.8"
          textAnchor="middle"
          fill="currentColor"
          className="font-mono"
          fontSize="8.25"
          fontWeight="700"
          textLength={singleGlyph ? 6 : 12}
          lengthAdjust="spacingAndGlyphs"
          textRendering="geometricPrecision"
        >
          {text}
        </text>
      </svg>
    </span>
  );
}
