import { Alignment, type PhysicalMonitor } from "@seelen-ui/types";
import { test } from "node:test";
import { deepStrictEqual as assertEquals } from "node:assert/strict";
import { adjustPositionByPlacement, setMonitorsForTests } from "./positioning.ts";

// The user's rig: a 4K screen at 150% and a 1080p screen at 100% to its right.
const big = {
  id: "a",
  name: "a",
  rect: { left: 0, top: 0, right: 3840, bottom: 2160 },
  scaleFactor: 1.5,
  isPrimary: true,
};
const small = {
  id: "b",
  name: "b",
  rect: { left: 3840, top: 0, right: 5760, bottom: 1080 },
  scaleFactor: 1,
  isPrimary: false,
};
setMonitorsForTests([big, small] as unknown as PhysicalMonitor[]);

function place(dpr: number, x: number, y: number, width: number, height: number, ax: Alignment, ay: Alignment) {
  (globalThis as { devicePixelRatio?: number }).devicePixelRatio = dpr;
  return adjustPositionByPlacement({ frame: { x, y, width, height }, originX: ax, originY: ay });
}

test("a card last shown on the 150% screen opens on the 100% dock that asked for it, at its scale", () => {
  // dock preview: centred over the second monitor's dock, resting on its pill (y = 1020)
  const frame = place(1.5, 4800, 1020, 2880, 341, Alignment.Center, Alignment.End);
  assertEquals(frame, { x: 3840, y: 793, width: 1920, height: 227 });
});

test("a menu anchored near the left edge of the second monitor stays on it", () => {
  // user menu under the first toolbar item of the second monitor (it used to land on the 4K screen)
  const frame = place(1.5, 3870, 28, 555, 924, Alignment.Center, Alignment.Start);
  assertEquals(frame, { x: 3840, y: 28, width: 370, height: 616 });
});

test("an anchor on the bottom edge picks the monitor it touches", () => {
  const frame = place(1, 4800, 1080, 400, 200, Alignment.Center, Alignment.End);
  assertEquals(frame, { x: 4600, y: 880, width: 400, height: 200 });
});

test("same monitor: nothing is rescaled", () => {
  const frame = place(1.5, 1920, 1630, 600, 300, Alignment.Center, Alignment.End);
  assertEquals(frame, { x: 1620, y: 1330, width: 600, height: 300 });
});
