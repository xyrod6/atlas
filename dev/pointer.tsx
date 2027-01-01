// `pnpm dev`, then /dev/pointer.html?on=light|dark|busy: Atlas' pointer and marks over a made-up app, to look at them.
// By hand: `show({ cue: { seq: 2, kind: "point", x: 900, y: 300, label: "Send" } })`, `show({ held: true })`,
// `show({ marks: [...] })`. No build contains this page.
import { useState } from "react";
import ReactDOM from "react-dom/client";
import AtlasCursor, { type CursorCue } from "../src/components/atlas/AtlasCursor";
import AtlasInk, { type InkMark } from "../src/components/atlas/AtlasInk";
import "../src/styles/overlay.css";

interface Shown {
  cue: CursorCue | null;
  held: boolean;
  marks: InkMark[];
}

const on = new URLSearchParams(location.search).get("on") ?? "light";
const dark = on === "dark";
const GROUND = {
  light: "#ffffff",
  dark: "#16181c",
  busy: "conic-gradient(from 40deg at 30% 40%, #e8543f, #f3c244, #3f9d6b, #2b6fd6, #6a3fb5, #e8543f), #888",
}[on];
const WORDS = "The plumber comes on Thursday between nine and eleven. Please leave the key with the neighbour and put the dog in the garden. ";

/** A window with a tool bar, a list and text: what usually lies under the pointer. */
function App() {
  const text = dark ? "#d8dbe2" : "#22252c";
  const line = dark ? "#33373f" : "#d9dce2";
  return (
    <div style={{ position: "fixed", inset: 0, background: GROUND, color: text, font: "13px/1.5 -apple-system, sans-serif" }}>
      <div style={{ height: 52, display: "flex", gap: 10, alignItems: "center", padding: "0 20px", borderBottom: `1px solid ${line}` }}>
        {["Archive", "Reply", "Forward", "Move to…", "Send"].map((b) => (
          <span key={b} style={{ padding: "4px 12px", border: `1px solid ${line}`, borderRadius: 7, background: dark ? "#2a2d34" : "#fff" }}>
            {b}
          </span>
        ))}
      </div>
      <p style={{ columns: 3, columnGap: 40, padding: 24, margin: 0, fontWeight: on === "busy" ? 600 : 400, opacity: on === "busy" ? 0.85 : 1 }}>{WORDS.repeat(26)}</p>
      <div style={{ position: "absolute", right: 24, bottom: 24, width: 380, height: 240, borderRadius: 12, background: "radial-gradient(circle at 30% 30%, #ffe9a8, #f09a5b 35%, #9b3c6e 65%, #1c2d5e)" }} />
    </div>
  );
}

function Page() {
  const [s, setS] = useState<Shown>({ cue: null, held: false, marks: [] });
  Object.assign(window, { show: (next: Partial<Shown>) => setS((old) => ({ ...old, ...next })) });
  const o = { x: 0, y: 0 };
  return (
    <>
      <App />
      <AtlasInk marks={s.marks} origin={o} screen={{ w: window.innerWidth, h: window.innerHeight }} />
      <AtlasCursor cue={s.cue} origin={o} held={s.held} />
    </>
  );
}

ReactDOM.createRoot(document.getElementById("root") as HTMLElement).render(<Page />);
