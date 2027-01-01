// How fast a download is and how long it still takes, from what was measured, and the words for it.

/** Only the last seconds count, so the estimate follows a line that gets faster or slower. */
const WINDOW_MS = 12_000;
/** Less than this is a guess, not a measurement. */
const MIN_MS = 2_000;

export interface Sample {
  at: number;
  bytes: number;
}

/** `samples` with a new one; starts afresh when the count goes back (a new step, or the download began again). */
export function addSample(samples: readonly Sample[], next: Sample): Sample[] {
  const last = samples.at(-1);
  if (last && (next.bytes < last.bytes || next.at < last.at)) return [next];
  return [...samples.filter((s) => next.at - s.at <= WINDOW_MS), next];
}

/** Bytes per second, or null while there is not enough to tell. */
export function speed(samples: readonly Sample[]): number | null {
  const first = samples[0];
  const last = samples.at(-1);
  if (!first || !last || last.at - first.at < MIN_MS) return null;
  const perSecond = ((last.bytes - first.bytes) / (last.at - first.at)) * 1000;
  return perSecond > 0 ? perSecond : null;
}

/** macOS counts in decimal units. */
export function bytes(n: number): string {
  if (n >= 999.5e6) return `${(n / 1e9).toFixed(1)} GB`;
  if (n >= 1e6) return `${Math.round(n / 1e6)} MB`;
  return `${Math.round(n / 1e3)} KB`;
}

export function timeLeft(remainingBytes: number, perSecond: number | null): string | null {
  if (perSecond === null || remainingBytes <= 0) return null;
  const s = remainingBytes / perSecond;
  if (s < 50) return "less than a minute left";
  const min = Math.max(1, Math.round(s / 60));
  if (min < 60) return `about ${min} ${min === 1 ? "minute" : "minutes"} left`;
  const h = Math.round(min / 60);
  return `about ${h} ${h === 1 ? "hour" : "hours"} left`;
}
