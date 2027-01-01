import { useCallback, useEffect, useId, useRef, useState } from "react";
import { useAtlas, useRoomPoll } from "../app/data";
import { goesTo } from "../app/planner";
import { onVoiceLevel, voiceCancel, voiceInstall, voiceLogOpen, voiceRemove, voiceSet, voiceStatus, voiceTest, type Result, type VoiceMode, type VoiceStatus } from "../lib/appIpc";
import { spokenShortcut } from "../lib/shortcut";
import { useSwitches } from "./switches";
import DownloadPanel from "../ui/DownloadPanel";
import { Group, Notice, Row, ShortcutField, SwitchRow } from "../ui/controls";

const MODES: readonly { value: VoiceMode; title: string; text: string }[] = [
  { value: "hold", title: "Hold the keys and speak", text: "Atlas listens while you hold the keys." },
  { value: "toggle", title: "Press once to start and stop", text: "Press the keys to talk, and again when you are done." },
  { value: "always", title: "Always listening: no key needed", text: "The microphone is open the whole time Atlas is on. The sound never leaves your Mac." },
  { value: "off", title: "Off", text: "Atlas does not listen. The keys do nothing." },
];
const MIC_OPEN: Record<VoiceMode, string> = {
  hold: "only while you hold the keys",
  toggle: "only from the first press of the keys to the second",
  always: "the whole time Atlas is on",
  off: "only while you test your voice",
};

const TEST_MS = 30_000;
const BARS = 24;

/** Opens the microphone for a moment and shows how loud it is and what was understood. Nothing is done with the words. */
function VoiceTest() {
  const [on, setOn] = useState(false);
  const [level, setLevel] = useState(0);
  const [text, setText] = useState("");
  const [error, setError] = useState<string | null>(null);
  const running = useRef(false);

  const stop = useCallback(() => {
    if (!running.current) return;
    running.current = false;
    setOn(false);
    setLevel(0);
    void voiceTest(false);
  }, []);
  // The microphone never stays open behind a page that was left, or for longer than a test takes.
  useEffect(() => stop, [stop]);
  useEffect(() => {
    if (!on) return;
    let gone = false;
    let off: (() => void) | null = null;
    void onVoiceLevel((v) => {
      setLevel(v.level);
      if (v.text !== "") setText(v.text);
    }).then((f) => {
      if (gone) f?.();
      else off = f;
    });
    const t = setTimeout(stop, TEST_MS);
    return () => {
      gone = true;
      off?.();
      clearTimeout(t);
    };
  }, [on, stop]);

  const start = async () => {
    setText("");
    setError(null);
    running.current = true;
    setOn(true);
    const r = await voiceTest(true);
    if (!r.ok) {
      running.current = false;
      setOn(false);
      setError(r.error);
    }
  };
  return (
    <div className="voice-test">
      <div className="voice-test-head">
        <button type="button" className="btn" onClick={() => (on ? stop() : void start())}>
          {on ? "Stop the test" : "Test your voice"}
        </button>
        <div className="meter" role="meter" aria-label="Loudness" aria-valuemin={0} aria-valuemax={100} aria-valuenow={Math.round(level * 100)}>
          {Array.from({ length: BARS }, (_, i) => (
            <i key={i} data-lit={on && level * BARS > i} />
          ))}
        </div>
      </div>
      {error ? (
        <Notice kind="bad">{error}</Notice>
      ) : (
        <p className={text === "" ? "heard muted" : "heard"} aria-live="polite">
          {text !== "" ? `“${text}”` : on ? "Say something…" : "Say a sentence and see what Atlas understands. It won’t do anything with it."}
        </p>
      )}
    </div>
  );
}

/** Talking to Atlas: the speech model, how to talk, the keys and a test. The same in the setup and in the settings. */
export default function VoicePanel({ settings }: { settings?: boolean }) {
  const { voice, setVoice, planner, provider } = useAtlas();
  const [error, setError] = useState<string | null>(null);
  const take = useCallback(
    (r: Result<VoiceStatus>) => {
      if (r.ok) setVoice(r.value);
      setError(r.ok ? null : r.error);
    },
    [setVoice],
  );
  const look = useCallback(() => void voiceStatus().then((r) => r.ok && setVoice(r.value)), [setVoice]);
  useRoomPoll(look, voice?.state);
  const mode = voice?.mode ?? "hold";
  const { settings: switches, change } = useSwitches();
  const named = switches?.name_required === true;
  const stays = planner && goesTo(planner.planner, provider, planner.local_url) === null;
  const room = planner && !named ? ` Every sentence Atlas hears then ${stays ? "stays on this Mac" : "goes to your planner"}, also one meant for somebody else in the room.` : "";
  const id = useId();
  const setShortcut = useCallback((keys: string) => void voiceSet(mode, keys).then(take), [mode, take]);
  if (!voice) return <p className="muted">One moment…</p>;
  const ready = voice.state === "ready";
  return (
    <>
      <Group title={settings ? "Speech model" : undefined}>
        <div className="pad">
          <DownloadPanel name="the speech model" size="About 670 MB" status={voice} onInstall={() => void voiceInstall().then(take)} onCancel={() => void voiceCancel().then(take)} onLog={() => void voiceLogOpen().then((r) => setError(r.ok ? null : r.error))}>
            {settings ? (
              <div className="download-head">
                <Notice kind="good">The speech model is on your Mac.</Notice>
                <button type="button" className="btn btn-small" onClick={() => void voiceRemove().then(take)}>
                  Remove
                </button>
              </div>
            ) : (
              <Notice kind="good">The speech model is on your Mac.</Notice>
            )}
          </DownloadPanel>
        </div>
      </Group>
      <section className="group">
        {settings && <h2 className="group-title">How you talk</h2>}
        <div className="cards" role="radiogroup" aria-label="How you talk">
          {/* In the setup there is nothing to switch off yet. */}
          {MODES.filter((m) => settings || m.value !== "off" || mode === "off").map((m) => (
            <div key={m.value} className="card" data-open={mode === m.value}>
              <label className="card-head">
                <input type="radio" className="radio" name={id} checked={mode === m.value} onChange={() => void voiceSet(m.value, voice.shortcut).then(take)} aria-labelledby={`${id}-${m.value}-title`} aria-describedby={`${id}-${m.value}`} />
                <span className="card-text">
                  <span className="card-title" id={`${id}-${m.value}-title`}>
                    {m.title}
                  </span>
                  <span className="muted" id={`${id}-${m.value}`}>
                    {m.text}
                    {m.value === "always" && room}
                  </span>
                </span>
              </label>
              {m.value === "always" && mode === "always" && (
                <div className="card-body">
                  <p className="muted">
                    {named ? "Atlas reacts only to sentences that begin with “Atlas”." : "Atlas takes what sounds like a request and leaves the rest alone. If it reacts to talk in the room, switch on “Only when I say ‘Atlas’ first” below."} To say yes to a question, press Return or click.
                  </p>
                </div>
              )}
            </div>
          ))}
        </div>
      </section>
      <Group>
        {mode !== "always" && (
          <Row label="Keys" hint={`${spokenShortcut(voice.shortcut)}. They work in every app.`}>
            <ShortcutField label="Keys" value={voice.shortcut} onChange={setShortcut} />
          </Row>
        )}
        {/* The name counts in every mode, so where it is on it can also be switched off. */}
        {(mode === "always" || (settings && mode === "toggle") || named) && (
          <SwitchRow
            label="Only when I say “Atlas” first"
            hint="Everything that does not begin with the name is ignored."
            checked={named}
            disabled={!switches}
            onChange={(name_required) => change({ name_required })}
          />
        )}
      </Group>
      {error && <Notice kind="bad">{error}</Notice>}
      {voice.microphone !== "granted" ? (
        <Notice kind="warn">Atlas has no permission for the microphone yet. {settings ? "Allow it under Permissions." : "Go back one page to Permissions to allow it."}</Notice>
      ) : (
        ready && (
          <Group title={settings ? "Test" : undefined}>
            <div className="pad">
              <VoiceTest />
            </div>
          </Group>
        )
      )}
      <Notice kind="private">
        Your speech becomes text on this Mac. The sound is never stored and never sent. The microphone is open {MIC_OPEN[mode]}.
      </Notice>
    </>
  );
}
