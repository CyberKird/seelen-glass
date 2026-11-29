//! Reads what is on screen behind the glass, without the glass itself.
//!
//! Desktop Duplication and Windows.Graphics.Capture hand back the finished
//! desktop, so the dock would end up refracting its own previous frame. The
//! Magnification API is the one screen reader that takes a list of windows to
//! leave out, which is exactly what is needed here, and it does so without
//! hiding those windows from screenshots or recordings.
//!
//! The magnifier control is hosted in a 1/255-alpha layered window kept at the
//! bottom of the z-order. Asking it to paint (UpdateWindow) delivers the source
//! pixels synchronously to the image callback, on this thread.

use std::cell::{Cell, RefCell};

use windows::{
    Win32::{
        Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM},
        Graphics::Gdi::{HRGN, InvalidateRect, UpdateWindow},
        System::LibraryLoader::GetModuleHandleW,
        UI::{
            Magnification::{
                MAGIMAGEHEADER, MW_FILTERMODE_EXCLUDE, MagInitialize, MagSetImageScalingCallback,
                MagSetWindowFilterList, MagSetWindowSource, MagUninitialize, WC_MAGNIFIERW,
            },
            WindowsAndMessaging::{
                CreateWindowExW, DefWindowProcW, DestroyWindow, HWND_BOTTOM, LWA_ALPHA,
                RegisterClassExW, SW_SHOWNA, SWP_NOACTIVATE, SWP_NOZORDER,
                SetLayeredWindowAttributes, SetWindowPos, ShowWindow, WINDOW_EX_STYLE, WNDCLASSEXW,
                WS_CHILD, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT,
                WS_POPUP, WS_VISIBLE,
            },
        },
    },
    core::{GUID, w},
};

use crate::error::Result;

/// GUID_WICPixelFormat32bppRGBA, the other format the magnifier may hand back is BGRA.
const WIC_RGBA: GUID = GUID::from_u128(0xf5c7ad2d_6a8d_43dd_a7a8_a29935261ae9);

pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub rgba: bool,
    pub pixels: Vec<u8>,
}

thread_local! {
    static LAST_FRAME: RefCell<Option<Frame>> = const { RefCell::new(None) };
    /// set by the callback, so a capture never returns a recycled (stale) buffer
    static FRESH: Cell<bool> = const { Cell::new(false) };
}

unsafe extern "system" fn on_scaled(
    _hwnd: HWND,
    src: *mut core::ffi::c_void,
    header: MAGIMAGEHEADER,
    _dest: *mut core::ffi::c_void,
    _dest_header: MAGIMAGEHEADER,
    _unclipped: RECT,
    _clipped: RECT,
    _dirty: HRGN,
) -> windows::core::BOOL {
    if src.is_null() || header.width == 0 || header.height == 0 {
        return true.into();
    }
    let width = header.width;
    let height = header.height;
    let stride = header.stride.max(width * 4) as usize;
    let row = (width * 4) as usize;
    let base = unsafe { (src as *const u8).add(header.offset as usize) };

    LAST_FRAME.with_borrow_mut(|slot| {
        let mut frame = slot.take().unwrap_or(Frame {
            width: 0,
            height: 0,
            rgba: false,
            pixels: Vec::new(),
        });
        frame.width = width;
        frame.height = height;
        frame.rgba = header.format == WIC_RGBA;
        frame.pixels.resize(row * height as usize, 0);
        for y in 0..height as usize {
            unsafe {
                std::ptr::copy_nonoverlapping(
                    base.add(y * stride),
                    frame.pixels.as_mut_ptr().add(y * row),
                    row,
                );
            }
        }
        *slot = Some(frame);
    });
    FRESH.set(true);
    true.into()
}

unsafe extern "system" fn host_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

pub struct Magnifier {
    host: HWND,
    control: HWND,
    size: (i32, i32),
    excluded: Vec<HWND>,
}

impl Magnifier {
    pub fn new() -> Result<Self> {
        unsafe {
            if !MagInitialize().as_bool() {
                return Err("MagInitialize failed".into());
            }
            let instance = GetModuleHandleW(None)?;
            let class = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(host_proc),
                hInstance: instance.into(),
                lpszClassName: w!("SeelenGlassMagHost"),
                ..Default::default()
            };
            RegisterClassExW(&class);

            let host = CreateWindowExW(
                WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                w!("SeelenGlassMagHost"),
                w!("Seelen Glass Capture"),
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
            SetLayeredWindowAttributes(host, COLORREF(0), 1, LWA_ALPHA)?;

            let control = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                WC_MAGNIFIERW,
                w!(""),
                WS_CHILD | WS_VISIBLE,
                0,
                0,
                1,
                1,
                Some(host),
                None,
                Some(instance.into()),
                None,
            )?;
            if !MagSetImageScalingCallback(control, Some(on_scaled)).as_bool() {
                let _ = DestroyWindow(host);
                return Err("magnifier image callback is unavailable".into());
            }
            let _ = ShowWindow(host, SW_SHOWNA);
            let _ = SetWindowPos(host, Some(HWND_BOTTOM), 0, 0, 1, 1, SWP_NOACTIVATE);
            Ok(Self {
                host,
                control,
                size: (1, 1),
                excluded: Vec::new(),
            })
        }
    }

    pub fn host(&self) -> HWND {
        self.host
    }

    /// Windows left out of every capture (Seelen's own windows and the plates).
    pub fn set_excluded(&mut self, mut list: Vec<HWND>) {
        list.sort_by_key(|h| h.0 as isize);
        list.dedup();
        if list == self.excluded {
            return;
        }
        self.excluded = list;
        if self.excluded.is_empty() {
            return;
        }
        unsafe {
            let _ = MagSetWindowFilterList(
                self.control,
                MW_FILTERMODE_EXCLUDE,
                self.excluded.len() as i32,
                self.excluded.as_mut_ptr(),
            );
        }
    }

    /// Captures the given screen rectangle (physical pixels).
    pub fn capture(&mut self, rect: RECT) -> Option<Frame> {
        let width = rect.right - rect.left;
        let height = rect.bottom - rect.top;
        if width <= 0 || height <= 0 {
            return None;
        }
        unsafe {
            if self.size != (width, height) {
                let _ = SetWindowPos(
                    self.host,
                    Some(HWND_BOTTOM),
                    0,
                    0,
                    width,
                    height,
                    SWP_NOACTIVATE,
                );
                let _ = SetWindowPos(
                    self.control,
                    None,
                    0,
                    0,
                    width,
                    height,
                    SWP_NOACTIVATE | SWP_NOZORDER,
                );
                self.size = (width, height);
            }
            if !MagSetWindowSource(self.control, rect).as_bool() {
                return None;
            }
            FRESH.set(false);
            let _ = InvalidateRect(Some(self.control), None, false);
            let _ = UpdateWindow(self.control);
        }
        if !FRESH.get() {
            return None;
        }
        let frame = LAST_FRAME.with_borrow_mut(|slot| slot.take())?;
        if frame.width as i32 != width || frame.height as i32 != height {
            // the magnifier clipped the source (e.g. off-screen part); skip this frame
            LAST_FRAME.with_borrow_mut(|slot| *slot = Some(frame));
            return None;
        }
        Some(frame)
    }

    /// Gives a frame's buffer back so the next capture reuses its allocation.
    pub fn recycle(&self, frame: Frame) {
        LAST_FRAME.with_borrow_mut(|slot| {
            if slot.is_none() {
                *slot = Some(frame);
            }
        });
    }
}

impl Drop for Magnifier {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.host);
            let _ = MagUninitialize();
        }
    }
}
