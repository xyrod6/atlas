// Entry of Atlas's overlay windows (atlas-overlay.html?view=hud|highlight|scene&idx=N&macos=V), created by the backend only
// while Atlas runs. A separate, small entry: the main window's App is not loaded here.
import React from "react";
import ReactDOM from "react-dom/client";
import AtlasOverlayRoot from "./components/atlas/AtlasOverlayRoot";
import "./styles/overlay.css";

const params = new URLSearchParams(location.search);
const idx = Number.parseInt(params.get("idx") ?? "0", 10);

ReactDOM.createRoot(document.getElementById("root") as HTMLElement).render(
  <React.StrictMode>
    <AtlasOverlayRoot view={params.get("view")} index={Number.isInteger(idx) && idx >= 0 ? idx : 0} macos={params.get("macos") ?? undefined} />
  </React.StrictMode>,
);
