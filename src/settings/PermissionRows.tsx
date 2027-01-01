import { useEffect, useState, type ReactNode } from "react";
import { useAtlas } from "../app/data";
import { atlasOpenPrivacy, type AtlasPrivacyPane } from "../lib/atlasIpc";
import { voiceMicRequest, type ScreenCheck, type VoiceMode } from "../lib/appIpc";
import { accessName, accessWarns, WIDE } from "../lib/macos";
import Icon, { type IconName } from "../ui/Icon";
import { ExternalLink, Group, Notice, Row } from "../ui/controls";
import { useBeside } from "./beside";

const PANE: Record<Exclude<AtlasPrivacyPane, "accessibility">, string> = { screen_recording: "Screen & System Audio Recording", microphone: "Microphone" };

/** When Atlas looks at the screen. Without a key it cannot know who speaks, and looks at every voice. */
export const looksAtScreen = (mode: VoiceMode | undefined): string =>
  `Atlas looks at the screen only from the moment ${mode === "always" ? "it hears someone speak" : "you talk to it"} until the request is done.`;

const NOT_SEEN: Record<NonNullable<ScreenCheck["error"]>, string> = {
  permission: "Screen Recording is still off for Atlas. Switch it on in System Settings, then try again.",
  declined: "You did not allow it, so Atlas can’t look at the screen.",
  unanswered: "macOS got no answer, so Atlas can’t look at the screen yet.",
  failed: "Atlas could not take a picture of the screen.",
};

const IN_LIST = "Find Atlas in the list and switch it on.";
const IN_LIST_OR_ADD = `${IN_LIST} Not there? Press + and choose Atlas in your Applications folder.`;

const Steps = ({ children }: { children: ReactNode[] }) => (
  <ol className="steps steps-small muted small">
    {children.map((step, i) => (
      <li key={i}>{step}</li>
    ))}
  </ol>
);

/** The way through System Settings since macOS 27.3, with its own words. */
const OVERRIDE_STEPS = (
  <Steps>
    {[
      "Press + under the list. Atlas is not in the list by itself.",
      "Choose Atlas under “Recently Requested”. Not there? Press “Choose App…” and take it from your Applications folder.",
      "Press “Override System Protections”, the plain button on the left. Not the blue “Choose Apps”: that one limits Atlas to the apps you pick.",
      "Read the five points and press OK at each of them. Scroll down for the last ones.",
      `Press “Allow ${WIDE}”.`,
      "Enter the password of your Mac and press “Modify Settings”.",
    ]}
  </Steps>
);
/** What macOS asks at the first picture, in its own words: announced as the last step, and said again while it waits. */
const ASKS_ONCE_MORE = "macOS asks once more: “Atlas is requesting to bypass the system private window picker and directly access your screen and audio.” Click “Allow”.";
const RECORDING_STEPS = (
  <Steps>
    {[
      "Press + under the upper list, “Screen & System Audio Recording”. The lower list, “System Audio Recording Only”, is the wrong one. Is Atlas in the upper list already? Then just switch it on.",
      "Choose Atlas in your Applications folder and press “Add”.",
      "Press “Quit & Reopen”. Atlas opens again by itself.",
      ASKS_ONCE_MORE,
    ]}
  </Steps>
);

function Permission({ icon, label, why, granted, pane, paneName, side, before, steps, after, beside, ask }: { icon: IconName; label: string; why: string; granted: boolean | null; pane: AtlasPrivacyPane; paneName: string; /** Instead of the button. */ side?: ReactNode; before?: ReactNode; /** What to do in System Settings. */ steps?: ReactNode; after?: ReactNode; beside: ReturnType<typeof useBeside>; ask?: () => Promise<unknown> }) {
  const [opened, setOpened] = useState(false);
  const [failed, setFailed] = useState(false);
  const open = async () => {
    setOpened(true);
    if (ask) return void (await ask());
    const ok = await atlasOpenPrivacy(pane);
    setFailed(!ok);
    if (ok) beside.move(pane);
  };
  // The list of the microphone has no buttons to add or remove an app.
  const listed = pane !== "microphone";
  // Beside System Settings there is room for the steps of one permission only.
  const help = granted === false && !ask && (beside.pane === null || beside.pane === pane);
  return (
    <div data-testid={`permission-${pane}`} data-granted={granted === true}>
      <Row icon={icon} label={label} hint={why}>
        {granted === true ? (
          <span className="granted">
            <Icon name="check" /> Allowed
          </span>
        ) : side !== undefined ? (
          side
        ) : (
          <button type="button" className="btn" aria-label={`Allow ${label}`} onClick={() => void open()}>
            {ask ? "Allow…" : "Open System Settings"}
          </button>
        )}
      </Row>
      {/* All of it before the button is pressed: System Settings may cover this window. */}
      {help && (
        <div className="row-more">
          {beside.pane === null && before}
          {beside.pane === null && (
            <p className="muted small">
              {beside.failed ? "System Settings opens on top of this window. Drag it aside to keep these lines in view." : "Atlas moves beside System Settings so that you can read these steps."}
            </p>
          )}
          {steps}
          {beside.pane === pane && (
            <button type="button" className="link small" onClick={beside.back}>
              Back to the full window
            </button>
          )}
        </div>
      )}
      {help && opened && (failed || listed) && (
        <div className="row-more">
          {failed && (
            <Notice kind="bad">
              System Settings did not open. Open it yourself: Privacy &amp; Security, then {paneName}.
            </Notice>
          )}
          {listed && (
            <p className="muted small">
              <strong>Already on, but still missing here?</strong> Remove Atlas with –, then add it again with +. macOS ties a permission to one build of an app, so the old entry does not count for a new build.
            </p>
          )}
        </div>
      )}
      {after && <div className="row-more">{after}</div>}
    </div>
  );
}

/** The three permissions, each with its reason. They tick themselves when macOS has granted them (data.tsx asks). */
export default function PermissionRows() {
  const { info, permissions, screen, checkScreen, voice, setVoice } = useAtlas();
  const macos = info?.macos ?? "";
  const warning = accessWarns(macos);
  const access = accessName(macos);
  const mic = voice?.microphone ?? null;
  // With Screen Recording on, macOS still asks once more at the first picture: here, and not in the middle of a task.
  const recording = permissions?.screen_recording ?? null;
  const seen = screen !== null && screen !== "asking" && screen.ok;
  const trouble = screen !== null && screen !== "asking" ? screen.error : null;
  const beside = useBeside({ accessibility: permissions?.accessibility === true, screen_recording: recording === true, microphone: mic === "granted" });
  useEffect(() => {
    if (recording && !seen) checkScreen();
    // Once per visit: what came of it does not ask again.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [recording, checkScreen]);
  return (
    <Group foot="You can take a permission back at any time in System Settings, under Privacy & Security.">
      <Permission
        beside={beside}
        icon="pointer"
        label={access}
        why="To read buttons and text fields, and to click and type for you."
        granted={permissions?.accessibility ?? null}
        pane="accessibility"
        paneName={access}
        before={
          warning !== false && (
            <p className="muted small">
              {warning ? "macOS will show" : "macOS 27.3 and later show"} a red warning with five points. Take it seriously: this one permission is what lets any app read your screen, and click and type for you. Atlas uses it to read the controls and the text on the screen, and to click, type and scroll where you ask. It does not go through your photos, mail or history by itself, but it can read what is on the screen while it works.{" "}
              <ExternalLink to="security">What Atlas asks you first</ExternalLink> <ExternalLink to="privacy">What leaves your Mac</ExternalLink>
            </p>
          )
        }
        steps={
          <>
            {warning !== true && <p className="muted small">{warning === null && "Before macOS 27.3: "}{IN_LIST_OR_ADD}</p>}
            {warning === null && <p className="muted small">macOS 27.3 and later:</p>}
            {warning !== false && OVERRIDE_STEPS}
          </>
        }
      />
      <Permission
        beside={beside}
        icon="screen"
        label="Screen Recording"
        why="To look at what has no name on the screen, such as a picture."
        granted={recording === true ? (seen ? true : trouble === "permission" ? false : null) : recording}
        pane="screen_recording"
        paneName={PANE.screen_recording}
        steps={RECORDING_STEPS}
        side={recording !== true || trouble === "permission" ? undefined : <span className="muted">{trouble ? "Not yet" : "Waiting…"}</span>}
        after={
          recording && (
            <>
              {!seen && !trouble && <Notice kind="plain">{ASKS_ONCE_MORE}</Notice>}
              {trouble && (
                <Notice
                  kind="warn"
                  action={
                    <button type="button" className="btn btn-small" onClick={checkScreen}>
                      Try again
                    </button>
                  }
                >
                  {NOT_SEEN[trouble]}
                </Notice>
              )}
              <p className="muted small">macOS asks this again about every 30 days.</p>
            </>
          )
        }
      />
      <Permission
        beside={beside}
        icon="mic"
        label="Microphone"
        why={voice?.mode === "always" ? "To hear you, the whole time Atlas is on." : "To hear you, only while you talk to Atlas."}
        granted={mic === null ? null : mic === "granted"}
        pane="microphone"
        paneName={PANE.microphone}
        steps={<p className="muted small">{IN_LIST}</p>}
        // macOS asks once; after a no, only System Settings can change it.
        ask={mic === "denied" ? undefined : () => voiceMicRequest().then((r) => r.ok && setVoice(r.value))}
      />
    </Group>
  );
}
