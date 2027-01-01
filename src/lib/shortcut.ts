// Shortcuts as the backend writes them ("ctrl+shift+space"), as a person reads them, and from the keys pressed.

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

/** The caps of a shortcut, in the order macOS writes them: ⌃ ⌥ ⇧ ⌘ and the key. */
export function keycaps(accelerator: string): string[] {
  const parts = accelerator
    .split("+")
    .map((p) => p.trim().toLowerCase())
    .filter((p) => p !== "");
  const mods = new Set(parts.map((p) => MODIFIERS[p]));
  const keys = parts.filter((p) => !(p in MODIFIERS)).map((p) => KEYS[p] ?? p.replace(/^(key|digit)(?=.$)/, "").toUpperCase());
  return [...ORDER.filter((m) => mods.has(m)), ...keys];
}

/** "Control Shift Space": for screen readers, and for text in a sentence. */
export const spokenShortcut = (accelerator: string): string =>
  keycaps(accelerator)
    .map((c) => SPOKEN[c] ?? c)
    .join(" ");

const CODES = /^(Key[A-Z]|Digit[0-9]|F([1-9]|1[0-9]|20)|Space|Arrow(Up|Down|Left|Right)|Backquote|Minus|Equal|Comma|Period|Slash|Enter)$/;

/** The shortcut a key press stands for. "more": only modifiers so far. null: cannot be a shortcut (without Control,
 *  Option or Command it would take a key that is needed for typing). */
export function fromKeyPress(e: Pick<KeyboardEvent, "code" | "ctrlKey" | "altKey" | "shiftKey" | "metaKey">): string | "more" | null {
  if (/^(Control|Alt|Shift|Meta)(Left|Right)$/.test(e.code)) return "more";
  if (!CODES.test(e.code)) return null;
  if (!e.ctrlKey && !e.altKey && !e.metaKey && !/^F\d/.test(e.code)) return null;
  const mods = [e.ctrlKey && "ctrl", e.altKey && "alt", e.shiftKey && "shift", e.metaKey && "cmd"].filter((m): m is string => m !== false);
  return [...mods, e.code.replace(/^(Key|Digit)/, "").toLowerCase()].join("+");
}
