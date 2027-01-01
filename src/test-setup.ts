import "@testing-library/jest-dom";

// Node 26 defines `globalThis.localStorage` itself, as an accessor that yields
// undefined unless the process was started with --localstorage-file. That
// native property shadows the working Storage jsdom installs, so every
// `localStorage.*` call in a component or a test throws on undefined. Swap in
// an in-memory Storage when the platform's own read is unusable. Scoped per
// test file (vitest builds a fresh environment per file), matching how jsdom's
// own localStorage behaved before: writes persist across tests within a file.
if (typeof globalThis.localStorage === "undefined") {
  const entries = new Map<string, string>();
  const storage = {
    getItem: (key: string) => entries.get(String(key)) ?? null,
    setItem: (key: string, value: string) => {
      entries.set(String(key), String(value));
    },
    removeItem: (key: string) => {
      entries.delete(String(key));
    },
    clear: () => entries.clear(),
    key: (index: number) => [...entries.keys()][index] ?? null,
    get length() {
      return entries.size;
    },
  };
  Object.defineProperty(globalThis, "localStorage", {
    configurable: true,
    value: storage as unknown as Storage,
  });
}

// jsdom's `document.hasFocus()` always returns false — it doesn't track real
// window focus. `usePollingInterval` reads it to seed its blur/focus cadence,
// so left alone every poller-driven component would start "unfocused" in
// every test. Default it to true (a normal, focused desktop window, which is
// what these tests are actually modeling); tests that specifically exercise
// blur/focus behavior override it with `vi.spyOn(document, "hasFocus")`.
if (typeof document !== "undefined" && typeof document.hasFocus === "function") {
  document.hasFocus = () => true;
}

// jsdom may lack crypto.randomUUID, which the store uses for ids.
try {
  const c = globalThis.crypto as unknown as { randomUUID?: () => string };
  if (c && typeof c.randomUUID !== "function") {
    c.randomUUID = () =>
      "xxxxxxxx-xxxx-4xxx-yxxx-xxxxxxxxxxxx".replace(/[xy]/g, (ch) => {
        const r = (Math.random() * 16) | 0;
        const v = ch === "x" ? r : (r & 0x3) | 0x8;
        return v.toString(16);
      });
  }
} catch {
  /* environment without a writable crypto — ignore */
}
