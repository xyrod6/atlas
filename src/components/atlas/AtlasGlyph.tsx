import type { ReactNode } from "react";

/** The small shapes that say what Atlas is doing, for the mic and for the rows of its speech bubble. */
export type Glyph = "ready" | "mic" | "wave" | "lock" | "pause" | "stop" | "question" | "dots" | "cursor" | "alert" | "check" | "say" | "power";

const MIC = (
  <>
    <rect x="5.75" y="1.5" width="4.5" height="8" rx="2.25" fill="currentColor" stroke="none" />
    <path d="M3.25 7.5a4.75 4.75 0 0 0 9.5 0M8 12.25v2.25" />
  </>
);

const SHAPES: Record<Glyph, ReactNode> = {
  ready: <circle cx="8" cy="8" r="3.25" fill="currentColor" stroke="none" />,
  mic: MIC,
  wave: <path d="M2 6.5v3M5 4v8M8 1.5v13M11 4v8M14 6.5v3" strokeWidth="1.8" />,
  lock: (
    <>
      <rect x="3" y="7" width="10" height="7" rx="1.5" fill="currentColor" stroke="none" />
      <path d="M5.25 7V4.75a2.75 2.75 0 0 1 5.5 0V7" />
    </>
  ),
  pause: <path d="M5.25 3v10M10.75 3v10" strokeWidth="2.6" />,
  stop: <rect x="3.5" y="3.5" width="9" height="9" rx="1.5" fill="currentColor" stroke="none" />,
  question: (
    <>
      <path d="M5 5.5a3 3 0 1 1 4.4 2.65C8.5 8.6 8 9.1 8 10.25" strokeWidth="1.8" />
      <circle cx="8" cy="13.25" r="1.1" fill="currentColor" stroke="none" />
    </>
  ),
  dots: (
    <g fill="currentColor" stroke="none">
      <circle cx="3" cy="8" r="1.6" />
      <circle cx="8" cy="8" r="1.6" />
      <circle cx="13" cy="8" r="1.6" />
    </g>
  ),
  cursor: <path d="M3 2.5l10 4.2-4.3 1.7L6.9 13z" fill="currentColor" stroke="none" />,
  alert: (
    <>
      <path d="M8 2.5v7" strokeWidth="2.2" />
      <circle cx="8" cy="13" r="1.3" fill="currentColor" stroke="none" />
    </>
  ),
  check: <path d="M3 8.5l3.3 3.3L13 4.8" strokeWidth="2" />,
  say: <path d="M2.5 3h11v7.5H7.5L4.5 13v-2.5h-2z" />,
  power: <path d="M8 2v5.5M4.9 4.3a5 5 0 1 0 6.2 0" strokeWidth="1.8" />,
};

export default function AtlasGlyph({ glyph, size = 14 }: { glyph: Glyph; size?: number }) {
  return (
    <svg
      className="atlas-glyph"
      data-glyph={glyph}
      viewBox="0 0 16 16"
      width={size}
      height={size}
      fill="none"
      stroke="currentColor"
      strokeWidth="1.5"
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden="true"
    >
      {SHAPES[glyph]}
    </svg>
  );
}
