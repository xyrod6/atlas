const MODIFIERS: Record<string, string> = {
  ctrl: "⌃",
  control: "⌃",
  alt: "⌥",
  option: "⌥",
  shift: "⇧",
  cmd: "⌘",
  command: "⌘",
  super: "⌘",
};
const ORDER = ["⌃", "⌥", "⇧", "⌘"];
const SPOKEN: Record<string, string> = { "⌃": "Control", "⌥": "Option", "⇧": "Shift", "⌘": "Command" };
const KEYS: Record<string, string> = {
  space: "Space",
  arrowup: "↑",
  arrowdown: "↓",
  arrowleft: "←",
  arrowright: "→",
  enter: "Return",
  backquote: "`",
  minus: "-",
  equal: "=",
  comma: ",",
  period: ".",
  slash: "/",
};

/** From "ctrl+shift+space", in the order macOS writes them. */
export function keycaps(accelerator: string): string[] {
  const parts = accelerator
    .split("+")
    .map((p) => p.trim().toLowerCase())
    .filter((p) => p !== "");
  const mods = new Set(parts.map((p) => MODIFIERS[p]));
  const keys = parts.filter((p) => !(p in MODIFIERS)).map((p) => KEYS[p] ?? p.replace(/^(key|digit)(?=.$)/, "").toUpperCase());
  return [...ORDER.filter((m) => mods.has(m)), ...keys];
}

/** "Control Shift Space": for screen readers and for sentences. */
export const spokenShortcut = (accelerator: string): string =>
  keycaps(accelerator)
    .map((c) => SPOKEN[c] ?? c)
    .join(" ");

const CODES = /^(Key[A-Z]|Digit[0-9]|F([1-9]|1[0-9]|20)|Space|Arrow(Up|Down|Left|Right)|Backquote|Minus|Equal|Comma|Period|Slash|Enter)$/;

/** "more": only modifiers so far. null: without Control, Option or Command it would take a key needed for typing. */
export function fromKeyPress(e: Pick<KeyboardEvent, "code" | "ctrlKey" | "altKey" | "shiftKey" | "metaKey">): string | "more" | null {
  if (/^(Control|Alt|Shift|Meta)(Left|Right)$/.test(e.code)) return "more";
  if (!CODES.test(e.code)) return null;
  if (!e.ctrlKey && !e.altKey && !e.metaKey && !/^F\d/.test(e.code)) return null;
  const mods = [e.ctrlKey && "ctrl", e.altKey && "alt", e.shiftKey && "shift", e.metaKey && "cmd"].filter((m): m is string => m !== false);
  return [...mods, e.code.replace(/^(Key|Digit)/, "").toLowerCase()].join("+");
}
