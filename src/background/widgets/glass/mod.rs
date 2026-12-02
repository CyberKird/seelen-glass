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
//! backdrop is sampled at 10 Hz for a second after it really changed (or a
//! window behind appeared, vanished, moved or took the focus), and then less and
//! less often while it stays the same (0.4 s doubling up to 2 s). A frame is only
//! drawn when the backdrop or the shapes changed, only the pixels the shapes can
//! reach are rasterized, and the swap chain only covers that part of the window.

mod capture;
mod gpu;

use std::{
    cell::RefCell,
    collections::HashMap,
    sync::{OnceLock, mpsc},
    time::{Duration, Instant},
};

use seelen_core::state::{GlassLayer, GlassMotion, GlassShape};
use windows::{
    Win32::{
        Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
        Graphics::Gdi::{
            GetMonitorInfoW, HMONITOR, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow,
        },
        System::{LibraryLoader::GetModuleHandleW, Threading::GetCurrentProcessId},
        UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook},
        UI::WindowsAndMessaging::{
            CHILDID_SELF, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
            EVENT_OBJECT_HIDE, EVENT_OBJECT_SHOW, EVENT_SYSTEM_FOREGROUND,
            EVENT_SYSTEM_MINIMIZEEND, EVENT_SYSTEM_MINIMIZESTART, EVENT_SYSTEM_MOVESIZEEND,
            EVENT_SYSTEM_MOVESIZESTART, EnumWindows, GA_ROOT, GW_HWNDNEXT, GWL_EXSTYLE,
            GetAncestor, GetCursorPos, GetWindow, GetWindowLongPtrW, GetWindowRect,
            GetWindowThreadProcessId, HWND_NOTOPMOST, IsIconic, IsWindow, IsWindowVisible,
            LWA_ALPHA, MSG, MWMO_INPUTAVAILABLE, MsgWaitForMultipleObjectsEx, OBJID_WINDOW,
            PM_REMOVE, PeekMessageW, PostThreadMessageW, QS_ALLINPUT, RegisterClassExW, SW_HIDE,
            SW_SHOWNA, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOOWNERZORDER, SWP_NOSIZE,
            SetLayeredWindowAttributes, SetWindowPos, ShowWindow, TranslateMessage,
            WINEVENT_OUTOFCONTEXT, WM_APP, WM_QUIT, WNDCLASSEXW, WS_EX_LAYERED, WS_EX_NOACTIVATE,
            WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT,
            WS_POPUP,
        },
    },
    core::{BOOL, w},
};

use crate::error::Result;

use capture::{CaptureRequest, CaptureResult, CaptureWorker};
use gpu::{Backdrop, FrameConstants, Gpu, MAX_SHAPES, Presenter, PxRect};

/// backdrop sampling right after it changed (`capture_fast_ms` in liquid-glass.ini)
const FAST_INTERVAL_MS: f32 = 100.0;
/// first sampling interval once it stopped changing; it doubles up to `IDLE_MAX_MS`
const SLOW_INTERVAL: Duration = Duration::from_millis(400);
/// slowest sampling of a backdrop that does not change (`capture_idle_ms` in liquid-glass.ini)
const IDLE_MAX_MS: f32 = 2000.0;
const FAST_WINDOW: Duration = Duration::from_secs(1);
/// sampling of a backdrop that keeps changing after `FAST_WINDOW` (a video, a scroll)
const MOVING_INTERVAL: Duration = Duration::from_millis(250);
/// longest a glass skips its reads while the user works on the shell of its monitor
const BUSY_MAX_WAIT: Duration = Duration::from_millis(1500);
/// how often a skipped read looks again whether the user is done
const BUSY_RECHECK: Duration = Duration::from_millis(250);
const EXCLUSION_REFRESH: Duration = Duration::from_secs(2);
const WM_GLASS_WAKE: u32 = WM_APP + 0x47;
/// The glass pass skips every pixel farther than this from the outline (see glass.hlsl).
const REACH_PX: f32 = 162.0;
/// Swap chains are sized on this grid, with this much room, so they rarely change.
const AREA_GRID: i32 = 64;
/// How long a glass that never had a backdrop waits for its own first read before a stand-in.
const FIRST_READ_WAIT: Duration = Duration::from_millis(120);

/// What the window event hook saw since the last tick: windows of other apps that
/// appeared or vanished (their rects), focus / move / minimize (anything may have
/// changed behind the glass) and windows of this process (refresh the exclusions).
#[derive(Default)]
struct Pokes {
    all: bool,
    rects: Vec<RECT>,
    own: bool,
}

impl Pokes {
    fn any(&self) -> bool {
        self.all || self.own || !self.rects.is_empty()
    }
}

thread_local! {
    static POKES: RefCell<Pokes> = RefCell::new(Pokes::default());
}

unsafe extern "system" fn on_win_event(
    _hook: HWINEVENTHOOK,
    event: u32,
    hwnd: HWND,
    id_object: i32,
    id_child: i32,
    _thread: u32,
    _time: u32,
) {
    if id_object != OBJID_WINDOW.0 || id_child != CHILDID_SELF as i32 || hwnd.0.is_null() {
        return;
    }
    if event == EVENT_OBJECT_SHOW || event == EVENT_OBJECT_HIDE {
        unsafe {
            if GetAncestor(hwnd, GA_ROOT) != hwnd {
                return;
            }
            let mut pid = 0;
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            let own = pid == GetCurrentProcessId();
            let mut rect = RECT::default();
            let has_rect = GetWindowRect(hwnd, &mut rect).is_ok();
            POKES.with_borrow_mut(|pokes| {
                if own {
                    pokes.own = true;
                } else if !has_rect || pokes.rects.len() >= 32 {
                    pokes.all = true;
                } else {
                    pokes.rects.push(rect);
                }
            });
        }
        return;
    }
    // A popup or menu of the shell taking the focus changes nothing behind any glass (every
    // window of this process is left out of the captures): only the exclusion list is due.
    // Treating it like a foreign focus change re-read every glass at 10 Hz right while the
    // menu was opening, and each magnifier read costs the GPU ~15-20 ms.
    if event == EVENT_SYSTEM_FOREGROUND {
        let mut pid = 0;
        unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
        if pid == unsafe { GetCurrentProcessId() } {
            POKES.with_borrow_mut(|pokes| pokes.own = true);
            return;
        }
    }
    POKES.with_borrow_mut(|pokes| pokes.all = true);
}

fn install_window_hooks() {
    let ranges = [
        (EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND),
        (EVENT_SYSTEM_MOVESIZESTART, EVENT_SYSTEM_MOVESIZEEND),
        (EVENT_SYSTEM_MINIMIZESTART, EVENT_SYSTEM_MINIMIZEEND),
        (EVENT_OBJECT_SHOW, EVENT_OBJECT_HIDE),
    ];
    for (min, max) in ranges {
        let hook = unsafe {
            SetWinEventHook(
                min,
                max,
                None,
                Some(on_win_event),
                0,
                0,
                WINEVENT_OUTOFCONTEXT,
            )
        };
        if hook.0.is_null() {
            log::warn!("liquid glass: window event hook {min:#x} unavailable");
        }
    }
}

fn rects_touch(a: &RECT, b: &RECT) -> bool {
    a.left < b.right && b.left < a.right && a.top < b.bottom && b.top < a.bottom
}

fn area_within(inner: &PxRect, outer: &PxRect) -> bool {
    inner[0] >= outer[0] && inner[1] >= outer[1] && inner[2] <= outer[2] && inner[3] <= outer[3]
}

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
    /// when the pending capture was queued: a capture that never comes back is given up
    capture_at: Instant,
    /// logged once, when its first frame reaches the screen
    ever_shown: bool,
    /// captures in a row that returned no pixels (logged, so a dead backdrop shows in the log)
    capture_failures: u32,
    /// outline of the glass this one is melted into, as last drawn
    fusion: Vec<f32>,
    /// the backdrop is a flat stand-in until the first capture arrives
    placeholder: bool,
    /// next sampling interval while the backdrop stays the same (doubles up to the idle max)
    idle_interval: Duration,
    /// reads in a row whose pixels differed from the one before (0: the backdrop is still)
    changes: u32,
    /// part of the plate window the swap chain covers (window px); grows while shown
    area: Option<PxRect>,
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
    /// a capture never came back: the capture thread is replaced once (see `tick`)
    capture_stuck: bool,
    capture_respawned: bool,
    /// backdrop sampling while it changes and the slowest one while it does not (liquid-glass.ini)
    fast_interval: Duration,
    idle_max: Duration,
    /// monitors where the pointer is on a glass or a glass is moving this tick: the
    /// glasses there that already have a backdrop are not read (see `tick_surface`)
    busy_monitors: Vec<RECT>,
    /// monitor of a glass replaying a motion this tick: the loop waits for its vblank
    pace_monitor: Option<HMONITOR>,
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

impl Engine {
    fn new() -> Result<Self> {
        let gpu = Gpu::new()?;
        let render_thread = unsafe { windows::Win32::System::Threading::GetCurrentThreadId() };
        let capture = CaptureWorker::spawn(render_thread, WM_GLASS_WAKE)?;
        install_window_hooks();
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
        let mut engine = Self {
            gpu,
            capture,
            excluded: Vec::new(),
            surfaces: HashMap::new(),
            excluded_at: None,
            started: Instant::now(),
            shader_stamp: shader_stamp(),
            animating: false,
            lead: Duration::ZERO,
            fuse_px: DEFAULT_FUSE_PX,
            tone: None,
            capture_stuck: false,
            capture_respawned: false,
            fast_interval: Duration::ZERO,
            idle_max: Duration::ZERO,
            busy_monitors: Vec::new(),
            pace_monitor: None,
        };
        engine.read_settings();
        Ok(engine)
    }

    /// liquid-glass.ini, read in one go
    fn read_settings(&mut self) {
        let text = gpu::override_path()
            .and_then(|path| std::fs::read_to_string(path.with_file_name("liquid-glass.ini")).ok())
            .unwrap_or_default();
        let ms = |v: f32| Duration::from_secs_f32(v / 1000.0);
        self.lead = ms(ini_value(&text, "lead_ms", 8.0, 0.0, 60.0));
        self.fuse_px = ini_value(&text, "fuse_px", DEFAULT_FUSE_PX, 0.0, 200.0);
        self.fast_interval = ms(ini_value(
            &text,
            "capture_fast_ms",
            FAST_INTERVAL_MS,
            16.0,
            1000.0,
        ));
        self.idle_max = ms(ini_value(
            &text,
            "capture_idle_ms",
            IDLE_MAX_MS,
            400.0,
            10000.0,
        ));
    }

    fn run(&mut self, receiver: mpsc::Receiver<Command>) {
        let mut next: Option<Instant> = Some(Instant::now());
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

            let mut work = false;
            while let Ok(command) = receiver.try_recv() {
                work = true;
                match command {
                    Command::SetLayer { webview, layer } => self.set_layer(webview, layer),
                }
            }
            while let Ok(result) = self.capture.results.try_recv() {
                work = true;
                if let Err(err) = self.on_capture(result) {
                    log::warn!("liquid glass backdrop upload failed: {err}");
                }
            }
            work |= POKES.with_borrow(Pokes::any);

            // wakes for nothing (an event of a window far from any glass) do no work
            if work || self.animating || next.is_some_and(|at| Instant::now() >= at) {
                self.animating = false;
                next = self.tick();
                if self.animating {
                    // one frame per refresh of the monitor the motion is on, in step with the
                    // webview's own transition (DwmFlush paced every glass at the fastest
                    // monitor's rate: 165 Hz frames on the 144 Hz screen, a visible judder)
                    self.gpu.wait_vblank(self.pace_monitor);
                    continue;
                }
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
                // the backdrop did not change: no faster sampling for a new outline
                surface.layer = layer;
                surface.layer_at = Instant::now();
                surface.dirty = true;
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
                        capture_at: now,
                        capture_failures: 0,
                        ever_shown: false,
                        fusion: Vec::new(),
                        placeholder: false,
                        idle_interval: SLOW_INTERVAL,
                        changes: 0,
                        area: None,
                    },
                );
                self.excluded_at = None;
                self.precapture(webview);
            }
            Err(err) => log::error!("liquid glass plate could not be created: {err}"),
        }
    }

    /// Reads what is behind a new glass right away, while its window is usually still hidden
    /// (a lazy popup reports before its first show): its first frame then shows the real
    /// backdrop, not a flat stand-in that turned into it ~300 ms later (a blink on first hover).
    fn precapture(&mut self, webview: isize) {
        let hwnd = HWND(webview as _);
        let mut rect = RECT::default();
        if unsafe { GetWindowRect(hwnd, &mut rect) }.is_err() {
            return;
        }
        let Some(monitor) = monitor_rect(hwnd) else {
            return;
        };
        let region = RECT {
            left: rect.left.max(monitor.left),
            top: rect.top.max(monitor.top),
            right: rect.right.min(monitor.right),
            bottom: rect.bottom.min(monitor.bottom),
        };
        if region.right <= region.left || region.bottom <= region.top {
            return;
        }
        self.refresh_exclusions();
        let queued = self.capture.request(CaptureRequest {
            key: webview,
            region,
            excluded: self.excluded.clone(),
        });
        if let Some(surface) = self.surfaces.get_mut(&webview) {
            surface.capture_pending = queued;
            surface.capture_at = Instant::now();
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

        self.read_settings();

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
            surface.capture_failures += 1;
            if surface.capture_failures <= 3 || surface.capture_failures % 100 == 0 {
                let r = result.region;
                log::warn!(
                    "liquid glass: capture for {:#x} returned no pixels ({} in a row, region {},{} {}x{})",
                    result.key,
                    surface.capture_failures,
                    r.left,
                    r.top,
                    r.right - r.left,
                    r.bottom - r.top
                );
            }
            return Ok(());
        };
        surface.capture_failures = 0;
        let region_changed = !rect_eq(&result.region, &surface.region);
        let sum = checksum(&frame.pixels);
        if sum == surface.checksum && !region_changed && surface.backdrop.is_some() {
            surface.changes = 0;
            return Ok(());
        }
        if sum != surface.checksum && !region_changed {
            // the scene behind moves: sample faster while it keeps moving (intervals in `tick_surface`)
            if surface.changes == 0 {
                surface.last_change = Instant::now();
            }
            surface.changes += 1;
            surface.idle_interval = SLOW_INTERVAL;
        }
        surface.checksum = sum;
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

        // windows behind a glass appeared, vanished, moved or took the focus: sample now
        let now = Instant::now();
        let pokes = POKES.with_borrow_mut(std::mem::take);
        if pokes.own {
            self.excluded_at = None;
        }
        if pokes.all || !pokes.rects.is_empty() {
            for surface in self.surfaces.values_mut().filter(|s| s.shown) {
                if pokes.all || pokes.rects.iter().any(|r| rects_touch(r, &surface.region)) {
                    // read once now; faster sampling only if the reads show it really moves
                    surface.idle_interval = SLOW_INTERVAL;
                    surface.next_capture = surface.next_capture.min(now);
                }
            }
        }

        // the exclusion list (and the ini / shader override) is only needed by captures
        let capture_soon = self
            .surfaces
            .values()
            .any(|s| !s.capture_pending && (s.backdrop.is_none() || s.next_capture <= now));
        if needs_exclusions && (capture_soon || self.excluded_at.is_none()) {
            self.refresh_exclusions();
        }

        // where every glass is on screen this frame, then which ones touch
        let placed: HashMap<isize, Placed> = self
            .surfaces
            .iter()
            .filter_map(|(key, surface)| Some((*key, place(surface, now, self.lead)?)))
            .collect();
        let fusions = fuse(&placed, self.fuse_px);

        // The user is working on the shell of a monitor (the pointer rests on a glass, or a
        // glass there moves): reading the backdrop now would put a ~15-20 ms magnifier pass
        // on the GPU right while the webview animates the hover, the menu or the slide, and
        // what is behind a glass does not change because the pointer is on it.
        self.busy_monitors.clear();
        self.pace_monitor = None;
        let mut cursor = POINT::default();
        let cursor = unsafe { GetCursorPos(&mut cursor) }
            .is_ok()
            .then_some(cursor);
        for (key, surface) in &self.surfaces {
            let Some(at) = placed.get(key) else { continue };
            let hovered = surface.shown
                && cursor.is_some_and(|c| {
                    let (x, y) = (c.x as f32, c.y as f32);
                    at.shapes.iter().any(|(_, r)| {
                        x >= r[0] - 24.0
                            && x < r[0] + r[2] + 24.0
                            && y >= r[1] - 24.0
                            && y < r[1] + r[3] + 24.0
                    })
                });
            if hovered || at.moving {
                if let Some(monitor) = monitor_rect(surface.webview) {
                    self.busy_monitors.push(monitor);
                }
            }
        }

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
        if self.capture_stuck && !self.capture_respawned {
            // the magnifier thread hangs: start a fresh one (once; the old one is left behind)
            self.capture_respawned = true;
            let render_thread = unsafe { windows::Win32::System::Threading::GetCurrentThreadId() };
            match CaptureWorker::spawn(render_thread, WM_GLASS_WAKE) {
                Ok(worker) => {
                    log::warn!("liquid glass: capture thread replaced");
                    self.capture = worker;
                    for surface in self.surfaces.values_mut() {
                        surface.capture_pending = false;
                    }
                }
                Err(err) => {
                    log::error!("liquid glass: capture thread could not be replaced: {err}")
                }
            }
        }
        self.capture_stuck = false;
        next
    }

    /// A glass that was reported but is not on screen (its window is still hidden, off screen,
    /// cloaked or under a fullscreen app) can come on screen without any event reaching this
    /// thread (a move, an uncloak, a fullscreen app leaving fullscreen): look again shortly,
    /// often right after the report (startup, a widget opening), then once a second.
    fn waiting(surface: &Surface, now: Instant) -> Option<Instant> {
        let reported = surface.layer.shapes.iter().any(|s| s.opacity > 0.01);
        reported.then(|| {
            let fresh = now.duration_since(surface.layer_at) < Duration::from_secs(5);
            now + Duration::from_millis(if fresh { 200 } else { 1000 })
        })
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
            return Ok(Self::waiting(surface, now));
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
            return Ok(Self::waiting(surface, now));
        }
        let fused = shapes.iter().any(|(_, _, f)| f.is_some());
        let appearing = !surface.shown;
        if appearing {
            // what was behind may have changed while hidden: read it right away
            surface.idle_interval = SLOW_INTERVAL;
            surface.next_capture = surface.next_capture.min(now);
        }
        // a neck that has to bridge a gap gets wider, so it stretches instead of tearing
        let k = self.fuse_px * placed.dpr + 2.6 * fusion.map_or(0.0, |f| f.stretch);

        // The pixels the glass can reach this frame (window px): the shapes, their
        // widest shadow and the neck of a fusion. Everything else stays transparent.
        let reach_pad = REACH_PX + if fused { k } else { 0.0 };
        let clamp_area = |a: PxRect| -> PxRect {
            [
                a[0].clamp(0, width as i32),
                a[1].clamp(0, height as i32),
                a[2].clamp(0, width as i32),
                a[3].clamp(0, height as i32),
            ]
        };
        let grow = |acc: &mut PxRect, r: [f32; 4], pad: f32| {
            acc[0] = acc[0].min((r[0] - pad).floor() as i32);
            acc[1] = acc[1].min((r[1] - pad).floor() as i32);
            acc[2] = acc[2].max((r[0] + r[2] + pad).ceil() as i32);
            acc[3] = acc[3].max((r[1] + r[3] + pad).ceil() as i32);
        };
        let empty: PxRect = [i32::MAX, i32::MAX, i32::MIN, i32::MIN];
        let mut reach = empty;
        for (_, r, _) in &shapes {
            grow(&mut reach, *r, reach_pad);
        }
        let reach = clamp_area(reach);
        // The swap chain covers the reach over the whole running motion (so a slide or a
        // glide never resizes it), with room for a spring overshoot, on a coarse grid.
        let mut want = reach;
        if let (true, Some(motion)) = (placed.moving, &surface.layer.motion) {
            let span = [
                (motion.to[0] - motion.from[0]).abs() * placed.dpr * 0.25,
                (motion.to[1] - motion.from[1]).abs() * placed.dpr * 0.25,
            ];
            for at in &placed.resting {
                for offset in [motion.from, motion.to] {
                    let r = [
                        at[0] - origin[0] + offset[0] * placed.dpr - span[0],
                        at[1] - origin[1] + offset[1] * placed.dpr - span[1],
                        at[2] + 2.0 * span[0],
                        at[3] + 2.0 * span[1],
                    ];
                    grow(&mut want, r, reach_pad);
                }
            }
        }
        let path = clamp_area(want);
        let want = clamp_area([
            (path[0] - AREA_GRID).div_euclid(AREA_GRID) * AREA_GRID,
            (path[1] - AREA_GRID).div_euclid(AREA_GRID) * AREA_GRID,
            (path[2] + 2 * AREA_GRID - 1).div_euclid(AREA_GRID) * AREA_GRID,
            (path[3] + 2 * AREA_GRID - 1).div_euclid(AREA_GRID) * AREA_GRID,
        ]);
        // shrinks only when the glass (re)appears: while shown it only grows, so it does
        // not move under the glass in the middle of an interaction
        let area = match surface.area {
            Some(current) if !appearing => {
                let current = clamp_area(current);
                if area_within(&path, &current) {
                    current
                } else {
                    [
                        current[0].min(want[0]),
                        current[1].min(want[1]),
                        current[2].max(want[2]),
                        current[3].max(want[3]),
                    ]
                }
            }
            _ => want,
        };
        if area[2] <= area[0] || area[3] <= area[1] {
            Self::hide(surface);
            return Ok(if moving {
                self.animating = true;
                Some(now)
            } else {
                None
            });
        }
        if surface.area != Some(area) {
            surface.area = Some(area);
            surface.dirty = true;
        }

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
        // A window much taller than its glass (the task switcher covers the desktop) only
        // reads the band its swap chain covers, which already holds any motion.
        let tall =
            monitor_rect(webview).is_some_and(|m| (rect.bottom - rect.top) * 2 > m.bottom - m.top);
        let mut region = RECT {
            left: i32::MAX,
            top: if tall { rect.top + area[1] } else { rect.top },
            right: i32::MIN,
            bottom: if tall {
                rect.top + area[3]
            } else {
                rect.bottom
            },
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
        if surface.capture_pending
            && now.duration_since(surface.capture_at) > Duration::from_secs(3)
        {
            // a magnifier read that never came back must not freeze this glass forever
            log::warn!("liquid glass: capture for {key:#x} did not come back in 3 s, asking again");
            surface.capture_pending = false;
            self.capture_stuck = true;
        }
        // A glass with a real backdrop on a monitor where the user is busy with the shell
        // waits (up to BUSY_MAX_WAIT since its last read) unless it moved somewhere new.
        let busy = !surface.placeholder
            && surface.backdrop.is_some()
            && !region_changed
            && !outgrown
            && now.duration_since(surface.capture_at) < BUSY_MAX_WAIT
            && monitor_rect(webview)
                .is_some_and(|m| self.busy_monitors.iter().any(|b| rect_eq(b, &m)));
        let capture_due = !surface.capture_pending
            && !busy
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
            surface.capture_at = now;
            let interval = match surface.changes {
                // nothing moves behind: back off, 0.4 s doubling up to the idle max
                0 => {
                    let interval = surface.idle_interval.min(self.idle_max);
                    surface.idle_interval = (interval * 2).min(self.idle_max);
                    interval
                }
                // one change (a window that opened, a page that loaded): look once more soon
                1 => self.fast_interval * 2,
                // it keeps moving (a video, a scroll): fast for a moment, then calmer,
                // so a playing video behind a glass does not keep the GPU busy at 10 Hz
                _ if now.duration_since(surface.last_change) < FAST_WINDOW => self.fast_interval,
                _ => self.fast_interval.max(MOVING_INTERVAL),
            };
            surface.next_capture = now + interval;
        } else if busy && !moving {
            // look again once the user is done (or BUSY_MAX_WAIT passed)
            surface.next_capture = surface.next_capture.max(now + BUSY_RECHECK);
        }

        // A glass that appears for the first time (a popup opening) has no backdrop
        // until its first capture lands (~30 ms and more): draw it meanwhile over the
        // average colour of the last capture, so its content never shows without glass.
        // No capture has ever worked (they fail, or the first one hangs): a neutral stand-in,
        // so the glass is at least there (bevel, tint, light) until a real backdrop arrives.
        let no_backdrop_yet = surface.capture_failures >= 2
            || (surface.capture_pending
                && now.duration_since(surface.capture_at) > Duration::from_secs(1));
        // its own first read is on the way (~30-60 ms): wait for it rather than flash a flat
        // stand-in that turns into the real backdrop a moment later (seen as a blink)
        let first_read_soon = surface.capture_pending
            && surface.capture_failures == 0
            && now.duration_since(surface.capture_at) < FIRST_READ_WAIT;
        let tone = if first_read_soon {
            None
        } else {
            self.tone
                .or_else(|| no_backdrop_yet.then_some(([128, 128, 128, 255], false)))
        };
        if surface.backdrop.is_none() {
            if let Some((tone, rgba)) = tone {
                let backdrop = self.gpu.backdrop(1, 1, rgba)?;
                self.gpu.upload(&backdrop, &tone)?;
                surface.backdrop = Some(backdrop);
                surface.region = region;
                surface.placeholder = true;
                surface.dirty = true;
            }
        }

        if surface.backdrop.is_none() && first_read_soon {
            // shown with its first frame once the read lands (it wakes this thread)
            return Ok(Some(surface.capture_at + FIRST_READ_WAIT));
        }
        let must_draw = surface.dirty || !surface.shown || moving;
        if must_draw && surface.backdrop.is_some() {
            match &mut surface.presenter {
                Some(presenter) => self.gpu.resize(presenter, area)?,
                None => {
                    surface.presenter = Some(self.gpu.presenter(surface.plate, area)?);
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
                self.gpu.draw(presenter, backdrop, &frame, reach)?;
            }
            surface.dirty = false;
            if !surface.shown {
                unsafe {
                    let _ = ShowWindow(surface.plate, SW_SHOWNA);
                }
                if surface.presenter.is_some() && !surface.ever_shown {
                    surface.ever_shown = true;
                    log::debug!(
                        "liquid glass: {key:#x} first frame on screen ({}x{}, area {:?})",
                        width,
                        height,
                        area
                    );
                }
                surface.shown = true;
                self.excluded_at = None;
            }
        }

        if moving {
            self.animating = true;
            if self.pace_monitor.is_none() {
                self.pace_monitor =
                    Some(unsafe { MonitorFromWindow(webview, MONITOR_DEFAULTTONEAREST) });
            }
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
/// Visibility is the widget's own decision (Seelen hides the shell over fullscreen apps and the
/// reporter drops faded shapes): the engine does not second-guess it. It used to hide the glass
/// whenever the foreground window covered the monitor, which left icons without glass when the
/// shell stayed up (a fullscreen tool window or overlay that Seelen rightly ignores).
fn place(surface: &Surface, now: Instant, lead: Duration) -> Option<Placed> {
    let webview = surface.webview;
    let mut rect = RECT::default();
    unsafe {
        if !IsWindowVisible(webview).as_bool() || IsIconic(webview).as_bool() {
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

const DEFAULT_FUSE_PX: f32 = 30.0;

/// `key = N` in the text of %APPDATA%/com.seelen.seelen-ui/liquid-glass.ini, clamped.
fn ini_value(text: &str, name: &str, default: f32, min: f32, max: f32) -> f32 {
    text.lines()
        .find_map(|line| {
            let (key, value) = line.split_once('=')?;
            (key.trim() == name).then(|| value.trim().parse::<f32>().ok())?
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
