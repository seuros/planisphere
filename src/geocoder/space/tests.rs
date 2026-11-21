//! Tests for [`space`](super): the room check as a pure function, and the probe.

use super::*;

const GIB: u64 = 1 << 30;
const DIR: &str = "/data/geocoder";

fn room(available: u64, total: u64, expected: u64, reserve: FreeSpace) -> Result<(), Shortage> {
    check(Path::new(DIR), Space { available, total }, expected, 0, reserve)
}

#[test]
fn a_download_must_leave_the_byte_reserve_free() {
    // 29 GiB disk, 8 GiB free, a 5.1 GiB extract: 2.9 GiB left.
    let extract = 51 * GIB / 10;
    assert_eq!(room(8 * GIB, 29 * GIB, extract, FreeSpace::Bytes(2 * GIB)), Ok(()));
    let short = room(8 * GIB, 29 * GIB, extract, FreeSpace::Bytes(3 * GIB)).unwrap_err();
    assert_eq!((short.expected, short.available, short.total), (extract, 8 * GIB, 29 * GIB));
    assert_eq!(short.dir, Path::new(DIR));
    let message = short.to_string();
    assert!(message.contains("/data/geocoder") && message.contains("5.1 GiB"), "{message}");
    assert!(
        message.contains("2.9 GiB of 8.0 GiB free") && message.contains("3.0 GiB"),
        "{message}"
    );
}

#[test]
fn exactly_the_reserve_left_fits() {
    assert_eq!(room(10 * GIB, 100 * GIB, 8 * GIB, FreeSpace::Bytes(2 * GIB)), Ok(()));
    assert!(room(10 * GIB, 100 * GIB, 8 * GIB + 1, FreeSpace::Bytes(2 * GIB)).is_err());
}

#[test]
fn a_percent_reserve_is_a_share_of_the_filesystem() {
    // 10% of 100 GiB is 10 GiB.
    assert_eq!(room(20 * GIB, 100 * GIB, 10 * GIB, FreeSpace::Percent(10.0)), Ok(()));
    assert!(room(20 * GIB, 100 * GIB, 10 * GIB + 1, FreeSpace::Percent(10.0)).is_err());
    assert!(room(20 * GIB, 0, 0, FreeSpace::Percent(1.0)).is_err(), "no total, no share");
}

#[test]
fn an_extract_larger_than_the_free_space_never_fits() {
    assert!(room(GIB, 100 * GIB, 2 * GIB, FreeSpace::Bytes(0)).is_err());
    assert!(room(GIB, 100 * GIB, 2 * GIB, FreeSpace::Percent(0.0)).is_err());
    assert_eq!(room(GIB, 100 * GIB, GIB, FreeSpace::Bytes(0)), Ok(()));
}

#[test]
fn a_partial_file_the_download_truncates_counts_as_free() {
    let reserve = FreeSpace::Bytes(GIB);
    let space = Space { available: 2 * GIB, total: 100 * GIB };
    assert!(check(Path::new(DIR), space, 3 * GIB, 0, reserve).is_err());
    assert_eq!(check(Path::new(DIR), space, 3 * GIB, 2 * GIB, reserve), Ok(()));
}

#[tokio::test]
async fn probes_a_directory_that_does_not_exist_yet_at_its_ancestor() {
    let dir = tempfile::TempDir::new().expect("dir");
    let here = probe(dir.path()).await.expect("probe");
    let later = probe(&dir.path().join("not/yet")).await.expect("ancestor");
    assert!(here.total > 0 && here.available <= here.total, "{here:?}");
    assert_eq!(here.total, later.total, "same filesystem");
}
