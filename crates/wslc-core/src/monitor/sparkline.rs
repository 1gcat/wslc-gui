use std::collections::{HashMap, HashSet, VecDeque};

use serde::{Deserialize, Serialize};
use wslc_driver::{ContainerStats, ResourceKey};

/// Fixed sample count retained in each container's rolling sparkline ring buffer.
pub const SPARKLINE_CAPACITY: usize = 60;

/// Single CPU and memory telemetry sample stored in [`SparklineHistory`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct SparklineSample {
    pub cpu_pct: f32,
    pub mem_mib: f32,
    pub timestamp_ms: u64,
}

/// Fixed-capacity ring buffer of recent `(cpu_pct, mem_mib)` telemetry samples.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SparklineHistory {
    capacity: usize,
    samples: VecDeque<SparklineSample>,
}

impl Default for SparklineHistory {
    fn default() -> Self {
        Self::new()
    }
}

impl SparklineHistory {
    /// Creates an empty sparkline buffer retaining up to [`SPARKLINE_CAPACITY`] (60) samples.
    #[must_use]
    pub fn new() -> Self {
        Self::with_capacity(SPARKLINE_CAPACITY)
    }

    /// Creates an empty sparkline buffer retaining at least 1 and up to `capacity` samples.
    #[must_use]
    pub fn with_capacity(capacity: usize) -> Self {
        let cap = capacity.max(1);
        Self {
            capacity: cap,
            samples: VecDeque::with_capacity(cap),
        }
    }

    /// Appends a sample, evicting the oldest entry once capacity is reached.
    pub fn push(&mut self, sample: SparklineSample) {
        if self.samples.len() == self.capacity {
            self.samples.pop_front();
        }
        self.samples.push_back(sample);
    }

    /// Appends a sample constructed from raw `(cpu_pct, mem_mib, timestamp_ms)` values.
    pub fn push_values(&mut self, cpu_pct: f32, mem_mib: f32, timestamp_ms: u64) {
        self.push(SparklineSample {
            cpu_pct,
            mem_mib,
            timestamp_ms,
        });
    }

    #[must_use]
    pub const fn len(&self) -> usize {
        self.samples.len()
    }

    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.samples.is_empty()
    }

    #[must_use]
    pub const fn capacity(&self) -> usize {
        self.capacity
    }

    #[must_use]
    pub fn latest(&self) -> Option<&SparklineSample> {
        self.samples.back()
    }

    pub fn iter(&self) -> impl Iterator<Item = &SparklineSample> {
        self.samples.iter()
    }

    #[must_use]
    pub fn samples(&self) -> Vec<SparklineSample> {
        self.samples.iter().copied().collect()
    }

    #[must_use]
    pub fn cpu_series(&self) -> Vec<f32> {
        self.samples.iter().map(|s| s.cpu_pct).collect()
    }

    #[must_use]
    pub fn mem_series(&self) -> Vec<f32> {
        self.samples.iter().map(|s| s.mem_mib).collect()
    }
}

/// Converts a [`ContainerStats`] snapshot into a finite, non-negative [`SparklineSample`].
#[must_use]
pub fn sample_from_stats(stats: &ContainerStats, timestamp_ms: u64) -> SparklineSample {
    let cpu_pct = if stats.cpu_pct.is_finite() {
        stats.cpu_pct.max(0.0) as f32
    } else {
        0.0
    };
    let mem_mib = stats
        .mem_usage_bytes
        .map(|bytes| bytes as f32 / (1024.0 * 1024.0))
        .or_else(|| stats.mem_usage_raw.as_deref().and_then(parse_mem_mib))
        .filter(|v| v.is_finite() && *v >= 0.0)
        .unwrap_or(0.0);

    SparklineSample {
        cpu_pct,
        mem_mib,
        timestamp_ms,
    }
}

/// Parses the used-memory portion of strings like `"42.5MiB / 512MiB"` into MiB.
#[must_use]
pub fn parse_mem_mib(raw: &str) -> Option<f32> {
    let used = raw.split('/').next()?.trim();
    let split = used
        .find(|ch: char| !(ch.is_ascii_digit() || ch == '.'))
        .unwrap_or(used.len());
    let num_str = used[..split].trim();
    let unit = used[split..].trim().to_ascii_lowercase();
    let value: f64 = num_str.parse().ok()?;
    let mib = match unit.as_str() {
        "" | "b" => value / (1024.0 * 1024.0),
        "k" | "kb" => value * 1_000.0 / (1024.0 * 1024.0),
        "ki" | "kib" => value / 1024.0,
        "m" | "mb" => value * 1_000_000.0 / (1024.0 * 1024.0),
        "mi" | "mib" => value,
        "g" | "gb" => value * 1_000_000_000.0 / (1024.0 * 1024.0),
        "gi" | "gib" => value * 1024.0,
        "t" | "tb" => value * 1_000_000_000_000.0 / (1024.0 * 1024.0),
        "ti" | "tib" => value * 1024.0 * 1024.0,
        _ => return None,
    };
    Some(mib as f32)
}

/// Removes sparkline histories whose keys are no longer present in `live_keys`.
pub fn prune_sparklines(
    sparklines: &mut HashMap<ResourceKey, SparklineHistory>,
    live_keys: &HashSet<ResourceKey>,
) {
    sparklines.retain(|key, _| live_keys.contains(key));
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn inspect_const(history: &SparklineHistory) -> (usize, bool, usize) {
        (history.len(), history.is_empty(), history.capacity())
    }

    #[test]
    fn sparkline_len_and_is_empty_are_const() {
        let mut history = SparklineHistory::new();
        assert_eq!(inspect_const(&history), (0, true, SPARKLINE_CAPACITY));
        history.push_values(12.5, 64.0, 1_000);
        assert_eq!(inspect_const(&history), (1, false, SPARKLINE_CAPACITY));
    }
}
