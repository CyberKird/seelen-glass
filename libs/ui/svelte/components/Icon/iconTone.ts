/**
 * Tone of an icon's outline, so a theme can separate it from what is behind it with a rim of the
 * opposite tone (a light rim around a dark tile, a dark rim around a white page).
 *
 * The outline pixels of a 32x32 copy are averaged once per image source, off the critical path
 * (idle callbacks, one image at a time), and cached for the lifetime of the page. Images the
 * webview cannot read back (no CORS) simply get no tone, so the theme keeps its neutral rim.
 */
export type IconTone = "dark" | "light";
export interface IconToneInfo {
  tone: IconTone;
  /** a single colour glyph (tray style): themes can recolour it to their ink */
  mono: boolean;
}

const SIZE = 32;
// relative luminance of the outline under which a light rim reads better than a dark one: the
// point where both reach the same WCAG ratio against a near white / near black rim
const DARK_BELOW = 0.2;
// mean channel spread (0..255) under which an icon counts as a single colour glyph
const MONO_CHROMA = 14;

const cache = new Map<string, Promise<IconToneInfo | null>>();
const queue: Array<() => Promise<void>> = [];
let running = false;

function idle(): Promise<void> {
  return new Promise((resolve) => {
    if ("requestIdleCallback" in globalThis) {
      requestIdleCallback(() => resolve(), { timeout: 500 });
    } else {
      setTimeout(resolve, 16);
    }
  });
}

async function pump() {
  if (running) return;
  running = true;
  while (queue.length) {
    await idle();
    await queue.shift()!();
  }
  running = false;
}

function toLinear(v: number): number {
  v /= 255;
  return v <= 0.04045 ? v / 12.92 : ((v + 0.055) / 1.055) ** 2.4;
}

async function measure(src: string): Promise<IconToneInfo | null> {
  const img = new Image();
  img.crossOrigin = "anonymous";
  img.decoding = "async";
  img.src = src;
  await img.decode();
  const w0 = img.naturalWidth || SIZE;
  const h0 = img.naturalHeight || SIZE;
  const scale = Math.min(SIZE / w0, SIZE / h0);
  const w = w0 * scale;
  const h = h0 * scale;
  const canvas = new OffscreenCanvas(SIZE, SIZE);
  const ctx = canvas.getContext("2d", { willReadFrequently: true });
  if (!ctx) return null;
  ctx.drawImage(img, (SIZE - w) / 2, (SIZE - h) / 2, w, h);
  const data = ctx.getImageData(0, 0, SIZE, SIZE).data;

  const alpha = (x: number, y: number) => x < 0 || y < 0 || x >= SIZE || y >= SIZE ? 0 : data[(y * SIZE + x) * 4 + 3]!;
  let sum = 0;
  let count = 0;
  let chroma = 0;
  let solid = 0;
  for (let y = 0; y < SIZE; y++) {
    for (let x = 0; x < SIZE; x++) {
      if (alpha(x, y) < 128) continue;
      const p = (y * SIZE + x) * 4;
      chroma += Math.max(data[p]!, data[p + 1]!, data[p + 2]!) - Math.min(data[p]!, data[p + 1]!, data[p + 2]!);
      solid++;
      // keep only outline pixels: opaque with a transparent neighbour
      if (alpha(x - 1, y) >= 128 && alpha(x + 1, y) >= 128 && alpha(x, y - 1) >= 128 && alpha(x, y + 1) >= 128) {
        continue;
      }
      const i = (y * SIZE + x) * 4;
      sum += 0.2126 * toLinear(data[i]!) + 0.7152 * toLinear(data[i + 1]!) + 0.0722 * toLinear(data[i + 2]!);
      count++;
    }
  }
  if (!count) return null;
  return { tone: sum / count < DARK_BELOW ? "dark" : "light", mono: chroma / solid < MONO_CHROMA };
}

export function iconTone(src: string): Promise<IconToneInfo | null> {
  let tone = cache.get(src);
  if (!tone) {
    tone = new Promise<IconToneInfo | null>((resolve) => {
      queue.push(() => measure(src).then(resolve, () => resolve(null)));
      pump();
    });
    cache.set(src, tone);
  }
  return tone;
}

/**
 * Svelte action: marks `node` with data-tone (and data-mono) for the image at `src`.
 * Usage: <figure use:toneOf={src}>.
 */
export function toneOf(node: HTMLElement, src: string | null | undefined) {
  let current: string | null | undefined;
  const apply = (next: string | null | undefined) => {
    current = next;
    delete node.dataset.tone;
    delete node.dataset.mono;
    if (!next) return;
    iconTone(next).then((info) => {
      if (!info || current !== next) return;
      node.dataset.tone = info.tone;
      if (info.mono) node.dataset.mono = "";
    });
  };
  apply(src);
  return {
    update: apply,
  };
}
