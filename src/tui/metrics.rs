//! CPU and RAM for the status bar: `/proc` on Linux, the Win32 system calls on
//! Windows.
//!
//! Not macOS yet. On a system with neither, the reads fail and the bar shows
//! nothing, which is honest; a crate such as `sysinfo` would cover macOS but
//! needs a newer compiler than the one this project declares, and costs a
//! platform matrix for two numbers. Machine-wide figures, not forge's own: a coding
//! agent's cost is mostly the programs it starts (`bash`, `npm test`).

// The `/proc` parsers are used only on Linux (they are still unit-tested everywhere).
#![cfg_attr(not(target_os = "linux"), allow(dead_code))]

#[cfg(target_os = "linux")]
use std::fs;

/// Cumulative jiffies from the first line of `/proc/stat`. One reading says
/// nothing: utilization is the change between two readings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CpuTimes {
    busy: u64,
    total: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ram {
    pub used_kb: u64,
    pub total_kb: u64,
}

/// What the status bar shows. A `None` is a figure that could not be read yet.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Reading {
    pub cpu_percent: Option<u8>,
    pub ram: Option<Ram>,
}

/// `cpu  user nice system idle iowait irq softirq steal guest guest_nice`.
/// `guest` time is already inside `user`, so only the first eight fields count.
pub fn parse_cpu(stat: &str) -> Option<CpuTimes> {
    let line = stat.lines().next()?;
    let mut fields = line.split_whitespace();
    if fields.next()? != "cpu" {
        return None;
    }
    let jiffies: Vec<u64> = fields
        .take(8)
        .map(|f| f.parse().ok())
        .collect::<Option<_>>()?;
    if jiffies.len() < 8 {
        return None;
    }
    let total: u64 = jiffies.iter().sum();
    // Waiting on disk is idle for the CPU.
    let idle = jiffies[3] + jiffies[4];
    Some(CpuTimes {
        busy: total - idle,
        total,
    })
}

/// None when no time passed between the readings (a percentage of nothing).
pub fn cpu_percent(before: CpuTimes, after: CpuTimes) -> Option<u8> {
    let total = after.total.checked_sub(before.total).filter(|t| *t > 0)?;
    let busy = after.busy.saturating_sub(before.busy);
    Some((busy * 100 / total).min(100) as u8)
}

/// "In use" is total minus *available*, not minus *free*: Linux spends free
/// memory on caches it gives back on demand, so free is always nearly zero.
pub fn parse_ram(meminfo: &str) -> Option<Ram> {
    let field = |name: &str| -> Option<u64> {
        meminfo
            .lines()
            .find_map(|line| line.strip_prefix(name)?.strip_prefix(':'))?
            .split_whitespace()
            .next()?
            .parse()
            .ok()
    };
    let total_kb = field("MemTotal")?;
    let available = field("MemAvailable")?;
    Some(Ram {
        used_kb: total_kb.saturating_sub(available),
        total_kb,
    })
}

/// "6.1/15.6G": gigabytes, one decimal, because the bar is a glance. The used
/// figure is padded to the width of the total, so it is the same length from
/// 0.0 to the total and the text beside it never moves.
pub fn format_ram(ram: Ram) -> String {
    let gb = |kb: u64| kb as f64 / 1024.0 / 1024.0;
    let total = format!("{:.1}", gb(ram.total_kb));
    format!("{:>w$.1}/{total}G", gb(ram.used_kb), w = total.len())
}

/// "  7%", " 42%", "100%": always four cells, so a one-digit reading does not
/// pull the figures next to it over. No reading is "  --".
pub fn format_cpu(percent: Option<u8>) -> String {
    match percent {
        Some(p) => format!("{:>4}", format!("{p}%")),
        None => "  --".to_owned(),
    }
}

/// How many CPU readings the footer's sparkline remembers.
pub const HISTORY: usize = 8;

/// One block per reading, eight heights for 0 to 100%. Oldest on the left.
pub fn sparkline(history: &[u8]) -> String {
    const BARS: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];
    history
        .iter()
        .map(|&p| BARS[(usize::from(p.min(100)) * 7 + 50) / 100])
        .collect()
}

/// Remembers the previous CPU reading, because a percentage needs two.
#[derive(Default)]
pub struct Sampler {
    last_cpu: Option<CpuTimes>,
}

impl Sampler {
    pub fn sample(&mut self) -> Reading {
        let cpu = read_cpu();
        let cpu_percent = match (self.last_cpu, cpu) {
            (Some(before), Some(after)) => cpu_percent(before, after),
            _ => None,
        };
        if cpu.is_some() {
            self.last_cpu = cpu;
        }
        Reading {
            cpu_percent,
            ram: read_ram(),
        }
    }
}

#[cfg(target_os = "linux")]
fn read_cpu() -> Option<CpuTimes> {
    parse_cpu(&fs::read_to_string("/proc/stat").ok()?)
}

#[cfg(target_os = "linux")]
fn read_ram() -> Option<Ram> {
    parse_ram(&fs::read_to_string("/proc/meminfo").ok()?)
}

/// Windows counts in 100 ns ticks since boot, per kind of time. Kernel time
/// *includes* idle time, so busy is user plus kernel minus idle.
#[cfg(windows)]
fn read_cpu() -> Option<CpuTimes> {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::Threading::GetSystemTimes;
    let (mut idle, mut kernel, mut user) = (
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
    );
    // SAFETY: three valid out-pointers to FILETIME values on this stack.
    if unsafe { GetSystemTimes(&mut idle, &mut kernel, &mut user) } == 0 {
        return None;
    }
    let ticks = |t: FILETIME| (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime);
    let total = ticks(kernel) + ticks(user);
    Some(CpuTimes {
        busy: total.saturating_sub(ticks(idle)),
        total,
    })
}

/// "In use" is total minus *available*, as on Linux: Windows also keeps cache
/// it gives back on demand.
#[cfg(windows)]
fn read_ram() -> Option<Ram> {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    // SAFETY: the struct is zeroed except for the size field the call requires.
    let mut status: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    status.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
    if unsafe { GlobalMemoryStatusEx(&mut status) } == 0 {
        return None;
    }
    Some(Ram {
        used_kb: status.ullTotalPhys.saturating_sub(status.ullAvailPhys) / 1024,
        total_kb: status.ullTotalPhys / 1024,
    })
}

/// Neither `/proc` nor Win32 (macOS): no figures.
#[cfg(not(any(target_os = "linux", windows)))]
fn read_cpu() -> Option<CpuTimes> {
    None
}

#[cfg(not(any(target_os = "linux", windows)))]
fn read_ram() -> Option<Ram> {
    None
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_sparkline_scales_zero_to_one_hundred_onto_eight_heights() {
        assert_eq!(sparkline(&[0, 50, 100]), "▁▅█");
        assert_eq!(sparkline(&[250]), "█", "over 100 is clamped");
        assert_eq!(sparkline(&[]), "");
    }

    use super::*;

    const STAT: &str = "cpu  100 0 50 800 50 0 0 0 0 0\ncpu0 1 2 3 4 5 6 7 8 9 10\n";

    #[test]
    fn busy_time_excludes_idle_and_iowait() {
        let t = parse_cpu(STAT).unwrap();
        assert_eq!((t.busy, t.total), (150, 1000));
    }

    #[test]
    fn utilization_is_the_change_between_two_readings() {
        let before = parse_cpu(STAT).unwrap();
        // 100 more jiffies pass, 25 of them busy.
        let after = parse_cpu("cpu  120 0 55 875 50 0 0 0 0 0\n").unwrap();
        assert_eq!(cpu_percent(before, after), Some(25));
    }

    #[test]
    fn no_elapsed_time_is_no_figure_not_a_division_by_zero() {
        let t = parse_cpu(STAT).unwrap();
        assert_eq!(cpu_percent(t, t), None);
    }

    #[test]
    fn a_per_core_line_is_not_the_total() {
        assert_eq!(parse_cpu("cpu0 1 2 3 4 5 6 7 8\n"), None);
        assert_eq!(parse_cpu("cpu  1 2 3\n"), None);
        assert_eq!(parse_cpu(""), None);
    }

    #[test]
    fn cpu_and_ram_keep_one_width_from_the_smallest_reading_to_the_largest() {
        let widths: Vec<usize> = [Some(0), Some(7), Some(42), Some(100), None]
            .into_iter()
            .map(|p| format_cpu(p).chars().count())
            .collect();
        assert!(widths.iter().all(|w| *w == 4), "{widths:?}");
        assert_eq!(format_cpu(Some(7)), "  7%");
        let at = |used_gb: f64| {
            format_ram(Ram {
                used_kb: (used_gb * 1024.0 * 1024.0) as u64,
                total_kb: (15.3 * 1024.0 * 1024.0) as u64,
            })
        };
        assert_eq!(at(9.9).len(), at(10.1).len(), "{} {}", at(9.9), at(10.1));
    }

    #[test]
    fn ram_in_use_is_total_minus_available() {
        let meminfo = "MemTotal:       16000000 kB\nMemFree:          100000 kB\nMemAvailable:   10000000 kB\n";
        let ram = parse_ram(meminfo).unwrap();
        assert_eq!(
            ram,
            Ram {
                used_kb: 6_000_000,
                total_kb: 16_000_000
            }
        );
        assert_eq!(format_ram(ram), " 5.7/15.3G");
    }

    /// The fixtures above are what I believe `/proc` looks like; this is the
    /// system's own answer (`/proc` on Linux, the Win32 calls on Windows).
    #[cfg(any(target_os = "linux", windows))]
    #[test]
    fn the_real_system_readings_are_sane() {
        let mut sampler = Sampler::default();
        assert_eq!(
            sampler.sample().cpu_percent,
            None,
            "one reading is not a rate"
        );
        std::thread::sleep(std::time::Duration::from_millis(200));
        let reading = sampler.sample();
        let ram = reading.ram.expect("a RAM reading");
        assert!(ram.total_kb > 0 && ram.used_kb <= ram.total_kb);
        assert!(reading.cpu_percent.expect("a CPU reading") <= 100);
        println!("real: {reading:?}");
    }

    #[test]
    fn a_name_that_only_starts_the_same_is_not_the_field() {
        // "MemTotalExtra" must not satisfy "MemTotal".
        assert_eq!(parse_ram("MemTotalExtra: 1 kB\nMemAvailable: 1 kB\n"), None);
    }
}
