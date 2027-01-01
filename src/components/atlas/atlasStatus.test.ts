import { describe, expect, it } from "vitest";
import type { AtlasReceiptEvent } from "../../lib/atlasIpc";
import { confirmHint, outcomeOf, standingNotice } from "./atlasStatus";

const refused = (reason: string): AtlasReceiptEvent => ({
  type: "receipt",
  action_id: 1,
  epoch: 1,
  disposition: "not_delivered",
  retry_safe: true,
  reason,
  ms: 5,
});

describe("confirmHint", () => {
  const shortcut = "ctrl+option+space";

  // A spoken yes counts only while the keys are held: with the microphone left on, a loudspeaker could say it.
  it("asks for a spoken yes only where it counts", () => {
    expect(confirmHint({ mode: "hold", shortcut })).toBe("Hold Control Option Space and say yes or no, or press Return.");
    for (const mode of ["toggle", "always"] as const) expect(confirmHint({ mode, shortcut })).toBe("Press Return to allow it, or say no.");
  });

  it("names only the keys when nobody listens, or that is not known", () => {
    for (const v of [{ mode: "off" as const, shortcut }, null]) expect(confirmHint(v)).toBe("Press Return to allow it, or Esc to refuse.");
  });
});

it("names the missing permission as the person's macOS does", () => {
  const notice = (macos?: string) => standingNotice("needs_permission", null, macos);
  expect(notice("15.5")).toBe("Atlas needs Accessibility. I'll start as soon as you turn it on.");
  expect(notice("27.3")).toBe("Atlas needs System & App Protection Override. I'll start as soon as you turn it on.");
  expect(notice()).toBe("Atlas needs Accessibility, or System & App Protection Override. I'll start as soon as you turn it on.");
});

describe("outcomeOf", () => {
  // A menu entry that is not there is not "the screen changed".
  it("says that something was not found, not that the screen changed", () => {
    expect(outcomeOf(refused("not_performed_invalid_element"))).toEqual({ kind: "fail", text: "I couldn't find that, so I didn't do it." });
    expect(outcomeOf(refused("refused_stale_ref")).text).toBe("The screen changed, so I couldn't do it. Please ask again.");
  });
});
