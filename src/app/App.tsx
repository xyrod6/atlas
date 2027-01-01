import { useRef, useState } from "react";
import ConfirmSheet from "../components/atlas/ConfirmSheet";
import Home from "../home/Home";
import { AboutPage, AppsPage, GeneralPage, ModelPage, PermissionsPage, PlannerPage, PrivacyPage, VoicePage } from "../settings/pages";
import Setup from "../setup/Setup";
import Icon, { type IconName } from "../ui/Icon";
import { Notice } from "../ui/controls";
import { AtlasProvider, useAtlas } from "./data";
import Frame from "./Frame";
import type { Page } from "./issues";

const SETTINGS: { page: Page; name: string; icon: IconName }[] = [
  { page: "general", name: "General", icon: "general" },
  { page: "voice", name: "Voice", icon: "mic" },
  { page: "planner", name: "Planner", icon: "planner" },
  { page: "model", name: "Fast model", icon: "fast" },
  { page: "apps", name: "App rules", icon: "apps" },
  { page: "permissions", name: "Permissions", icon: "permissions" },
  { page: "privacy", name: "Privacy", icon: "privacy" },
  { page: "about", name: "About", icon: "about" },
];

function Main({ onSetup }: { onSetup: () => void }) {
  const { info } = useAtlas();
  const [page, setPage] = useState<Page>("home");
  const scroller = useRef<HTMLDivElement>(null);
  const go = (p: Page) => {
    setPage(p);
    scroller.current?.scrollTo?.(0, 0);
  };
  const item = (p: Page, name: string, icon: IconName) => (
    <li key={p}>
      <button type="button" className="nav-item" aria-current={p === page ? "page" : undefined} onClick={() => go(p)}>
        <Icon name={icon} />
        {name}
      </button>
    </li>
  );
  const content = {
    home: <Home go={go} setupOpen={info?.onboarding_done === false} onSetup={onSetup} />,
    general: <GeneralPage onSetup={onSetup} />,
    voice: <VoicePage />,
    planner: <PlannerPage />,
    model: <ModelPage />,
    apps: <AppsPage />,
    permissions: <PermissionsPage />,
    privacy: <PrivacyPage />,
    about: <AboutPage />,
  } satisfies Record<Page, React.ReactNode>;
  return (
    <Frame
      scroller={scroller}
      side={
        <nav aria-label="Atlas">
          <ul>{item("home", "Home", "home")}</ul>
          <h2 className="side-title" id="settings">
            Settings
          </h2>
          <ul aria-labelledby="settings">{SETTINGS.map((s) => item(s.page, s.name, s.icon))}</ul>
        </nav>
      }
    >
      <div key={page}>{content[page]}</div>
    </Frame>
  );
}

function Window() {
  const { info, infoError, voice } = useAtlas();
  // null: as the app says, the setup until it was finished once.
  const [setup, setSetup] = useState<boolean | null>(null);
  if (!info) {
    return infoError === null ? null : (
      <div className="page" role="group" aria-label="Atlas">
        <h1>Atlas could not start</h1>
        <Notice kind="bad">{infoError}</Notice>
        <p className="muted">Quit Atlas and open it again. If that doesn’t help, install it again.</p>
      </div>
    );
  }
  return (
    <>
      {(setup ?? !info.onboarding_done) ? <Setup onLeave={() => setSetup(false)} /> : <Main onSetup={() => setSetup(true)} />}
      <ConfirmSheet voice={voice} />
    </>
  );
}

export default function App() {
  return (
    <AtlasProvider>
      <Window />
    </AtlasProvider>
  );
}
