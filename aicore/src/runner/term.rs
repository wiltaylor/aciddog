use std::io::IsTerminal;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

static RAW_ACTIVE: AtomicBool = AtomicBool::new(false);
static PANIC_HOOK: OnceLock<()> = OnceLock::new();

/// RAII raw-mode guard. Raw mode is entered only when both stdin and stdout
/// are terminals; otherwise the session runs in degraded (non-interactive)
/// mode, which is what makes CI e2e tests possible.
///
/// Restoration is idempotent and wired into three paths: this guard's Drop,
/// a chained panic hook, and the signal-driven shutdown in the session loop.
pub struct RawGuard {
    interactive: bool,
}

impl RawGuard {
    pub fn new() -> Self {
        let interactive = std::io::stdin().is_terminal() && std::io::stdout().is_terminal();
        if interactive && crossterm::terminal::enable_raw_mode().is_ok() {
            RAW_ACTIVE.store(true, Ordering::SeqCst);
            PANIC_HOOK.get_or_init(|| {
                let prev = std::panic::take_hook();
                std::panic::set_hook(Box::new(move |info| {
                    restore();
                    prev(info);
                }));
            });
        }
        RawGuard { interactive }
    }

    pub fn interactive(&self) -> bool {
        self.interactive
    }
}

impl Drop for RawGuard {
    fn drop(&mut self) {
        restore();
    }
}

/// Leave raw mode if we entered it. Safe to call from any thread, any number
/// of times.
pub fn restore() {
    if RAW_ACTIVE.swap(false, Ordering::SeqCst) {
        let _ = crossterm::terminal::disable_raw_mode();
    }
}

/// Current terminal size as (rows, cols), with an 80x24 fallback for
/// non-interactive runs.
pub fn size() -> (u16, u16) {
    match crossterm::terminal::size() {
        Ok((cols, rows)) if cols > 0 && rows > 0 => (rows, cols),
        _ => (24, 80),
    }
}
