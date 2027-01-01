import { useEffect, useState } from "react";
import { useAtlas } from "../app/data";
import { atlasSettingsGet, atlasSettingsSet, type AtlasSettings } from "../lib/atlasIpc";

/** The switches of Atlas. */
export function useSwitches() {
  const [settings, setSettings] = useState<AtlasSettings | null>(null);
  useEffect(() => void atlasSettingsGet().then((s) => s && setSettings(s)), []);
  // Shows what the backend answered, so a refused change leaves the switch where it was.
  const change = (patch: Partial<AtlasSettings>) => void atlasSettingsSet(patch).then((s) => s && setSettings(s));
  return { settings, change };
}

/** Atlas reacts only to what begins with its name. Off unless the person has switched it on. */
export const useNamed = () => useSwitches().settings?.name_required === true;

/** Every sentence in the room reaches the planner: only the planner can tell whether it was a request. */
export function useHearsAll(): boolean {
  const named = useNamed();
  return useAtlas().voice?.mode === "always" && !named;
}
