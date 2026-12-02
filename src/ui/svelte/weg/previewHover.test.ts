import assert from "node:assert/strict";
import { test } from "node:test";
import {
  classifyCursor,
  type CursorRegion,
  type DockGeometry,
  GAP_GRACE_MS,
  HOVER_DWELL_MS,
  type PreviewAction,
  PreviewHoverMachine,
} from "./previewHover.ts";

// A bottom dock like the user's: icons 64 px apart, 8 px gaps, a separator area, a card over A.
const geometry: DockGeometry = {
  pill: { left: 800, top: 2080, right: 1400, bottom: 2160 },
  items: ([["A", 960, true], ["B", 1024, true], ["C", 1088, true], ["P", 1152, false], ["D", 1240, true]] as const)
    .map(([key, left, windows]) => ({ key, box: { left, right: left + 56, top: 2080, bottom: 2160 }, windows })),
  card: null,
  cardTracked: true,
};
const ROW_Y = 2114;

interface Event {
  t: number;
  action: NonNullable<PreviewAction>;
}

/** Runs a cursor trace (time, x, y) through the machine with the dock's timer loop. */
function run(
  points: [number, number, number][],
  options: { card?: DockGeometry["card"]; m?: PreviewHoverMachine; until?: number } = {},
) {
  const m = options.m ?? new PreviewHoverMachine();
  const events: Event[] = [];
  const push = (t: number, action: PreviewAction) => action && events.push({ t, action });
  const timers = (upTo: number) => {
    for (let d = m.deadline(); d !== null && d <= upTo; d = m.deadline()) {
      const before = m.state;
      push(d, m.tick(d));
      if (m.state === before && m.deadline() === d) break;
    }
  };
  for (const [t, x, y] of points) {
    timers(t);
    const g = { ...geometry, card: options.card === undefined ? cardFor(m.shownKey) : options.card };
    push(t, m.sample(classifyCursor(x, y, g), t));
  }
  timers(options.until ?? (points.at(-1)?.[0] ?? 0) + 2000);
  return { m, events, shows: events.filter((e) => e.action.type === "show") };
}

/** the card rests on the pill over its icon, wider than the icon */
function cardFor(key: string | null): DockGeometry["card"] {
  const item = geometry.items.find((i) => i.key === key)?.box;
  if (!item) return null;
  const mid = (item.left + item.right) / 2;
  return { left: mid - 180, top: 2080 - 260, right: mid + 180, bottom: 2080 };
}

const center = (key: string) => {
  const i = geometry.items.find((item) => item.key === key)!.box;
  return (i.left + i.right) / 2;
};

/** samples every `step` ms along a straight line */
function line(t0: number, x0: number, y0: number, x1: number, y1: number, ms: number, step = 33) {
  const out: [number, number, number][] = [];
  for (let t = 0; t <= ms; t += step) {
    const k = ms === 0 ? 1 : t / ms;
    out.push([t0 + t, Math.round(x0 + (x1 - x0) * k), Math.round(y0 + (y1 - y0) * k)]);
  }
  return out;
}

test("hover A opens after the dwell, not before", () => {
  const { events } = run([[0, center("A"), ROW_Y], [100, center("A") + 2, ROW_Y]]);
  assert.deepEqual(events, [{ t: HOVER_DWELL_MS, action: { type: "show", key: "A", opened: true } }]);
});

test("A to B with a card open switches at once (glide), no dismiss in between", () => {
  const { events } = run([
    [0, center("A"), ROW_Y],
    [300, center("A"), ROW_Y],
    [333, 1020, ROW_Y], // the 8 px gap between A and B
    [366, center("B"), ROW_Y],
  ]);
  assert.deepEqual(events.map((e) => e.action), [
    { type: "show", key: "A", opened: true },
    { type: "show", key: "B", opened: false },
  ]);
  assert.equal(events[1]!.t, 366);
});

test("A to a pinned app without windows dismisses fast, card never stays in the air", () => {
  const { events, m } = run([[0, center("A"), ROW_Y], [300, center("A"), ROW_Y], [333, center("P"), ROW_Y]]);
  assert.deepEqual(events.at(-1), { t: 333 + GAP_GRACE_MS, action: { type: "dismiss" } });
  assert.equal(m.state, "idle");
});

test("A to the gap or the empty pill dismisses after the grace", () => {
  for (const x of [1020, 1220, 850]) {
    const { events } = run([[0, center("A"), ROW_Y], [300, center("A"), ROW_Y], [333, x, ROW_Y]]);
    assert.deepEqual(events.at(-1), { t: 333 + GAP_GRACE_MS, action: { type: "dismiss" } }, `x=${x}`);
  }
});

test("passing a pinned app on the way from C to D glides, no close and reopen", () => {
  const { events } = run([
    [0, center("C"), ROW_Y],
    [300, center("C"), ROW_Y],
    [333, center("P"), ROW_Y],
    [366, center("D"), ROW_Y],
  ]);
  assert.deepEqual(events.map((e) => e.action.type), ["show", "show"]);
});

test("after an in-dock dismissal the next app opens warm, without the dwell", () => {
  const { events } = run([
    [0, center("C"), ROW_Y],
    [300, center("C"), ROW_Y],
    [333, center("P"), ROW_Y],
    [500, center("D"), ROW_Y],
  ]);
  assert.deepEqual(events.map((e) => [e.t, e.action.type]), [[250, "show"], [393, "dismiss"], [500, "show"]]);
});

test("leaving the dock in any direction dismisses on that same sample", () => {
  const exits: [number, number][] = [[center("A"), 1700], [700, ROW_Y], [1500, ROW_Y], [1700, 1000]];
  for (const [x, y] of exits) {
    const { events } = run([[0, center("A"), ROW_Y], [300, center("A"), ROW_Y], [333, x, y]]);
    assert.deepEqual(events.at(-1), { t: 333, action: { type: "dismiss" } }, `exit ${x},${y}`);
  }
});

test("from the icon onto the card keeps it, leaving the card dismisses, card to B switches", () => {
  const onCard: [number, number] = [center("A") + 150, 2000]; // over the card, beside the icon column
  const keep = run([[0, center("A"), ROW_Y], [300, center("A"), ROW_Y], [333, ...onCard], [900, ...onCard]]);
  assert.deepEqual(keep.events.map((e) => e.action.type), ["show"]);
  const leave = run([[0, center("A"), ROW_Y], [300, ...onCard], [333, onCard[0], 1700]]);
  assert.deepEqual(leave.events.at(-1), { t: 333, action: { type: "dismiss" } });
  const toB = run([[0, center("A"), ROW_Y], [300, ...onCard], [333, center("B"), ROW_Y]]);
  assert.deepEqual(toB.events.at(-1)!.action, { type: "show", key: "B", opened: false });
});

test("beside the card above the pill is outside: dismiss at once (the old bridge kept it)", () => {
  const { events } = run([[0, center("A"), ROW_Y], [300, center("A"), ROW_Y], [333, center("A") + 400, 2040]]);
  assert.deepEqual(events.at(-1), { t: 333, action: { type: "dismiss" } });
});

test("cold fast sweep across all icons opens nothing and leaves nothing", () => {
  for (const speed of [1, 2, 3]) {
    const from = 900;
    const to = 1350;
    const ms = Math.round((to - from) / speed);
    const there = run(line(0, from, ROW_Y, to, ROW_Y, ms));
    assert.equal(there.shows.length, 0, `right ${speed} px/ms`);
    const back = run(line(0, to, ROW_Y, from, ROW_Y, ms));
    assert.equal(back.shows.length, 0, `left ${speed} px/ms`);
  }
});

test("slow sweep opens only icons the cursor stayed on for the dwell", () => {
  // 0.15 px/ms: 64 px per icon = ~427 ms on each
  const { shows } = run(line(0, 940, ROW_Y, 1310, ROW_Y, 2466));
  for (const s of shows) assert.notEqual(s.action.type === "show" && s.action.key, "P");
});

test("warm sweep: the card is always on the icon under the cursor (or gone), never on one passed", () => {
  for (const speed of [1, 2, 3]) {
    const pre: [number, number, number][] = [[0, center("A"), ROW_Y], [300, center("A"), ROW_Y]];
    const ms = Math.round((1350 - center("A")) / speed);
    const trace = [...pre, ...line(333, center("A"), ROW_Y, 1350, ROW_Y, ms, 8)];
    const m = new PreviewHoverMachine();
    let shown: string | null = null;
    run(trace, { m });
    // replay with a check after every sample
    const m2 = new PreviewHoverMachine();
    const lastOn = new Map<string, number>();
    for (const [t, x, y] of trace) {
      for (let d = m2.deadline(); d !== null && d <= t; d = m2.deadline()) m2.tick(d);
      const g = { ...geometry, card: cardFor(m2.shownKey) };
      const region: CursorRegion = classifyCursor(x, y, g);
      m2.sample(region, t);
      shown = m2.shownKey;
      if (region.kind === "item") lastOn.set(region.key, t);
      if (shown && region.kind === "item" && region.windows) assert.equal(shown, region.key, `t=${t} x=${x}`);
      // a card for X only while the cursor was over X in the last ~100 ms
      if (shown) assert.ok(t - (lastOn.get(shown) ?? -Infinity) <= 100, `t=${t} card ${shown} is stale`);
    }
    for (let d = m2.deadline(); d !== null; d = m2.deadline()) m2.tick(d);
    assert.equal(m2.shownKey, null, `${speed} px/ms ends with no card past the last icon`);
  }
});

test("click on a multi-window app opens at once; moving to B switches; leaving dismisses", () => {
  const m = new PreviewHoverMachine();
  const g = { ...geometry };
  assert.equal(m.sample(classifyCursor(center("A"), ROW_Y, g), 0), null);
  assert.deepEqual(m.click("A"), { type: "show", key: "A", opened: true });
  assert.equal(m.deadline(), null);
  assert.deepEqual(m.sample(classifyCursor(center("B"), ROW_Y, g), 50), { type: "show", key: "B", opened: false });
  assert.deepEqual(m.sample(classifyCursor(center("B"), 1500, g), 80), { type: "dismiss" });
});

test("a press closes the card and keeps that icon closed until the cursor leaves it", () => {
  const m = new PreviewHoverMachine();
  m.sample({ kind: "item", key: "A", windows: true }, 0);
  m.tick(250);
  assert.deepEqual(m.press("A"), { type: "dismiss" });
  assert.equal(m.sample({ kind: "item", key: "A", windows: true }, 300), null);
  m.tick(2000);
  assert.equal(m.shownKey, null, "no reopen under a resting cursor after the context menu");
  assert.equal(m.sample({ kind: "item", key: "B", windows: true }, 2100), null);
  assert.equal(m.pendingKey, "B");
});

test("card closed by itself (thumbnail click, windows gone, Alt+Tab) does not reopen under the cursor", () => {
  const m = new PreviewHoverMachine();
  m.sample({ kind: "item", key: "A", windows: true }, 0);
  m.tick(250);
  m.closed();
  m.sample({ kind: "item", key: "A", windows: true }, 400);
  assert.equal(m.deadline(), null);
  m.sample({ kind: "dock" }, 450);
  m.sample({ kind: "item", key: "A", windows: true }, 500);
  assert.deepEqual(m.tick(750), { type: "show", key: "A", opened: true });
});

test("side docks: leaving towards the untracked popup forgets it without dismissing", () => {
  const m = new PreviewHoverMachine();
  m.sample({ kind: "item", key: "A", windows: true }, 0);
  m.tick(250);
  assert.equal(m.sample(classifyCursor(10, 10, { ...geometry, cardTracked: false }), 300), null);
  assert.equal(m.shownKey, null);
});

test("re-entering the dock right after leaving starts a fresh dwell (no warm reopen from outside)", () => {
  const { events } = run([
    [0, center("A"), ROW_Y],
    [300, center("A"), 1800],
    [350, center("A"), ROW_Y],
  ]);
  assert.deepEqual(events.map((e) => [e.t, e.action.type]), [[250, "show"], [300, "dismiss"], [600, "show"]]);
});
