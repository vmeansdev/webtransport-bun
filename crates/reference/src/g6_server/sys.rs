use super::*;
use std::path::{Path, PathBuf};

pub(super) fn ready_marker_temp_path(path: &Path) -> PathBuf {
    let mut temp = path.as_os_str().to_os_string();
    temp.push(format!(".tmp.{}", std::process::id()));
    PathBuf::from(temp)
}

fn remove_file_if_present(path: &Path) -> std::io::Result<()> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

pub(super) fn clear_ready_marker(path: &Path) -> std::io::Result<()> {
    remove_file_if_present(path)?;
    remove_file_if_present(&ready_marker_temp_path(path))
}

pub(super) fn publish_ready_marker(path: &Path, port: u16) -> std::io::Result<()> {
    let temp = ready_marker_temp_path(path);
    remove_file_if_present(&temp)?;
    std::fs::write(
        &temp,
        format!("{{\"schema\":\"g6-rust-server-ready/1\",\"port\":{port}}}\n"),
    )?;
    std::fs::rename(temp, path)
}

// getrusage/getrlimit are POSIX-only; on other hosts (Windows CI builds the
// harness bins too) the resource readings report as absent.
#[cfg(unix)]
#[expect(
    unsafe_code,
    reason = "getrusage has no std equivalent; the call writes one local MaybeUninit, read only after success"
)]
fn rusage_self() -> Option<libc::rusage> {
    let mut usage = std::mem::MaybeUninit::<libc::rusage>::uninit();
    // SAFETY: the out-pointer is a local of the right type.
    let result = unsafe { libc::getrusage(libc::RUSAGE_SELF, usage.as_mut_ptr()) };
    if result != 0 {
        return None;
    }
    // SAFETY: getrusage filled the struct when it returned 0.
    Some(unsafe { usage.assume_init() })
}

#[cfg(unix)]
pub(super) fn self_cpu_ms() -> Option<f64> {
    let usage = rusage_self()?;
    let user_ms = usage.ru_utime.tv_sec as f64 * 1000.0 + usage.ru_utime.tv_usec as f64 / 1000.0;
    let system_ms = usage.ru_stime.tv_sec as f64 * 1000.0 + usage.ru_stime.tv_usec as f64 / 1000.0;
    Some(user_ms + system_ms)
}

#[cfg(not(unix))]
pub(super) fn self_cpu_ms() -> Option<f64> {
    None
}

#[cfg(unix)]
pub(super) fn self_rss_mb() -> Option<f64> {
    let usage = rusage_self()?;
    let raw = usage.ru_maxrss as f64;
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    {
        Some(raw / 1024.0 / 1024.0)
    }
    #[cfg(not(any(target_os = "macos", target_os = "ios")))]
    {
        Some(raw / 1024.0)
    }
}

#[cfg(not(unix))]
pub(super) fn self_rss_mb() -> Option<f64> {
    None
}

// A blocking read returning text, on the emitter's worker every tick: part of
// the frozen g6 instrument (see the exception at the top of emitter.rs).
pub(super) fn phase_from_file(path: Option<&PathBuf>) -> String {
    let Some(path) = path else {
        return "steady".to_string();
    };
    std::fs::read_to_string(path)
        .ok()
        .map(|text| text.trim().to_string())
        .filter(|text| !text.is_empty())
        .unwrap_or_else(|| "connect".to_string())
}

pub(super) fn monotonic_ms() -> u64 {
    latency_probe::monotonic_ns() / 1_000_000
}
