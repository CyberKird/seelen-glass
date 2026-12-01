//! Native liquid glass for widget windows (dock, toolbar, ...).
//!
//! A widget reports the rounded rectangles it wants drawn as glass (see
//! `GlassLayer`). For each such widget window the engine keeps a click-through
//! "plate" window glued right below it in the z-order and draws the glass there
//! on the GPU, from a capture of what is behind that leaves every Seelen window
//! out. The webview stays on top with its icons and text.
//!
//! Cost model: everything runs on one thread that sleeps in the message wait.
//! Nothing visible means no timer at all. While a glass is on screen, the
//! backdrop is sampled at 30 Hz for a second after anything changed and at a
//! few hertz otherwise; a frame is only drawn when the backdrop or the shapes
//! actually changed, and only the strip under the shapes is ever read.

mod capture;
mod gpu;

use std::{
    collections::HashMap,
    sync::{OnceLock, mpsc},
    time::{Duration, Instant},
};

use seelen_core::state::{GlassLayer, GlassMotion, GlassShape};
use windows::{
    Win32::{
        Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM},
        Graphics::Gdi::{
            GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow,
        },
        System::{LibraryLoader::GetModuleHandleW, Threading::GetCurrentProcessId},
        UI::WindowsAndMessaging::{
            CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, EnumWindows,
            GW_HWNDNEXT, GWL_EXSTYLE, GetForegroundWindow, GetWindow, GetWindowLongPtrW,
            GetWindowRect, GetWindowThreadProcessId, HWND_NOTOPMOST, IsIconic, IsWindow,
            IsWindowVisible, IsZoomed, LWA_ALPHA, MSG, MWMO_INPUTAVAILABLE,
            MsgWaitForMultipleObjectsEx, PM_REMOVE, PeekMessageW, PostThreadMessageW, QS_ALLINPUT,
            RegisterClassExW, SW_HIDE, SW_SHOWNA, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOOWNERZORDER,
            SWP_NOSIZE, SetLayeredWindowAttributes, SetWindowPos, ShowWindow, TranslateMessage,
            WM_APP, WM_QUIT, WNDCLASSEXW, WS_EX_LAYERED, WS_EX_NOACTIVATE,
            WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT,
            WS_POPUP,
        },
    },
    core::{BOOL, w},
};

use crate::error::Result;

use capture::{CaptureRequest, CaptureResult, CaptureWorker};
use gpu::{Backdrop, FrameConstants, Gpu, MAX_SHAPES, Presenter};

const FAST_INTERVAL: Duration = Duration::from_millis(50);
const SLOW_INTERVAL: Duration = Duration::from_millis(400);
const FAST_WINDOW: Duration = Duration::from_secs(1);
const EXCLUSION_REFRESH: Duration = Duration::from_secs(2);
const WM_GLASS_WAKE: u32 = WM_APP + 0x47;

enum Command {
    SetLayer { webview: isize, layer: GlassLayer },
}

struct Channel {
    sender: mpsc::Sender<Command>,
    thread_id: u32,
}

static CHANNEL: OnceLock<Option<Channel>> = OnceLock::new();

/// Reports the glass shapes of a widget window. Cheap: it only queues the
/// update and wakes the engine thread.
pub fn set_layer(webview_hwnd: isize, layer: GlassLayer) {
    let channel = CHANNEL.get_or_init(spawn_engine);
    if let Some(channel) = channel {
        if channel
            .sender
            .send(Command::SetLayer {
                webview: webview_hwnd,
                layer,
            })
            .is_ok()
        {
            unsafe {
                let _ = PostThreadMessageW(channel.thread_id, WM_GLASS_WAKE, WPARAM(0), LPARAM(0));
            }
        }
    }
}

fn spawn_engine() -> Option<Channel> {
    let (sender, receiver) = mpsc::channel();
    let (ready_tx, ready_rx) = mpsc::channel();
    let spawned = std::thread::Builder::new()
        .name("liquid-glass".into())
        .spawn(move || {
            let thread_id = unsafe { windows::Win32::System::Threading::GetCurrentThreadId() };
            match Engine::new() {
                Ok(mut engine) => {
                    let _ = ready_tx.send(Some(thread_id));
                    engine.run(receiver);
                }
                Err(err) => {
                    log::error!("liquid glass engine could not start: {err}");
                    let _ = ready_tx.send(None);
                }
            }
        });
    if spawned.is_err() {
        return None;
    }
    let thread_id = ready_rx.recv().ok().flatten()?;
    Some(Channel { sender, thread_id })
}

unsafe extern "system" fn plate_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

struct Surface {
    webview: HWND,
    layer: GlassLayer,
    plate: HWND,
    presenter: Option<Presenter>,
    backdrop: Option<Backdrop>,
    window_rect: RECT,
    region: RECT,
    checksum: u64,
    last_change: Instant,
    next_capture: Instant,
    dirty: bool,
    shown: bool,
    /// when the current layer arrived, the clock of its motion
    layer_at: Instant,
    /// a capture for this surface is queued on the capture thread
    capture_pending: bool,
}

struct Engine {
    gpu: Gpu,
    capture: CaptureWorker,
    /// every window of this process, left out of the captures
    excluded: Vec<isize>,
    surfaces: HashMap<isize, Surface>,
    excluded_at: Option<Instant>,
    started: Instant,
    shader_stamp: Option<std::time::SystemTime>,
    /// some surface is replaying a motion: pace the loop on the compositor
    animating: bool,
    /// how far ahead of the message clock slides are replayed, to hide the
    /// latency between the webview's frame and the plate's (liquid-glass.ini)
    lead: Duration,
}

fn rect_eq(a: &RECT, b: &RECT) -> bool {
    a.left == b.left && a.top == b.top && a.right == b.right && a.bottom == b.bottom
}

/// Sparse checksum: one pixel in 61, enough to notice any visible change in a
/// strip without hashing megabytes every tick.
fn checksum(pixels: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf29ce484222325;
    let mut i = 0;
    while i + 4 <= pixels.len() {
        let px = u32::from_ne_bytes([pixels[i], pixels[i + 1], pixels[i + 2], pixels[i + 3]]);
        hash ^= px as u64;
        hash = hash.wrapping_mul(0x100000001b3);
        i += 61 * 4;
    }
    hash ^ pixels.len() as u64
}

fn is_fullscreen_foreground(own_pid: u32, near: HWND) -> bool {
    unsafe {
        let fg = GetForegroundWindow();
        if fg.0.is_null() {
            return false;
        }
        let mut pid = 0;
        GetWindowThreadProcessId(fg, Some(&mut pid));
        if pid == own_pid {
            return false;
        }
        let monitor = MonitorFromWindow(fg, MONITOR_DEFAULTTONEAREST);
        if monitor != MonitorFromWindow(near, MONITOR_DEFAULTTONEAREST) {
            return false;
        }
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if !GetMonitorInfoW(monitor, &mut info).as_bool() {
            return false;
        }
        let mut rect = RECT::default();
        if GetWindowRect(fg, &mut rect).is_err() {
            return false;
        }
        // a maximized window overhangs the monitor by its invisible frame: that is
        // not fullscreen, the shell bars are still on screen above it
        if IsZoomed(fg).as_bool() {
            return false;
        }
        let m = info.rcMonitor;
        rect.left <= m.left && rect.top <= m.top && rect.right >= m.right && rect.bottom >= m.bottom
    }
}

impl Engine {
    fn new() -> Result<Self> {
        let gpu = Gpu::new()?;
        let render_thread = unsafe { windows::Win32::System::Threading::GetCurrentThreadId() };
        let capture = CaptureWorker::spawn(render_thread, WM_GLASS_WAKE)?;
        unsafe {
            let instance = GetModuleHandleW(None)?;
            let class = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(plate_proc),
                hInstance: instance.into(),
                lpszClassName: w!("SeelenGlassPlate"),
                ..Default::default()
            };
            RegisterClassExW(&class);
        }
        Ok(Self {
            gpu,
            capture,
            excluded: Vec::new(),
            surfaces: HashMap::new(),
            excluded_at: None,
            started: Instant::now(),
            shader_stamp: shader_stamp(),
            animating: false,
            lead: read_lead(),
        })
    }

    fn run(&mut self, receiver: mpsc::Receiver<Command>) {
        loop {
            unsafe {
                let mut msg = MSG::default();
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    if msg.message == WM_QUIT {
                        return;
                    }
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }

            while let Ok(command) = receiver.try_recv() {
                match command {
                    Command::SetLayer { webview, layer } => self.set_layer(webview, layer),
                }
            }
            while let Ok(result) = self.capture.results.try_recv() {
                if let Err(err) = self.on_capture(result) {
                    log::warn!("liquid glass backdrop upload failed: {err}");
                }
            }

            self.animating = false;
            let next = self.tick();
            if self.animating {
                // one frame per composition, in step with the webview's own transition
                unsafe {
                    let _ = windows::Win32::Graphics::Dwm::DwmFlush();
                }
                continue;
            }
            let timeout = match next {
                Some(at) => at.saturating_duration_since(Instant::now()).as_millis() as u32,
                None => u32::MAX, // INFINITE: nothing on screen, nothing to do
            };
            unsafe {
                MsgWaitForMultipleObjectsEx(None, timeout, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
            }
        }
    }

    fn set_layer(&mut self, webview: isize, layer: GlassLayer) {
        if let Some(surface) = self.surfaces.get_mut(&webview) {
            if surface.layer != layer {
                if surface.layer.shapes.len() != layer.shapes.len() {
                    log::debug!(
                        "liquid glass: {webview:#x} now has {} shape(s)",
                        layer.shapes.len()
                    );
                }
                surface.layer = layer;
                surface.layer_at = Instant::now();
                surface.dirty = true;
                surface.last_change = Instant::now();
            }
            return;
        }
        if layer.shapes.is_empty() {
            return;
        }
        log::debug!(
            "liquid glass: new surface {webview:#x} with {} shape(s)",
            layer.shapes.len()
        );
        match self.create_plate() {
            Ok(plate) => {
                let now = Instant::now();
                self.surfaces.insert(
                    webview,
                    Surface {
                        webview: HWND(webview as _),
                        layer,
                        plate,
                        presenter: None,
                        backdrop: None,
                        window_rect: RECT::default(),
                        region: RECT::default(),
                        checksum: 0,
                        last_change: now,
                        next_capture: now,
                        dirty: true,
                        shown: false,
                        layer_at: now,
                        capture_pending: false,
                    },
                );
                self.excluded_at = None;
            }
            Err(err) => log::error!("liquid glass plate could not be created: {err}"),
        }
    }

    fn create_plate(&self) -> Result<HWND> {
        unsafe {
            let instance = GetModuleHandleW(None)?;
            let plate = CreateWindowExW(
                WS_EX_NOREDIRECTIONBITMAP
                    | WS_EX_LAYERED
                    | WS_EX_TRANSPARENT
                    | WS_EX_TOOLWINDOW
                    | WS_EX_NOACTIVATE,
                w!("SeelenGlassPlate"),
                w!("Seelen Glass"),
                WS_POPUP,
                0,
                0,
                1,
                1,
                None,
                None,
                Some(instance.into()),
                None,
            )?;
            SetLayeredWindowAttributes(plate, COLORREF(0), 255, LWA_ALPHA)?;
            Ok(plate)
        }
    }

    /// Every top-level window of this process: the widgets, their plates and the
    /// magnifier host. None of them may end up in the backdrop.
    fn refresh_exclusions(&mut self) {
        let now = Instant::now();
        if self
            .excluded_at
            .is_some_and(|at| now.duration_since(at) < EXCLUSION_REFRESH)
        {
            return;
        }
        self.excluded_at = Some(now);

        self.lead = read_lead();

        // the shader override is checked on the same slow cadence
        let stamp = shader_stamp();
        if stamp != self.shader_stamp {
            self.shader_stamp = stamp;
            match self.gpu.reload_shaders() {
                Ok(()) => {
                    for surface in self.surfaces.values_mut() {
                        surface.dirty = true;
                    }
                }
                Err(err) => log::warn!("liquid glass shader override rejected: {err}"),
            }
        }

        struct Collect {
            pid: u32,
            list: Vec<HWND>,
        }
        unsafe extern "system" fn collect(hwnd: HWND, lp: LPARAM) -> BOOL {
            let state = unsafe { &mut *(lp.0 as *mut Collect) };
            let mut pid = 0;
            unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
            if pid == state.pid && unsafe { IsWindowVisible(hwnd).as_bool() } {
                state.list.push(hwnd);
            }
            true.into()
        }
        let mut state = Collect {
            pid: unsafe { GetCurrentProcessId() },
            list: Vec::new(),
        };
        unsafe {
            let _ = EnumWindows(Some(collect), LPARAM(&mut state as *mut Collect as isize));
        }
        self.excluded = state.list.into_iter().map(|h| h.0 as isize).collect();
    }

    /// Takes a finished capture: uploads it only if the backdrop really changed.
    fn on_capture(&mut self, result: CaptureResult) -> Result<()> {
        let Some(surface) = self.surfaces.get_mut(&result.key) else {
            return Ok(());
        };
        surface.capture_pending = false;
        let Some(frame) = result.frame else {
            return Ok(());
        };
        let region_changed = !rect_eq(&result.region, &surface.region);
        let sum = checksum(&frame.pixels);
        if sum == surface.checksum && !region_changed && surface.backdrop.is_some() {
            return Ok(());
        }
        surface.checksum = sum;
        surface.last_change = Instant::now();
        let reuse = surface
            .backdrop
            .as_ref()
            .is_some_and(|b| b.matches(frame.width, frame.height, frame.rgba));
        if !reuse {
            surface.backdrop = Some(self.gpu.backdrop(frame.width, frame.height, frame.rgba)?);
        }
        if let Some(backdrop) = &surface.backdrop {
            self.gpu.upload(backdrop, &frame.pixels)?;
        }
        surface.region = result.region;
        surface.dirty = true;
        Ok(())
    }

    /// Runs every surface that is due and returns when the next one is due.
    fn tick(&mut self) -> Option<Instant> {
        let own_pid = unsafe { GetCurrentProcessId() };
        let mut next: Option<Instant> = None;
        let keys: Vec<isize> = self.surfaces.keys().copied().collect();
        let mut needs_exclusions = false;

        for key in keys {
            let alive = unsafe { IsWindow(Some(HWND(key as _))).as_bool() };
            if !alive {
                if let Some(surface) = self.surfaces.remove(&key) {
                    unsafe {
                        let _ = DestroyWindow(surface.plate);
                    }
                }
                self.excluded_at = None;
                continue;
            }
            needs_exclusions = true;
        }
        if needs_exclusions {
            self.refresh_exclusions();
        }

        let keys: Vec<isize> = self.surfaces.keys().copied().collect();
        for key in keys {
            match self.tick_surface(key, own_pid) {
                Ok(Some(at)) => next = Some(next.map_or(at, |n| n.min(at))),
                Ok(None) => {}
                Err(err) => {
                    log::warn!("liquid glass frame failed: {err}");
                    // a lost device or a transient failure: try again shortly
                    let at = Instant::now() + Duration::from_millis(500);
                    next = Some(next.map_or(at, |n| n.min(at)));
                }
            }
        }
        next
    }

    fn hide(surface: &mut Surface) {
        if surface.shown {
            unsafe {
                let _ = ShowWindow(surface.plate, SW_HIDE);
            }
            surface.shown = false;
        }
    }

    fn tick_surface(&mut self, key: isize, own_pid: u32) -> Result<Option<Instant>> {
        let now = Instant::now();
        let surface = self.surfaces.get_mut(&key).ok_or("surface vanished")?;
        let webview = surface.webview;

        let visible = unsafe {
            IsWindowVisible(webview).as_bool()
                && !IsIconic(webview).as_bool()
                && !is_fullscreen_foreground(own_pid, webview)
        };
        if !visible {
            Self::hide(surface);
            return Ok(None);
        }

        let mut rect = RECT::default();
        unsafe { GetWindowRect(webview, &mut rect)? };
        let width = (rect.right - rect.left).max(1) as u32;
        let height = (rect.bottom - rect.top).max(1) as u32;

        // shapes in plate pixels, clipped to the window
        let dpr = if surface.layer.dpr > 0.0 {
            surface.layer.dpr
        } else {
            1.0
        };
        let (offset, moving) = match &surface.layer.motion {
            Some(motion) => motion_offset(motion, now.duration_since(surface.layer_at) + self.lead),
            None => ([0.0, 0.0], false),
        };
        let shapes: Vec<(GlassShape, [f32; 4])> = surface
            .layer
            .shapes
            .iter()
            .filter(|s| s.opacity > 0.01 && s.width > 0.5 && s.height > 0.5)
            .map(|s| {
                (
                    s.clone(),
                    [
                        (s.x + offset[0]) * dpr,
                        (s.y + offset[1]) * dpr,
                        s.width * dpr,
                        s.height * dpr,
                    ],
                )
            })
            .filter(|(_, r)| {
                r[0] < width as f32
                    && r[1] < height as f32
                    && r[0] + r[2] > 0.0
                    && r[1] + r[3] > 0.0
            })
            .take(MAX_SHAPES)
            .collect();
        if shapes.is_empty() {
            Self::hide(surface);
            if moving {
                // still off screen at the start of a slide in: keep the clock
                // running so the glass enters together with the widget
                self.animating = true;
                return Ok(Some(now));
            }
            return Ok(None);
        }

        // place the plate exactly under the widget window
        let moved = !rect_eq(&rect, &surface.window_rect);
        unsafe {
            let topmost = GetWindowLongPtrW(webview, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0 != 0;
            let below = GetWindow(webview, GW_HWNDNEXT).ok();
            if moved || below != Some(surface.plate) || !surface.shown {
                SetWindowPos(
                    surface.plate,
                    Some(webview),
                    rect.left,
                    rect.top,
                    width as i32,
                    height as i32,
                    SWP_NOACTIVATE | SWP_NOOWNERZORDER,
                )?;
                if !topmost {
                    // inserting after a topmost window made it topmost; undo when the widget is not
                    let plate_topmost =
                        GetWindowLongPtrW(surface.plate, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0 != 0;
                    if plate_topmost {
                        let _ = SetWindowPos(
                            surface.plate,
                            Some(HWND_NOTOPMOST),
                            0,
                            0,
                            0,
                            0,
                            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                        );
                        let _ = SetWindowPos(
                            surface.plate,
                            Some(webview),
                            0,
                            0,
                            0,
                            0,
                            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER,
                        );
                    }
                }
            }
        }
        if moved {
            surface.window_rect = rect;
            surface.dirty = true;
        }

        // The strip that has to be read: the shapes plus room for the bent rim,
        // over the full height of the widget window. Widgets slide their content
        // inside a fixed window (dock auto-hide), so with the full height the
        // backdrop stays valid during the whole slide and only the shapes have
        // to be redrawn, at full frame rate and without any capture.
        let mut region = RECT {
            left: i32::MAX,
            top: rect.top,
            right: i32::MIN,
            bottom: rect.bottom,
        };
        for (shape, r) in &shapes {
            let pad = (shape.bevel * dpr * shape.refraction.abs() * 1.6 + 4.0).ceil() as i32;
            region.left = region.left.min(rect.left + r[0] as i32 - pad);
            region.right = region
                .right
                .max(rect.left + (r[0] + r[2]).ceil() as i32 + pad);
        }
        if let Some(monitor) = monitor_rect(webview) {
            region.left = region.left.max(monitor.left);
            region.top = region.top.max(monitor.top);
            region.right = region.right.min(monitor.right);
            region.bottom = region.bottom.min(monitor.bottom);
        }
        if region.right <= region.left || region.bottom <= region.top {
            Self::hide(surface);
            if moving {
                self.animating = true;
                return Ok(Some(now));
            }
            return Ok(None);
        }

        // Captures run on their own thread (one takes ~30 ms); this one only
        // queues them. During a slide nothing is queued: the backdrop is read
        // over the full window height, so it stays valid for the whole slide.
        let region_changed = !rect_eq(&region, &surface.region);
        let capture_due = !surface.capture_pending
            && (surface.backdrop.is_none()
                || (!moving && (now >= surface.next_capture || region_changed)));
        if capture_due {
            let queued = self.capture.request(CaptureRequest {
                key,
                region,
                excluded: self.excluded.clone(),
            });
            surface.capture_pending = queued;
            let interval = if now.duration_since(surface.last_change) < FAST_WINDOW {
                FAST_INTERVAL
            } else {
                SLOW_INTERVAL
            };
            surface.next_capture = now + interval;
        }

        let must_draw = surface.dirty || !surface.shown || moving;
        if must_draw && surface.backdrop.is_some() {
            match &mut surface.presenter {
                Some(presenter) => self.gpu.resize(presenter, width, height)?,
                None => {
                    surface.presenter = Some(self.gpu.presenter(surface.plate, width, height)?);
                }
            }

            let mut frame = FrameConstants {
                window_origin: [rect.left as f32, rect.top as f32],
                region_origin: [surface.region.left as f32, surface.region.top as f32],
                region_size: [
                    (surface.region.right - surface.region.left) as f32,
                    (surface.region.bottom - surface.region.top) as f32,
                ],
                shape_count: shapes.len() as f32,
                time: now.duration_since(self.started).as_secs_f32(),
                ..Default::default()
            };
            for (i, (shape, r)) in shapes.iter().enumerate() {
                frame.rects[i] = *r;
                frame.geo[i] = [
                    shape.radius * dpr,
                    shape.bevel * dpr,
                    shape.refraction,
                    shape.dispersion,
                ];
                frame.look[i] = [
                    shape.frost,
                    shape.light,
                    shape.light_angle.to_radians(),
                    shape.opacity,
                ];
                frame.tints[i] = shape.tint;
            }
            if let (Some(presenter), Some(backdrop)) = (&surface.presenter, &surface.backdrop) {
                self.gpu.draw(presenter, backdrop, &frame)?;
            }
            surface.dirty = false;
            if !surface.shown {
                unsafe {
                    let _ = ShowWindow(surface.plate, SW_SHOWNA);
                }
                surface.shown = true;
                self.excluded_at = None;
            }
        }

        if moving {
            self.animating = true;
            return Ok(Some(now));
        }
        Ok(Some(surface.next_capture))
    }
}

/// Where a CSS transform transition is now, replayed from what the widget sent.
fn motion_offset(motion: &GlassMotion, since_sent: Duration) -> ([f32; 2], bool) {
    let duration = motion.duration_ms.max(1.0);
    let progress = (motion.progress + since_sent.as_secs_f32() * 1000.0 / duration).clamp(0.0, 1.0);
    let eased = cubic_bezier(motion.easing, progress);
    let at = [
        motion.from[0] + (motion.to[0] - motion.from[0]) * eased,
        motion.from[1] + (motion.to[1] - motion.from[1]) * eased,
    ];
    (at, progress < 1.0)
}

/// CSS cubic-bezier(x1, y1, x2, y2) evaluated at time x.
fn cubic_bezier([x1, y1, x2, y2]: [f32; 4], x: f32) -> f32 {
    if x <= 0.0 || x >= 1.0 {
        return x.clamp(0.0, 1.0);
    }
    let curve = |a: f32, b: f32, t: f32| {
        let u = 1.0 - t;
        3.0 * u * u * t * a + 3.0 * u * t * t * b + t * t * t
    };
    // Newton on x(t) = x, with bisection as a safety net
    let mut t = x;
    for _ in 0..8 {
        let dx = curve(x1, x2, t) - x;
        if dx.abs() < 1e-5 {
            return curve(y1, y2, t);
        }
        let u = 1.0 - t;
        let slope = 3.0 * u * u * x1 + 6.0 * u * t * (x2 - x1) + 3.0 * t * t * (1.0 - x2);
        if slope.abs() < 1e-6 {
            break;
        }
        t = (t - dx / slope).clamp(0.0, 1.0);
    }
    let (mut lo, mut hi) = (0.0, 1.0);
    for _ in 0..24 {
        t = (lo + hi) * 0.5;
        if curve(x1, x2, t) < x {
            lo = t;
        } else {
            hi = t;
        }
    }
    curve(y1, y2, t)
}

#[cfg(test)]
mod tests {
    use super::cubic_bezier;

    #[test]
    fn cubic_bezier_matches_css_keywords() {
        let linear = [0.0, 0.0, 1.0, 1.0];
        assert!((cubic_bezier(linear, 0.3) - 0.3).abs() < 1e-3);
        let ease_in_out = [0.42, 0.0, 0.58, 1.0];
        assert!((cubic_bezier(ease_in_out, 0.5) - 0.5).abs() < 1e-3);
        assert!(cubic_bezier(ease_in_out, 0.1) < 0.1);
        assert!(cubic_bezier(ease_in_out, 0.9) > 0.9);
        assert_eq!(cubic_bezier(ease_in_out, 0.0), 0.0);
        assert_eq!(cubic_bezier(ease_in_out, 1.0), 1.0);
    }
}

/// `lead_ms = N` in %APPDATA%/com.seelen.seelen-ui/liquid-glass.ini (default 8).
fn read_lead() -> Duration {
    let ms = gpu::override_path()
        .and_then(|path| std::fs::read_to_string(path.with_file_name("liquid-glass.ini")).ok())
        .and_then(|text| {
            text.lines().find_map(|line| {
                let (key, value) = line.split_once('=')?;
                (key.trim() == "lead_ms").then(|| value.trim().parse::<f32>().ok())?
            })
        })
        .unwrap_or(8.0)
        .clamp(0.0, 60.0);
    Duration::from_secs_f32(ms / 1000.0)
}

fn shader_stamp() -> Option<std::time::SystemTime> {
    gpu::override_path()
        .and_then(|path| std::fs::metadata(path).ok())
        .and_then(|meta| meta.modified().ok())
}

fn monitor_rect(hwnd: HWND) -> Option<RECT> {
    unsafe {
        let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        GetMonitorInfoW(monitor, &mut info)
            .as_bool()
            .then_some(info.rcMonitor)
    }
}

/// Used by `Handlers::set_self_glass`; logs instead of failing the command.
pub fn report(webview_hwnd: isize, layer: GlassLayer) -> Result<()> {
    set_layer(webview_hwnd, layer);
    Ok(())
}
