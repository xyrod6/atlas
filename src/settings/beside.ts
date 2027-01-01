import { useCallback, useEffect, useRef, useState } from "react";
import type { AtlasPrivacyPane } from "../lib/atlasIpc";
import { windowBeside } from "../lib/appIpc";

/** One after the other: moving waits for System Settings to open, and a way back that overtook it would come too early. */
let last: Promise<unknown> = Promise.resolve();
const inTurn = (on: boolean) => {
  const now = last.then(() => windowBeside(on));
  last = now;
  return now;
};

/** Keeps the window beside System Settings while a permission is switched on there, and puts it back when the permission is
 *  there or the page is left. `pane`: the permission it stands there for. */
export function useBeside(granted: Record<AtlasPrivacyPane, boolean>) {
  const [pane, setPane] = useState<AtlasPrivacyPane | null>(null);
  const [failed, setFailed] = useState(false);
  const moved = useRef<AtlasPrivacyPane | null>(null);

  const back = useCallback(() => {
    if (moved.current === null) return;
    moved.current = null;
    setPane(null);
    void inTurn(false);
  }, []);
  const move = useCallback((to: AtlasPrivacyPane) => {
    moved.current = to;
    setPane(to);
    setFailed(false);
    void inTurn(true).then((r) => {
      if (r.ok || moved.current !== to) return;
      moved.current = null;
      setPane(null);
      setFailed(true);
    });
  }, []);

  const there = pane !== null && granted[pane];
  useEffect(() => {
    if (there) back();
  }, [there, back]);
  useEffect(() => back, [back]);
  return { pane, failed, move, back };
}
