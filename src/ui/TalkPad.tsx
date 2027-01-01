import { useAtlas } from "../app/data";
import { isWorking } from "../app/live";
import { visible } from "../components/atlas/ConfirmSheet";
import Icon from "./Icon";
import { Keys } from "./controls";

/** The heart of Atlas: how to talk to it, and the words as they are heard. The drawn keys go down with the real ones; Atlas
 *  that always listens needs none and shows whether the microphone is open. `named`: only with its name first. */
export default function TalkPad({ ready, named }: { ready: boolean; named: boolean }) {
  const { live, voice, activity } = useAtlas();
  const hearing = voice?.listening === true;
  const toggle = voice?.mode === "toggle";
  const always = voice?.mode === "always";
  const latest = activity.requests[0];
  const working = isWorking(live) && latest?.outcome === null;

  let title = toggle ? "Press the keys and say what you want" : "Hold the keys and say what you want";
  let hint = toggle ? "Press them again when you are done." : "Let go when you are done.";
  if (always) {
    title = named ? "Say: “Atlas, open Notes”" : "Just say it: “Open Notes”";
    hint = hearing ? "I’m listening. No key needed." : "Atlas listens as soon as it is on.";
  }
  // The open microphone alone says nothing when it is always open.
  if (hearing && (!always || activity.hearing !== "")) {
    title = activity.hearing === "" ? "I’m listening…" : `“${visible(activity.hearing)}”`;
  } else if (working) {
    title = `“${visible(latest.text)}”`;
    hint = "Press Esc twice to stop.";
  }
  return (
    <div className="talk" data-hearing={hearing} data-ready={ready}>
      {always ? (
        <span className="talk-mic">
          <Icon name="mic" size={30} />
        </span>
      ) : (
        <Keys shortcut={voice?.shortcut ?? "ctrl+option+space"} big down={hearing} />
      )}
      <div className="talk-words" aria-live="polite">
        <p className="talk-title">{title}</p>
        <p className="muted">{hint}</p>
      </div>
    </div>
  );
}
