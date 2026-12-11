// Responsive Draft Hero heading adapted from pingdotgg/t3code (MIT) DraftHeroProjectHeading.tsx.
// Measures the full inline headline with ResizeObserver and cleanly switches between inline
// ("What should we build in <repo>?") and stacked ("What should we build?" over the repo picker).
import { useLayoutEffect, useRef, useState } from 'react';
import type { ReactNode } from 'react';

export function DraftHeroProjectHeading({
  projectName,
  children,
}: {
  readonly projectName: string;
  readonly children: ReactNode;
}) {
  const containerRef = useRef<HTMLDivElement | null>(null);
  const inlineRef = useRef<HTMLSpanElement | null>(null);
  const [fitsInline, setFitsInline] = useState(false);

  useLayoutEffect(() => {
    const container = containerRef.current;
    const inline = inlineRef.current;
    if (!container || !inline) return;

    const update = () => {
      const containerWidth = container.getBoundingClientRect().width;
      const inlineWidth = inline.getBoundingClientRect().width;
      if (containerWidth > 0 && inlineWidth > 0) {
        setFitsInline(inlineWidth <= containerWidth);
      }
    };
    update();

    if (typeof ResizeObserver === 'undefined') return;
    const observer = new ResizeObserver(update);
    observer.observe(container);
    observer.observe(inline);
    return () => observer.disconnect();
  }, [projectName]);

  return (
    <div
      ref={containerRef}
      data-testid="draft-hero-heading"
      data-inline={fitsInline ? 'true' : 'false'}
      className="group/draft-hero relative w-full"
    >
      {/* Hidden inline measurement span so switching to stacked never oscillates the fit check. */}
      <span
        aria-hidden="true"
        className="pointer-events-none invisible absolute inset-x-0 top-0 h-0 overflow-hidden"
      >
        <span
          ref={inlineRef}
          className="flex w-max items-baseline gap-2 whitespace-nowrap text-3xl font-normal tracking-tight"
        >
          <span>What should we build in</span>
          <span>
            <span className="font-medium">{projectName}</span>?
          </span>
        </span>
      </span>

      <h1 className="flex w-full flex-col items-center justify-center gap-2 text-center text-2xl font-normal tracking-tight text-fg sm:text-3xl lg:group-data-[inline=true]/draft-hero:flex-row">
        <span className="max-w-full lg:group-data-[inline=true]/draft-hero:shrink-0 [@media(max-height:28rem)]:sr-only">
          <span className="lg:group-data-[inline=true]/draft-hero:hidden">
            What should we build?
          </span>
          <span className="hidden lg:group-data-[inline=true]/draft-hero:inline">
            What should we build in
          </span>
        </span>
        <span className="flex min-w-0 max-w-full items-baseline justify-center text-base tracking-normal lg:group-data-[inline=true]/draft-hero:text-3xl lg:group-data-[inline=true]/draft-hero:tracking-tight">
          <span className="min-w-0">{children}</span>
          <span className="hidden shrink-0 whitespace-pre font-normal text-fg lg:group-data-[inline=true]/draft-hero:inline [@media(max-height:28rem)]:hidden!">
            ?
          </span>
        </span>
      </h1>
    </div>
  );
}
