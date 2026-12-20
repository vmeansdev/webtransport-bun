use super::*;

// getrusage/getrlimit are POSIX-only; on other hosts (Windows CI builds the
// harness bins too) the resource readings report as absent.
#[cfg(unix)]
#[expect(
    unsafe_code,
    reason = "getrusage/getrlimit have no std equivalent; each call writes one local MaybeUninit read only after success"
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
#[expect(
    unsafe_code,
    reason = "getrusage/getrlimit have no std equivalent; each call writes one local MaybeUninit read only after success"
)]
pub(super) fn current_nofile_soft_limit() -> Option<u64> {
    let mut limit = std::mem::MaybeUninit::<libc::rlimit>::uninit();
    // SAFETY: the out-pointer is a local of the right type.
    let status = unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, limit.as_mut_ptr()) };
    if status != 0 {
        return None;
    }
    // SAFETY: getrlimit filled the struct when it returned 0.
    let limit = unsafe { limit.assume_init() };
    if limit.rlim_cur == libc::RLIM_INFINITY {
        None
    } else {
        Some(limit.rlim_cur)
    }
}

#[cfg(not(unix))]
pub(super) fn current_nofile_soft_limit() -> Option<u64> {
    None
}

pub(super) fn spawn_rss_guard() {
    match self_rss_mb() {
        Some(rss) => {
            println!(
                "mmo-client: rss guard armed limitMb={:.0} rssMb={rss:.1}",
                client_rss_limit_mb()
            )
        }
        None => println!("mmo-client: rss guard inactive (no /proc/self/status)"),
    }
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(RSS_GUARD_INTERVAL).await;
            let Some(rss) = self_rss_mb() else { continue };
            if rss > client_rss_limit_mb() {
                println!(
                    "mmo-client: abort client-rss-guard rssMb={rss:.1} limitMb={:.0}",
                    client_rss_limit_mb()
                );
                let _ = std::io::Write::flush(&mut std::io::stdout());
                #[expect(
                    clippy::exit,
                    reason = "the RSS guard must stop the process from a task at once with its documented exit code; unwinding to main could wait on the very sessions that grew it"
                )]
                std::process::exit(EXIT_RSS_GUARD);
            }
        }
    });
}
