//! `[worker.vitals]`: host vitals that stop the worker claiming jobs while the disk under
//! the geocoder's `data_dir` is short of space (or, opted in, the OS reports thermal
//! pressure), mapped onto stampeded's host-vitals admission.

use std::fmt;
use std::path::Path;
use std::time::Duration;

use serde::Deserialize;
use serde::de::{self, Deserializer, Visitor};
use stampeded::{DiskVital, FreeSpace, VitalsConfig};

use super::ConfigError;

/// `min_free` when `[worker.vitals]` is present without one.
pub const DEFAULT_MIN_FREE: FreeSpace = FreeSpace::Bytes(2 << 30);
/// What a download must leave free when there is no `[worker.vitals]`.
pub const DOWNLOAD_MARGIN: FreeSpace = FreeSpace::Bytes(1 << 30);

/// Host vitals that hold the worker's claiming back; jobs already running are never
/// stopped by them.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct VitalsSettings {
    /// Free space the `data_dir` filesystem must keep: bytes (`2147483648`, `"2GiB"`,
    /// `"500 MB"`) or a share of the filesystem (`"10%"`). Below it the worker stops
    /// claiming, and a sync refuses a download that would end below it.
    #[serde(deserialize_with = "free_space")]
    pub min_free: FreeSpace,
    /// Claiming resumes only once free space is back above this. Unset: above `min_free`.
    #[serde(deserialize_with = "optional_free_space")]
    pub resume_free: Option<FreeSpace>,
    /// Stop claiming while the OS reports thermal pressure (macOS, FreeBSD; never on Linux).
    pub thermal_pressure: bool,
    /// How long every vital must hold headroom, without a gap, before claiming resumes.
    pub headroom_secs: u64,
    /// How often the host is probed.
    pub probe_interval_secs: u64,
}

impl Default for VitalsSettings {
    fn default() -> Self {
        Self {
            min_free: DEFAULT_MIN_FREE,
            resume_free: None,
            thermal_pressure: false,
            headroom_secs: 120,
            probe_interval_secs: 15,
        }
    }
}

impl VitalsSettings {
    /// stampeded's config: the `data_dir` disk when there is a geocoder (`data_dir` must be
    /// absolute), thermal pressure when asked for.
    pub fn to_stampeded(&self, data_dir: Option<&Path>) -> VitalsConfig {
        let mut config = VitalsConfig::default()
            .headroom_for(Duration::from_secs(self.headroom_secs))
            .probe_interval(Duration::from_secs(self.probe_interval_secs));
        if let Some(dir) = data_dir {
            let mut disk = DiskVital::new(dir, self.min_free);
            disk.resume_free = self.resume_free;
            config = config.disk(disk);
        }
        if self.thermal_pressure {
            config = config.thermal_pressure();
        }
        config
    }

    pub(super) fn validate(&self) -> Result<(), ConfigError> {
        (self.probe_interval_secs > 0)
            .ok_or(ConfigError::Invalid("worker.vitals.probe_interval_secs must be > 0"))?;
        let below = match (self.min_free, self.resume_free) {
            (FreeSpace::Bytes(min), Some(FreeSpace::Bytes(resume))) => resume < min,
            (FreeSpace::Percent(min), Some(FreeSpace::Percent(resume))) => resume < min,
            _ => false,
        };
        (!below)
            .ok_or(ConfigError::Invalid("worker.vitals.resume_free must not be below min_free"))?;
        Ok(())
    }
}

fn free_space<'de, D: Deserializer<'de>>(deserializer: D) -> Result<FreeSpace, D::Error> {
    deserializer.deserialize_any(FreeSpaceVisitor)
}

fn optional_free_space<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<FreeSpace>, D::Error> {
    free_space(deserializer).map(Some)
}

struct FreeSpaceVisitor;

impl Visitor<'_> for FreeSpaceVisitor {
    type Value = FreeSpace;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a byte count (2147483648, \"2GiB\", \"500 MB\") or a percentage (\"10%\")")
    }

    fn visit_u64<E: de::Error>(self, bytes: u64) -> Result<FreeSpace, E> {
        Ok(FreeSpace::Bytes(bytes))
    }

    fn visit_i64<E: de::Error>(self, value: i64) -> Result<FreeSpace, E> {
        u64::try_from(value)
            .map(FreeSpace::Bytes)
            .map_err(|_| E::invalid_value(de::Unexpected::Signed(value), &self))
    }

    fn visit_str<E: de::Error>(self, text: &str) -> Result<FreeSpace, E> {
        parse_free_space(text).ok_or_else(|| E::invalid_value(de::Unexpected::Str(text), &self))
    }
}

/// `"10%"`, `"2GiB"`, `"500 MB"`, `"1048576"`; units are case-insensitive, `KB`..`TB`
/// decimal and `KiB`..`TiB` binary.
pub fn parse_free_space(text: &str) -> Option<FreeSpace> {
    let text = text.trim();
    if let Some(percent) = text.strip_suffix('%') {
        let percent: f64 = percent.trim().parse().ok()?;
        return (percent.is_finite() && (0.0..=100.0).contains(&percent))
            .then_some(FreeSpace::Percent(percent));
    }
    let split = text.find(|c: char| !(c.is_ascii_digit() || c == '.')).unwrap_or(text.len());
    let (number, unit) = text.split_at(split);
    let scale: u64 = match unit.trim().to_ascii_lowercase().as_str() {
        "" | "b" => 1,
        "kb" => 1_000,
        "mb" => 1_000_000,
        "gb" => 1_000_000_000,
        "tb" => 1_000_000_000_000,
        "kib" => 1 << 10,
        "mib" => 1 << 20,
        "gib" => 1 << 30,
        "tib" => 1 << 40,
        _ => return None,
    };
    if let Ok(whole) = number.parse::<u64>() {
        return whole.checked_mul(scale).map(FreeSpace::Bytes);
    }
    let value: f64 = number.parse().ok()?;
    #[expect(clippy::cast_precision_loss, reason = "a unit multiplier, at most 2^40")]
    let bytes = (value * scale as f64).round();
    #[expect(clippy::cast_precision_loss, reason = "a bound check, not an exact count")]
    let in_range = bytes.is_finite() && bytes >= 0.0 && bytes < u64::MAX as f64;
    if !in_range {
        return None;
    }
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "checked finite, non-negative and below u64::MAX above"
    )]
    let bytes = bytes as u64;
    Some(FreeSpace::Bytes(bytes))
}
