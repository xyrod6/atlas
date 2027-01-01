import type { ReactNode, RefObject } from "react";
import Mark from "../ui/Mark";

/** The window: a side bar, the page, and a foot for the setup. */
export default function Frame({ side, sideFoot, foot, scroller, children }: { side: ReactNode; sideFoot?: ReactNode; foot?: ReactNode; scroller?: RefObject<HTMLDivElement | null>; children: ReactNode }) {
  return (
    <div className="frame" role="group" aria-label="Atlas">
      <aside className="side">
        <div className="side-head" data-tauri-drag-region>
          <Mark size={22} />
          <span data-tauri-drag-region>Atlas</span>
        </div>
        {side}
        {sideFoot && <div className="side-foot">{sideFoot}</div>}
      </aside>
      <div className="main">
        <div className="main-drag" data-tauri-drag-region />
        <main className="scroll" ref={scroller}>
          {children}
        </main>
        {foot && <footer className="foot">{foot}</footer>}
      </div>
    </div>
  );
}
