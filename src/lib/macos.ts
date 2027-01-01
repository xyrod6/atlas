// How macOS calls the permission to read and use other apps. Since 27.3 it has another name, and macOS shows a warning
// before it gives it.
const OLD = "Accessibility";
export const WIDE = "System & App Protection Override";

/** Whether this version of macOS ("27.3.1") uses the new name and the warning. null: the version cannot be read. */
export function accessWarns(macos: string): boolean | null {
  const [, major, minor = "0"] = /^(\d+)(?:\.(\d+))?/.exec(macos) ?? [];
  return major === undefined ? null : Number(major) > 27 || (major === "27" && Number(minor) >= 3);
}

/** The name of the permission in the System Settings of this version; both names when the version cannot be read. */
export function accessName(macos: string): string {
  const warns = accessWarns(macos);
  return warns === null ? `${OLD}, or ${WIDE}` : warns ? WIDE : OLD;
}
