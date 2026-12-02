import { invoke, SeelenCommand } from "@seelen-ui/lib";
import type { GlassLayer, GlassMotion, GlassShape } from "@seelen-ui/lib/types";

/**
 * Liquid glass reporter.
 *
 * Elements matched by `selector` become native liquid glass when the theme
 * opts them in with `--liquid-glass: on`. The look is driven by theme
 * variables on the same element:
 *
 *   --liquid-glass-refraction  0..1     how strongly the rim bends the backdrop
 *   --liquid-glass-bevel       px       width of the curved rim
 *   --liquid-glass-dispersion  0..1     colour split at the rim
 *   --liquid-glass-frost       0..1     how much blurred backdrop is mixed in
 *   --liquid-glass-tint        <color>  wash over the backdrop (alpha = amount)
 *   --liquid-glass-light       0..1     specular rim light
 *   --liquid-glass-light-angle deg      0 = light from the top
 *
 * Only measures when something can have changed: a resize, a class/style
 * change, or while a CSS transition/animation runs (then once per frame).
 * Sends to the backend only when the measured shapes differ.
 */
export function startLiquidGlass(selector: string): void {
  // lets themes style the CSS fallback only when the native glass is present
  document.documentElement.setAttribute("data-liquid-glass", "");
  let lastSent = "";
  let animating = 0;
  let frameRequested = false;
  let settleTimer: ReturnType<typeof setTimeout> | undefined;
  const parser = document.createElement("span");
  parser.style.display = "none";
  document.documentElement.appendChild(parser);

  const num = (style: CSSStyleDeclaration, name: string, fallback: number): number => {
    const raw = style.getPropertyValue(name).trim();
    if (!raw) return fallback;
    const value = parseFloat(raw);
    return Number.isFinite(value) ? value : fallback;
  };

  const color = (style: CSSStyleDeclaration, name: string): [number, number, number, number] => {
    const raw = style.getPropertyValue(name).trim();
    if (!raw) return [1, 1, 1, 0];
    parser.style.color = raw;
    const parsed = getComputedStyle(parser).color.match(/[\d.]+/g)?.map(Number) ?? [];
    const [r = 255, g = 255, b = 255, a = 1] = parsed;
    return [r / 255, g / 255, b / 255, a];
  };

  const effectiveOpacity = (el: Element): number => {
    let opacity = 1;
    let node: Element | null = el;
    while (node && opacity > 0) {
      const style = getComputedStyle(node);
      if (style.visibility === "hidden" || style.display === "none") return 0;
      opacity *= parseFloat(style.opacity) || 0;
      node = node.parentElement;
    }
    return opacity;
  };

  /** translation part of a computed `transform` ("none", matrix(), matrix3d()) */
  const translation = (transform: string | null | undefined): [number, number] => {
    if (!transform || transform === "none") return [0, 0];
    const values = transform.match(/-?[\d.e+-]+/g)?.map(Number) ?? [];
    if (transform.startsWith("matrix3d")) return [values[12] ?? 0, values[13] ?? 0];
    if (transform.startsWith("matrix")) return [values[4] ?? 0, values[5] ?? 0];
    const translate = transform.match(/translate[XY3d]*\(([^)]*)\)/);
    if (translate) {
      const [x = 0, y = 0] = translate[1]!.split(",").map((v) => parseFloat(v) || 0);
      return transform.includes("translateY") ? [0, x] : [x, y];
    }
    return [0, 0];
  };

  const EASINGS: Record<string, [number, number, number, number]> = {
    linear: [0, 0, 1, 1],
    ease: [0.25, 0.1, 0.25, 1],
    "ease-in": [0.42, 0, 1, 1],
    "ease-out": [0, 0, 0.58, 1],
    "ease-in-out": [0.42, 0, 0.58, 1],
  };
  /**
   * A spring is written in CSS as `linear(...)` (sampled) and declared on the same element as
   * `--liquid-glass-spring: <omega> <zeta>`: the engine evaluates the same spring, marked by a
   * negative first value (never valid for a cubic-bezier, whose x1 is in 0..1).
   */
  const easing = (value: string, style?: CSSStyleDeclaration): [number, number, number, number] => {
    if (value.trim().startsWith("linear(") && style) {
      const [omega = NaN, zeta = NaN] = style.getPropertyValue("--liquid-glass-spring").trim().split(/\s+/).map(Number);
      if (omega > 0 && zeta > 0) return [-1, omega, zeta, 0];
    }
    const bezier = value.match(/cubic-bezier\(([^)]*)\)/);
    if (bezier) {
      const [a = 0, b = 0, c = 1, d = 1] = bezier[1]!.split(",").map(Number);
      return [a, b, c, d];
    }
    return EASINGS[value.trim()] ?? EASINGS.ease!;
  };

  /**
   * A transform transition running on the element or one of its ancestors.
   * Returned with the translation it has right now, so the shape can be
   * reported without it and the engine can replay the slide on its own clock.
   */
  type Slide = { motion: GlassMotion; current: [number, number] } | "pending" | null;
  const runningSlide = (el: Element): Slide => {
    for (let node: Element | null = el; node; node = node.parentElement) {
      for (const animation of node.getAnimations()) {
        if (!(animation instanceof CSSTransition) || animation.transitionProperty !== "transform") {
          continue;
        }
        if (animation.playState !== "running" && !animation.pending) continue;
        // not started yet: its start time (and so its progress) is unknown until the next frame
        if (animation.pending || animation.startTime === null) return "pending";
        const effect = animation.effect as KeyframeEffect | null;
        if (!effect) continue;
        const frames = effect.getKeyframes();
        const timing = effect.getComputedTiming();
        const duration = Number(timing.duration) || 0;
        if (frames.length < 2 || duration <= 0) continue;
        // keyframes of a transition come in device pixels while layout and
        // computed styles are in CSS pixels: bring them to CSS pixels
        const scale = 1 / (globalThis.devicePixelRatio || 1);
        // a translate() given in % of the element (e.g. a panel sliding by its own height) is
        // kept as written: resolve it against the element's size, which is in CSS pixels
        const css = (transform: string): [number, number] => {
          const percent = transform.match(/translate([XY]?)\(\s*(-?[\d.]+)%\s*(?:,\s*(-?[\d.]+)%)?/);
          if (percent) {
            const box = node as HTMLElement;
            const [axis, a = "0", b = "0"] = [percent[1], percent[2], percent[3]];
            if (axis === "Y") return [0, (parseFloat(a) / 100) * box.offsetHeight];
            if (axis === "X") return [(parseFloat(a) / 100) * box.offsetWidth, 0];
            return [(parseFloat(a) / 100) * box.offsetWidth, (parseFloat(b) / 100) * box.offsetHeight];
          }
          const value = translation(transform);
          return [value[0] * scale, value[1] * scale];
        };
        return {
          motion: {
            from: css(frames[0]!.transform as string),
            to: css(frames[frames.length - 1]!.transform as string),
            durationMs: duration,
            // progress at the moment this is sent, not at the start of the frame
            progress: Math.min(
              1,
              (timing.progress ?? 0) +
                (performance.now() - Number(document.timeline.currentTime ?? performance.now())) / duration,
            ),
            easing: easing(effect.getTiming().easing ?? "ease", getComputedStyle(node)),
          },
          current: translation(getComputedStyle(node).transform),
        };
      }
    }
    return null;
  };

  let waiting = false;
  const measure = (): { shapes: GlassShape[]; motion: GlassMotion | null } => {
    const shapes: GlassShape[] = [];
    let motion: GlassMotion | null = null;
    waiting = false;
    for (const el of Array.from(document.querySelectorAll(selector))) {
      const style = getComputedStyle(el);
      if (style.getPropertyValue("--liquid-glass").trim() !== "on") continue;
      const rect = el.getBoundingClientRect();
      if (rect.width < 1 || rect.height < 1) continue;
      const opacity = effectiveOpacity(el);
      if (opacity <= 0.01) continue;
      const round = (v: number) => Math.round(v * 100) / 100;
      // while sliding, report the shape without the slide and hand the slide over
      let [dx, dy] = [0, 0];
      const slide: Slide = motion ? null : runningSlide(el);
      if (slide === "pending") {
        waiting = true;
        continue;
      }
      if (slide) {
        motion = slide.motion;
        [dx, dy] = slide.current;
      }
      // a page that scales its own content (the task switcher scales its monitor box by the
      // monitor's DPI instead of using devicePixelRatio) draws radius and bevel scaled too
      const width = (el as HTMLElement).offsetWidth;
      const scale = width > 0 ? rect.width / width : 1;
      shapes.push({
        x: round(rect.x - dx),
        y: round(rect.y - dy),
        width: round(rect.width),
        height: round(rect.height),
        radius: (parseFloat(style.borderTopLeftRadius) || 0) * scale,
        opacity: round(opacity),
        refraction: num(style, "--liquid-glass-refraction", 0.55),
        bevel: num(style, "--liquid-glass-bevel", Math.min(16, rect.height / 2 / scale)) * scale,
        dispersion: num(style, "--liquid-glass-dispersion", 0.2),
        frost: num(style, "--liquid-glass-frost", 0.12),
        tint: color(style, "--liquid-glass-tint"),
        light: num(style, "--liquid-glass-light", 0.7),
        lightAngle: num(style, "--liquid-glass-light-angle", -35),
      });
    }
    return { shapes, motion };
  };

  const flush = () => {
    frameRequested = false;
    const { shapes, motion } = measure();
    if (waiting) {
      // a slide is about to start: send it next frame, with its real progress
      schedule();
      return;
    }
    const layer: GlassLayer = { dpr: globalThis.devicePixelRatio || 1, shapes, motion };
    // a slide in progress is sent once: its progress moves every frame but the
    // engine replays it on its own, so progress is left out of the comparison
    const key = JSON.stringify({ ...layer, motion: motion && { ...motion, progress: 0 } });
    if (key !== lastSent) {
      lastSent = key;
      invoke(SeelenCommand.SetSelfGlass, { layer }).catch(() => {});
    }
    if (animating > 0) schedule();
  };

  /** only motion that can move or resize a glass element is worth following */
  const affectsGlass = (event: Event): boolean => {
    const target = event.target;
    if (!(target instanceof Element)) return false;
    if (target.matches(selector)) return true;
    return Array.from(document.querySelectorAll(selector)).some((el) => target.contains(el));
  };

  const schedule = () => {
    if (frameRequested) return;
    frameRequested = true;
    requestAnimationFrame(flush);
  };

  // While anything animates, follow it frame by frame; stop shortly after the
  // last transition/animation ends (end events can go missing on interrupts).
  const startMotion = (event: Event) => {
    if (!affectsGlass(event)) return;
    animating++;
    clearTimeout(settleTimer);
    schedule();
  };
  const endMotion = (event: Event) => {
    if (!affectsGlass(event)) return;
    animating = Math.max(0, animating - 1);
    clearTimeout(settleTimer);
    settleTimer = setTimeout(() => {
      animating = 0;
      schedule();
    }, 120);
    schedule();
  };
  document.addEventListener("transitionrun", startMotion, true);
  document.addEventListener("animationstart", startMotion, true);
  document.addEventListener("transitionend", endMotion, true);
  document.addEventListener("transitioncancel", endMotion, true);
  document.addEventListener("animationend", endMotion, true);
  document.addEventListener("animationcancel", endMotion, true);

  const resizeObserver = new ResizeObserver(schedule);
  const observed = new WeakSet<Element>();
  const observeTargets = () => {
    for (const el of Array.from(document.querySelectorAll(selector))) {
      if (!observed.has(el)) {
        observed.add(el);
        resizeObserver.observe(el);
      }
    }
  };

  /**
   * A change inside a glass element (an item's hover class, the toolbar's --pointer-x, the
   * clock's text) cannot move it or change its look; a size change is seen by the
   * ResizeObserver. Only changes on a glass element, its ancestors or elsewhere count.
   */
  const relevant = (mutation: MutationRecord): boolean => {
    const target = mutation.target;
    if (target === parser) return false;
    if (mutation.type === "childList") {
      for (const node of Array.from(mutation.addedNodes)) {
        if (node instanceof Element && (node.matches(selector) || node.querySelector(selector))) return true;
      }
    }
    const el = target instanceof Element ? target : target.parentElement;
    const glass = el?.parentElement?.closest(selector);
    return !glass;
  };

  new MutationObserver((mutations) => {
    if (!mutations.some(relevant)) return;
    observeTargets();
    schedule();
  }).observe(document.documentElement, {
    subtree: true,
    childList: true,
    attributes: true,
    attributeFilter: ["class", "style", "data-hidden", "data-widget-hidden", "hidden"],
  });

  // Light/dark: the tint comes from light-dark() and theme variables, which change without any
  // resize or class change on the glass element. Follow the system scheme and any attribute a
  // theme or the shell sets on the root (data-theme, color-scheme in style, ...).
  globalThis.matchMedia("(prefers-color-scheme: dark)").addEventListener("change", schedule);
  new MutationObserver(schedule).observe(document.documentElement, { attributes: true });

  globalThis.addEventListener("resize", schedule);
  observeTargets();
  schedule();
}
