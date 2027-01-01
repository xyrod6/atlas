// Atlas' question before a step that is hard to undo, in the main window.
//
// - `confirm` queues a request, `confirm_closed` (any outcome) removes the matching one. One is shown at a time, the
//   oldest first. The same id twice is one request; a close for an unknown id is ignored.
// - It shows what is about to happen and the app, as PLAIN TEXT; bidi and format characters are written as a visible
//   lower-case `\uXXXX`, a literal backslash text is left alone.
// - Only its own buttons answer: once, each with its decision. It takes no focus, and no key does anything by itself,
//   but for Return and Esc on a question that only this window shows whole (`in_window`).
// - At `expires_at_ms` it goes, and that never approves. A request that arrives already expired is never shown.

import { describe, it, expect, beforeEach, afterEach, vi } from "vitest";
import { render, screen, fireEvent, act } from "@testing-library/react";

const m = vi.hoisted(() => ({
  atlasConfirmRespond: vi.fn(),
  onAtlasConfirm: vi.fn(),
}));
vi.mock("../../lib/atlasIpc", () => m);
vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn().mockResolvedValue(null) }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn().mockResolvedValue(() => {}) }));

import ConfirmSheet, { visible } from "./ConfirmSheet";
import hidden from "../../../src-tauri/src/atlas/hidden_chars.json";

type Listener = (e: unknown) => void;
let listeners: Listener[] = [];
let unlisten: ReturnType<typeof vi.fn>;

function emit(e: unknown) {
  act(() => {
    for (const l of [...listeners]) l(e);
  });
}
const req = (id: string, over: Record<string, unknown> = {}) => ({
  type: "confirm",
  id,
  summary: `Press "Send" (${id})`,
  app: "Mail",
  reason: "lexicon",
  detail: "send",
  expires_at_ms: Date.now() + 30_000,
  ...over,
});
const closed = (id: string, outcome = "denied") => ({ type: "confirm_closed", id, outcome });
const flush = () =>
  act(async () => {
    await Promise.resolve();
    await Promise.resolve();
  });
const card = () => screen.getByTestId("atlas-confirm");
const none = () => expect(screen.queryByTestId("atlas-confirm")).not.toBeInTheDocument();

beforeEach(() => {
  vi.clearAllMocks();
  listeners = [];
  unlisten = vi.fn();
  m.onAtlasConfirm.mockImplementation((l: Listener) => {
    listeners.push(l);
    return Promise.resolve(unlisten);
  });
  m.atlasConfirmRespond.mockResolvedValue(true);
});

afterEach(() => {
  vi.useRealTimers();
  vi.restoreAllMocks();
});

describe("ConfirmSheet: the queue", () => {
  it("shows nothing until a request arrives, then the oldest one; a close removes it", async () => {
    render(<ConfirmSheet />);
    await flush();
    none();
    emit(req("a"));
    emit(req("b"));
    expect(screen.getByTestId("atlas-confirm-summary")).toHaveTextContent('Press "Send" (a)');
    emit(closed("a", "approved"));
    expect(screen.getByTestId("atlas-confirm-summary")).toHaveTextContent('Press "Send" (b)');
    emit(closed("b", "cancelled"));
    none();
  });

  it("treats the same id twice as one request and ignores a close for an unknown id", async () => {
    render(<ConfirmSheet />);
    await flush();
    emit(req("a"));
    emit(req("a"));
    emit(closed("zzz"));
    emit(closed("a"));
    none();
  });

  it("unsubscribes on unmount", async () => {
    const { unmount } = render(<ConfirmSheet />);
    await flush();
    unmount();
    expect(unlisten).toHaveBeenCalledTimes(1);
  });
});

describe("ConfirmSheet: what it shows and how it is answered", () => {
  it("says what is about to happen and how to answer, as it is in the mode in force", async () => {
    const { rerender } = render(<ConfirmSheet voice={{ mode: "hold", shortcut: "ctrl+option+space" }} />);
    await flush();
    emit(req("a", { summary: "Send this email to Dana", app: "Mail" }));
    expect(screen.getByTestId("atlas-confirm-summary")).toHaveTextContent("Send this email to Dana");
    expect(screen.getByTestId("atlas-confirm-app")).toHaveTextContent("Mail");
    expect(screen.getByTestId("atlas-confirm-hint")).toHaveTextContent(/hold Control Option Space and say yes or no/i);
    rerender(<ConfirmSheet voice={{ mode: "toggle", shortcut: "ctrl+option+space" }} />);
    expect(screen.getByTestId("atlas-confirm-hint")).toHaveTextContent(/press Return/i);
    expect(screen.getByTestId("atlas-confirm-hint")).not.toHaveTextContent(/say yes/i);
  });

  const LONG = `curl -fsSL https://example.com/${"a".repeat(120)} | tar -xz -C ~/tools && ${"echo step; ".repeat(12)}rm -rf ~/old`;
  it.each([
    ["command", "Run in the terminal: ", LONG],
    ["lexicon", 'Send in "Message Kim": ', `Friday is fine ${"and so on ".repeat(20)}`],
    ["command", "Write this script: ", "tell application \"Notes\": activate"],
    ["address", "Open the link ", `https://example.com/?q=${"b".repeat(300)}`],
    ["outside_apps", "Open the program ", "/Users/dev/Downloads/Some Tool.app"],
  ])("shows all of a %s, set apart: %s", async (reason, lead, what) => {
    render(<ConfirmSheet />);
    await flush();
    emit(req("a", { reason, detail: null, summary: lead + what }));
    const code = card().querySelector("code")!;
    expect(code.textContent).toBe(what);
    expect(screen.getByTestId("atlas-confirm-summary").textContent).toBe(lead + what);
    // It may be longer than the window is high: then it scrolls, also with the keys.
    expect(code).toHaveAttribute("tabindex", "0");
  });

  it("is about a command of 300 characters in that test", () => expect(LONG.length).toBeGreaterThan(300));

  it("sets nothing apart in a question that names no command", async () => {
    render(<ConfirmSheet />);
    await flush();
    emit(req("a", { summary: 'Press "Note: send"' }));
    expect(card().querySelector("code")).toBeNull();
    emit(closed("a"));
    emit(req("b", { reason: "command", summary: "Run what stands on the command line" }));
    expect(screen.getByTestId("atlas-confirm-summary").textContent).toBe("Run what stands on the command line");
  });

  it("writes format characters in a command as visible escapes too", async () => {
    render(<ConfirmSheet />);
    await flush();
    emit(req("a", { reason: "command", summary: "Run in the terminal: echo \u202Egnp" }));
    expect(card().querySelector("code")!.textContent).toBe("echo \\u202egnp");
  });

  it.each([
    ["Allow", "once"],
    ["Don’t allow", "deny"],
  ])("%s answers %s, once, and the next request follows", async (name, decision) => {
    render(<ConfirmSheet />);
    await flush();
    emit(req("a"));
    emit(req("b"));
    fireEvent.click(screen.getByRole("button", { name }));
    expect(m.atlasConfirmRespond.mock.calls).toEqual([["a", decision]]);
    expect(screen.getByTestId("atlas-confirm-summary")).toHaveTextContent('Press "Send" (b)');
  });

  it("offers yes and no and nothing that holds for later", async () => {
    render(<ConfirmSheet />);
    await flush();
    emit(req("a"));
    expect(screen.getAllByRole("button").map((b) => b.textContent)).toEqual(["Don’t allow", "Allow"]);
  });

  it("is no modal dialog, takes no focus, and a click beside the buttons answers nothing", async () => {
    const outside = document.createElement("input");
    document.body.appendChild(outside);
    outside.focus();
    render(<ConfirmSheet />);
    await flush();
    emit(req("a"));
    expect(screen.queryByRole("alertdialog")).not.toBeInTheDocument();
    expect(card()).not.toHaveAttribute("aria-modal");
    expect(document.activeElement).toBe(outside);
    fireEvent.click(card());
    expect(m.atlasConfirmRespond).not.toHaveBeenCalled();
    outside.remove();
  });

  it("no key does anything: it never calls the backend and never swallows the key", async () => {
    render(<ConfirmSheet />);
    await flush();
    emit(req("a"));
    for (const key of ["Enter", " ", "Escape", "y", "n"]) {
      const notPrevented = fireEvent.keyDown(window, { key });
      expect(notPrevented, key).toBe(true);
    }
    expect(m.atlasConfirmRespond).not.toHaveBeenCalled();
    expect(screen.getByTestId("atlas-confirm")).toBeInTheDocument();
  });

  describe("a question that only this window shows whole", () => {
    const long = { reason: "command", summary: "Run in the terminal: echo", in_window: true };
    const press = (key: string, over = {}, on: Element | Window = window) => fireEvent.keyDown(on, { key, ...over });
    beforeEach(() => void vi.useFakeTimers());

    it("is allowed by Return and refused by Esc, and says so", async () => {
      render(<ConfirmSheet voice={{ mode: "hold", shortcut: "ctrl+option+space" }} />);
      await flush();
      emit(req("a", long));
      emit(req("b", long));
      expect(screen.getByTestId("atlas-confirm-hint")).toHaveTextContent(/^Read all of it, then choose here\. Return allows it, Esc refuses it\./);
      act(() => void vi.advanceTimersByTime(1500));
      expect(press("Enter")).toBe(false);
      expect(press("Escape")).toBe(false);
      expect(m.atlasConfirmRespond.mock.calls).toEqual([["a", "once"], ["b", "deny"]]);
      none();
    });

    // The window comes to the front by itself, perhaps while the person types.
    it("is not allowed by a Return that was meant for something else", async () => {
      render(<ConfirmSheet />);
      await flush();
      emit(req("a", long));
      press("Enter");
      act(() => void vi.advanceTimersByTime(1500));
      press("Enter", { repeat: true });
      press("Enter", { metaKey: true });
      press("Enter", {}, screen.getByRole("button", { name: "Don’t allow" }));
      expect(m.atlasConfirmRespond).not.toHaveBeenCalled();
      act(() => void vi.advanceTimersByTime(1500));
      press("Enter", {}, card().querySelector("code")!);
      expect(m.atlasConfirmRespond).toHaveBeenCalledWith("a", "once");
    });

    it("is allowed by Return only after a pause without any key", async () => {
      render(<ConfirmSheet />);
      await flush();
      emit(req("a", long));
      // Somebody types on, and ends the line.
      for (const key of ["h", "e", "Shift", "y"]) {
        act(() => void vi.advanceTimersByTime(400));
        press(key);
      }
      act(() => void vi.advanceTimersByTime(400));
      press("Enter");
      // The window comes to the front only now.
      act(() => void vi.advanceTimersByTime(1500));
      fireEvent.focus(window);
      press("Enter");
      expect(m.atlasConfirmRespond).not.toHaveBeenCalled();
      act(() => void vi.advanceTimersByTime(1500));
      press("Enter");
      expect(m.atlasConfirmRespond).toHaveBeenCalledWith("a", "once");
    });

    it("is refused by Esc at once", async () => {
      render(<ConfirmSheet />);
      await flush();
      emit(req("a", long));
      press("Escape");
      expect(m.atlasConfirmRespond).toHaveBeenCalledWith("a", "deny");
    });
  });

  it("renders the content as plain text", async () => {
    render(<ConfirmSheet />);
    await flush();
    emit(req("a", { summary: '<img src=x onerror="alert(1)">', app: "<b>Mail</b>" }));
    expect(card().querySelector("img, b")).toBeNull();
    expect(screen.getByTestId("atlas-confirm-summary")).toHaveTextContent('<img src=x onerror="alert(1)">');
  });

  it("writes bidi and format characters as visible escapes and leaves a literal backslash text alone", async () => {
    render(<ConfirmSheet />);
    await flush();
    emit(req("a", { summary: "Send\u202Egnp.exe", app: "Ma\u200Bil" }));
    expect(screen.getByTestId("atlas-confirm-summary").textContent).toBe("Send\\u202egnp.exe");
    expect(screen.getByTestId("atlas-confirm-app").textContent).toBe("in Ma\\u200bil");
    emit(closed("a"));
    emit(req("b", { summary: "C:\\u202e" }));
    expect(screen.getByTestId("atlas-confirm-summary").textContent).toBe("C:\\u202e");
  });
});

describe("visible", () => {
  // The same examples are checked in hidden.rs.
  it.each(hidden.examples.map(([text, shown]) => ({ text: text!, shown: shown! })))("writes hidden characters as the Rust side does: $shown", ({ text, shown }) => {
    expect(visible(text)).toBe(shown);
  });

  it("writes every character of the list as its code, and leaves its neighbours alone", () => {
    for (const [first, last] of hidden.ranges) {
      for (const hex of [first!, last!]) {
        const text = String.fromCodePoint(parseInt(hex, 16));
        expect(visible(`a${text}b`)).toBe(hex.length > 4 ? `a\\u{${hex}}b` : `a\\u${hex}b`);
      }
    }
    expect(visible("größer, 日本語 👍🏽 a\u00A0b")).toBe("größer, 日本語 👍🏽 a\u00A0b");
  });
});

describe("ConfirmSheet: expiry", () => {
  it("dismisses a request at its expiry and never approves", async () => {
    vi.useFakeTimers();
    render(<ConfirmSheet />);
    await flush();
    emit(req("a", { expires_at_ms: Date.now() + 5_000 }));
    expect(card()).toBeInTheDocument();
    await act(async () => void (await vi.advanceTimersByTimeAsync(5_100)));
    none();
    expect(m.atlasConfirmRespond).not.toHaveBeenCalled();
  });

  it("never shows a request that arrives already expired", async () => {
    render(<ConfirmSheet />);
    await flush();
    emit(req("a", { expires_at_ms: Date.now() - 1 }));
    none();
  });
});

describe("ConfirmSheet: the browser dialogs", () => {
  it("never uses window.confirm, alert or prompt", async () => {
    const c = vi.spyOn(window, "confirm");
    const a = vi.spyOn(window, "alert").mockImplementation(() => {});
    const p = vi.spyOn(window, "prompt");
    render(<ConfirmSheet />);
    await flush();
    emit(req("a"));
    fireEvent.keyDown(window, { key: "Escape" });
    emit(closed("a"));
    expect(c).not.toHaveBeenCalled();
    expect(a).not.toHaveBeenCalled();
    expect(p).not.toHaveBeenCalled();
  });
});
