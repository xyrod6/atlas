import { describe, it, expect, beforeEach, afterEach, vi } from "vitest";
import { render, screen, act } from "@testing-library/react";

const m = vi.hoisted(() => ({ atlasGetStatus: vi.fn() }));
vi.mock("../../lib/atlasIpc", () => m);
vi.mock("./AtlasHud", () => ({ default: ({ macos }: { macos?: string }) => <div data-testid="hud-stub" data-macos={macos} /> }));
vi.mock("./AtlasHighlight", () => ({ default: () => <div data-testid="highlight-stub" /> }));
vi.mock("./AtlasScene", () => ({ default: ({ index, macos }: { index: number; macos?: string }) => <div data-testid="scene-stub" data-index={index} data-macos={macos} /> }));

import AtlasOverlayRoot from "./AtlasOverlayRoot";

const status = (availability: string) => ({ availability, state: "idle", voice: "absent", reason: null });
const flush = () =>
  act(async () => {
    await Promise.resolve();
    await Promise.resolve();
  });

beforeEach(() => {
  vi.clearAllMocks();
});

afterEach(() => {
  document.documentElement.classList.remove("atlas-overlay-root");
});

describe("AtlasOverlayRoot", () => {
  it.each(["running", "stopped", "needs_permission", "failed"])("shows the HUD once the backend says %s", async (a) => {
    m.atlasGetStatus.mockResolvedValue(status(a));
    render(<AtlasOverlayRoot view="hud" />);
    expect(screen.queryByTestId("hud-stub")).not.toBeInTheDocument();
    await flush();
    expect(screen.getByTestId("hud-stub")).toBeInTheDocument();
  });

  it.each(["hud", "scene"])("hands the version of macOS to the %s", async (view) => {
    m.atlasGetStatus.mockResolvedValue(status("running"));
    render(<AtlasOverlayRoot view={view} macos="27.3" />);
    await flush();
    expect(screen.getByTestId(`${view}-stub`)).toHaveAttribute("data-macos", "27.3");
  });

  it("shows the outline component for view=highlight", async () => {
    m.atlasGetStatus.mockResolvedValue(status("running"));
    render(<AtlasOverlayRoot view="highlight" />);
    await flush();
    expect(screen.getByTestId("highlight-stub")).toBeInTheDocument();
    expect(screen.queryByTestId("hud-stub")).not.toBeInTheDocument();
  });

  it("shows the scene component for view=scene, with its display index (default 0)", async () => {
    m.atlasGetStatus.mockResolvedValue(status("running"));
    const { unmount } = render(<AtlasOverlayRoot view="scene" index={2} />);
    await flush();
    expect(screen.getByTestId("scene-stub")).toHaveAttribute("data-index", "2");
    unmount();
    render(<AtlasOverlayRoot view="scene" />);
    await flush();
    expect(screen.getByTestId("scene-stub")).toHaveAttribute("data-index", "0");
  });

  it("renders nothing where Atlas cannot run", async () => {
    m.atlasGetStatus.mockResolvedValue(status("unsupported"));
    const { container } = render(<AtlasOverlayRoot view="hud" />);
    await flush();
    expect(container).toBeEmptyDOMElement();
  });

  it("renders nothing without an answer", async () => {
    m.atlasGetStatus.mockResolvedValue(null);
    const { container } = render(<AtlasOverlayRoot view="hud" />);
    await flush();
    expect(container).toBeEmptyDOMElement();
  });

  it.each([null, "", "main", "HUD", "hud "])("renders nothing and calls no IPC for view %j", async (v) => {
    const { container } = render(<AtlasOverlayRoot view={v} />);
    await flush();
    expect(container).toBeEmptyDOMElement();
    expect(m.atlasGetStatus).not.toHaveBeenCalled();
  });

  it("marks <html> transparent while mounted and unmarks it on unmount", async () => {
    m.atlasGetStatus.mockResolvedValue(status("running"));
    const { unmount } = render(<AtlasOverlayRoot view="hud" />);
    expect(document.documentElement).toHaveClass("atlas-overlay-root");
    await flush();
    unmount();
    expect(document.documentElement).not.toHaveClass("atlas-overlay-root");
  });
});
