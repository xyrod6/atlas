import { expect, it } from "vitest";
import { accessName, accessWarns } from "./macos";

it.each([
  ["15.5", "Accessibility", false],
  ["27.2.1", "Accessibility", false],
  ["27", "Accessibility", false],
  ["27.3", "System & App Protection Override", true],
  ["27.10", "System & App Protection Override", true],
  ["28.0", "System & App Protection Override", true],
  ["", "Accessibility, or System & App Protection Override", null],
  ["unknown", "Accessibility, or System & App Protection Override", null],
] as const)("macOS %j calls it %s", (macos, name, warns) => {
  expect([accessName(macos), accessWarns(macos)]).toEqual([name, warns]);
});
