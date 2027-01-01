import { useEffect, useState } from "react";

/** A JS-stepped blink: a CSS `infinite` animation would repaint at every vsync and pin the GPU. */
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
