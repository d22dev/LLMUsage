/** The snapshot the Rust side sends, and the sums and wording built from it. */

export interface Limit {
  name: string;
  usedPercent: number;
  resetsAt: number | null;
  windowMs: number | null;
}

export interface Reading {
  plan: string | null;
  limits: Limit[];
  extras: { name: string; value: string }[];
  readAt: number;
  problem: string | null;
}

export interface Provider {
  id: string;
  name: string;
  reading: Reading | null;
}

export interface UsageRow {
  day: string;
  provider: string;
  surface: string;
  model: string;
  requests: number;
  input: number;
  cacheRead: number;
  cacheWrite: number;
  output: number;
  costUsd: number;
}

/** Time spent working with agents on one day: idle time and agents running at once count once. */
export interface ActiveDay {
  day: string;
  activeMs: number;
}

export interface Settings {
  alerts: boolean;
  showLeft: boolean;
}

export interface Snapshot {
  providers: Provider[];
  usage: UsageRow[];
  /** Null when it couldn't be worked out. The reason is in `problems`. */
  activeTime: ActiveDay[] | null;
  today: string;
  updatedAt: number;
  problems: string[];
  settings: Settings;
  /** Limits are being read, so the refresh isn't finished even if new usage is already here. */
  refreshing: boolean;
}

export const tokens = (r: UsageRow) => r.input + r.cacheRead + r.cacheWrite + r.output;

export const sum = <T>(items: T[], value: (item: T) => number) =>
  items.reduce((total, item) => total + value(item), 0);

/** Totals per key, largest first. */
export function totals(rows: UsageRow[], key: (r: UsageRow) => string): [string, number][] {
  const byKey = new Map<string, number>();
  for (const row of rows) byKey.set(key(row), (byKey.get(key(row)) ?? 0) + tokens(row));
  return [...byKey].sort((a, b) => b[1] - a[1]);
}

/**
 * Usage and active time from `first` to today, both included. Anything dated after today, from a
 * clock that was ahead, is left out. `activeMs` is null when active time couldn't be worked out.
 */
export function period(snapshot: Snapshot, first = "") {
  const within = (day: string) => day >= first && day <= snapshot.today;
  return {
    rows: snapshot.usage.filter((r) => within(r.day)),
    activeMs: snapshot.activeTime && sum(snapshot.activeTime.filter((d) => within(d.day)), (d) => d.activeMs),
  };
}

/** The last `count` days as YYYY-MM-DD, oldest first, ending today. */
export function lastDays(today: string, count: number): string[] {
  const end = Date.parse(`${today}T00:00:00Z`);
  return Array.from({ length: count }, (_, i) =>
    new Date(end - (count - 1 - i) * 86_400_000).toISOString().slice(0, 10),
  );
}

/** Every day from `first` to `today`, both included. */
const daysSince = (first: string, today: string) =>
  lastDays(today, Math.round((Date.parse(today) - Date.parse(first)) / 86_400_000) + 1);

/**
 * What the whole history up to today covers: totals per day (largest first), its days, and one bar
 * per day or month. Null when there is none.
 */
export function collected(snapshot: Snapshot) {
  const { rows } = period(snapshot);
  const { today } = snapshot;
  const perDay = totals(rows, (r) => r.day);
  const first = perDay.map(([day]) => day).sort()[0];
  if (!first) return null;
  const days = daysSince(first, today);
  // Past two months, days are too thin to read, so each bar covers a month.
  const bars = days.length > 60 ? [...new Set(days.map((day) => day.slice(0, 7)))] : days;
  return { rows, perDay, first, days, bars };
}

/** Each bar's tokens per provider, in the order of `providers`. Bars are days (YYYY-MM-DD) or months (YYYY-MM). */
export const buckets = (bars: string[], rows: UsageRow[], providers: Provider[]) =>
  bars.map((bar) => {
    const own = rows.filter((r) => r.day.startsWith(bar));
    return { bar, parts: providers.map((provider) => ({ provider, count: sum(own.filter((r) => r.provider === provider.id), tokens) })) };
  });

export const dayLabel = (day: string, year = false) =>
  new Date(`${day}T00:00:00`).toLocaleDateString("en", { month: "short", day: "numeric", year: year ? "numeric" : undefined });
export const monthLabel = (month: string) =>
  new Date(`${month}-01T00:00:00`).toLocaleDateString("en", { month: "short", year: "numeric" });

const compactFormat = new Intl.NumberFormat("en", { notation: "compact", maximumFractionDigits: 1 });
export const compact = (n: number) => compactFormat.format(n);

/** The two largest units, like "4h 12m" or "2d 5h". */
function units(minutes: number): string {
  const [d, h, m] = [Math.floor(minutes / 1440), Math.floor((minutes % 1440) / 60), minutes % 60];
  const parts = d ? [`${d}d`, h && `${h}h`] : h ? [`${h}h`, m && `${m}m`] : [`${m}m`];
  return parts.filter(Boolean).join(" ");
}

/** Time until something happens. It is never shown as less than a minute. */
export const duration = (ms: number) => units(Math.max(1, Math.round(ms / 60_000)));

/** Time spent, which can be none at all. */
export const elapsed = (ms: number) => (ms > 0 && ms < 30_000 ? "<1m" : units(Math.round(ms / 60_000)));

/** Time until the limit runs out at the current pace, or null if it lasts until the reset. */
export function runsOutIn(limit: Limit, readAt: number): number | null {
  if (!limit.resetsAt || !limit.windowMs || limit.usedPercent >= 100) return null;
  const elapsed = limit.windowMs - (limit.resetsAt - readAt);
  // The first few percent of a window say little about the pace.
  if (elapsed < limit.windowMs * 0.05 || limit.usedPercent <= 0) return null;
  const left = ((100 - limit.usedPercent) * elapsed) / limit.usedPercent;
  return readAt + left < limit.resetsAt ? left : null;
}
