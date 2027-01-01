import { readdirSync, readFileSync } from "node:fs";
import { beforeEach, describe, expect, it, vi } from "vitest";

const openUrl = vi.hoisted(() => vi.fn());
vi.mock("@tauri-apps/plugin-opener", () => ({ openUrl }));
import { LINKS, openLink, type LinkName } from "./links";

beforeEach(() => void openUrl.mockReset().mockResolvedValue(undefined));

describe("links", () => {
  it("are all https pages without a login or a query in the address", () => {
    for (const url of Object.values(LINKS)) {
      const u = new URL(url);
      expect([u.protocol, u.username, u.password, u.search], url).toEqual(["https:", "", "", ""]);
    }
  });

  it("opens a page of the list, exactly", async () => {
    expect(await openLink("sleight")).toBe(true);
    expect(openUrl.mock.calls).toEqual([[LINKS.sleight]]);
  });

  it.each(["https://example.com", "toString", "__proto__", ""])("refuses %j, which is not on the list", async (name) => {
    expect(await openLink(name as LinkName)).toBe(false);
    expect(openUrl).not.toHaveBeenCalled();
  });

  it("says so when macOS does not open it", async () => {
    openUrl.mockRejectedValue("not allowed");
    expect(await openLink("repository")).toBe(false);
  });

  it("nothing else in the windows can open or load a page", () => {
    const sources = readdirSync("src", { recursive: true, encoding: "utf8" }).filter((f) => /\.tsx?$/.test(f) && !/\.test\./.test(f) && f !== "lib/links.ts");
    expect(sources.length).toBeGreaterThan(20);
    for (const f of sources) expect(readFileSync(`src/${f}`, "utf8"), f).not.toMatch(/plugin-opener|window\.open|<a\b|href=|fetch\(|XMLHttpRequest|WebSocket/);
  });
});
