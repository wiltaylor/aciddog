//! Hardware probing for model targets. One composite shell command gathers
//! arch, RAM, CPU, GPUs, device-tree model and disk in a single remote
//! round-trip; the parser is tolerant of PTY echo and CRLF noise.

use std::time::Duration;

use anyhow::{Context, Result, bail};
use chrono::Utc;

use crate::config::TargetConfig;
use crate::exec::HostExec;
use crate::model::{Arch, GpuInfo, HardwareInfo};

const PROBE_TIMEOUT: Duration = Duration::from_secs(60);

/// GPU / device-tree names that imply a unified-memory platform
/// (NVIDIA Grace family: DGX Spark GB10, GB200, GH200).
const UNIFIED_NAMES: &[&str] = &["gb10", "gb200", "gh200", "grace", "dgx spark"];

pub fn probe_command(model_dir: &str) -> String {
    let dir = crate::exec::shell_quote(model_dir);
    [
        "echo @@ARCH; uname -m".to_string(),
        "echo @@RAM; grep MemTotal /proc/meminfo".to_string(),
        "echo @@CPU; nproc; grep -m1 'model name' /proc/cpuinfo 2>/dev/null || lscpu 2>/dev/null | grep -m1 'Model name' || true".to_string(),
        "echo @@GPU; nvidia-smi --query-gpu=index,name,memory.total --format=csv,noheader,nounits 2>/dev/null || echo none".to_string(),
        "echo @@DTM; cat /proc/device-tree/model 2>/dev/null; echo".to_string(),
        format!("echo @@DISK; (df -Pk {dir} 2>/dev/null || df -Pk /) | tail -1"),
        "echo @@END".to_string(),
    ]
    .join("; ")
}

pub fn probe(exec: &dyn HostExec, target: &TargetConfig) -> Result<HardwareInfo> {
    let command = probe_command(&target.model_dir);
    let out = exec.run(&["sh".into(), "-c".into(), command], None, PROBE_TIMEOUT)?;
    let merged = format!("{}\n{}", out.stdout, out.stderr);
    if !out.ok() {
        bail!("probe failed (exit {}): {}", out.exit, merged.trim())
    }
    parse_probe_output(&merged, target.unified_memory)
}

/// Section marker lines. A marker only counts when it is the entire trimmed
/// line, so the PTY echo of the probe command itself never matches.
fn sections(output: &str) -> std::collections::HashMap<&'static str, Vec<String>> {
    const MARKERS: &[&str] = &[
        "@@ARCH", "@@RAM", "@@CPU", "@@GPU", "@@DTM", "@@DISK", "@@END",
    ];
    let mut map: std::collections::HashMap<&'static str, Vec<String>> =
        std::collections::HashMap::new();
    let mut current: Option<&'static str> = None;
    for raw in output.lines() {
        let line = raw.trim_end_matches('\r').trim();
        if let Some(marker) = MARKERS.iter().find(|m| **m == line) {
            current = if *marker == "@@END" {
                None
            } else {
                Some(marker)
            };
            continue;
        }
        if let Some(section) = current
            && !line.is_empty()
        {
            map.entry(section).or_default().push(line.to_string());
        }
    }
    map
}

pub fn parse_probe_output(output: &str, unified_override: Option<bool>) -> Result<HardwareInfo> {
    let map = sections(output);
    let first = |k: &str| -> Option<&String> { map.get(k).and_then(|v| v.first()) };

    let arch_line = first("@@ARCH").context("probe output has no @@ARCH section")?;
    let arch = Arch::parse(arch_line).with_context(|| {
        format!("unsupported architecture {arch_line:?} (need x86_64 or aarch64)")
    })?;

    // "MemTotal:       131072000 kB"
    let ram_mb = first("@@RAM")
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|n| n.parse::<u64>().ok())
        .map(|kb| kb / 1024)
        .context("probe output has no parsable MemTotal")?;

    let cpu_lines = map.get("@@CPU").cloned().unwrap_or_default();
    let cpus = cpu_lines
        .first()
        .and_then(|l| l.trim().parse::<u32>().ok())
        .unwrap_or(0);
    let cpu_model = cpu_lines.get(1).map(|l| {
        l.split(':')
            .nth(1)
            .map(|s| s.trim().to_string())
            .unwrap_or_else(|| l.trim().to_string())
    });

    // "0, NVIDIA GB10, 122880" per GPU, or a single "none".
    let mut gpus = Vec::new();
    for line in map.get("@@GPU").into_iter().flatten() {
        if line.eq_ignore_ascii_case("none") {
            continue;
        }
        let parts: Vec<&str> = line.split(',').map(str::trim).collect();
        if parts.len() < 3 {
            continue;
        }
        let Some(index) = parts[0].parse::<u32>().ok() else {
            continue;
        };
        gpus.push(GpuInfo {
            index,
            name: parts[1].to_string(),
            // "[N/A]" and friends on some unified platforms → 0.
            vram_mb: parts[2].parse::<u64>().unwrap_or(0),
        });
    }

    let device_tree = first("@@DTM").cloned().unwrap_or_default();

    // "/dev/nvme0n1p2  999320000  100 899220000  1% /"
    let disk = first("@@DISK")
        .map(|l| l.split_whitespace().collect::<Vec<_>>())
        .unwrap_or_default();
    let disk_total_mb = disk
        .get(1)
        .and_then(|n| n.parse::<u64>().ok())
        .map(|kb| kb / 1024)
        .unwrap_or(0);
    let disk_free_mb = disk
        .get(3)
        .and_then(|n| n.parse::<u64>().ok())
        .map(|kb| kb / 1024)
        .unwrap_or(0);

    let unified_memory = unified_override.unwrap_or_else(|| {
        let named = gpus
            .iter()
            .map(|g| g.name.to_lowercase())
            .chain(std::iter::once(device_tree.to_lowercase()))
            .any(|name| UNIFIED_NAMES.iter().any(|u| name.contains(u)));
        if named {
            return true;
        }
        // Grace-class platforms report the shared LPDDR pool as GPU memory:
        // aarch64 + a GPU whose "VRAM" is within 15% of system RAM.
        arch == Arch::Aarch64
            && gpus.iter().any(|g| {
                g.vram_mb > 0 && (g.vram_mb.abs_diff(ram_mb) as f64) / (ram_mb as f64) < 0.15
            })
    });

    Ok(HardwareInfo {
        arch,
        cpu_model,
        cpus,
        ram_mb,
        gpus,
        unified_memory,
        disk_total_mb,
        disk_free_mb,
        probed_at: Utc::now().to_rfc3339(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn x86_with_discrete_gpus() {
        let out = "\
@@ARCH\nx86_64\n@@RAM\nMemTotal:       131072000 kB\n@@CPU\n32\nmodel name\t: AMD Ryzen 9 7950X\n\
@@GPU\n0, NVIDIA GeForce RTX 4090, 24564\n1, NVIDIA GeForce RTX 4090, 24564\n@@DTM\n\
@@DISK\n/dev/nvme0n1p2 1999320000 100 1899220000 1% /\n@@END\n";
        let hw = parse_probe_output(out, None).unwrap();
        assert_eq!(hw.arch, Arch::X86_64);
        assert_eq!(hw.cpus, 32);
        assert_eq!(hw.cpu_model.as_deref(), Some("AMD Ryzen 9 7950X"));
        assert_eq!(hw.ram_mb, 128000);
        assert_eq!(hw.gpus.len(), 2);
        assert_eq!(hw.gpus[0].vram_mb, 24564);
        assert!(!hw.unified_memory);
        assert_eq!(hw.disk_total_mb, 1952460);
        assert_eq!(hw.disk_free_mb, 1854707);
    }

    #[test]
    fn dgx_spark_is_unified_by_name() {
        let out = "\
@@ARCH\naarch64\n@@RAM\nMemTotal:       125829120 kB\n@@CPU\n20\nModel name: Cortex-X925\n\
@@GPU\n0, NVIDIA GB10, 122880\n@@DTM\nNVIDIA DGX Spark\n\
@@DISK\n/dev/nvme0n1p2 3999320000 100 3899220000 1% /\n@@END\n";
        let hw = parse_probe_output(out, None).unwrap();
        assert_eq!(hw.arch, Arch::Aarch64);
        assert!(hw.unified_memory);
        assert_eq!(hw.gpus[0].name, "NVIDIA GB10");
    }

    #[test]
    fn aarch64_without_gpu_is_not_unified_and_not_an_error() {
        let out = "@@ARCH\naarch64\n@@RAM\nMemTotal: 16384000 kB\n@@CPU\n8\n@@GPU\nnone\n@@DTM\nRaspberry Pi 5\n@@DISK\n/dev/sda1 100000 1 99999 1% /\n@@END\n";
        let hw = parse_probe_output(out, None).unwrap();
        assert!(hw.gpus.is_empty());
        assert!(!hw.unified_memory);
        assert_eq!(hw.cpu_model, None);
    }

    #[test]
    fn vram_close_to_ram_heuristic_marks_unified() {
        let out = "@@ARCH\naarch64\n@@RAM\nMemTotal: 125829120 kB\n@@CPU\n20\n@@GPU\n0, NVIDIA Graphics Device, 120000\n@@DTM\n@@DISK\n/dev/sda1 100000 1 99999 1% /\n@@END\n";
        let hw = parse_probe_output(out, None).unwrap();
        assert!(hw.unified_memory);
        // The same GPU on x86_64 is treated as discrete.
        let out_x86 = out.replace("aarch64", "x86_64");
        assert!(!parse_probe_output(&out_x86, None).unwrap().unified_memory);
    }

    #[test]
    fn wcl_override_wins() {
        let out = "@@ARCH\naarch64\n@@RAM\nMemTotal: 125829120 kB\n@@CPU\n20\n@@GPU\n0, NVIDIA GB10, 122880\n@@DTM\n@@DISK\n/dev/sda1 100000 1 99999 1% /\n@@END\n";
        assert!(!parse_probe_output(out, Some(false)).unwrap().unified_memory);
        let none = "@@ARCH\nx86_64\n@@RAM\nMemTotal: 1024 kB\n@@CPU\n1\n@@GPU\nnone\n@@DTM\n@@DISK\n/dev/sda1 1 1 1 1% /\n@@END\n";
        assert!(parse_probe_output(none, Some(true)).unwrap().unified_memory);
    }

    #[test]
    fn tolerates_crlf_and_pty_echo_of_the_command() {
        // A PTY echoes the typed command (which contains the markers inline)
        // and terminates lines with CRLF; neither may confuse the parser.
        let echoed = probe_command("/models");
        let out = format!(
            "$ {echoed}\r\n@@ARCH\r\nx86_64\r\n@@RAM\r\nMemTotal: 2048000 kB\r\n@@CPU\r\n4\r\n@@GPU\r\nnone\r\n@@DTM\r\n@@DISK\r\n/dev/sda1 100000 1 99999 1% /\r\n@@END\r\n"
        );
        let hw = parse_probe_output(&out, None).unwrap();
        assert_eq!(hw.arch, Arch::X86_64);
        assert_eq!(hw.ram_mb, 2000);
        assert_eq!(hw.cpus, 4);
    }

    #[test]
    fn unsupported_arch_errors() {
        let out = "@@ARCH\nriscv64\n@@RAM\nMemTotal: 1024 kB\n@@END\n";
        assert!(parse_probe_output(out, None).is_err());
    }
}
