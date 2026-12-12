import type { UsagePriceOverride, UsagePricingSettings } from '../types/factory';

export const priceFields = [
  { key: 'input', label: 'Input' },
  { key: 'read', label: 'Cache read' },
  { key: 'write', label: 'Cache write' },
  { key: 'output', label: 'Output' },
] as const;

export interface PriceRow {
  id: number;
  model: string;
  alias: string;
  input: string;
  read: string;
  write: string;
  output: string;
  added?: boolean;
  removed?: boolean;
}

export function newPriceRow(id: number, model = ''): PriceRow {
  return { id, model, alias: '', input: '', read: '', write: '', output: '', added: true };
}

export function priceRows(settings: UsagePricingSettings, selected?: string): PriceRow[] {
  const prices = new Map(Object.entries(settings.usage_price_overrides));
  const aliases = new Map(Object.entries(settings.usage_model_aliases));
  const models = [...new Set([...prices.keys(), ...aliases.keys()])].sort();
  const rows = models.map((model, id) => {
    const price = prices.get(model);
    return {
      id, model, alias: aliases.get(model) ?? '',
      input: String(price?.input_cost_per_million_tokens ?? ''),
      read: String(price?.cache_read_cost_per_million_tokens ?? ''),
      write: String(price?.cache_write_cost_per_million_tokens ?? ''),
      output: String(price?.output_cost_per_million_tokens ?? ''),
    };
  });
  if (!selected) return rows;
  const index = models.indexOf(selected);
  const first = index < 0 ? newPriceRow(rows.length, selected) : rows.splice(index, 1)[0];
  return [first, ...rows];
}

type Result = { settings: UsagePricingSettings } | { id: number; error: string };

export function parsePriceRows(rows: PriceRow[]): Result {
  const prices = new Map<string, UsagePriceOverride>();
  const aliases = new Map<string, string>();
  const ids = new Map<string, number>();
  for (const row of rows) {
    if (row.removed) continue;
    const { id } = row;
    const model = row.model.trim();
    if (!model) return { id, error: 'Enter a model ID.' };
    if (ids.has(model)) return { id, error: 'This model already has a row. Edit its prices there.' };
    ids.set(model, id);
    const alias = row.alias.trim();
    if (alias) {
      if (model === alias) return { id, error: 'Map to a different model.' };
      aliases.set(model, alias);
      continue;
    }
    for (const { key, label } of priceFields) {
      const value = row[key].trim();
      if (!value && (key === 'input' || key === 'output')) return { id, error: label + ' is required.' };
      if (value && (!Number.isFinite(Number(value)) || Number(value) < 0)) {
        return { id, error: 'Use non-negative numbers for prices.' };
      }
    }
    prices.set(model, {
      input_cost_per_million_tokens: Number(row.input),
      output_cost_per_million_tokens: Number(row.output),
      ...(row.read.trim() && { cache_read_cost_per_million_tokens: Number(row.read) }),
      ...(row.write.trim() && { cache_write_cost_per_million_tokens: Number(row.write) }),
    });
  }
  const checked = new Set<string>();
  for (const model of aliases.keys()) {
    const seen = new Set<string>();
    let cursor: string | undefined = model;
    while (cursor && !checked.has(cursor)) {
      if (seen.has(cursor)) return { id: ids.get(cursor)!, error: 'Model mappings cannot form a cycle.' };
      seen.add(cursor);
      cursor = aliases.get(cursor);
    }
    for (const value of seen) checked.add(value);
  }
  return { settings: {
    usage_price_overrides: Object.fromEntries(prices),
    usage_model_aliases: Object.fromEntries(aliases),
  } };
}
