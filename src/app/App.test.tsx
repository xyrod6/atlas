import { clearMocks } from "@tauri-apps/api/mocks";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { fresh, MODEL_BYTES, settled, startFake, VOICE_BYTES, type Backend, type Fake } from "../../dev/fakeBackend";
import type { ScreenCheck } from "../lib/appIpc";
import App from "./App";

const start = async (fake: Fake): Promise<Backend> => {
  const b = startFake(fake);
  render(<App />);
  await screen.findByRole("group", { name: "Atlas" });
  // Every first answer is in.
  await act(async () => void (await new Promise((r) => setTimeout(r, 20))));
  return b;
};
/** In the middle of the first start, with everything there, apart from `change`. */
const during = (step: string, change: (f: Fake) => void = () => {}) => {
  localStorage.setItem("atlas.setup.step", step);
  const f = settled();
  f.info.onboarding_done = false;
  change(f);
  return start(f);
};
const button = (name: string | RegExp) => screen.getByRole("button", { name });
const click = (name: string | RegExp) => act(async () => void fireEvent.click(button(name)));
const choose = (name: string | RegExp) => act(async () => void fireEvent.click(screen.getByRole("radio", { name })));
const heading = () => screen.getByRole("heading", { level: 1 }).textContent;
const go = (page: string) => act(async () => void fireEvent.click(within(screen.getByRole("navigation")).getByRole("button", { name: page })));

beforeEach(() => localStorage.clear());
afterEach(() => {
  cleanup();
  clearMocks();
  vi.useRealTimers();
});

describe("the window", () => {
  it("is one labelled group around every page", async () => {
    await start(settled());
    for (const page of ["Home", "General", "Voice", "Planner", "Fast model", "App rules", "Permissions", "Privacy", "About"]) {
      await go(page);
      expect(screen.getByRole("group", { name: "Atlas" }), page).toContainElement(screen.getByRole("main"));
    }
  });

  it("notices that Atlas was switched off from the pill or the menu bar", async () => {
    const b = await start(settled());
    expect(heading()).toBe("Ready");
    b.state.status = { availability: "stopped", state: "idle", voice: "absent", reason: null };
    await act(() => b.emit("atlas://layout", { type: "layout", reset: true }));
    expect(heading()).toBe("Switched off");
    const asked = b.called("atlas_status").length;
    await act(() => b.emit("atlas://layout", { type: "layout" }));
    expect(b.called("atlas_status")).toHaveLength(asked);
  });

  it("says so when the app cannot tell how it is, instead of staying empty", async () => {
    const f = settled();
    f.refuse.app_info = "The settings could not be read.";
    startFake(f);
    render(<App />);
    expect(await screen.findByRole("alert")).toHaveTextContent("The settings could not be read.");
  });

  it("has no field to type a request into, anywhere", async () => {
    const b = await start(settled());
    await go("Home");
    expect(screen.queryAllByRole("textbox")).toEqual([]);
    expect(b.called("atlas_command")).toEqual([]);
  });
});

describe("the setup", () => {
  it("a Mac that has never seen Atlas: no planner yet, and nothing counts as done", async () => {
    const b = await start(fresh());
    await click("Get started");
    expect(document.querySelectorAll('.setup-steps [data-done="true"]')).toHaveLength(1);
    expect(b.called("atlas_set_enabled")).toEqual([]);
  });

  it("shows both models at once, and who does what, without a number", async () => {
    await during("welcome");
    const picture = screen.getByRole("img", { name: /^You hold the keys/ });
    expect(picture).toHaveAccessibleName(/Sleight-2B, on your Mac.*planner thinks about the rest/);
    expect(picture).toHaveTextContent("Your planner");
    expect(picture).toHaveTextContent("Sleight-2B, on your Mac");
    expect(screen.getByRole("main").textContent?.replace("Sleight-2B", "")).not.toMatch(/\d/);
  });

  const ORDER = ["Say what you want done", "Let Atlas see, hear and click", "Choose a planner", "Talk to Atlas", "Add the fast model", "Try it"];

  it("goes through its pages in order, back too, and ends at Home for good", async () => {
    const b = await during("welcome");
    const seen = [heading()];
    for (const name of ["Get started", "Continue", "Continue", "Continue", "Continue"]) {
      await click(name);
      seen.push(heading());
    }
    expect(seen).toEqual(ORDER);
    await click("Back");
    expect(heading()).toBe(ORDER[4]);
    await click("Continue");
    await click("Finish");
    expect(b.called("onboarding_set")).toEqual([{ done: true }]);
    expect(heading()).toBe("Ready");
    expect(screen.queryByText(/setup isn’t finished/)).not.toBeInTheDocument();
  });

  it("goes on where it was after a restart", async () => {
    await during("welcome");
    await click("Get started");
    await click("Continue");
    cleanup();
    await start({ ...settled(), info: { ...settled().info, onboarding_done: false } });
    expect(heading()).toBe("Choose a planner");
  });

  it("begins at the start when the saved place is not one of its pages", async () => {
    await during("nonsense");
    expect(heading()).toBe(ORDER[0]);
  });

  it("can be left, is not finished then, and Home leads back to the same page", async () => {
    const b = await during("voice");
    await click("Finish later");
    expect(b.called("onboarding_set")).toEqual([]);
    expect(screen.getByText("The setup isn’t finished")).toBeInTheDocument();
    await click("Go on");
    expect(heading()).toBe("Talk to Atlas");
  });

  it("starts nobody's second run from the setup page", async () => {
    await start(settled());
    expect(heading()).toBe("Ready");
  });

  it("ticks a permission by itself once macOS has granted it", async () => {
    const b = await during("permissions", (f) => {
      f.permissions = { accessibility: false, screen_recording: true };
      f.status.availability = "needs_permission";
    });
    const row = () => screen.getByTestId("permission-accessibility");
    expect(row()).toHaveAttribute("data-granted", "false");
    expect(button("Do this later")).toBeInTheDocument();
    await click("Allow Accessibility");
    expect(b.called("atlas_open_privacy")).toEqual([{ pane: "accessibility" }]);
    b.state.permissions = { accessibility: true, screen_recording: true };
    await waitFor(() => expect(row()).toHaveAttribute("data-granted", "true"), { timeout: 3000 });
    // Atlas, which was waiting for it, starts without being asked.
    await waitFor(() => expect(b.called("atlas_set_enabled")).toEqual([{ on: true }]));
    expect(button("Continue")).toBeInTheDocument();
  });

  const ASKS = "macOS asks once more: “Atlas is requesting to bypass the system private window picker and directly access your screen and audio.” Click “Allow”.";

  describe("the second question of macOS about the screen", () => {
    const row = () => screen.getByTestId("permission-screen_recording");

    it("comes here, and the tick only after the answer", async () => {
      let answer!: (c: ScreenCheck) => void;
      const b = await during("permissions", (f) => (f.screen = new Promise((r) => (answer = r))));
      expect(row()).toHaveTextContent(ASKS);
      expect(row()).toHaveTextContent("about every 30 days");
      expect(row()).toHaveAttribute("data-granted", "false");
      expect(button("Do this later")).toBeInTheDocument();
      await click("Do this later");
      await click("Back");
      expect(row()).toHaveTextContent(ASKS);
      await act(async () => answer({ ok: true, error: null }));
      expect(row()).toHaveAttribute("data-granted", "true");
      expect(row()).not.toHaveTextContent(ASKS);
      await click("Continue");
      await click("Back");
      expect(b.called("screen_check")).toHaveLength(1);
    });

    it("waits for Screen Recording itself", async () => {
      const b = await during("permissions", (f) => (f.permissions = { accessibility: true, screen_recording: false }));
      expect(b.called("screen_check")).toEqual([]);
      expect(row()).not.toHaveTextContent("30 days");
      b.state.permissions = { accessibility: true, screen_recording: true };
      await waitFor(() => expect(row()).toHaveAttribute("data-granted", "true"), { timeout: 3000 });
      expect(b.called("screen_check")).toHaveLength(1);
    });

    it.each([
      ["declined", "You did not allow it"],
      ["unanswered", "macOS got no answer"],
      ["failed", "Atlas could not take a picture of the screen"],
      ["permission", "Screen Recording is still off for Atlas"],
      ["something new", "Atlas could not take a picture of the screen"],
    ])("%s: says what happened and asks again only on a click, or on the next visit", async (error, words) => {
      vi.useFakeTimers({ shouldAdvanceTime: true });
      const b = await during("permissions", (f) => (f.screen = { ok: false, error } as ScreenCheck));
      expect(row()).toHaveTextContent(words);
      expect(button("Do this later")).toBeInTheDocument();
      await act(() => vi.advanceTimersByTimeAsync(20_000));
      expect(b.called("screen_check")).toHaveLength(1);
      await click("Do this later");
      await click("Back");
      expect(b.called("screen_check")).toHaveLength(2);
      b.state.screen = { ok: true, error: null };
      await click("Try again");
      expect(b.called("screen_check")).toHaveLength(3);
      expect(row()).toHaveAttribute("data-granted", "true");
      expect(button("Continue")).toBeInTheDocument();
    });

    it("says it in the settings too, also when the question cannot be asked at all", async () => {
      const f = settled();
      f.refuse.screen_check = "no";
      await start(f);
      await go("Permissions");
      expect(row()).toHaveTextContent("Atlas could not take a picture of the screen");
      expect(button("Try again")).toBeInTheDocument();
    });

    it("loses its tick when Screen Recording is taken away", async () => {
      const b = await during("permissions");
      expect(row()).toHaveAttribute("data-granted", "true");
      b.state.permissions = { accessibility: true, screen_recording: false };
      await act(async () => void fireEvent.focus(window));
      expect(row()).toHaveAttribute("data-granted", "false");
      b.state.permissions = { accessibility: true, screen_recording: true };
      await act(async () => void fireEvent.focus(window));
      expect(b.called("screen_check")).toHaveLength(2);
    });
  });

  it("says how to repair a permission that is switched on and does not count", async () => {
    await during("permissions", (f) => {
      f.permissions = { accessibility: false, screen_recording: false };
      f.voice.microphone = "denied";
    });
    // Beside System Settings the help is there for one permission at a time.
    for (const [name, pane] of [["Accessibility", "accessibility"], ["Screen Recording", "screen_recording"]]) {
      await click(`Allow ${name}`);
      const row = screen.getByTestId(`permission-${pane}`);
      expect(row).toHaveTextContent("Already on, but still missing here? Remove Atlas with –, then add it again");
      expect(row).toHaveTextContent("macOS ties a permission to one build of an app");
    }
    await click("Allow Microphone");
    // That list has no buttons to add or remove an app.
    expect(screen.getByTestId("permission-microphone")).not.toHaveTextContent(/Remove Atlas|Press \+/);
  });

  const WIDE = "System & App Protection Override";
  const withoutAccess = (macos: string) => (f: Fake) => {
    f.info.macos = macos;
    f.permissions = { accessibility: false, screen_recording: true };
  };
  const access = () => screen.getByTestId("permission-accessibility");

  it.each(["15.5", "26.9", "27.2.1"])("macOS %s: the permission is called Accessibility, and no warning is announced", async (macos) => {
    await during("permissions", withoutAccess(macos));
    // Before System Settings opens and covers this window.
    expect(access()).toHaveTextContent("Find Atlas in the list and switch it on. Not there? Press + and choose Atlas in your Applications folder.");
    await click("Allow Accessibility");
    expect(access()).not.toHaveTextContent(WIDE);
    expect(access()).not.toHaveTextContent(/warning|five points/);
  });

  it.each(["27.3", "27.3.1", "27.10", "28.0"])("macOS %s: names the permission as macOS does, and prepares for its warning before the click", async (macos) => {
    await during("permissions", withoutAccess(macos));
    expect(access()).toHaveTextContent(WIDE);
    expect(access()).not.toHaveTextContent("Accessibility");
    expect(access()).toHaveTextContent("macOS will show a red warning with five points");
    // All of it before the button, which opens System Settings over this window.
    expect(within(access()).getAllByRole("listitem").map((li) => li.textContent)).toEqual([
      "Press + under the list. Atlas is not in the list by itself.",
      "Choose Atlas under “Recently Requested”. Not there? Press “Choose App…” and take it from your Applications folder.",
      "Press “Override System Protections”, the plain button on the left. Not the blue “Choose Apps”: that one limits Atlas to the apps you pick.",
      "Read the five points and press OK at each of them. Scroll down for the last ones.",
      `Press “Allow ${WIDE}”.`,
      "Enter the password of your Mac and press “Modify Settings”.",
    ]);
    for (const name of [/What Atlas asks you first/, /What leaves your Mac/]) expect(within(access()).getByRole("button", { name })).toBeInTheDocument();
  });

  describe("the window beside System Settings", () => {
    const COVERS = "System Settings opens on top of this window. Drag it aside to keep these lines in view.";
    const BESIDE = "Atlas moves beside System Settings so that you can read these steps.";
    const moves = (b: Backend) => b.called("window_beside_settings").map((a) => a.on);

    it("moves right after the button, shows the steps alone, and goes back when the permission is there", async () => {
      const b = await during("permissions", (f) => ((f.info.macos = "27.3"), (f.permissions = { accessibility: false, screen_recording: false })));
      expect(access()).toHaveTextContent(BESIDE);
      await click(`Allow ${WIDE}`);
      expect(b.calls.map((c) => c.cmd).filter((c) => /privacy|beside/.test(c))).toEqual(["atlas_open_privacy", "window_beside_settings"]);
      expect(moves(b)).toEqual([true]);
      expect(access()).toHaveTextContent("Press “Override System Protections”");
      expect(access()).not.toHaveTextContent("red warning with five points");
      expect(screen.getByTestId("permission-screen_recording")).not.toHaveTextContent("Quit & Reopen");
      b.state.permissions = { accessibility: true, screen_recording: false };
      await waitFor(() => expect(moves(b)).toEqual([true, false]), { timeout: 3000 });
      expect(screen.getByTestId("permission-screen_recording")).toHaveTextContent("Quit & Reopen");
    });

    it.each(["Do this later", "Finish later", "Back to the full window"])("%s brings it back", async (name) => {
      const b = await during("permissions", withoutAccess("27.3"));
      await click(`Allow ${WIDE}`);
      await click(name);
      expect(moves(b)).toEqual([true, false]);
    });

    it("in the settings too; leaving a page that moved nothing calls nothing", async () => {
      const f = settled();
      withoutAccess("27.3")(f);
      const b = await start(f);
      await go("Permissions");
      await go("Voice");
      expect(moves(b)).toEqual([]);
      await go("Permissions");
      await click(`Allow ${WIDE}`);
      await go("Home");
      expect(moves(b)).toEqual([true, false]);
    });

    it("goes back only after it has moved, when the person was faster", async () => {
      let there!: (v: null) => void;
      const b = await during("permissions", (f) => (withoutAccess("27.3")(f), (f.beside = new Promise((r) => (there = r)))));
      await click(`Allow ${WIDE}`);
      await click("Do this later");
      expect(moves(b)).toEqual([true]);
      await act(async () => there(null));
      expect(moves(b)).toEqual([true, false]);
    });

    it("says that System Settings covers the steps when it cannot move, and stays when nothing opened", async () => {
      const b = await during("permissions", (f) => (withoutAccess("27.3")(f), (f.refuse.window_beside_settings = "no")));
      await click(`Allow ${WIDE}`);
      expect(access()).toHaveTextContent(COVERS);
      expect(access()).not.toHaveTextContent(BESIDE);
      cleanup();
      const c = await during("permissions", (f) => (withoutAccess("27.3")(f), (f.refuse.atlas_open_privacy = "no")));
      await click(`Allow ${WIDE}`);
      expect([moves(b).length, moves(c).length]).toEqual([1, 0]);
    });
  });

  it("Screen Recording: says which of the two lists is the right one, before System Settings opens", async () => {
    await during("permissions", (f) => (f.permissions = { accessibility: true, screen_recording: false }));
    expect(within(screen.getByTestId("permission-screen_recording")).getAllByRole("listitem").map((li) => li.textContent)).toEqual([
      "Press + under the upper list, “Screen & System Audio Recording”. The lower list, “System Audio Recording Only”, is the wrong one. Is Atlas in the upper list already? Then just switch it on.",
      "Choose Atlas in your Applications folder and press “Add”.",
      "Press “Quit & Reopen”. Atlas opens again by itself.",
      ASKS,
    ]);
  });

  it.each([
    ["hold", "only from the moment you talk to it until", "To hear you, only while you talk to Atlas."],
    ["always", "only from the moment it hears someone speak until", "To hear you, the whole time Atlas is on."],
  ] as const)("says when Atlas looks and listens (%s), in the setup and in the settings", async (mode, looks, hears) => {
    const both = () => {
      expect(screen.getByRole("main")).toHaveTextContent(looks);
      expect(screen.getByTestId("permission-microphone")).toHaveTextContent(hears);
    };
    await during("permissions", (f) => (f.voice.mode = mode));
    both();
    cleanup();
    const f = settled();
    f.voice.mode = mode;
    await start(f);
    await go("Permissions");
    both();
  });

  it("shows no steps for what is allowed, or what macOS asks by itself", async () => {
    await during("permissions", (f) => (f.voice.microphone = "undetermined"));
    expect(screen.queryAllByRole("listitem").filter((li) => li.closest("main"))).toEqual([]);
  });

  it("names both when the version of macOS is not known", async () => {
    await during("permissions", withoutAccess(""));
    expect(access()).toHaveTextContent(`Accessibility, or ${WIDE}`);
    expect(access()).toHaveTextContent("macOS 27.3 and later show a red warning with five points");
  });

  it("names it the same when System Settings does not open, and in the settings", async () => {
    const f = settled();
    withoutAccess("27.3")(f);
    f.refuse.atlas_open_privacy = "no";
    await start(f);
    await go("Permissions");
    await click(`Allow ${WIDE}`);
    expect(access()).toHaveTextContent(`Privacy & Security, then ${WIDE}.`);
  });

  it("says nothing about the warning once the permission is there", async () => {
    await during("permissions", (f) => (f.info.macos = "27.3"));
    expect(access()).toHaveTextContent(WIDE);
    expect(access()).not.toHaveTextContent("warning");
  });

  it("lets macOS ask for the microphone once, and leads to System Settings after a no", async () => {
    const b = await during("permissions", (f) => (f.voice.microphone = "undetermined"));
    await click("Allow Microphone");
    expect(b.called("voice_mic_request")).toHaveLength(1);
    expect(screen.getByTestId("permission-microphone")).toHaveAttribute("data-granted", "true");
    cleanup();
    const c = await during("permissions", (f) => (f.voice.microphone = "denied"));
    await click("Allow Microphone");
    expect(c.called("voice_mic_request")).toEqual([]);
    expect(c.called("atlas_open_privacy")).toEqual([{ pane: "microphone" }]);
  });

  it("ends with the keys to hold, which go down while the microphone is open", async () => {
    const b = await during("try");
    expect(screen.getByText("Hold the keys and say what you want")).toBeInTheDocument();
    const keys = screen.getByRole("img", { name: "Control Option Space" });
    expect(keys).toHaveAttribute("data-down", "false");
    await act(() => b.setVoice({ listening: true }));
    await act(() => b.emit("atlas://transcript", { type: "transcript", session: 1, text: "open Notes", stage: "partial" }));
    expect(keys).toHaveAttribute("data-down", "true");
    expect(screen.getByText("“open Notes”")).toBeInTheDocument();
  });

  it.each([
    ["failed", "The input tap could not start."],
    ["needs_permission", "Atlas needs Accessibility."],
  ] as const)("the last page says why Atlas is not ready (%s) and invites nobody to talk", async (availability, reason) => {
    await during("try", (f) => {
      f.status = { ...f.status, availability, reason };
      f.refuse.atlas_set_enabled = "no";
    });
    const page = screen.getByRole("main");
    expect(page).toHaveTextContent(reason);
    expect(page).not.toHaveTextContent(/Hold the keys|Let go when|For example|works in every app/);
  });

  it("the last page starts Atlas and then invites to talk", async () => {
    const b = await during("try", (f) => (f.status = { ...f.status, availability: "stopped" }));
    expect(b.called("atlas_set_enabled")).toEqual([{ on: true }]);
    expect(screen.getByText("Hold the keys and say what you want")).toBeInTheDocument();
  });

  it("the last page tells what to say when Atlas always listens", async () => {
    await during("try", (f) => (f.voice = { ...f.voice, mode: "always", listening: true }));
    const page = screen.getByRole("main");
    expect(page).toHaveTextContent("Just say it: “Open Notes”");
    expect(page).toHaveTextContent("“What does this button do?”");
    expect(page).not.toHaveTextContent(/the keys|“Atlas,/);
  });

  it("the last page says the name first where the person wants that", async () => {
    await during("try", (f) => ((f.voice = { ...f.voice, mode: "always", listening: true }), (f.settings.name_required = true)));
    const page = screen.getByRole("main");
    expect(page).toHaveTextContent("Say: “Atlas, open Notes”");
    expect(page).toHaveTextContent("“Atlas, what does this button do?”");
  });

  const cannot = { type: "say", text: "The speech model is not installed yet.", kind: "error" };
  it.each(["welcome", "permissions", "planner", "voice", "model"])("%s: a press of the keys that Atlas cannot take is explained", async (step) => {
    const b = await during(step, (f) => (f.status = { ...f.status, availability: "stopped" }));
    await act(() => b.emit("atlas://say", { ...cannot, text: "Some other line.", kind: "say" }));
    expect(screen.getByRole("main")).not.toHaveTextContent("Some other line.");
    await act(() => b.emit("atlas://say", cannot));
    expect(screen.getByRole("main")).toHaveTextContent(cannot.text);
    await act(async () => void fireEvent.click(document.querySelector(".setup-foot .btn:last-child")!));
    expect(screen.getByRole("main")).not.toHaveTextContent(cannot.text);
  });

  it("brings that sentence into view", async () => {
    const b = await during("planner", (f) => (f.status = { ...f.status, availability: "stopped" }));
    const scrolled = vi.fn();
    (screen.getByRole("main") as HTMLElement).scrollTo = scrolled;
    await act(() => b.emit("atlas://say", cannot));
    expect(scrolled).toHaveBeenCalledWith(0, 0);
  });

  it("explains it also while Atlas runs: nothing is drawn on the screen during the setup", async () => {
    const b = await during("voice");
    await act(() => b.emit("atlas://say", cannot));
    expect(screen.getByRole("main")).toHaveTextContent(cannot.text);
  });

  it("the last page shows all that Atlas says, and its question", async () => {
    const b = await during("try");
    const page = screen.getByRole("main");
    const say = (text: string, kind = "say") => act(() => b.emit("atlas://say", { type: "say", text, kind }));
    const state = (name: string) => act(() => b.emit("atlas://state", { type: "state", state: name, voice: "connected", reason: null }));
    await say("I can’t hear you.", "error");
    expect(screen.getAllByRole("alert").map((a) => a.textContent)).toEqual(["I can’t hear you."]);
    await act(() => b.emit("atlas://transcript", { type: "transcript", session: 1, text: "open the note", stage: "final" }));
    expect(page).not.toHaveTextContent("I can’t hear you.");
    await state("thinking");
    await say("Looking for your note.");
    expect(page).toHaveTextContent("Looking for your note.");
    await say("Which note do you mean?", "ask");
    expect(page).toHaveTextContent("Which note do you mean?");
    await act(() => b.emit("atlas://confirm", { type: "confirm", id: "a", summary: "Delete the note", app: "Notes", reason: "lexicon", detail: null, expires_at_ms: Date.now() + 30_000 }));
    expect(screen.getByRole("group", { name: "Atlas asks first" })).toHaveTextContent("Delete the note");
    await act(() => b.emit("atlas://answer", { type: "answer", text: "It is the one from Monday.", x: null, y: null, w: null, h: null }));
    await state("idle");
    expect(page).toHaveTextContent("“open the note”: It is the one from Monday.");
  });

  it("stays and says so when the end of the setup cannot be saved", async () => {
    const b = await during("try", (f) => (f.refuse.onboarding_set = "The settings could not be saved."));
    await click("Finish");
    expect(heading()).toBe("Try it");
    expect(screen.getByRole("alert")).toHaveTextContent("The settings could not be saved.");
    delete b.state.refuse.onboarding_set;
    await click("Finish");
    expect(heading()).toBe("Ready");
  });

  it("says when something from before is missing on the last page", async () => {
    await during("try", (f) => (f.voice = { ...fresh().voice, microphone: "granted" }));
    expect(screen.getByText(/still missing/)).toBeInTheDocument();
  });
});

describe("the planner cards", () => {
  const body = () => screen.getByRole("main").textContent ?? "";

  it("Claude: not installed, then installed but not signed in, then ready, all by itself", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    const b = await during("planner", (f) => (f.claude = fresh().claude));
    expect(body()).toContain("curl -fsSL https://claude.ai/install.sh | bash");
    expect(button("Do this later")).toBeInTheDocument();
    b.state.claude = { ...settled().claude, signed_in: false };
    await act(() => vi.advanceTimersByTimeAsync(4100));
    expect(body()).toContain("Claude Code is installed, but you are not signed in.");
    b.state.claude = settled().claude;
    await act(() => vi.advanceTimersByTimeAsync(4100));
    expect(body()).toContain("Claude Code 2.1.0 is installed and signed in.");
    expect(button("Continue")).toBeInTheDocument();
  });

  const tag = () => document.querySelector(".card .tag")?.textContent ?? null;

  it("says that a choice is in use only when it can work now, and what is missing otherwise", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    const b = await during("planner", (f) => ((f.planner.planner = "none"), (f.model = fresh().model), (f.claude = fresh().claude)));
    expect(tag()).toBe("Not ready yet");
    expect(body()).toContain("This needs the fast model, which is not on your Mac yet.");
    await act(() => b.setModel({ state: "ready" }));
    expect(tag()).toBe("In use");
    await choose("Use my Claude subscription");
    expect(tag()).toBe("Not ready yet");
    expect(body()).toContain("Claude Code is not installed.");
    b.state.claude = { ...settled().claude, signed_in: false };
    await act(() => vi.advanceTimersByTimeAsync(4100));
    expect(tag()).toBe("Not ready yet");
    b.state.claude = settled().claude;
    await act(() => vi.advanceTimersByTimeAsync(4100));
    expect(tag()).toBe("In use");
  });

  it("claims nothing while it is still looking for the app", async () => {
    await during("planner", (f) => (f.refuse.claude_probe = "no"));
    expect(tag()).toBeNull();
  });

  it("an API key that is missing is named", async () => {
    await during("planner", (f) => ((f.planner.planner = "api:some-model"), (f.provider = { ...f.provider, model: "some-model", has_key: false })));
    expect(tag()).toBe("Not ready yet");
    expect(body()).toContain("No API key is saved.");
  });

  it("Claude: a new choice begins with Opus 5.6, and says so", async () => {
    const b = await during("planner", (f) => (f.planner.planner = "none"));
    await choose("Use my Claude subscription");
    expect(b.called("atlas_planner_set")).toEqual([{ planner: "claude:claude-opus-5-6" }]);
    expect(b.state.planner.effort).toBe("low");
    expect(body()).toContain("Model: Opus 5.6.");
  });

  it("recommends Opus 5.6 first, says what Sonnet is good for, and leaves a model that is set alone", async () => {
    const options = () => within(screen.getByLabelText("Model")).getAllByRole("option").map((o) => o.textContent);
    const b = await start(settled());
    await go("Planner");
    expect(options()).toEqual(["Opus 5.6 (recommended)", "Sonnet", "Haiku"]);
    expect(screen.getByLabelText("Model")).toHaveValue("claude:sonnet");
    expect(body()).toContain("Sonnet uses less of your plan’s limit.");
    await choose("Use my Claude subscription");
    expect(b.called("atlas_planner_set")).toEqual([]);
    cleanup();
    const f = settled();
    f.planner.planner = "claude:opus";
    await start(f);
    await go("Planner");
    expect(options()).toEqual(["Opus 5.6 (recommended)", "Sonnet", "Haiku", "Opus"]);
    expect(screen.getByLabelText("Model")).toHaveValue("claude:opus");
  });

  it("names the model that is used and where to change it", async () => {
    await during("planner");
    expect(body()).toContain("Model: Sonnet. You can change it in Settings, under Planner.");
    cleanup();
    const f = settled();
    f.planner.planner = "claude:opus";
    await start(f);
    await go("Planner");
    expect(body()).toContain("Model: Opus. You can change it below, under Options.");
  });

  it("ChatGPT: chosen with one click, with OpenAI's own commands and no login of Atlas' own", async () => {
    const b = await during("planner", (f) => (f.codex = fresh().codex));
    await choose("Use my ChatGPT plan");
    expect(b.called("atlas_planner_set")).toMatchObject([{ planner: "chatgpt:default" }]);
    expect(body()).toContain("codex login");
    expect(body()).toContain("go to OpenAI, through your Codex app");
    expect(document.querySelector("input[type=password]")).toBeNull();
  });

  it("says when it cannot tell whether the person is signed in", async () => {
    await during("planner", (f) => (f.planner.planner = "chatgpt:default"));
    await waitFor(() => expect(body()).toContain("can’t see whether you are signed in"));
  });

  const PINNED = "curl -fsSL https://chatgpt.com/codex/install.sh | sh -s -- --release 0.180.0";

  it("ChatGPT: a Codex that is newer than the checked one is a problem, with the way out, until it is gone", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    const b = await during("planner", (f) => {
      f.planner.planner = "chatgpt:default";
      f.codex = { ...f.codex, version: "0.181.0", signed_in: true, supported: false };
    });
    expect(body()).toContain("0.181.0");
    expect(body()).toContain(PINNED);
    expect(body()).not.toContain("is installed and signed in");
    expect(button("Do this later")).toBeInTheDocument();
    b.state.codex = { ...b.state.codex, version: "0.180.0", supported: true };
    await act(() => vi.advanceTimersByTimeAsync(4100));
    expect(body()).toContain("Codex 0.180.0 is installed and signed in.");
    expect(button("Continue")).toBeInTheDocument();
  });

  it("ChatGPT: installs the checked version, or the newest when none is known", async () => {
    await during("planner", (f) => ((f.planner.planner = "chatgpt:default"), (f.codex = fresh().codex)));
    await waitFor(() => expect(body()).toContain(PINNED));
    cleanup();
    await during("planner", (f) => ((f.planner.planner = "chatgpt:default"), (f.codex = { ...fresh().codex, checked_version: null })));
    await waitFor(() => expect(body()).toContain("codex/install.sh | sh"));
    expect(body()).not.toContain("--release");
  });

  it("API key: says that the Keychain could not be read, not that a key is missing, until one is saved", async () => {
    const locked = "The Keychain could not be read.";
    await during("planner", (f) => {
      f.planner.planner = "api:some-model";
      f.provider = { ...f.provider, model: "some-model", has_key: false, key_error: locked };
    });
    expect(body()).toContain(locked);
    expect(button("Do this later")).toBeInTheDocument();
    await click("Save");
    expect(screen.getAllByRole("alert").map((a) => a.textContent)).toEqual([locked]);
    expect(body()).not.toContain("Paste your key too.");
    fireEvent.change(screen.getByLabelText("Key"), { target: { value: "made-up" } });
    await click("Save");
    expect(body()).not.toContain(locked);
    expect(button("Continue")).toBeInTheDocument();
  });

  it("shows a planner that was refused as not in use", async () => {
    await during("planner", (f) => (f.refuse.atlas_planner_set = "The settings could not be saved."));
    await choose("No planner");
    expect(screen.getByRole("alert")).toHaveTextContent("The settings could not be saved.");
    expect(screen.getByText("In use").closest("label")).toHaveTextContent("Use my Claude subscription");
  });

  it("no planner: everything stays here, but the fast model is needed", async () => {
    const b = await during("planner", (f) => (f.model = fresh().model));
    await choose("No planner");
    expect(b.called("atlas_planner_set")).toMatchObject([{ planner: "none" }]);
    expect(body()).toContain("your screen stay on your Mac");
    expect(body()).toContain("This needs the fast model");
    expect(button("Do this later")).toBeInTheDocument();
  });

  it("a model on this Mac: used only once it is filled in", async () => {
    const b = await during("planner");
    await choose("Use a model on this Mac");
    await click("Use it");
    expect(screen.getByRole("alert")).toHaveTextContent("Enter the name of a model.");
    expect(b.called("atlas_planner_set")).toEqual([]);
    await choose("Ollama");
    fireEvent.change(screen.getByLabelText("Model"), { target: { value: "some-model:8b" } });
    await click("Use it");
    expect(b.called("atlas_planner_set")).toMatchObject([{ planner: "local:some-model:8b", localUrl: "http://localhost:11434/v1" }]);
  });

  it("a model on this Mac: the address is the one Atlas has, and the window keeps none itself", async () => {
    const b = await during("planner", (f) => (f.planner.local_url = "http://localhost:8080/v1"));
    await choose("Use a model on this Mac");
    expect(screen.getByLabelText("Address")).toHaveValue("http://localhost:8080/v1");
    fireEvent.change(screen.getByLabelText("Address"), { target: { value: "http://localhost:9999/v1" } });
    fireEvent.change(screen.getByLabelText("Model"), { target: { value: "some-model" } });
    await click("Use it");
    expect(body()).toContain("your screen stay on your Mac");
    expect(JSON.stringify({ ...localStorage })).not.toContain("9999");
    await choose("No planner");
    await choose("Use a model on this Mac");
    expect(screen.getByLabelText("Address")).toHaveValue("http://localhost:9999/v1");
    expect(b.state.planner.planner).toBe("none");
  });

  it("shows how the test went, good and bad", async () => {
    const b = await during("planner");
    await waitFor(() => button("Test the planner"));
    await click("Test the planner");
    expect(body()).toContain("The planner answered in 1.2 seconds");
    b.state.test = { ok: false, ms: null, error: "You have reached the limit of your plan." };
    await click("Test the planner");
    expect(screen.getByRole("alert")).toHaveTextContent("You have reached the limit of your plan.");
  });
});

describe("the API key", () => {
  const KEY = "made-up-key";
  const nowhere = () => {
    expect(document.documentElement.outerHTML).not.toContain(KEY);
    for (const i of document.querySelectorAll("input")) expect(i.value).not.toContain(KEY);
    expect(JSON.stringify({ ...localStorage })).not.toContain(KEY);
    expect(JSON.stringify({ ...sessionStorage })).not.toContain(KEY);
  };
  const fill = async () => {
    await choose("Use an API key");
    const field = screen.getByLabelText<HTMLInputElement>("Key");
    expect(field.type).toBe("password");
    field.value = KEY;
    fireEvent.input(field);
    fireEvent.change(screen.getByLabelText("Model"), { target: { value: "some-model" } });
    await click("Save and use");
  };

  it("is sent once, kept nowhere in the window and never shown again", async () => {
    const b = await during("planner");
    await fill();
    expect(b.called("provider_set")).toEqual([{ preset: "openai", base_url: "", model: "some-model" }]);
    expect(b.called("provider_key_set")).toEqual([{ key: KEY }]);
    expect(b.called("atlas_planner_set")).toMatchObject([{ planner: "api:some-model" }]);
    expect(JSON.stringify(b.calls).split(KEY)).toHaveLength(2);
    expect(screen.getByText("Saved in your Mac’s Keychain")).toBeInTheDocument();
    nowhere();
    await click("Replace…");
    nowhere();
  });

  it("is gone from the window also when it is refused, and the planner stays as it was", async () => {
    const b = await during("planner", (f) => (f.refuse.provider_key_set = "The Keychain is locked."));
    await fill();
    expect(screen.getByRole("alert")).toHaveTextContent("The Keychain is locked.");
    expect(b.called("atlas_planner_set")).toEqual([]);
    nowhere();
  });

  it("is never sent to another service: changing the service empties the field", async () => {
    await during("planner");
    await choose("Use an API key");
    const field = screen.getByLabelText<HTMLInputElement>("Key");
    field.value = KEY;
    await choose("OpenRouter");
    nowhere();
  });

  it("is asked for when it is missing, and can be removed", async () => {
    const b = await during("planner");
    await choose("Use an API key");
    fireEvent.change(screen.getByLabelText("Model"), { target: { value: "some-model" } });
    await click("Save and use");
    expect(screen.getByRole("alert")).toHaveTextContent("Paste your key too.");
    expect(b.called("provider_key_set")).toEqual([]);
    await fill();
    await click("Remove");
    expect(b.called("provider_key_clear")).toHaveLength(1);
    expect(screen.getByLabelText("Key")).toBeInTheDocument();
  });
});

describe("downloads", () => {
  it("the fast model: start, progress, ready", async () => {
    const b = await during("model", (f) => (f.model = fresh().model));
    await click("Download Sleight-2B");
    expect(b.called("model_install")).toHaveLength(1);
    await act(() => b.setModel({ step: "model", done_bytes: MODEL_BYTES / 4 }));
    expect(screen.getByRole("progressbar")).toHaveAttribute("aria-valuenow", "25");
    expect(screen.getByText("552 MB of 2.2 GB")).toBeInTheDocument();
    expect(button("Continue")).toBeInTheDocument();
    await act(() => b.setModel({ state: "ready", step: null, done_bytes: MODEL_BYTES, version: "0.3" }));
    expect(screen.queryByRole("progressbar")).not.toBeInTheDocument();
    expect(screen.getByText("Sleight-2B is on your Mac and ready.")).toBeInTheDocument();
  });

  it("can be stopped, and goes on from what is there", async () => {
    const b = await during("model", (f) => (f.model = { ...fresh().model, state: "installing", step: "model", done_bytes: 1.1e9 }));
    await click("Stop");
    expect(b.called("model_cancel")).toHaveLength(1);
    await click("Continue the download");
    expect(b.called("model_install")).toHaveLength(1);
  });

  it.each([
    ["tools", "Getting the tools…"],
    ["python", "Setting up Python…"],
    ["packages", "Installing packages…"],
    ["check", "Checking every file…"],
  ] as const)("names the step %s and shows no number that nobody knows", async (step, words) => {
    await during("model", (f) => (f.model = { ...fresh().model, state: "installing", step, done_bytes: 0 }));
    expect(screen.getByText(words)).toBeInTheDocument();
    const bar = screen.getByRole("progressbar");
    expect(bar).not.toHaveAttribute("aria-valuenow");
    expect(screen.getByRole("main")).not.toHaveTextContent(/\d of|left/);
  });

  it.each(["The download needs an internet connection.", "The server of the download does not answer.", "The connection broke off.", "Python could not be downloaded.", "The Python packages could not be downloaded."])("explains a proxy after: %s", async (error) => {
    await during("model", (f) => (f.model = { ...fresh().model, state: "failed", error }));
    expect(screen.getByRole("main")).toHaveTextContent(error);
    expect(screen.getByRole("main")).toHaveTextContent("can’t download through a proxy");
  });

  it("does not blame the network for a full disk", async () => {
    await during("model", (f) => (f.model = { ...fresh().model, state: "failed", error: "The disk is full." }));
    expect(screen.getByRole("main")).not.toHaveTextContent("proxy");
  });

  it("says what went wrong and offers to try again", async () => {
    const b = await during("model", (f) => (f.model = { ...fresh().model, state: "failed", error: "A file was damaged on the way." }));
    expect(screen.getByRole("alert")).toHaveTextContent("A file was damaged on the way.");
    await click("Try again");
    expect(b.called("model_install")).toHaveLength(1);
  });

  it.each([
    ["model", "model_log_open", (f: Fake): void => void (f.model = { ...fresh().model, state: "failed", error: "The installation broke off." })],
    ["voice", "voice_log_open", (f: Fake): void => void (f.voice = { ...f.voice, state: "failed", error: "The installation broke off." })],
  ] as const)("%s: shows the log of what failed, and says so when it cannot", async (step, cmd, failed) => {
    const b = await during(step, failed);
    await click("Show log");
    expect(b.called(cmd)).toEqual([{}]);
    expect(screen.getAllByRole("alert")).toHaveLength(1);
    b.state.refuse[cmd] = "The folder could not be opened.";
    await click("Show log");
    expect(screen.getByRole("main")).toHaveTextContent("The folder could not be opened.");
  });

  it("offers no log as long as nothing failed", async () => {
    await during("model", (f) => (f.model = fresh().model));
    expect(screen.queryByRole("button", { name: "Show log" })).not.toBeInTheDocument();
  });

  it("does not begin on a full disk", async () => {
    await during("model", (f) => (f.model = { ...fresh().model, free_bytes: 3e9 }));
    expect(screen.getByText(/Your disk has 3\.0 GB free, but 3\.3 GB are needed/)).toBeInTheDocument();
    expect(button("Download Sleight-2B")).toBeDisabled();
  });

  it("goes by the size of the files when it is not told what it needs", async () => {
    await during("model", (f) => (f.model = { ...fresh().model, need_bytes: null, free_bytes: 1e9 }));
    expect(screen.getByText(/Your disk has 1\.0 GB free, but 2\.2 GB are needed/)).toBeInTheDocument();
  });

  it.each(["model", "voice"] as const)("%s: notices by itself that there is room again, also after a failure", async (step) => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    const b = await during(step, (f) => void (f[step] = { ...f[step], state: "failed", done_bytes: 0, free_bytes: 1e8, error: "There is not enough free space on the disk." } as never));
    expect(button("Try again")).toBeDisabled();
    b.state[step].free_bytes = 9e9;
    await act(() => vi.advanceTimersByTimeAsync(5100));
    expect(button("Try again")).toBeEnabled();
  });

  it("explains a Mac that cannot run the fast model, without a button", async () => {
    await during("model", (f) => (f.model = { ...fresh().model, state: "unsupported", error: "The fast model needs a newer Mac." }));
    expect(screen.getByText(/The fast model needs a newer Mac\. Atlas works without it/)).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: /Download/ })).not.toBeInTheDocument();
  });

  it("the speech model works the same way", async () => {
    const b = await during("voice", (f) => (f.voice = { ...fresh().voice, microphone: "granted" }));
    await click("Download the speech model");
    expect(b.called("voice_install")).toHaveLength(1);
    await act(() => b.setVoice({ step: "model", done_bytes: VOICE_BYTES / 2 }));
    expect(screen.getByRole("progressbar")).toHaveAttribute("aria-valuenow", "50");
  });
});

describe("voice", () => {
  it("records new keys, and Esc leaves them as they are", async () => {
    const b = await during("voice");
    await click("Change: Keys");
    fireEvent.keyDown(window, { code: "KeyJ" });
    expect(screen.getByText(/Use Control, Option or Command/)).toBeInTheDocument();
    fireEvent.keyDown(window, { code: "Escape" });
    expect(b.called("voice_set")).toEqual([]);
    await click("Change: Keys");
    await act(async () => void fireEvent.keyDown(window, { code: "KeyJ", ctrlKey: true, metaKey: true }));
    expect(b.called("voice_set")).toEqual([{ mode: "hold", shortcut: "ctrl+cmd+j" }]);
  });

  it("shows the backend's reason when another app has the keys", async () => {
    await during("voice", (f) => (f.refuse.voice_set = "Another app already uses these keys."));
    await choose("Press once to start and stop");
    expect(screen.getByRole("alert")).toHaveTextContent("Another app already uses these keys.");
    expect(screen.getByRole("radio", { name: "Hold the keys and speak" })).toBeChecked();
  });

  it("always listening: no keys, what that means, and the name only for those who want it", async () => {
    const b = await during("voice");
    expect(screen.getByRole("radio", { name: "Hold the keys and speak" })).toBeChecked();
    expect(screen.queryByRole("switch")).not.toBeInTheDocument();
    await choose("Always listening: no key needed");
    expect(b.called("voice_set")).toEqual([{ mode: "always", shortcut: "ctrl+option+space" }]);
    const page = screen.getByRole("main");
    expect(screen.queryByRole("button", { name: "Change: Keys" })).not.toBeInTheDocument();
    expect(page).toHaveTextContent("The microphone is open the whole time Atlas is on. The sound never leaves your Mac.");
    expect(page).toHaveTextContent("Atlas takes what sounds like a request and leaves the rest alone. If it reacts to talk in the room, switch on “Only when I say ‘Atlas’ first” below.");
    expect(page).toHaveTextContent("To say yes to a question, press Return or click.");
    expect(page).toHaveTextContent("never sent. The microphone is open the whole time Atlas is on.");
    const name = screen.getByRole("switch", { name: "Only when I say “Atlas” first" });
    expect(name).not.toBeChecked();
    await act(async () => void fireEvent.click(name));
    expect(b.called("atlas_settings_set")).toEqual([{ patch: { name_required: true } }]);
    expect(name).toBeChecked();
    expect(page).toHaveTextContent("Atlas reacts only to sentences that begin with “Atlas”. To say yes to a question, press Return or click.");
    expect(page).not.toHaveTextContent("leaves the rest alone");
  });

  // The name counts with the keys too, so the switch must not be out of reach there.
  it.each(["hold", "toggle"] as const)("%s: the name can be switched off again", async (mode) => {
    const b = await during("voice", (f) => ((f.voice.mode = mode), (f.settings.name_required = true)));
    const name = screen.getByRole("switch", { name: "Only when I say “Atlas” first" });
    expect(name).toBeChecked();
    await act(async () => void fireEvent.click(name));
    expect(b.state.settings.name_required).toBe(false);
  });

  describe("always listening without the name: what is said in the room goes to the planner", () => {
    const ROOM = /somebody else in the room/;
    const page = () => screen.getByRole("main");
    const always = (f: Fake) => void (f.voice.mode = "always");
    const named = (f: Fake) => void (f.settings.name_required = true);

    it("is said at the choice, before it is made, and not once the name is asked for", async () => {
      await during("voice");
      const choice = () => screen.getByRole("radio", { name: "Always listening: no key needed" });
      const SAYS = "Every sentence Atlas hears then goes to your planner, also one meant for somebody else in the room.";
      expect(choice()).toHaveAccessibleDescription(expect.stringContaining(SAYS));
      await choose("Always listening: no key needed");
      expect(choice()).toHaveAccessibleDescription(expect.stringContaining(SAYS));
      await act(async () => void fireEvent.click(screen.getByRole("switch", { name: "Only when I say “Atlas” first" })));
      expect(page()).not.toHaveTextContent(ROOM);
    });

    it.each([
      ["none", undefined],
      ["local:some-model", "http://localhost:1234/v1"],
    ])("stays on this Mac with the planner %s", async (planner, local_url) => {
      const f = settled();
      f.planner = { ...f.planner, planner, local_url };
      await start(f);
      await go("Voice");
      expect(page()).toHaveTextContent("Every sentence Atlas hears then stays on this Mac, also one meant for somebody else in the room.");
      expect(page()).not.toHaveTextContent("goes to your planner");
    });

    it("is said on the planner page of the setup, also after the switch for the name was used", async () => {
      await during("planner", always);
      expect(page()).toHaveTextContent("While Atlas is on, every sentence it hears goes to Anthropic, through your Claude Code app, with what is on the screen, also one meant for somebody else in the room.");
      expect(page()).not.toHaveTextContent("While you talk to Atlas");
      await click("Continue");
      await act(async () => void fireEvent.click(screen.getByRole("switch", { name: "Only when I say “Atlas” first" })));
      await click("Back");
      expect(page()).toHaveTextContent("While you talk to Atlas and while it works, your request");
      expect(page()).not.toHaveTextContent(ROOM);
    });

    it("is said on the Privacy page, and only then", async () => {
      for (const [change, room] of [[() => {}, false], [always, true], [(f: Fake) => (always(f), named(f)), false]] as const) {
        const f = settled();
        change(f);
        await start(f);
        await go("Privacy");
        if (room) expect(page()).toHaveTextContent("From every sentence Atlas hears, also one meant for somebody else in the room, until the request is done: what was said,");
        else expect(page()).toHaveTextContent("From the moment you start to talk until the request is done: what you ask,");
        expect(ROOM.test(page().textContent ?? "")).toBe(room);
        cleanup();
      }
    });
  });

  it("the settings offer the same ways to talk, and to switch it off", async () => {
    await start(settled());
    await go("Voice");
    expect(screen.getAllByRole("radio").map((r) => (r as HTMLInputElement).labels?.[0].querySelector(".card-title")?.textContent)).toEqual(["Hold the keys and speak", "Press once to start and stop", "Always listening: no key needed", "Off"]);
    await choose("Always listening: no key needed");
    expect(screen.getByRole("switch", { name: "Only when I say “Atlas” first" })).not.toBeChecked();
    await go("Permissions");
    expect(screen.getByTestId("permission-microphone")).toHaveTextContent("To hear you, the whole time Atlas is on.");
  });

  it("the test shows the level and the words, and closes the microphone when the page is left", async () => {
    const b = await during("voice");
    await click("Test your voice");
    await act(() => b.emit("atlas://voice-level", { level: 0.5, text: "hello there" }));
    expect(screen.getByRole("meter")).toHaveAttribute("aria-valuenow", "50");
    expect(screen.getByText("“hello there”")).toBeInTheDocument();
    await click("Continue");
    expect(b.called("voice_test")).toEqual([{ on: true }, { on: false }]);
  });
});

describe("Home", () => {
  it("always listening: shows no keys, but what to say and whether the microphone is open", async () => {
    const f = settled();
    f.voice = { ...f.voice, mode: "always", listening: true };
    const b = await start(f);
    const talk = () => document.querySelector(".talk")!;
    expect(screen.queryByRole("img", { name: "Control Option Space" })).not.toBeInTheDocument();
    expect(talk()).toHaveTextContent("Just say it: “Open Notes”");
    expect(talk()).toHaveTextContent("I’m listening. No key needed.");
    expect(heading()).toBe("Listening");
    expect(screen.getByRole("main")).toHaveTextContent("“Make the text bigger”");
    await act(() => b.emit("atlas://transcript", { type: "transcript", session: 1, text: "open my", stage: "partial" }));
    expect(talk()).toHaveTextContent("“open my”");
    await act(() => b.setVoice({ listening: false }));
    expect(talk()).not.toHaveTextContent("I’m listening");
  });

  it("says the name first when it is switched on, also in the examples for the keys", async () => {
    await start(settled());
    await go("Voice");
    await choose("Always listening: no key needed");
    await act(async () => void fireEvent.click(screen.getByRole("switch", { name: "Only when I say “Atlas” first" })));
    await go("Home");
    expect(document.querySelector(".talk")).toHaveTextContent("Say: “Atlas, open Notes”");
    expect(screen.getByRole("main")).toHaveTextContent("“Atlas, make the text bigger”");
    await go("Voice");
    await choose("Hold the keys and speak");
    await go("Home");
    expect(screen.getByRole("main")).toHaveTextContent("“Atlas, make the text bigger”");
  });

  // `voice: connected` says that the keys would open the microphone, not that it is open.
  it("does not claim to listen while the microphone is closed", async () => {
    const b = await start(settled());
    await act(() => b.emit("atlas://state", { type: "state", state: "idle", voice: "connected", reason: null }));
    const keys = screen.getByRole("img", { name: "Control Option Space" });
    expect([heading(), keys.dataset.down]).toEqual(["Ready", "false"]);
    await act(() => b.setVoice({ listening: true }));
    expect([heading(), keys.dataset.down]).toEqual(["Listening", "true"]);
    await act(() => b.setVoice({ listening: false }));
    expect([heading(), keys.dataset.down]).toEqual(["Ready", "false"]);
  });

  it("never says Ready above something that has to be fixed first, and leads to the page that fixes it", async () => {
    await start({ ...settled(), voice: { ...fresh().voice, microphone: "denied" } });
    expect(heading()).toBe("Almost ready");
    const todo = within(screen.getByRole("list", { name: "To do" })).getAllByRole("listitem");
    expect(todo.map((li) => li.querySelector("strong")?.textContent)).toEqual(["Atlas can’t understand you yet", "Atlas can’t hear you"]);
    await act(async () => void fireEvent.click(within(todo[1]).getByRole("button")));
    expect(heading()).toBe("Permissions");
  });

  it("says that the app rules cannot be read, once, and leads to them", async () => {
    const sentence = "Your app rules cannot be read, so Atlas will not act in any app.";
    const f = settled();
    f.refuse.atlas_policy_get = sentence;
    f.status = { ...f.status, availability: "failed", reason: sentence };
    await start(f);
    expect(heading()).toBe("Atlas could not start");
    const todo = within(screen.getByRole("list", { name: "To do" })).getByRole("listitem");
    expect(todo).toHaveAttribute("data-blocks", "true");
    expect(todo).toHaveTextContent(sentence);
    expect(screen.getAllByText(sentence)).toHaveLength(1);
    await act(async () => void fireEvent.click(within(todo).getByRole("button")));
    expect(heading()).toBe("App rules");
  });

  it("offers Stop only while there is something to stop", async () => {
    const b = await start(settled());
    expect(screen.queryByRole("button", { name: "Stop" })).not.toBeInTheDocument();
    await act(() => b.emit("atlas://state", { type: "state", state: "acting", voice: "absent", reason: null }));
    await click("Stop");
    expect(b.called("atlas_stop")).toHaveLength(1);
  });

  it("says that Atlas waits for a moment on the screen, and offers Stop", async () => {
    const b = await start(settled());
    await act(() => b.emit("atlas://state", { type: "state", state: "waiting", voice: "connected", reason: null }));
    expect(heading()).toBe("Waiting for the right moment");
    expect(button("Stop")).toBeInTheDocument();
  });

  it("Fast model: names a model of the person's own, and what is wrong with it", async () => {
    const f = settled();
    f.model.other_model = { folder: "/Users/dev/my-model", problem: null };
    const b = await start(f);
    await go("Fast model");
    const page = screen.getByRole("main");
    expect(page).toHaveTextContent("Using your own model from /Users/dev/my-model. Atlas has not checked it.");
    const problem = "The folder in small_model_folder has no config.json or no atlas.json.";
    await act(() => b.setModel({ other_model: { folder: "/Users/dev/my-model", problem } }));
    expect(page).toHaveTextContent(`Your own model in /Users/dev/my-model cannot be used, so no fast model is running. ${problem}`);
    expect(page).not.toHaveTextContent("Using your own model");
    await act(() => b.setModel({ other_model: null }));
    expect(page).not.toHaveTextContent(/your own model/i);
  });

  it("lists what was said and what became of it", async () => {
    const b = await start(settled());
    await act(async () => {
      await b.emit("atlas://transcript", { type: "transcript", session: 1, text: "Open Notes", stage: "final" });
      await b.emit("atlas://state", { type: "state", state: "thinking", voice: "absent", reason: null });
      await b.emit("atlas://say", { type: "say", text: "Notes is open.", kind: "say" });
      await b.emit("atlas://state", { type: "state", state: "idle", voice: "absent", reason: null });
    });
    const list = screen.getByRole("region", { name: "This session" });
    expect(list).toHaveTextContent("Open Notes");
    expect(list).toHaveTextContent("Notes is open.");
  });

  it("switches Atlas off and on", async () => {
    const b = await start(settled());
    const toggle = screen.getByRole("switch", { name: "Atlas on" });
    await act(async () => void fireEvent.click(toggle));
    expect(b.called("atlas_set_enabled")).toEqual([{ on: false }]);
    expect(heading()).toBe("Switched off");
    expect(toggle).not.toBeChecked();
  });
});

describe("what it says about privacy", () => {
  const body = () => screen.getByRole("main").textContent ?? "";

  // The planner is asked at the same time as the fast model and hears what was done (docs/PRIVACY.md), so with a
  // planner in the cloud no step may be promised to stay here.
  it("never promises that a step of the fast model stays on the Mac", async () => {
    await start(settled());
    for (const page of ["Privacy", "Fast model"]) {
      await go(page);
      expect(body(), page).not.toMatch(/steps never leave|without asking the planner|When the planner is needed/);
    }
    await go("Privacy");
    expect(body()).toContain("To Anthropic, through your Claude Code app");
    expect(body()).toContain("From the moment you start to talk");
  });

  it("says that all stays here only with no planner or a local one", async () => {
    await start({ ...settled(), planner: { planner: "none", effort: "low" } });
    await go("Privacy");
    expect(screen.getAllByText("Stays on your Mac")).toHaveLength(2);
  });

  it("shows the address when the browser does not open, so that nobody is stuck", async () => {
    const f = settled();
    f.refuse["plugin:opener|open_url"] = "not allowed";
    await start(f);
    await go("About");
    await click(/MIT/);
    expect(body()).toContain("https://github.com/xyrod6/atlas/blob/main/LICENSE");
  });
});

it("About credits the work of others also without the list", async () => {
  const f = settled();
  f.refuse.app_credits = "command app_credits not found";
  const b = await start(f);
  await go("About");
  expect(screen.getByRole("main")).toHaveTextContent("Parakeet v3 by NVIDIA, for speechCC BY 4.0");
  await click(/Third-party notices/);
  expect(b.called("plugin:opener|open_url")).toMatchObject([{ url: "https://github.com/xyrod6/atlas/blob/main/THIRD-PARTY-NOTICES.md" }]);
});

describe("the credits", () => {
  it("names everyone whose work is in Atlas, with the license to read", async () => {
    const f = settled();
    f.credits.push({ name: "no-text", license: "ISC", text: "" });
    await start(f);
    await go("About");
    const credits = screen.getByRole("region", { name: "With the work of" });
    expect(credits).toHaveTextContent("Parakeet TDT 0.6B v3 by NVIDIACC BY 4.0");
    expect(credits).toHaveTextContent("© NVIDIA Corporation.");
    expect(credits).toHaveTextContent("no-textISC");
    expect(credits.querySelectorAll("details")).toHaveLength(2);
    expect(button(/Third-party notices/)).toBeInTheDocument();
  });

  it.each([
    ["fails", (f: Fake): void => void (f.refuse.app_credits = "command app_credits not found")],
    ["is empty", (f: Fake): void => void (f.credits = [])],
  ])("still names NVIDIA when the list %s", async (_l, change) => {
    const f = settled();
    change(f);
    await start(f);
    await go("About");
    expect(screen.getByRole("main")).toHaveTextContent("Parakeet v3 by NVIDIA, for speechCC BY 4.0");
  });

  it("opens the full list of licenses, and says why when it cannot", async () => {
    const b = await start(settled());
    await go("About");
    await click("Open the list");
    expect(b.called("licenses_open")).toHaveLength(1);
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
    b.state.refuse.licenses_open = "The list could not be opened.";
    await click("Open the list");
    expect(screen.getByRole("alert")).toHaveTextContent("The list could not be opened.");
  });

  it("the question says how to answer it as the person talks to Atlas", async () => {
    const f = settled();
    f.voice.mode = "toggle";
    const b = await start(f);
    await act(() => b.emit("atlas://confirm", { type: "confirm", id: "a", summary: "Press \"Send\"", app: "Mail", reason: "lexicon", detail: "send", expires_at_ms: Date.now() + 30_000 }));
    expect(screen.getByTestId("atlas-confirm-hint")).toHaveTextContent("Press Return to allow it, or say no.");
  });
});

describe("App rules", () => {
  it("keeps Atlas out of an app by its name, and takes the rule back", async () => {
    const b = await start(settled());
    await go("App rules");
    const field = screen.getByLabelText("App to keep Atlas out of");
    fireEvent.change(field, { target: { value: "mail" } });
    await click("Keep Atlas out");
    expect(b.called("atlas_policy_set")).toEqual([{ bundleId: "com.apple.mail", status: "deny" }]);
    await click("Remove the rule for Mail");
    expect(b.called("atlas_policy_set")[1]).toEqual({ bundleId: "com.apple.mail", status: "ask" });
  });

  it("does not make a rule that would never match", async () => {
    const b = await start(settled());
    await go("App rules");
    fireEvent.change(screen.getByLabelText("App to keep Atlas out of"), { target: { value: "My Bank" } });
    await click("Keep Atlas out");
    expect(screen.getByRole("alert")).toHaveTextContent("doesn’t know this app by name");
    expect(b.called("atlas_policy_set")).toEqual([]);
  });

  const keepOut = async (text: string) => {
    fireEvent.change(screen.getByLabelText("App to keep Atlas out of"), { target: { value: text } });
    await click("Keep Atlas out");
  };

  it("offers the apps on this Mac, and only them", async () => {
    const b = await start(settled());
    await go("App rules");
    expect([...document.querySelectorAll("datalist option")].map((o) => o.getAttribute("value"))).toEqual(["Mail", "Notes", "Sketchbook"]);
    await keepOut("Sketchbook");
    expect(b.called("atlas_policy_set")).toEqual([{ bundleId: "com.example.sketchbook", status: "deny" }]);
    await keepOut("Slack");
    expect(screen.getByRole("alert")).toHaveTextContent("doesn’t know this app by name");
  });

  it("keeps Atlas out of every app that has the name", async () => {
    const f = settled();
    f.apps.push({ name: "Notes", bundle_id: "com.example.notes" });
    const b = await start(f);
    await go("App rules");
    await keepOut("notes");
    expect(b.state.policy.deny).toEqual(["com.apple.Notes", "com.example.notes"]);
  });

  it("takes a bundle identifier when the apps cannot be listed", async () => {
    const f = settled();
    f.refuse.apps_list = "command apps_list not found";
    const b = await start(f);
    await go("App rules");
    expect(screen.getByLabelText("App to keep Atlas out of")).toHaveAttribute("placeholder", expect.stringContaining("Bundle identifier"));
    await keepOut("com.example.bank");
    expect(b.called("atlas_policy_set")).toEqual([{ bundleId: "com.example.bank", status: "deny" }]);
  });

  it("does not say that there are no rules when they cannot be read, and comes back once they can", async () => {
    const f = settled();
    f.refuse.atlas_policy_get = "Your app rules cannot be read.";
    f.policy.deny = ["com.apple.mail"];
    const b = await start(f);
    await go("App rules");
    expect(screen.getByRole("alert")).toHaveTextContent("Your app rules cannot be read.");
    expect(screen.getByRole("main")).not.toHaveTextContent("No rules yet");
    expect(screen.queryByRole("button", { name: "Keep Atlas out" })).not.toBeInTheDocument();
    delete b.state.refuse.atlas_policy_get;
    await act(async () => void fireEvent.focus(window));
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
    expect(button("Remove the rule for Mail")).toBeInTheDocument();
  });

  it("shows why a rule was refused", async () => {
    const f = settled();
    f.refuse.atlas_policy_set = "The disk is full.";
    await start(f);
    await go("App rules");
    await keepOut("Mail");
    expect(screen.getByRole("alert")).toHaveTextContent("The disk is full.");
  });
});
