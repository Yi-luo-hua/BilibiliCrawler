//! Secret-scrubbed UTF-8 stderr logger keeping stdout clean for pure JSON / JSON-RPC.

use std::io::Write;
use std::sync::{Once, OnceLock};

use bilibili_crawler_core::credentials::{register_env_secrets, scrub};
use chrono::Local;
use log::{LevelFilter, Metadata, Record};

struct ScrubbedStderrLogger;

static MAX_LEVEL: OnceLock<LevelFilter> = OnceLock::new();
static LOGGER: ScrubbedStderrLogger = ScrubbedStderrLogger;
static INIT_ONCE: Once = Once::new();

impl log::Log for ScrubbedStderrLogger {
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        let level = *MAX_LEVEL.get().unwrap_or(&LevelFilter::Info);
        metadata.level() <= level
    }

    fn log(&self, record: &Record<'_>) {
        if !self.enabled(record.metadata()) {
            return;
        }
        let timestamp = Local::now().format("%Y-%m-%d %H:%M:%S");
        let message = scrub(&record.args().to_string());
        let mut stderr = std::io::stderr().lock();
        let _ = writeln!(
            stderr,
            "{timestamp} [{}] {}: {message}",
            record.level(),
            record.target()
        );
    }

    fn flush(&self) {
        let _ = std::io::stderr().flush();
    }
}

/// Install the global secret-scrubbed stderr logger (idempotent).
pub fn init_logging() {
    register_env_secrets();
    INIT_ONCE.call_once(|| {
        let level = std::env::var("BILIBILI_LOG_LEVEL")
            .ok()
            .and_then(|v| v.trim().parse::<LevelFilter>().ok())
            .unwrap_or(LevelFilter::Info);
        let _ = MAX_LEVEL.set(level);
        if log::set_logger(&LOGGER).is_ok() {
            log::set_max_level(level);
        }
    });
}
