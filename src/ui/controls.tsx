// The few controls that every page shares.
import { useEffect, useId, useRef, useState, type ReactNode } from "react";
import { LINKS, openLink, type LinkName } from "../lib/links";
import { fromKeyPress, keycaps, spokenShortcut } from "../lib/shortcut";
import Icon, { type IconName } from "./Icon";

/** A rounded group of rows, as in System Settings. */
export function Group({ title, children, foot }: { title?: string; children: ReactNode; foot?: ReactNode }) {
  const id = useId();
  return (
    <section className="group" aria-labelledby={title ? id : undefined}>
      {title && (
        <h2 className="group-title" id={id}>
          {title}
        </h2>
      )}
      <div className="group-rows">{children}</div>
      {foot && <p className="group-foot">{foot}</p>}
    </section>
  );
}

export function Row({ label, hint, icon, children, htmlFor }: { label: ReactNode; hint?: ReactNode; icon?: IconName; children?: ReactNode; htmlFor?: string }) {
  return (
    <div className="row">
      {icon && (
        <span className="row-icon">
          <Icon name={icon} size={18} />
        </span>
      )}
      <div className="row-text">
        {htmlFor ? (
          <label className="row-label" htmlFor={htmlFor}>
            {label}
          </label>
        ) : (
          <span className="row-label">{label}</span>
        )}
        {hint && <span className="row-hint">{hint}</span>}
      </div>
      {children && <div className="row-side">{children}</div>}
    </div>
  );
}

export function Switch({ label, checked, disabled, onChange }: { label: string; checked: boolean; disabled?: boolean; onChange: (on: boolean) => void }) {
  return <input type="checkbox" role="switch" className="switch" aria-label={label} checked={checked} disabled={disabled} onChange={(e) => onChange(e.target.checked)} />;
}

export function SwitchRow({ label, hint, ...rest }: { label: string; hint?: ReactNode; checked: boolean; disabled?: boolean; onChange: (on: boolean) => void }) {
  return (
    <Row label={label} hint={hint}>
      <Switch label={label} {...rest} />
    </Row>
  );
}

/** One of a few, side by side. */
export function Segmented<T extends string>({ label, value, options, onChange }: { label: string; value: T; options: readonly { value: T; label: string }[]; onChange: (v: T) => void }) {
  const name = useId();
  return (
    <div className="segmented" role="radiogroup" aria-label={label}>
      {options.map((o) => (
        <label key={o.value} className="segment">
          <input type="radio" name={name} checked={o.value === value} onChange={() => onChange(o.value)} />
          <span>{o.label}</span>
        </label>
      ))}
    </div>
  );
}

const NOTICE_ICON: Record<string, IconName> = { good: "check", warn: "warning", bad: "warning", plain: "about", private: "lock" };

/** A line that says how something is. Errors are read out at once, the rest when there is time. */
export function Notice({ kind, children, action }: { kind: "good" | "warn" | "bad" | "plain" | "private"; children: ReactNode; action?: ReactNode }) {
  return (
    <div className={`notice notice-${kind}`} role={kind === "bad" ? "alert" : kind === "private" || kind === "plain" ? undefined : "status"}>
      <Icon name={NOTICE_ICON[kind]} />
      <div className="notice-text">{children}</div>
      {action}
    </div>
  );
}

export function ExternalLink({ to, children }: { to: LinkName; children: ReactNode }) {
  const [failed, setFailed] = useState(false);
  const button = (
    <button type="button" className="link" onClick={() => void openLink(to).then((ok) => setFailed(!ok))}>
      {children}
      <Icon name="away" size={11} />
      <span className="sr-only">(opens in your browser)</span>
    </button>
  );
  // Nobody is stuck when the browser does not open: the address can be copied.
  return failed ? (
    <span className="link-failed" role="status">
      {button} <span className="address">{LINKS[to]}</span>
    </span>
  ) : (
    button
  );
}

/** A command for the Terminal app, with a button to copy it. */
export function CopyLine({ text }: { text: string }) {
  const [copied, setCopied] = useState(false);
  const field = useRef<HTMLElement>(null);
  useEffect(() => {
    if (!copied) return;
    const t = setTimeout(() => setCopied(false), 2000);
    return () => clearTimeout(t);
  }, [copied]);
  const copy = async () => {
    try {
      await navigator.clipboard.writeText(text);
      setCopied(true);
    } catch {
      // No access to the clipboard: select it, so that Command C copies it.
      if (field.current) window.getSelection()?.selectAllChildren(field.current);
    }
  };
  return (
    <div className="copy-line">
      <code ref={field}>{text}</code>
      <button type="button" className="btn btn-small" onClick={() => void copy()} aria-label={`Copy ${text}`}>
        <Icon name={copied ? "check" : "copy"} size={13} />
        <span aria-live="polite">{copied ? "Copied" : "Copy"}</span>
      </button>
    </div>
  );
}

/** The words that stand on the keys of a Mac keyboard, for those who do not know the signs. */
const KEY_WORD: Record<string, string> = { "⌃": "control", "⌥": "option", "⌘": "command", "⇧": "shift" };

/** A shortcut, drawn as its keys. */
export function Keys({ shortcut, big, down }: { shortcut: string; big?: boolean; down?: boolean }) {
  return (
    <span className={big ? "keys keys-big" : "keys"} data-down={down} role="img" aria-label={spokenShortcut(shortcut)}>
      {keycaps(shortcut).map((k) => (
        <kbd key={k} className={k.length > 1 ? "key key-wide" : "key"}>
          {big && KEY_WORD[k] ? (
            <>
              <span className="key-sign">{k}</span>
              <span className="key-word">{KEY_WORD[k]}</span>
            </>
          ) : (
            k
          )}
        </kbd>
      ))}
    </span>
  );
}

/** Shows a shortcut and records a new one. Esc leaves it as it is. */
export function ShortcutField({ label, value, onChange }: { label: string; value: string; onChange: (accelerator: string) => void }) {
  const [recording, setRecording] = useState(false);
  const [hint, setHint] = useState<string | null>(null);
  useEffect(() => {
    if (!recording) return;
    const onKey = (e: KeyboardEvent) => {
      e.preventDefault();
      e.stopPropagation();
      if (e.repeat) return;
      if (e.code === "Escape") {
        setRecording(false);
        return;
      }
      const pressed = fromKeyPress(e);
      if (pressed === "more") return;
      if (pressed === null) {
        setHint("Use Control, Option or Command together with another key.");
        return;
      }
      setRecording(false);
      onChange(pressed);
    };
    window.addEventListener("keydown", onKey, true);
    return () => window.removeEventListener("keydown", onKey, true);
  }, [recording, onChange]);
  return (
    <div className="shortcut">
      {recording ? <span className="shortcut-wait">{hint ?? "Press the new keys…"}</span> : <Keys shortcut={value} />}
      <button
        type="button"
        className="btn btn-small"
        aria-label={recording ? "Cancel" : `Change: ${label}`}
        onClick={() => {
          setHint(null);
          setRecording((r) => !r);
        }}
      >
        {recording ? "Cancel" : "Change…"}
      </button>
    </div>
  );
}
