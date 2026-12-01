use std::time::Duration;

use seelen_core::{Point, handlers::SeelenEvent};

use crate::{
    app::emit_to_webviews, error::Result, utils::spawn_named_thread, windows_api::input::Mouse,
};

pub fn position() -> Result<Point> {
    Mouse::get_cursor_pos()
}

pub fn start_tracking() {
    spawn_named_thread("MouseEventHook", || {
        let mut last_pos = Point::default();
        // Polled at ~60 Hz but emitted at most every 33 ms: hover popups and the dock
        // auto-hide react to the cursor leaving, and 10 fps made that feel late.
        let sleep_time = Duration::from_millis(16);
        let min_emit_gap = Duration::from_millis(33);
        let mut last_emit = std::time::Instant::now();
        loop {
            // Pause when session is not interactive to reduce CPU usage
            if !crate::platform::session::is_interactive() {
                std::thread::sleep(Duration::from_secs(1));
                continue;
            }

            if let Ok(pos) = position()
                && last_pos != pos
                && last_emit.elapsed() >= min_emit_gap
            {
                emit_to_webviews(SeelenEvent::GlobalMouseMove, [pos.x, pos.y]);
                last_pos = pos;
                last_emit = std::time::Instant::now();
            }
            std::thread::sleep(sleep_time);
        }
    });
}
