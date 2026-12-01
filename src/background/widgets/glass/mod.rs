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
    /// outline of the glass this one is melted into, as last drawn
    fusion: Vec<f32>,
    /// the backdrop is a flat stand-in until the first capture arrives
    placeholder: bool,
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
    /// radius (CSS px) of the smooth union between glasses that touch (liquid-glass.ini)
    fuse_px: f32,
    /// average colour (and channel order) of the last capture: the stand-in
    /// backdrop of a glass that appears before its own first capture
    tone: Option<([u8; 4], bool)>,
}

fn rect_eq(a: &RECT, b: &RECT) -> bool {
    a.left == b.left && a.top == b.top && a.right == b.right && a.bottom == b.bottom
}

fn rect_within(inner: &RECT, outer: &RECT) -> bool {
    inner.left >= outer.left
        && inner.top >= outer.top
        && inner.right <= outer.right
        && inner.bottom <= outer.bottom
}

/// Average colour of a capture, from one pixel in 61 (same sampling as `checksum`).
fn average(pixels: &[u8]) -> [u8; 4] {
    let mut sum = [0u64; 4];
    let mut count = 0u64;
    let mut i = 0;
    while i + 4 <= pixels.len() {
        for c in 0..4 {
            sum[c] += pixels[i + c] as u64;
        }
        count += 1;
        i += 61 * 4;
    }
    let count = count.max(1);
    [
        (sum[0] / count) as u8,
        (sum[1] / count) as u8,
        (sum[2] / count) as u8,
        255,
    ]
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
            fuse_px: read_ini("fuse_px", DEFAULT_FUSE_PX, 0.0, 200.0),
            tone: None,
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
                        fusion: Vec::new(),
                        placeholder: false,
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
        self.fuse_px = read_ini("fuse_px", DEFAULT_FUSE_PX, 0.0, 200.0);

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
        surface.placeholder = false;
        self.tone = Some((average(&frame.pixels), frame.rgba));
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

        // where every glass is on screen this frame, then which ones touch
        let now = Instant::now();
        let placed: HashMap<isize, Placed> = self
            .surfaces
            .iter()
            .filter_map(|(key, surface)| Some((*key, place(surface, now, self.lead, own_pid)?)))
            .collect();
        let fusions = fuse(&placed, self.fuse_px);

        let keys: Vec<isize> = self.surfaces.keys().copied().collect();
        for key in keys {
            match self.tick_surface(key, now, placed.get(&key), fusions.get(&key)) {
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

    fn tick_surface(
        &mut self,
        key: isize,
        now: Instant,
        placed: Option<&Placed>,
        fusion: Option<&Fusion>,
    ) -> Result<Option<Instant>> {
        let surface = self.surfaces.get_mut(&key).ok_or("surface vanished")?;
        let webview = surface.webview;

        let Some(placed) = placed else {
            Self::hide(surface);
            return Ok(None);
        };
        let rect = placed.rect;
        let width = (rect.right - rect.left).max(1) as u32;
        let height = (rect.bottom - rect.top).max(1) as u32;
        let origin = [rect.left as f32, rect.top as f32];
        let local = |r: &[f32; 4]| [r[0] - origin[0], r[1] - origin[1], r[2], r[3]];
        let moving = placed.moving || fusion.is_some_and(|f| f.moving);

        // own shapes in plate pixels that reach into the window, with their fusion
        let shapes: Vec<(&GlassShape, [f32; 4], Option<[f32; 2]>)> = placed
            .shapes
            .iter()
            .enumerate()
            .map(|(i, (s, r))| (s, local(r), fusion.and_then(|f| f.own[i])))
            .filter(|(_, r, _)| {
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
        let fused = shapes.iter().any(|(_, _, f)| f.is_some());
        let ghosts: Vec<&Ghost> = match fusion {
            Some(f) if fused => f.ghosts.iter().take(MAX_SHAPES - shapes.len()).collect(),
            _ => Vec::new(),
        };

        // a new or moved partner changes the outline even when nothing here moved
        let mut signature = Vec::new();
        // own shapes too: the last frame of a slide must land exactly at rest
        for (_, r, f) in &shapes {
            signature.extend_from_slice(r);
            signature.extend_from_slice(&f.unwrap_or([0.0, -2.0]));
        }
        signature.push(fusion.map_or(0.0, |f| f.stretch));
        for ghost in &ghosts {
            signature.extend_from_slice(&ghost.rect);
            signature.extend_from_slice(&ghost.clip);
        }
        if signature != surface.fusion {
            surface.fusion = signature;
            surface.dirty = true;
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
        // to be redrawn, at full frame rate and without any capture. A panel
        // hanging from another glass also reads a little across the joint, so
        // its bent rim there sees what the other plate sees.
        let mut region = RECT {
            left: i32::MAX,
            top: rect.top,
            right: i32::MIN,
            bottom: rect.bottom,
        };
        for (shape, r, clip) in &shapes {
            let pad = (shape.bevel * placed.dpr * shape.refraction.abs() * 1.6 + 4.0).ceil() as i32;
            region.left = region.left.min(rect.left + r[0] as i32 - pad);
            region.right = region
                .right
                .max(rect.left + (r[0] + r[2]).ceil() as i32 + pad);
            match clip {
                Some([_, side]) if *side > 0.0 => region.top = region.top.min(rect.top - pad),
                Some([_, side]) if *side < 0.0 => {
                    region.bottom = region.bottom.max(rect.bottom + pad)
                }
                _ => {}
            }
        }
        // A shape gliding sideways (a preview moving to another dock icon) reads its whole
        // path: where it rests is where it is heading. Vertical slides change nothing here.
        if placed.moving {
            let pad = shapes
                .iter()
                .map(|(shape, _, _)| {
                    (shape.bevel * placed.dpr * shape.refraction.abs() * 1.6 + 4.0).ceil() as i32
                })
                .max()
                .unwrap_or(0);
            for at in &placed.resting {
                region.left = region.left.min(at[0] as i32 - pad);
                region.right = region.right.max((at[0] + at[2]).ceil() as i32 + pad);
            }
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
        // a slide stays inside what was read before it, except a glide to somewhere new
        let outgrown = moving && !surface.placeholder && !rect_within(&region, &surface.region);
        let capture_due = !surface.capture_pending
            && (surface.backdrop.is_none()
                || outgrown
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

        // A glass that appears for the first time (a popup opening) has no backdrop
        // until its first capture lands (~30 ms and more): draw it meanwhile over the
        // average colour of the last capture, so its content never shows without glass.
        if surface.backdrop.is_none() {
            if let Some((tone, rgba)) = self.tone {
                let backdrop = self.gpu.backdrop(1, 1, rgba)?;
                self.gpu.upload(&backdrop, &tone)?;
                surface.backdrop = Some(backdrop);
                surface.region = region;
                surface.placeholder = true;
                surface.dirty = true;
            }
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
                window_origin: origin,
                region_origin: [surface.region.left as f32, surface.region.top as f32],
                region_size: [
                    (surface.region.right - surface.region.left) as f32,
                    (surface.region.bottom - surface.region.top) as f32,
                ],
                shape_count: (shapes.len() + ghosts.len()) as f32,
                time: now.duration_since(self.started).as_secs_f32(),
                ..Default::default()
            };
            // a neck that has to bridge a gap gets wider, so it stretches instead of tearing
            let k = self.fuse_px * placed.dpr + 2.6 * fusion.map_or(0.0, |f| f.stretch);
            let entries = shapes
                .iter()
                .map(|(shape, r, clip)| (*shape, *r, placed.dpr, *clip, false))
                .chain(
                    ghosts
                        .iter()
                        .map(|g| (&g.shape, local(&g.rect), g.dpr, Some(g.clip), true)),
                );
            for (i, (shape, r, dpr, clip, ghost)) in entries.enumerate() {
                frame.rects[i] = r;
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
                if let Some([line, side]) = clip {
                    frame.fuse[i] = [k, line - origin[1], side, if ghost { 1.0 } else { 0.0 }];
                }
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

/// A widget's glass as it is on screen this frame.
struct Placed {
    rect: RECT,
    dpr: f32,
    /// shapes in screen px, with the running slide applied
    shapes: Vec<(GlassShape, [f32; 4])>,
    /// the same shapes where they rest (without the slide), to find contacts
    resting: Vec<[f32; 4]>,
    moving: bool,
}

/// A shape of another widget that one of this widget's shapes melts into. It
/// is not drawn here (its own plate draws it): it only bends the outline.
struct Ghost {
    shape: GlassShape,
    dpr: f32,
    /// screen px, with its slide applied
    rect: [f32; 4],
    /// clip line (screen y) and side kept, see `Fusion::own`
    clip: [f32; 2],
}

/// How the glass of a widget melts into the glass of others.
struct Fusion {
    /// per own shape: `Some([line, side])` when it is fused; a shape hanging
    /// from another one keeps only the side of the other's edge it hangs on
    /// (1 below, -1 above, 0 everything), so it can pour out of it
    own: Vec<Option<[f32; 2]>>,
    ghosts: Vec<Ghost>,
    /// a partner is sliding: redraw every frame
    moving: bool,
    /// how far (px) a hanging shape has swung past the edge it hangs from (a
    /// spring overshoot): the neck between them stretches by as much
    stretch: f32,
}

/// Snapshot of a surface on screen, or `None` when it is not visible.
fn place(surface: &Surface, now: Instant, lead: Duration, own_pid: u32) -> Option<Placed> {
    let webview = surface.webview;
    let mut rect = RECT::default();
    unsafe {
        if !IsWindowVisible(webview).as_bool()
            || IsIconic(webview).as_bool()
            || is_fullscreen_foreground(own_pid, webview)
        {
            return None;
        }
        GetWindowRect(webview, &mut rect).ok()?;
    }
    let dpr = if surface.layer.dpr > 0.0 {
        surface.layer.dpr
    } else {
        1.0
    };
    let (offset, moving) = match &surface.layer.motion {
        Some(motion) => motion_offset(motion, now.duration_since(surface.layer_at) + lead),
        None => ([0.0, 0.0], false),
    };
    let mut shapes = Vec::new();
    let mut resting = Vec::new();
    for s in surface
        .layer
        .shapes
        .iter()
        .filter(|s| s.opacity > 0.01 && s.width > 0.5 && s.height > 0.5)
    {
        let at = [
            rect.left as f32 + s.x * dpr,
            rect.top as f32 + s.y * dpr,
            s.width * dpr,
            s.height * dpr,
        ];
        resting.push(at);
        shapes.push((
            s.clone(),
            [
                at[0] + offset[0] * dpr,
                at[1] + offset[1] * dpr,
                at[2],
                at[3],
            ],
        ));
    }
    Some(Placed {
        rect,
        dpr,
        shapes,
        resting,
        moving,
    })
}

/// How close (px) the resting edges of two glasses must be to melt together.
const CONTACT_PX: f32 = 3.0;

/// Glass touching glass melts into one body: a narrower shape resting against
/// the top or bottom edge of a wider one (a panel hanging from the toolbar)
/// joins it with a smooth union. Popups that keep a gap stay separate.
fn fuse(placed: &HashMap<isize, Placed>, fuse_px: f32) -> HashMap<isize, Fusion> {
    let mut out: HashMap<isize, Fusion> = HashMap::new();
    if fuse_px <= 0.0 || placed.len() < 2 {
        return out;
    }
    for (&ka, a) in placed {
        for (&kb, b) in placed {
            if ka == kb {
                continue;
            }
            for (i, ra) in a.resting.iter().enumerate() {
                for (j, rb) in b.resting.iter().enumerate() {
                    // b hangs from a: narrower, overlapping it, resting on its edge
                    if rb[2] >= ra[2] {
                        continue;
                    }
                    let left = ra[0].max(rb[0]);
                    let right = (ra[0] + ra[2]).min(rb[0] + rb[2]);
                    if right - left < 1.0 {
                        continue;
                    }
                    let clip = if (rb[1] - (ra[1] + ra[3])).abs() <= CONTACT_PX {
                        [ra[1] + ra[3], 1.0]
                    } else if (ra[1] - (rb[1] + rb[3])).abs() <= CONTACT_PX {
                        [ra[1], -1.0]
                    } else {
                        continue;
                    };
                    let fa = out.entry(ka).or_insert_with(|| Fusion {
                        own: vec![None; a.shapes.len()],
                        ghosts: Vec::new(),
                        moving: false,
                        stretch: 0.0,
                    });
                    fa.own[i] = Some(fa.own[i].unwrap_or([0.0, 0.0]));
                    fa.ghosts.push(Ghost {
                        shape: b.shapes[j].0.clone(),
                        dpr: b.dpr,
                        rect: b.shapes[j].1,
                        clip,
                    });
                    fa.moving |= b.moving;
                    let fb = out.entry(kb).or_insert_with(|| Fusion {
                        own: vec![None; b.shapes.len()],
                        ghosts: Vec::new(),
                        moving: false,
                        stretch: 0.0,
                    });
                    fb.own[j] = Some(clip);
                    fb.ghosts.push(Ghost {
                        shape: a.shapes[i].0.clone(),
                        dpr: a.dpr,
                        rect: a.shapes[i].1,
                        clip: [0.0, 0.0],
                    });
                    fb.moving |= a.moving;
                    // the hanging shape swung away from the edge (spring overshoot)
                    let moved = b.shapes[j].1;
                    let gap = if clip[1] > 0.0 {
                        moved[1] - clip[0]
                    } else {
                        clip[0] - (moved[1] + moved[3])
                    };
                    let stretch = gap.max(0.0);
                    fb.stretch = fb.stretch.max(stretch);
                    if let Some(fa) = out.get_mut(&ka) {
                        fa.stretch = fa.stretch.max(stretch);
                    }
                }
            }
        }
    }
    out
}

/// Where a CSS transform transition is now, replayed from what the widget sent.
fn motion_offset(motion: &GlassMotion, since_sent: Duration) -> ([f32; 2], bool) {
    let duration = motion.duration_ms.max(1.0);
    let progress = (motion.progress + since_sent.as_secs_f32() * 1000.0 / duration).clamp(0.0, 1.0);
    let eased = if motion.easing[0] < 0.0 {
        // [-1, omega, zeta, _]: a spring the theme wrote as CSS linear() (see libs/ui/glass.ts)
        spring(
            motion.easing[1],
            motion.easing[2],
            progress * duration / 1000.0,
        )
    } else {
        cubic_bezier(motion.easing, progress)
    };
    let at = [
        motion.from[0] + (motion.to[0] - motion.from[0]) * eased,
        motion.from[1] + (motion.to[1] - motion.from[1]) * eased,
    ];
    (at, progress < 1.0)
}

/// Damped spring from 0 to 1 (unit mass, natural frequency `omega` rad/s, damping
/// ratio `zeta`) at `t` seconds. Themes write the same spring as CSS `linear()`.
fn spring(omega: f32, zeta: f32, t: f32) -> f32 {
    if t <= 0.0 {
        return 0.0;
    }
    if zeta < 1.0 {
        let wd = omega * (1.0 - zeta * zeta).sqrt();
        1.0 - (-zeta * omega * t).exp() * ((wd * t).cos() + zeta * omega / wd * (wd * t).sin())
    } else {
        1.0 - (-omega * t).exp() * (1.0 + omega * t)
    }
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
    use super::{cubic_bezier, spring};

    #[test]
    fn spring_settles_and_overshoots_when_underdamped() {
        assert_eq!(spring(20.0, 0.7, 0.0), 0.0);
        assert!((spring(20.0, 0.7, 2.0) - 1.0).abs() < 1e-3);
        let peak = (1..200)
            .map(|i| spring(20.0, 0.7, i as f32 / 400.0))
            .fold(0.0, f32::max);
        assert!(peak > 1.02 && peak < 1.08);
        assert!((spring(40.0, 1.0, 1.0) - 1.0).abs() < 1e-3);
    }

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
    Duration::from_secs_f32(read_ini("lead_ms", 8.0, 0.0, 60.0) / 1000.0)
}

const DEFAULT_FUSE_PX: f32 = 30.0;

/// `key = N` in %APPDATA%/com.seelen.seelen-ui/liquid-glass.ini, clamped.
fn read_ini(name: &str, default: f32, min: f32, max: f32) -> f32 {
    gpu::override_path()
        .and_then(|path| std::fs::read_to_string(path.with_file_name("liquid-glass.ini")).ok())
        .and_then(|text| {
            text.lines().find_map(|line| {
                let (key, value) = line.split_once('=')?;
                (key.trim() == name).then(|| value.trim().parse::<f32>().ok())?
            })
        })
        .unwrap_or(default)
        .clamp(min, max)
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
