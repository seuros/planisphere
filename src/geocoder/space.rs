//! Room for an extract before its download starts: free space on `data_dir`, less the
//! expected size, must stay at or above the reserve (`worker.vitals.min_free`, else
//! [`DOWNLOAD_MARGIN`](crate::config::DOWNLOAD_MARGIN)).

use std::path::{Path, PathBuf};

use stampeded::FreeSpace;
use vitals_machines::probe::{StorageRole, StorageTarget, inspect_storage};

/// Free space on one filesystem, as probed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Space {
    /// Available to this process (`statvfs` `f_bavail`).
    pub available: u64,
    pub total: u64,
}

/// A download that would leave less than the reserve free.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
#[error(
    "not enough free space in {dir}: the {need} extract would leave {left} of {available} \
     free, under the {reserve} reserve (worker.vitals.min_free)",
    dir = dir.display(),
    need = shown(*expected),
    left = shown(available.saturating_sub(*expected)),
    available = shown(*available),
)]
pub struct Shortage {
    pub dir: PathBuf,
    pub expected: u64,
    pub available: u64,
    pub total: u64,
    pub reserve: FreeSpace,
}

fn shown(bytes: u64) -> String {
    FreeSpace::Bytes(bytes).to_string()
}

/// Whether `expected` more bytes fit in `space` while keeping `reserve` free. `reclaimable`
/// is space the download frees as it starts (a leftover partial file it truncates).
pub fn check(
    dir: &Path,
    space: Space,
    expected: u64,
    reclaimable: u64,
    reserve: FreeSpace,
) -> Result<(), Shortage> {
    let available = space.available.saturating_add(reclaimable);
    let left = available.saturating_sub(expected);
    let fits = match reserve {
        FreeSpace::Bytes(bytes) => expected <= available && left >= bytes,
        #[expect(clippy::cast_precision_loss, reason = "a percentage, not an exact count")]
        FreeSpace::Percent(percent) => {
            expected <= available
                && space.total > 0
                && left as f64 * 100.0 / space.total as f64 >= percent
        }
    };
    if fits {
        return Ok(());
    }
    Err(Shortage { dir: dir.to_owned(), expected, available, total: space.total, reserve })
}

/// Free space on the filesystem `dir` is on, or on its nearest existing ancestor when it
/// does not exist yet. Blocking `statvfs`, so off the runtime.
pub async fn probe(dir: &Path) -> Result<Space, String> {
    let path = std::path::absolute(dir).map_err(|e| e.to_string())?;
    tokio::task::spawn_blocking(move || {
        let snapshot = inspect_storage(&[StorageTarget { role: StorageRole::Output, path }]);
        if let Some(fs) = snapshot.filesystems.first() {
            return Ok(Space { available: fs.available_bytes, total: fs.total_bytes });
        }
        Err(snapshot
            .unavailable
            .into_iter()
            .next()
            .map_or_else(|| "not reported by the probe".to_owned(), |f| f.reason))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[cfg(test)]
mod tests;
