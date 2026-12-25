//! The load of the computer: processor, memory, graphics, and network.

use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::Result;
use serde::{Deserialize, Serialize};

use super::State;

const INTERVAL: Duration = Duration::from_secs(2);

/// The first three values are in percent. The network values are in bytes per second.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Load {
    pub processor: Option<u8>,
    pub memory: Option<u8>,
    pub graphics: Option<u8>,
    pub sent: u64,
    pub received: u64,
}

pub async fn watch(state: State) -> Result<()> {
    let mut old_times = times(&fs::read_to_string("/proc/stat")?);
    let mut old_bytes = network_bytes();
    let mut read_at = Instant::now();
    loop {
        tokio::time::sleep(INTERVAL).await;
        let new_times = times(&fs::read_to_string("/proc/stat")?);
        let new_bytes = network_bytes();
        let seconds = read_at.elapsed().as_secs_f64();
        read_at = Instant::now();
        let rate = |new: u64, old: u64| (new.saturating_sub(old) as f64 / seconds) as u64;
        let load = Load {
            processor: old_times
                .zip(new_times)
                .and_then(|(old, new)| busy(old, new)),
            memory: memory(&fs::read_to_string("/proc/meminfo")?),
            graphics: graphics(),
            received: rate(new_bytes.0, old_bytes.0),
            sent: rate(new_bytes.1, old_bytes.1),
        };
        (old_times, old_bytes) = (new_times, new_bytes);
        state.update(|system| system.load = Some(load));
    }
}

/// The idle time and the total time of the processor, from `/proc/stat`.
fn times(stat: &str) -> Option<(u64, u64)> {
    let line = stat.lines().find_map(|line| line.strip_prefix("cpu "))?;
    let fields: Vec<u64> = line
        .split_whitespace()
        // The last two fields are also in the first two.
        .take(8)
        .map_while(|field| field.parse().ok())
        .collect();
    let idle = fields.get(3)? + fields.get(4)?;
    Some((idle, fields.iter().sum()))
}

fn busy(old: (u64, u64), new: (u64, u64)) -> Option<u8> {
    let total = new.1.checked_sub(old.1).filter(|total| *total > 0)?;
    let idle = new.0.saturating_sub(old.0).min(total);
    Some(((total - idle) * 100 / total) as u8)
}

fn memory(info: &str) -> Option<u8> {
    let value = |name: &str| -> Option<u64> {
        let line = info.lines().find_map(|line| line.strip_prefix(name))?;
        line.split_whitespace().next()?.parse().ok()
    };
    let total = value("MemTotal:").filter(|total| *total > 0)?;
    let available = value("MemAvailable:")?.min(total);
    Some(((total - available) * 100 / total) as u8)
}

fn graphics() -> Option<u8> {
    let cards = fs::read_dir("/sys/class/drm").ok()?.flatten();
    cards
        .filter_map(|card| number(&card.path().join("device/gpu_busy_percent")))
        .max()
        .map(|percent| percent.min(100) as u8)
}

/// The received and the sent bytes of all network devices that are hardware.
fn network_bytes() -> (u64, u64) {
    let devices = fs::read_dir("/sys/class/net").into_iter().flatten();
    devices
        .flatten()
        .map(|device| device.path())
        .filter(|path| path.join("device").exists())
        .fold((0, 0), |(received, sent), path| {
            let bytes = |name| number(&path.join("statistics").join(name)).unwrap_or(0);
            (received + bytes("rx_bytes"), sent + bytes("tx_bytes"))
        })
}

fn number(path: &Path) -> Option<u64> {
    fs::read_to_string(path).ok()?.trim().parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_files_of_the_kernel() {
        let old = times("cpu  10 0 10 70 10 0 0 0 5 5\ncpu0 1 1").unwrap();
        let new = times("cpu  40 0 30 120 10 0 0 0 9 9\n").unwrap();
        assert_eq!(old, (80, 100));
        assert_eq!(busy(old, new), Some(50));
        assert_eq!(busy(new, new), None);
        let info = "MemTotal:       1000 kB\nMemFree: 1 kB\nMemAvailable:    250 kB\n";
        assert_eq!(memory(info), Some(75));
        assert_eq!(memory(""), None);
    }
}
