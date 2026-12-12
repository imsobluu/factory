import type { ProviderInstanceSummary } from '../types/factory';

export function providerName(instance: Pick<ProviderInstanceSummary, 'display_name' | 'label'>) {
  return instance.display_name?.trim() || instance.label;
}

// Validate even server-provided colors before interpolating into a CSS gradient.
export function providerAccent(value?: string | null) {
  return value && /^#[0-9a-f]{6}$/i.test(value) ? value.toLowerCase() : undefined;
}

export function providerInitials(name: string) {
  const words = name.replace(/(\p{Ll})(\p{Lu})/gu, '$1 $2').match(/[\p{L}\p{N}\p{M}]+/gu) ?? [];
  const graphemes = (s: string) => Array.from(new Intl.Segmenter().segment(s), ({ segment }) => segment);
  return (words.length > 1
    ? words.slice(0, 2).map((word) => graphemes(word)[0]).join('')
    : graphemes(words[0] ?? name).slice(0, 2).join('')).toUpperCase();
}

function rgb(hex: string) {
  return [1, 3, 5].map((i) => Number.parseInt(hex.slice(i, i + 2), 16) / 255);
}

export function badgeText(hex: string) {
  const [r, g, b] = rgb(hex).map((v) => v <= 0.04045 ? v / 12.92 : ((v + 0.055) / 1.055) ** 2.4);
  const luminance = 0.2126 * r + 0.7152 * g + 0.0722 * b;
  return (luminance + 0.05) ** 2 > 1.05 * 0.05 ? '#000' : '#fff';
}

export interface Hsv { h: number; s: number; v: number }

export function hexToHsv(hex: string): Hsv {
  const [r, g, b] = rgb(hex);
  const v = Math.max(r, g, b);
  const d = v - Math.min(r, g, b);
  const sector = !d ? 0 : v === r ? (g - b) / d : v === g ? (b - r) / d + 2 : (r - g) / d + 4;
  return { h: (sector * 60 + 360) % 360, s: v ? d / v : 0, v };
}

export function hsvToHex({ h, s, v }: Hsv) {
  const channels = [5, 3, 1].map((offset) => {
    const k = (offset + h / 60) % 6;
    const channel = v * (1 - s * Math.max(0, Math.min(1, k, 4 - k)));
    return Math.round(channel * 255).toString(16).padStart(2, '0');
  });
  return '#' + channels.join('');
}
