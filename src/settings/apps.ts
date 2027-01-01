// A rule is made and read by the name of an app; Atlas keeps it under the identifier that macOS knows the app by.
import type { InstalledApp } from "../lib/appIpc";

const same = (a: string, b: string): boolean => a.toLowerCase() === b.toLowerCase();

export const appName = (apps: readonly InstalledApp[], bundle: string): string => apps.find((a) => same(a.bundle_id, bundle))?.name ?? bundle;

/** The identifiers for what was entered: of every app with that name, so that none of them is missed, or the identifier
 *  that it is itself. Empty when it is neither. */
export function findApps(apps: readonly InstalledApp[], text: string): string[] {
  const t = text.trim();
  const known = apps.filter((a) => same(a.name, t) || same(a.bundle_id, t)).map((a) => a.bundle_id);
  if (known.length > 0) return known;
  return /^[A-Za-z0-9-]+(\.[A-Za-z0-9_-]+)+$/.test(t) ? [t] : [];
}
