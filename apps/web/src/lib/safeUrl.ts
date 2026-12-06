export function safeUrl(raw: unknown, allowBlobOrDataImage = false): string | null {
  if (typeof raw !== 'string') return null;
  const value = raw.trim();
  if (!value || /[\u0000-\u001f\u007f\\]/.test(value) || value.startsWith('//')) return null;
  if (value.startsWith('/')) return value;
  if (allowBlobOrDataImage && (value.startsWith('blob:') || value.startsWith('data:image/'))) {
    return value;
  }
  try {
    const url = new URL(value, globalThis.location?.origin);
    return url.protocol === 'http:' || url.protocol === 'https:' ? url.href : null;
  } catch {
    return null;
  }
}
