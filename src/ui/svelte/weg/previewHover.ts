/**
 * The dock's window preview follows the icon under the cursor, like the native taskbar. Everything
 * is decided here, from where the cursor really is (the global cursor against the items' and the
 * card's rectangles), not from `pointerenter`/`pointerleave`: Chromium does not recompute `:hover`
 * for a pointer that stopped while the dock slid under it, and a pointer that leaves the dock
 * window for another window never gets a reliable leave event.
 *
 * Pure: no DOM, no timers. The caller feeds cursor samples and presses, runs `tick()` at
 * `deadline()`, and performs the returned action.
 *
 *            on item with windows              dwell elapsed / click
 *   idle ───────────────────────────▶ pending ───────────────────────▶ shown(K)
 *    ▲ ▲   (warm: straight to shown)    │ other item: restart dwell     │ item J with windows: switch to J
 *    │ │                                │ no item / away / outside      │ own icon, card: stay
 *    │ └────────────────────────────────┘                               │ gap, separator, no-window item:
 *    │                                                                  │   dismiss after GAP_GRACE_MS
 *    └────────────── dismiss (outside: at once, same sample as the dock hiding) ┘
 *
 * A press (context menu, click on a one-window app, drag), the card closing by itself (thumbnail
 * clicked, last window gone, focus moved) or the dock hiding blocks the icon under the cursor
 * until the cursor leaves it, so nothing reopens under a resting pointer.
 */

/** Hover time on a dock item before its preview opens. */
export const HOVER_DWELL_MS = 250;
/**
 * In-dock transit with a card open (A, gap or separator, B) keeps the card this long, so passing a
 * few px of gap glides the card to B instead of closing and opening it. At the 30 Hz cursor feed
 * one missed sample is tolerated; resting on the gap dismisses.
 */
export const GAP_GRACE_MS = 60;
/** After an in-dock dismissal, reaching an item with windows this soon opens it without the dwell. */
export const WARM_MS = 300;

/** Where the cursor is, from the dock's point of view. */
export type CursorRegion =
  /** over a dock item; `windows` = it has windows to preview */
  | { kind: "item"; key: string; windows: boolean }
  /** over the preview card poured out of the dock */
  | { kind: "card" }
  /** over the dock but not over an item with a preview: gap, separator, plugin, empty pill */
  | { kind: "dock" }
  /** off the dock and the card: the card leaves with the dock, at once */
  | { kind: "outside" }
  /**
   * off the dock towards a popup the dock does not track (previews of side docks): the popup's own
   * hover dismissal owns the closing, the machine just forgets it
   */
  | { kind: "away" };

export type PreviewAction =
  | { type: "show"; key: string; opened: boolean }
  | { type: "dismiss" }
  | null;

type Phase =
  | { name: "idle" }
  | { name: "pending"; key: string; since: number }
  | { name: "shown"; key: string; gapSince: number | null };

export class PreviewHoverMachine {
  private phase: Phase = { name: "idle" };
  /** item that may not open until the cursor leaves it */
  private blocked: string | null = null;
  /** when the last in-dock dismissal happened (warm reopen) */
  private warmUntil = -Infinity;

  /** item whose card is shown, or null */
  get shownKey(): string | null {
    return this.phase.name === "shown" ? this.phase.key : null;
  }

  /** item waiting for the dwell, or null */
  get pendingKey(): string | null {
    return this.phase.name === "pending" ? this.phase.key : null;
  }

  get state(): string {
    const p = this.phase;
    return p.name === "idle" ? "idle" : `${p.name}(${p.key})`;
  }

  /** When `tick()` has to run next (dwell or gap grace), or null. */
  deadline(): number | null {
    const p = this.phase;
    if (p.name === "pending") return p.since + HOVER_DWELL_MS;
    if (p.name === "shown" && p.gapSince !== null) return p.gapSince + GAP_GRACE_MS;
    return null;
  }

  /** A new cursor position. */
  sample(region: CursorRegion, now: number): PreviewAction {
    if (this.blocked !== null && !(region.kind === "item" && region.key === this.blocked)) {
      this.blocked = null;
    }
    const p = this.phase;
    switch (region.kind) {
      case "item": {
        if (!region.windows) return this.onDockGap(now);
        if (region.key === this.blocked) return this.onDockGap(now);
        if (p.name === "shown") {
          if (p.key === region.key) {
            p.gapSince = null;
            return null;
          }
          this.phase = { name: "shown", key: region.key, gapSince: null };
          return { type: "show", key: region.key, opened: false };
        }
        if (p.name === "pending" && p.key === region.key) return this.tick(now);
        if (now < this.warmUntil) return this.open(region.key);
        this.phase = { name: "pending", key: region.key, since: now };
        return this.tick(now);
      }
      case "card":
        if (p.name === "shown") {
          p.gapSince = null;
          return null;
        }
        // a card that is still tucking away: nothing to keep
        this.phase = { name: "idle" };
        return null;
      case "dock":
        return this.onDockGap(now);
      case "outside":
        this.warmUntil = -Infinity;
        return this.toIdle(true);
      case "away":
        this.warmUntil = -Infinity;
        return this.toIdle(false);
    }
  }

  /** Runs pending timers; call at `deadline()`. */
  tick(now: number): PreviewAction {
    const p = this.phase;
    if (p.name === "pending" && now - p.since >= HOVER_DWELL_MS) return this.open(p.key);
    if (p.name === "shown" && p.gapSince !== null && now - p.gapSince >= GAP_GRACE_MS) {
      this.warmUntil = now + WARM_MS;
      return this.toIdle(true);
    }
    return null;
  }

  /** Primary click on an app with several windows: its card at once. */
  click(key: string): PreviewAction {
    this.blocked = null;
    const p = this.phase;
    if (p.name === "shown" && p.key === key) return null;
    return this.open(key);
  }

  /**
   * A press that is not "open the card": context menu, click on a one-window app (it toggles the
   * window), drag start. Closes the card and keeps it closed while the cursor stays on that item.
   */
  press(key: string | null): PreviewAction {
    this.blocked = key;
    this.warmUntil = -Infinity;
    return this.toIdle(true);
  }

  /**
   * The card closed by itself (thumbnail clicked, its windows closed, focus moved) or the dock hid
   * and took it along. The item under the cursor stays closed until the cursor leaves it.
   */
  closed(): void {
    const p = this.phase;
    if (p.name === "shown" || p.name === "pending") this.blocked = p.key;
    this.warmUntil = -Infinity;
    this.phase = { name: "idle" };
  }

  private onDockGap(now: number): PreviewAction {
    const p = this.phase;
    if (p.name === "pending") {
      this.phase = { name: "idle" };
      return null;
    }
    if (p.name === "shown") {
      if (p.gapSince === null) p.gapSince = now;
      return this.tick(now);
    }
    return null;
  }

  private open(key: string): PreviewAction {
    const wasShown = this.phase.name === "shown";
    this.phase = { name: "shown", key, gapSince: null };
    this.warmUntil = -Infinity;
    return { type: "show", key, opened: !wasShown };
  }

  private toIdle(dismiss: boolean): PreviewAction {
    const wasShown = this.phase.name === "shown";
    this.phase = { name: "idle" };
    return wasShown && dismiss ? { type: "dismiss" } : null;
  }
}

export interface Box {
  left: number;
  top: number;
  right: number;
  bottom: number;
}

export interface DockGeometry {
  /** the pill, already widened by its tolerance (screen px) */
  pill: Box;
  /** the dock's apps (screen px; across the dock they span the whole pill) */
  items: { key: string; box: Box; windows: boolean }[];
  /** the poured card, null when none is out (screen px) */
  card: Box | null;
  /**
   * leaving the pill and the card hides the card at once (bottom dock: the card is tracked); else
   * the card's own hover dismissal owns it
   */
  cardTracked: boolean;
}

function inside(b: Box, x: number, y: number): boolean {
  return x >= b.left && x <= b.right && y >= b.top && y <= b.bottom;
}

/** Classifies a cursor position (screen px) against the dock. */
export function classifyCursor(x: number, y: number, g: DockGeometry): CursorRegion {
  if (g.card && inside(g.card, x, y)) return { kind: "card" };
  if (inside(g.pill, x, y)) {
    for (const item of g.items) {
      const r = item.box;
      if (x >= r.left && x < r.right && y >= r.top && y < r.bottom) {
        return { kind: "item", key: item.key, windows: item.windows };
      }
    }
    return { kind: "dock" };
  }
  return g.cardTracked ? { kind: "outside" } : { kind: "away" };
}
