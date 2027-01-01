import fc from "fast-check";
import { describe, expect, it } from "vitest";
import { addSample, bytes, speed, timeLeft, type Sample } from "./rate";

const feed = (all: Sample[]) => all.reduce<Sample[]>((s, x) => addSample(s, x), []);

describe("the speed of a download", () => {
  it("measures a steady line exactly, however often it is asked", () => {
    fc.assert(
      fc.property(fc.integer({ min: 1, max: 200 }), fc.integer({ min: 250, max: 1500 }), fc.integer({ min: 20, max: 60 }), (perMs, every, n) => {
        const got = speed(feed(Array.from({ length: n }, (_, i) => ({ at: i * every, bytes: i * every * perMs }))));
        expect(got).toBeCloseTo(perMs * 1000, 3);
      }),
    );
  });

  it("is never negative and never endless, whatever arrives", () => {
    fc.assert(
      fc.property(fc.array(fc.record({ at: fc.nat(1e6), bytes: fc.nat(3e9) }), { maxLength: 40 }), (all) => {
        const got = speed(feed(all));
        expect(got === null || (got > 0 && Number.isFinite(got))).toBe(true);
      }),
    );
  });

  it("follows a line that became slower", () => {
    const fast = Array.from({ length: 10 }, (_, i) => ({ at: i * 1000, bytes: i * 10e6 }));
    const slow = Array.from({ length: 20 }, (_, i) => ({ at: 10_000 + i * 1000, bytes: 90e6 + i * 1e6 }));
    expect(speed(feed([...fast, ...slow]))).toBeCloseTo(1e6, 0);
  });

  it("does not guess from one moment, or while nothing arrives", () => {
    expect(speed([])).toBeNull();
    expect(speed(feed([{ at: 0, bytes: 0 }, { at: 1000, bytes: 5e6 }]))).toBeNull();
    expect(speed(feed([{ at: 0, bytes: 5 }, { at: 9000, bytes: 5 }]))).toBeNull();
  });
});

it.each([
  [0, "0 KB"],
  [652e6, "652 MB"],
  [999.6e6, "1.0 GB"],
  [2_209_000_000, "2.2 GB"],
])("%d bytes are written %s", (n, words) => expect(bytes(n)).toBe(words));

it.each([
  [10e6, 1e6, "less than a minute left"],
  [60e6, 1e6, "about 1 minute left"],
  [300e6, 1e6, "about 5 minutes left"],
  [3600e6, 1e6, "about 1 hour left"],
  [10e6, null, null],
  [0, 1e6, null],
])("%d bytes at %s a second: %s", (left, rate, words) => expect(timeLeft(left, rate)).toBe(words));
