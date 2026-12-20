//! Space and mount checks for the local recording spool and selected destination.
use anyhow::{Context, Result, ensure};
use std::{
    ffi::CString,
    fs::{self, File},
    io::{self, Read},
    os::fd::AsRawFd,
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

const RESERVE_NAME: &str = "finalize.reserve";
const RESERVE_BYTES: u64 = 8 * 1024 * 1024;
const FINALIZE_MARGIN: u64 = 16 * 1024 * 1024;
const SAMPLE_PERIOD: Duration = Duration::from_millis(500);

pub fn available_bytes(path: &Path) -> Result<u64> {
    let path = CString::new(path.as_os_str().as_bytes())?;
    let mut stats = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // statvfs writes a complete statvfs structure on success.
    if unsafe { libc::statvfs(path.as_ptr(), stats.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error()).context("Read free filesystem space");
    }
    let stats = unsafe { stats.assume_init() };
    Ok((u128::from(stats.f_bavail) * u128::from(stats.f_frsize)).min(u128::from(u64::MAX)) as u64)
}

pub fn estimate(destination: &Path) -> Result<(u64, u64)> {
    fn nearest_existing(path: &Path) -> Result<PathBuf> {
        std::path::absolute(path)?
            .ancestors()
            .find(|parent| parent.is_dir())
            .map(Path::to_owned)
            .context("No accessible filesystem")
    }
    let local = nearest_existing(&crate::recovery::state_dir()?)?;
    let destination = nearest_existing(destination)?;
    Ok((available_bytes(&local)?, available_bytes(&destination)?))
}

pub(crate) fn reserve(directory: &Path, destination: &Path) -> Result<()> {
    ensure!(
        available_bytes(directory)? >= RESERVE_BYTES + FINALIZE_MARGIN,
        "Low disk space in Snapctl's local recording storage"
    );
    ensure!(
        available_bytes(destination)? >= FINALIZE_MARGIN,
        "Low disk space in the recording destination"
    );
    let mut file = File::options()
        .create_new(true)
        .write(true)
        .open(directory.join(RESERVE_NAME))?;
    // A sparse file would evaporate under pressure. Fall back to writing
    // incompressible bytes on filesystems without native preallocation.
    let error = unsafe { libc::posix_fallocate(file.as_raw_fd(), 0, RESERVE_BYTES as libc::off_t) };
    if matches!(error, libc::ENOSYS | libc::EOPNOTSUPP | libc::EINVAL) {
        let mut random = File::open("/dev/urandom")?.take(RESERVE_BYTES);
        ensure!(
            io::copy(&mut random, &mut file)? == RESERVE_BYTES,
            "Could not reserve disk space"
        );
    } else if error != 0 {
        return Err(io::Error::from_raw_os_error(error))
            .context("Reserve disk space for finalization");
    }
    file.sync_all()?;
    Ok(())
}

pub(crate) fn release(directory: &Path) {
    if let Err(error) = fs::remove_file(directory.join(RESERVE_NAME))
        && error.kind() != io::ErrorKind::NotFound
    {
        eprintln!("Release recording finalization reserve. {error}");
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct Destination {
    device: u64,
    inode: u64,
}

impl Destination {
    pub(crate) fn identify(directory: &Path) -> Result<Self> {
        let metadata = fs::metadata(directory)?;
        ensure!(
            metadata.is_dir(),
            "The recording destination is unavailable"
        );
        Ok(Self {
            device: metadata.dev(),
            inode: metadata.ino(),
        })
    }
}

pub(crate) struct Watch {
    local: PathBuf,
    output: PathBuf,
    identity: Destination,
    sampled: Instant,
    started: Instant,
    boot_started: Option<Duration>,
}

impl Watch {
    pub(crate) fn new(stage: &Path) -> Result<Option<Self>> {
        let Some((local, output, identity)) = crate::recovery::watch_paths(stage)? else {
            return Ok(None);
        };
        let started = Instant::now();
        Ok(Some(Self {
            local,
            output,
            identity,
            sampled: started - SAMPLE_PERIOD,
            started,
            boot_started: boot_time(),
        }))
    }

    pub(crate) fn check(&mut self) -> Option<&'static str> {
        if self.sampled.elapsed() < SAMPLE_PERIOD {
            return None;
        }
        self.sampled = Instant::now();
        if let (Some(before), Some(now)) = (self.boot_started, boot_time())
            && slept(now.saturating_sub(before), self.started.elapsed())
        {
            return Some("The workstation resumed from sleep.");
        }
        if !Destination::identify(&self.output).is_ok_and(|identity| identity == self.identity) {
            return Some("The recording destination became unavailable.");
        }
        let captured = fs::read_dir(self.local.join("segments"))
            .ok()
            .into_iter()
            .flatten()
            .filter_map(|entry| entry.ok()?.metadata().ok())
            .fold(0_u64, |bytes, metadata| {
                bytes.saturating_add(metadata.len())
            });
        let free = available_bytes(&self.local)
            .ok()
            .zip(available_bytes(&self.output).ok());
        match free {
            Some((local, output)) if has_room(local, output, captured) => None,
            Some(_) => Some("Disk space is low."),
            None => Some("The recording filesystem could no longer be checked."),
        }
    }
}

fn has_room(local: u64, output: u64, captured: u64) -> bool {
    let required = captured.saturating_add(FINALIZE_MARGIN);
    local >= required && output >= required
}

fn slept(boot_elapsed: Duration, active_elapsed: Duration) -> bool {
    boot_elapsed.saturating_sub(active_elapsed) >= Duration::from_secs(1)
}

fn boot_time() -> Option<Duration> {
    let mut time = std::mem::MaybeUninit::<libc::timespec>::uninit();
    // CLOCK_BOOTTIME includes time spent suspended, unlike Instant on Linux.
    if unsafe { libc::clock_gettime(libc::CLOCK_BOOTTIME, time.as_mut_ptr()) } != 0 {
        return None;
    }
    let time = unsafe { time.assume_init() };
    Some(Duration::new(
        time.tv_sec.try_into().ok()?,
        time.tv_nsec.try_into().ok()?,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_suspend_time_missing_from_the_active_clock() {
        assert!(!slept(Duration::from_millis(5200), Duration::from_secs(5)));
        assert!(slept(Duration::from_secs(60), Duration::from_secs(5)));
    }

    #[test]
    fn preserves_space_for_assembly_on_each_volume() {
        let captured = 50 * 1024 * 1024;
        let budget = FINALIZE_MARGIN + captured;
        assert!(has_room(budget, budget, captured));
        assert!(!has_room(budget - 1, budget, captured));
        assert!(!has_room(budget, budget - 1, captured));
    }
}
