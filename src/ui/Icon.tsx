import type { ReactNode } from "react";

const SHAPES = {
  home: <path d="M2.5 7.2 8 2.75l5.5 4.45M4 6.5v6.75h8V6.5" />,
  general: (
    <>
      <path d="M2.5 5h5M11.5 5h2M2.5 11h2M8.5 11h5" />
      <circle cx="9.5" cy="5" r="1.75" />
      <circle cx="6.5" cy="11" r="1.75" />
    </>
  ),
  mic: (
    <>
      <rect x="5.9" y="1.75" width="4.2" height="7.5" rx="2.1" />
      <path d="M3.25 7.5a4.75 4.75 0 0 0 9.5 0M8 12.25v2" />
    </>
  ),
  planner: <path d="M8 14V8.5M8 8.5 4 6M8 8.5 12 6M4 2.5a1.75 1.75 0 1 1 0 3.5 1.75 1.75 0 0 1 0-3.5ZM12 2.5A1.75 1.75 0 1 1 12 6a1.75 1.75 0 0 1 0-3.5Z" />,
  fast: <path d="M9 1.75 3.75 9H8l-1 5.25L12.25 7H8l1-5.25Z" />,
  apps: (
    <>
      <rect x="2.5" y="2.5" width="4.5" height="4.5" rx="1.25" />
      <rect x="9" y="2.5" width="4.5" height="4.5" rx="1.25" />
      <rect x="2.5" y="9" width="4.5" height="4.5" rx="1.25" />
      <rect x="9" y="9" width="4.5" height="4.5" rx="1.25" />
    </>
  ),
  permissions: (
    <>
      <circle cx="5.25" cy="8" r="2.75" />
      <path d="M8 8h6M12 8v2.5" />
    </>
  ),
  privacy: <path d="M8 1.75 13 3.5v4c0 3.2-2 5.5-5 6.75-3-1.25-5-3.55-5-6.75v-4L8 1.75Z" />,
  about: (
    <>
      <circle cx="8" cy="8" r="6" />
      <path d="M8 7.25v3.5M8 5v.01" />
    </>
  ),
  check: <path d="M3.25 8.5 6.5 11.75 12.75 4.75" />,
  warning: (
    <>
      <path d="M8 2.5 14 13H2L8 2.5Z" />
      <path d="M8 6.5v3M8 11.25v.01" />
    </>
  ),
  question: (
    <>
      <circle cx="8" cy="8" r="6" />
      <path d="M6.4 6.3a1.7 1.7 0 1 1 2.5 1.5c-.6.35-.9.7-.9 1.35M8 11.2v.01" />
    </>
  ),
  stop: <rect x="4" y="4" width="8" height="8" rx="1.5" />,
  lock: (
    <>
      <rect x="3.25" y="7" width="9.5" height="6.5" rx="1.5" />
      <path d="M5.25 7V5a2.75 2.75 0 0 1 5.5 0v2" />
    </>
  ),
  away: <path d="M6 3.5H3.25v9.25h9.25V10M9 2.75h4.25V7M13 3 7.5 8.5" />,
  copy: (
    <>
      <rect x="5.5" y="5.5" width="8" height="8" rx="1.5" />
      <path d="M10.5 3H4A1.5 1.5 0 0 0 2.5 4.5V11" />
    </>
  ),
  screen: (
    <>
      <rect x="2" y="2.75" width="12" height="8.5" rx="1.5" />
      <path d="M5.5 13.75h5" />
    </>
  ),
  pointer: <path d="m3.5 2.75 9.25 3.9-3.95 1.5-1.5 3.95-3.8-9.35Z" />,
  again: <path d="M13 8a5 5 0 1 1-1.6-3.65M13 2.5v2.75h-2.75" />,
} satisfies Record<string, ReactNode>;

export type IconName = keyof typeof SHAPES;

/** A line drawing of 16 points. Always beside words, so screen readers skip it. */
export default function Icon({ name, size = 16 }: { name: IconName; size?: number }) {
  return (
    <svg className="icon" viewBox="0 0 16 16" width={size} height={size} fill="none" stroke="currentColor" strokeWidth="1.4" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
      {SHAPES[name]}
    </svg>
  );
}
