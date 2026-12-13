// SPDX-FileCopyrightText: 2026 DING Station Display contributors
// SPDX-License-Identifier: LGPL-3.0-only

//! Host load for the diagnostics, read from `/proc` and `/sys`.
//!
//! Inside a container these files describe the whole host, which is what the
//! diagnostics should show. Every value is optional: a missing file (another
//! OS, no thermal sensor) only leaves that line empty.

use serde::Serialize;
use std::{fs, path::Path};

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct System {
    /// Load average over 1, 5 and 15 minutes.
    pub load: Option<[f64; 3]>,
    pub cpus: usize,
    pub memory_total_kb: Option<u64>,
    pub memory_available_kb: Option<u64>,
    pub uptime_seconds: Option<u64>,
    /// SoC temperature, e.g. of the Raspberry Pi.
    pub temperature_celsius: Option<f64>,
    /// Size and free space of the filesystem holding the data volume.
    pub disk_total_bytes: Option<u64>,
    pub disk_free_bytes: Option<u64>,
    /// Resident memory of the web service itself.
    pub process_memory_kb: Option<u64>,
}

impl System {
    pub fn read(data: &Path) -> Self {
        let text = |path: &str| fs::read_to_string(path).ok();
        let memory = text("/proc/meminfo").map(|text| meminfo(&text));
        let disk = rustix::fs::statvfs(data).ok().map(|stats| {
            (
                stats.f_blocks * stats.f_frsize,
                stats.f_bavail * stats.f_frsize,
            )
        });
        Self {
            load: text("/proc/loadavg").and_then(|text| loadavg(&text)),
            cpus: std::thread::available_parallelism().map_or(1, usize::from),
            memory_total_kb: memory.and_then(|memory| memory.0),
            memory_available_kb: memory.and_then(|memory| memory.1),
            uptime_seconds: text("/proc/uptime").and_then(|text| uptime(&text)),
            temperature_celsius: text("/sys/class/thermal/thermal_zone0/temp")
                .and_then(|text| temperature(&text)),
            disk_total_bytes: disk.map(|disk| disk.0),
            disk_free_bytes: disk.map(|disk| disk.1),
            process_memory_kb: text("/proc/self/status").and_then(|text| resident(&text)),
        }
    }

    pub fn memory_used_percent(&self) -> Option<f64> {
        let (total, available) = (self.memory_total_kb?, self.memory_available_kb?);
        (total > 0).then(|| 100.0 * total.saturating_sub(available) as f64 / total as f64)
    }

    pub fn disk_used_percent(&self) -> Option<f64> {
        let (total, free) = (self.disk_total_bytes?, self.disk_free_bytes?);
        (total > 0).then(|| 100.0 * total.saturating_sub(free) as f64 / total as f64)
    }
}

fn loadavg(text: &str) -> Option<[f64; 3]> {
    let mut fields = text.split_whitespace().map(str::parse::<f64>);
    Some([
        fields.next()?.ok()?,
        fields.next()?.ok()?,
        fields.next()?.ok()?,
    ])
}

/// `MemTotal` and `MemAvailable` in kB.
fn meminfo(text: &str) -> (Option<u64>, Option<u64>) {
    let field = |name: &str| {
        text.lines()
            .find_map(|line| line.strip_prefix(name)?.strip_prefix(':'))
            .and_then(|value| value.split_whitespace().next()?.parse().ok())
    };
    (field("MemTotal"), field("MemAvailable"))
}

fn uptime(text: &str) -> Option<u64> {
    text.split_whitespace()
        .next()?
        .parse::<f64>()
        .ok()
        .map(|seconds| seconds as u64)
}

/// Thermal zones report millidegrees Celsius.
fn temperature(text: &str) -> Option<f64> {
    text.trim()
        .parse::<f64>()
        .ok()
        .map(|milli| milli / 1000.0)
        .filter(|celsius| (-40.0..=150.0).contains(celsius))
}

fn resident(text: &str) -> Option<u64> {
    text.lines()
        .find_map(|line| line.strip_prefix("VmRSS:"))
        .and_then(|value| value.split_whitespace().next()?.parse().ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_proc_and_sys_files() {
        assert_eq!(
            loadavg("0.52 0.38 0.31 2/415 12345\n"),
            Some([0.52, 0.38, 0.31])
        );
        assert_eq!(loadavg("garbage"), None);
        let meminfo_text = "MemTotal:        3884188 kB\nMemFree:          212000 kB\nMemAvailable:    2911564 kB\n";
        assert_eq!(meminfo(meminfo_text), (Some(3_884_188), Some(2_911_564)));
        assert_eq!(meminfo("MemTotalX: 5 kB"), (None, None));
        assert_eq!(uptime("86465.27 340000.12\n"), Some(86_465));
        assert_eq!(temperature("48312\n"), Some(48.312));
        assert_eq!(
            temperature("999999"),
            None,
            "implausible sensor values are dropped"
        );
        assert_eq!(resident("Name:\tweb\nVmRSS:\t   9876 kB\n"), Some(9_876));
    }

    #[test]
    fn percentages_need_both_values() {
        let system = System {
            memory_total_kb: Some(1000),
            memory_available_kb: Some(250),
            disk_total_bytes: Some(200),
            disk_free_bytes: Some(50),
            ..System::default()
        };
        assert_eq!(system.memory_used_percent(), Some(75.0));
        assert_eq!(system.disk_used_percent(), Some(75.0));
        assert_eq!(System::default().memory_used_percent(), None);
    }

    #[test]
    fn reads_the_running_system() {
        let system = System::read(&std::env::temp_dir());
        assert!(system.cpus >= 1);
        assert!(system.disk_total_bytes.unwrap() >= system.disk_free_bytes.unwrap());
        if cfg!(target_os = "linux") {
            assert!(system.load.is_some() && system.memory_total_kb.is_some());
            assert!(system.process_memory_kb.unwrap() > 0);
        }
    }
}
