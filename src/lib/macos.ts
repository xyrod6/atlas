// macOS 27.3 renamed the permission to use other apps, and warns before it gives it.
const OLD = "Accessibility";
export const WIDE = "System & App Protection Override";

/** null: the version cannot be read. */
export function accessWarns(macos: string): boolean | null {
  const [, major, minor = "0"] = /^(\d+)(?:\.(\d+))?/.exec(macos) ?? [];
  return major === undefined ? null : Number(major) > 27 || (major === "27" && Number(minor) >= 3);
}

export function accessName(macos: string): string {
  const warns = accessWarns(macos);
  return warns === null ? `${OLD}, or ${WIDE}` : warns ? WIDE : OLD;
}
