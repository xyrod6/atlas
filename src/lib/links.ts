// Every web page Atlas can open, in one list. They open in the person's browser; no window of Atlas loads a web page.
import { openUrl } from "@tauri-apps/plugin-opener";

export const LINKS = {
  repository: "https://github.com/xyrod6/atlas",
  license: "https://github.com/xyrod6/atlas/blob/main/LICENSE",
  notices: "https://github.com/xyrod6/atlas/blob/main/THIRD-PARTY-NOTICES.md",
  privacy: "https://github.com/xyrod6/atlas/blob/main/docs/PRIVACY.md",
  security: "https://github.com/xyrod6/atlas/blob/main/SECURITY.md",
  speech: "https://huggingface.co/nvidia/parakeet-tdt-0.6b-v3",
  sleight: "https://huggingface.co/xyrod6/Sleight-2B",
  claudeSetup: "https://code.claude.com/docs/en/setup",
  claudeTerms: "https://code.claude.com/docs/en/legal-and-compliance",
  codexSetup: "https://github.com/openai/codex",
  codexTerms: "https://openai.com/policies/",
  openaiKeys: "https://platform.openai.com/api-keys",
  openaiModels: "https://developers.openai.com/api/docs/models",
  anthropicKeys: "https://platform.claude.com/keys/api-keys",
  anthropicModels: "https://platform.claude.com/docs/en/models/overview",
  openrouterKeys: "https://openrouter.ai/settings/keys",
  openrouterModels: "https://openrouter.ai/models",
} as const;

export type LinkName = keyof typeof LINKS;

/** Opens one of `LINKS` in the browser. False when the name is not on the list or macOS refuses. */
export async function openLink(name: LinkName): Promise<boolean> {
  if (!Object.hasOwn(LINKS, name)) return false;
  try {
    await openUrl(LINKS[name]);
    return true;
  } catch {
    return false;
  }
}
