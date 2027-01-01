import { useEffect, useState } from "react";
import { atlasGetStatus } from "../../lib/atlasIpc";
import AtlasHud from "./AtlasHud";
import AtlasHighlight from "./AtlasHighlight";
import AtlasScene from "./AtlasScene";
import "./atlas.css";

export default function AtlasOverlayRoot({ view, index = 0, macos }: { view: string | null; index?: number; macos?: string }) {
  const known = view === "hud" || view === "highlight" || view === "scene";
  const [ready, setReady] = useState(false);

  // The windows are see-through: atlas.css clears the page for this class.
  useEffect(() => {
    document.documentElement.classList.add("atlas-overlay-root");
    return () => document.documentElement.classList.remove("atlas-overlay-root");
  }, []);

  useEffect(() => {
    if (!known) return;
    let cancelled = false;
    void atlasGetStatus().then((s) => {
      if (cancelled || !s || s.availability === "unsupported") return;
      setReady(true);
    });
    return () => {
      cancelled = true;
    };
  }, [known]);

  if (!known || !ready) return null;
  if (view === "scene") return <AtlasScene index={index} macos={macos} />;
  return view === "hud" ? <AtlasHud macos={macos} /> : <AtlasHighlight />;
}
