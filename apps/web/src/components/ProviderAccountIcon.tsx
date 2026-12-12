import { badgeText, providerAccent, providerInitials } from '../lib/providerAppearance';
import type { AgentCli } from '../types/factory';
import { ProviderIcon } from './ProviderIcon';

export function ProviderAccountIcon({ provider, name, accent, className = 'size-4' }: {
  provider: AgentCli;
  name: string;
  accent?: string | null;
  className?: string;
}) {
  const color = providerAccent(accent);
  const icon = <ProviderIcon provider={provider} className={className} />;
  if (!color) return icon;
  return (
    <span aria-hidden="true" className="relative inline-grid shrink-0 place-items-center">
      {icon}
      <span
        className="absolute -right-0.5 -bottom-0.5 inline-flex h-3 min-w-3 items-center justify-center rounded-full px-0.5 text-[8px] leading-none font-semibold ring-1 ring-surface"
        style={{ backgroundColor: color, color: badgeText(color) }}
      >
        {providerInitials(name)}
      </span>
    </span>
  );
}
