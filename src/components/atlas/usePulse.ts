import { useEffect, useState } from "react";

/** A low-frequency JS-stepped blink for "alive" signals. A CSS `infinite` animation would advance on every
 *  compositor vsync and pin the GPU (see src/styles/no-continuous-animation.test.ts); a state toggle repaints
 *  only on its own beats, and CSS just transitions between the two. Idle (no timer at all) while `active` is false. */
export function usePulse(active: boolean, periodMs: number): boolean {
  const [high, setHigh] = useState(false);
  useEffect(() => {
    if (!active) {
      setHigh(false);
      return;
    }
    const t = setInterval(() => setHigh((h) => !h), periodMs);
    return () => clearInterval(t);
  }, [active, periodMs]);
  return high;
}
