import { useEffect, useState } from "react";
import Mark from "../ui/Mark";
import { Keys } from "../ui/controls";

/** When each part of the little story appears, in ms. It plays once and stays at its end. */
const BEATS = [300, 900, 1500, 2300, 3100, 3800, 4500, 5300, 6100];
const LAST = BEATS.length;

const reducedMotion = () => typeof matchMedia === "function" && matchMedia("(prefers-reduced-motion: reduce)").matches;

function Done({ on, done, children }: { on: boolean; done: boolean; children: string }) {
  return (
    <li data-on={on} data-done={done}>
      <i />
      {children}
    </li>
  );
}

/** A picture of how Atlas works: you say it, two models share the work, and it is done in the app. Both are asked at once:
 *  Sleight-2B already does the steps it is sure of while the planner still thinks about the rest. */
export default function WelcomeScene() {
  const [beat, setBeat] = useState(() => (reducedMotion() ? LAST : 0));
  const [run, setRun] = useState(0);
  useEffect(() => {
    if (reducedMotion()) return;
    setBeat(0);
    const timers = BEATS.map((ms, i) => setTimeout(() => setBeat(i + 1), ms));
    return () => timers.forEach(clearTimeout);
  }, [run]);

  const holding = beat >= 1 && beat < 4;
  const words = ["Open Notes", " and write:", " call the plumber"];
  return (
    <figure className="scene" data-beat={beat}>
      <div className="scene-stage" role="img" aria-label="You hold the keys and say: open Notes and write, call the plumber. Two models share the work. Sleight-2B, on your Mac, is sure of the first steps: open Notes, press New Note. Your planner thinks about the rest: type the text. Atlas does it all in the Notes app.">
        <div className="scene-say">
          <Keys shortcut="ctrl+option+space" down={holding} />
          <p className="scene-words">
            {words.map((w, i) => (
              <span key={w} data-on={beat >= i + 1}>
                {w}
              </span>
            ))}
          </p>
        </div>
        <div className="scene-minds" data-on={beat >= 5}>
          <div className="scene-mind">
            <strong>Your planner</strong>
            <span className="muted small">thinks about the rest</span>
            <ul>
              <Done on done={beat >= 9}>
                {beat >= 8 ? "Type “Call the plumber”" : "Thinking…"}
              </Done>
            </ul>
          </div>
          <div className="scene-mind scene-mind-here">
            <strong>Sleight-2B, on your Mac</strong>
            <span className="muted small">does the steps it is sure of</span>
            <ul>
              <Done on done={beat >= 6}>
                Open Notes
              </Done>
              <Done on={beat >= 6} done={beat >= 7}>
                Press New Note
              </Done>
            </ul>
          </div>
        </div>
        <div className="scene-app" data-on={beat >= 6}>
          <div className="scene-bar">
            <i />
            <i />
            <i />
            <span>Notes</span>
            <b data-hit={beat === 7}>New Note</b>
          </div>
          <div className="scene-body">
            <div className="scene-list">
              <i data-new data-on={beat >= 8} />
              <i />
              <i />
            </div>
            <p data-on={beat >= 9}>Call the plumber</p>
          </div>
          <span className="scene-cursor" data-at={beat >= 8 ? "text" : beat >= 7 ? "button" : "rest"}>
            <Mark size={24} />
          </span>
        </div>
      </div>
      <figcaption>
        <span>You say it</span>
        <span>Two models share the work</span>
        <span>It happens in the app</span>
      </figcaption>
      <button type="button" className="link scene-again" style={{ visibility: beat === LAST ? "visible" : "hidden" }} onClick={() => setRun((r) => r + 1)}>
        Play again
      </button>
    </figure>
  );
}
