import { Alignment, type Frame, type PhysicalMonitor } from "@seelen-ui/types";
import { invoke, subscribe } from "../../handlers/mod.ts";
import { SeelenCommand } from "../../handlers/commands.ts";
import { SeelenEvent } from "../../handlers/events.ts";

interface args {
  frame: Frame;
  originX?: Alignment | null;
  originY?: Alignment | null;
}

const monitors = {
  value: [] as PhysicalMonitor[],
};

export async function initMonitorsState(): Promise<void> {
  monitors.value = await invoke(SeelenCommand.SystemGetMonitors);
  subscribe(SeelenEvent.SystemMonitorsChanged, ({ payload }) => {
    monitors.value = payload;
  });
}

/** Tests only: the monitors the positioning helpers see. */
export function setMonitorsForTests(list: PhysicalMonitor[]): void {
  monitors.value = list;
}

function monitorFromPoint(x: number, y: number): PhysicalMonitor | undefined {
  return monitors.value.find(
    (m) => m.rect.left <= x && x < m.rect.right && m.rect.top <= y && y < m.rect.bottom,
  );
}

function primaryMonitor(): PhysicalMonitor | undefined {
  return monitors.value.find((m) => m.isPrimary);
}

/** The monitor containing the point, else the closest one (an anchor may sit on a far edge). */
function monitorNearestPoint(x: number, y: number): PhysicalMonitor | undefined {
  let best: PhysicalMonitor | undefined;
  let bestDistance = Infinity;
  for (const m of monitors.value) {
    const dx = Math.max(m.rect.left - x, 0, x - (m.rect.right - 1));
    const dy = Math.max(m.rect.top - y, 0, y - (m.rect.bottom - 1));
    const distance = dx * dx + dy * dy;
    if (distance < bestDistance) {
      best = m;
      bestDistance = distance;
    }
  }
  return best;
}

export function adjustPositionByPlacement({
  frame: { x, y, width, height },
  originX,
  originY,
}: args): Frame {
  // The anchor names the monitor the widget is meant for. A popup shared by every monitor still has
  // the size it got on the monitor it was last shown on, in that monitor's device px: a card sized
  // on a 150% screen is 1.5x too big for a 100% one, and its aligned corner may then fall on the
  // neighbour monitor and get clamped there. Size it for the target and fit it into the target.
  const target = monitorFromPoint(Math.round(x), Math.round(y)) ?? monitorNearestPoint(x, y);
  const currentScale = globalThis.devicePixelRatio || 1;
  if (target && target.scaleFactor > 0 && Math.abs(target.scaleFactor - currentScale) > 0.001) {
    width = (width * target.scaleFactor) / currentScale;
    height = (height * target.scaleFactor) / currentScale;
  }

  if (originX === Alignment.Center) {
    x -= width / 2;
  } else if (originX === Alignment.End) {
    x -= width;
  }

  if (originY === Alignment.Center) {
    y -= height / 2;
  } else if (originY === Alignment.End) {
    y -= height;
  }

  const newFrame = fitIntoMonitor({ x, y, width, height }, target);
  return {
    x: Math.round(newFrame.x),
    y: Math.round(newFrame.y),
    width: Math.round(newFrame.width),
    height: Math.round(newFrame.height),
  };
}

export function fitIntoMonitor({ x, y, width, height }: Frame, into?: PhysicalMonitor): Frame {
  const monitor = into ?? monitorFromPoint(Math.round(x), Math.round(y)) ?? primaryMonitor();
  if (monitor) {
    width = Math.min(width, monitor.rect.right - monitor.rect.left);
    height = Math.min(height, monitor.rect.bottom - monitor.rect.top);

    const x2 = x + width;
    const y2 = y + height;

    // check left edge
    if (x < monitor.rect.left) {
      x = monitor.rect.left;
    }

    // check top edge
    if (y < monitor.rect.top) {
      y = monitor.rect.top;
    }

    // check right edge
    if (x2 > monitor.rect.right) {
      x = monitor.rect.right - width;
    }

    // check bottom edge
    if (y2 > monitor.rect.bottom) {
      y = monitor.rect.bottom - height;
    }
  }

  return {
    x,
    y,
    width,
    height,
  };
}
