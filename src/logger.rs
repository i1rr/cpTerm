use std::collections::VecDeque;
use std::fs;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use log::{Level, Log, Metadata, Record};

const MAX_LOG_LINES: usize = 500;
const LOG_BYTES: usize = 1024 * 1024;
const LINE_BYTES: usize = 4096;
static DEBUG_FILE: Mutex<Option<LogFile>> = Mutex::new(None);

static DEBUG_MODE: AtomicBool = AtomicBool::new(false);
static BUFFER: Mutex<VecDeque<LogEntry>> = Mutex::new(VecDeque::new());

struct LogEntry {
    level: Level,
    message: String,
}

struct MemoryLogger;

impl Log for MemoryLogger {
    fn enabled(&self, metadata: &Metadata) -> bool {
        if DEBUG_MODE.load(Ordering::Relaxed) {
            metadata.level() <= Level::Warn
                || (metadata.target().starts_with("cpt::") && metadata.level() <= Level::Debug)
        } else {
            metadata.level() <= Level::Warn
        }
    }

    fn log(&self, record: &Record) {
        if self.enabled(record.metadata()) {
            let mut message = format!("[{}] {}", record.target(), record.args());
            message.truncate(message.floor_char_boundary(LINE_BYTES));

            if DEBUG_MODE.load(Ordering::Relaxed)
                && let Ok(mut guard) = DEBUG_FILE.lock()
                && let Some(file) = guard.as_mut()
            {
                let _ = file.append(record.level(), &message, true);
            }

            if let Ok(mut buf) = BUFFER.lock() {
                if buf.len() == MAX_LOG_LINES {
                    buf.pop_front();
                }
                buf.push_back(LogEntry {
                    level: record.level(),
                    message,
                });
            }
        }
    }

    fn flush(&self) {}
}

static LOGGER: MemoryLogger = MemoryLogger;

pub fn init() {
    let _ = log::set_logger(&LOGGER);
    log::set_max_level(log::LevelFilter::Warn);
}

/// Enable debug-level logging. Call after init() when --debug is passed.
pub fn enable_debug() {
    DEBUG_MODE.store(true, Ordering::Relaxed);
    log::set_max_level(log::LevelFilter::Debug);

    // Write a separator to the log file
    if let Some(path) = log_path()
        && let Ok(mut guard) = DEBUG_FILE.lock()
        && let Ok(mut file) = LogFile::open(&path)
    {
        let _ = file.append(Level::Info, "--- debug session started ---", true);
        *guard = Some(file);
    }
}

fn log_path() -> Option<PathBuf> {
    // Use the same directory as the session config so all cpt files are co-located.
    crate::config::config_path(Some("cpt"))
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("cpt.log")))
}

struct LogFile {
    file: fs::File,
    bytes: usize,
    lines: usize,
}

impl LogFile {
    fn open(path: &std::path::Path) -> std::io::Result<Self> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)?;
        let mut log = Self {
            file,
            bytes: 0,
            lines: 0,
        };
        log.keep_tail(MAX_LOG_LINES, LOG_BYTES)?;
        Ok(log)
    }

    fn keep_tail(&mut self, max_lines: usize, max_bytes: usize) -> std::io::Result<()> {
        let len = self.file.metadata()?.len();
        let offset = len.saturating_sub(max_bytes as u64);
        self.file.seek(SeekFrom::Start(offset))?;
        let mut bytes = Vec::new();
        (&mut self.file)
            .take(max_bytes as u64)
            .read_to_end(&mut bytes)?;
        let mut start = if offset == 0 {
            0
        } else {
            bytes
                .iter()
                .position(|&b| b == b'\n')
                .map_or(bytes.len(), |i| i + 1)
        };
        let mut lines = 0;
        for (i, &b) in bytes.iter().enumerate().skip(start).rev() {
            if b == b'\n' {
                lines += 1;
            }
            if lines > max_lines {
                start = i + 1;
                break;
            }
        }
        let tail = &bytes[start..];
        if offset != 0 || start != 0 {
            self.file.rewind()?;
            self.file.write_all(tail)?;
            self.file.set_len(tail.len() as u64)?;
        }
        self.lines = lines.min(max_lines);
        self.bytes = tail.len();
        Ok(())
    }

    fn append(&mut self, level: Level, message: &str, debug: bool) -> std::io::Result<()> {
        let now = crate::util::format_log_time(std::time::SystemTime::now(), debug);
        let message = &message[..message.floor_char_boundary(LINE_BYTES)];
        let line = format!("{now} {level}: {}\n", message.replace(['\n', '\r'], " "));
        if self.lines >= MAX_LOG_LINES || self.bytes + line.len() > LOG_BYTES {
            self.keep_tail(MAX_LOG_LINES * 3 / 4, LOG_BYTES * 3 / 4)?;
        }
        self.file.seek(SeekFrom::End(0))?;
        self.file.write_all(line.as_bytes())?;
        self.bytes += line.len();
        self.lines += 1;
        Ok(())
    }
}

/// Drain collected entries, print to stderr, and append to log file.
/// The log file is capped at MAX_LOG_LINES - oldest entries are dropped.
pub fn dump() -> usize {
    let entries = {
        let Ok(mut buf) = BUFFER.lock() else {
            return 0;
        };
        std::mem::take(&mut *buf)
    };

    if entries.is_empty() {
        if DEBUG_MODE.load(Ordering::Relaxed)
            && let Some(path) = log_path()
        {
            eprintln!("debug log: {}", path.display());
        }
        return 0;
    }

    // Print to stderr
    eprintln!(
        "\n--- session log ({} issue{}) ---",
        entries.len(),
        if entries.len() == 1 { "" } else { "s" }
    );
    for entry in &entries {
        eprintln!("{}: {}", entry.level, entry.message);
    }

    // In non-debug mode, append to log file at the end (debug mode already writes in real-time)
    if !DEBUG_MODE.load(Ordering::Relaxed)
        && let Some(path) = log_path()
    {
        let _ = write_to_file(&path, &entries);
    }

    if DEBUG_MODE.load(Ordering::Relaxed)
        && let Some(path) = log_path()
    {
        eprintln!("debug log: {}", path.display());
    }

    entries.len()
}

fn write_to_file(path: &std::path::Path, new_entries: &VecDeque<LogEntry>) -> std::io::Result<()> {
    let mut file = LogFile::open(path)?;
    for entry in new_entries {
        file.append(entry.level, &entry.message, false)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn long_existing_logs_and_oversized_messages_stay_bounded() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tail");
        fs::write(&path, vec![b'x'; 2 * LOG_BYTES]).unwrap();
        let mut log = LogFile::open(&path).unwrap();
        let long = "猫".repeat(2000);
        for _ in 0..600 {
            log.append(Level::Info, &long, true).unwrap();
        }
        log.append(Level::Warn, "latest", true).unwrap();
        let data = fs::read_to_string(path).unwrap();
        assert!(data.len() <= LOG_BYTES && data.lines().count() <= MAX_LOG_LINES);
        assert!(data.ends_with("latest\n"));
    }
}
