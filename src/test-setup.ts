import "@testing-library/jest-dom";

// Node 26 defines its own `globalThis.localStorage`, undefined without --localstorage-file, which shadows the one
// jsdom installs.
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

// jsdom's `document.hasFocus()` is always false; the tests model a focused window.
if (typeof document !== "undefined" && typeof document.hasFocus === "function") {
  document.hasFocus = () => true;
}

// jsdom may lack crypto.randomUUID.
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
