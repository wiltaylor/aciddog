//! Machine resource usage for the dashboard's Resources card: CPU, memory and
//! one row per filesystem, read straight out of `/proc` and `/sys/fs/cgroup`.
//!
//! Four things make these numbers wrong if they are not handled, and all four
//! are load-bearing here rather than incidental:
//!
//! 1. **A CPU percentage is a delta.** Both `/proc/stat` and cgroup `cpu.stat`
//!    are monotonic counters, so there is no instantaneous number to read. One
//!    request cannot produce a percentage without sleeping in the handler, so
//!    the predecessor sample is cached in [`CpuTracker`] (which lives in
//!    `AppState`) and the delta is taken against wall time. The first request
//!    after boot reports CPU as *unavailable* rather than 0% — 0% is
//!    indistinguishable from a genuinely idle machine.
//! 2. **There may be no cgroup denominator.** `memory.max` and `cpu.max` read
//!    `max` on an unlimited deployment (this one), so "% of limit" divides by
//!    nothing. Both paths are implemented: limit set → the cgroup's own usage
//!    over the limit; limit absent → the host's figures.
//! 3. **`memory.current` and `MemAvailable` answer different questions.**
//!    `memory.current` counts reclaimable page cache and `MemAvailable`
//!    correctly discounts it — on this machine that is ~14% against ~7%.
//!    Neither is a bug, so the basis is *chosen* and *published*: the
//!    [`ResourceScope`] rides on the wire and is rendered in the card label.
//!    Mixing the two (`memory.current / MemTotal`) is the plausible wrong
//!    answer this module exists to avoid.
//! 4. **Mount points are not filesystems.** `/`, `/home/overseer` and
//!    `/var/lib/docker` are one filesystem here; summing them triple-counts
//!    1.5 TiB. See [`RawDisk::fingerprint`] for why deduping on the device id
//!    does *not* fix that and what is used instead.
//!
//! Nothing in here returns an error to the caller. `GET /api/overview` answers
//! 200 with `{"available": false}` when the task daemon is down because the
//! dashboard has to render when its data sources are missing; the same contract
//! holds for every metric here. An absent `/proc` (a non-Linux dev host), a
//! locked-down container or cgroup v1 degrades to one unavailable metric — it
//! never 500s the route and never blanks the Agents and Tasks cards.

use std::ffi::CString;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::Serialize;

/// Which basis a percentage is measured against.
///
/// On the wire and in the card label on purpose: the host and cgroup views of
/// the same machine differ by ~3x when there are no limits, so a silently
/// chosen basis reads plausible and wrong.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ResourceScope {
    /// The whole machine: `/proc/stat`, `/proc/meminfo`.
    Host,
    /// This cgroup against its own limit: `cpu.stat`, `memory.current`.
    Container,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct CpuUsage {
    pub used_pct: f64,
    /// Whole CPUs the percentage is measured against: the host's core count,
    /// or the cgroup quota. Fractional because `cpu.max = 150000 100000` is a
    /// legal 1.5-CPU quota and rounding it would mislabel the card.
    pub cores: f64,
    pub scope: ResourceScope,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct MemUsage {
    pub used_bytes: u64,
    pub total_bytes: u64,
    pub used_pct: f64,
    pub scope: ResourceScope,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DiskUsage {
    /// The mount a user recognises this filesystem by — see [`dedupe_disks`]
    /// for how it is picked out of the mounts that collapsed into this row.
    pub label: String,
    /// The mount point `statvfs` was actually called on. Equal to `label`
    /// today; kept separate because the label is a choice and this is a fact.
    pub mount: String,
    pub fstype: String,
    pub used_bytes: u64,
    pub total_bytes: u64,
    pub used_pct: f64,
}

/// The Resources block of `GET /api/overview`. Always present; each metric is
/// independently absent, with its reason in `unavailable`.
#[derive(Debug, Default, Serialize)]
pub struct OverviewResources {
    pub cpu: Option<CpuUsage>,
    pub memory: Option<MemUsage>,
    /// Empty = unavailable. One row per distinct filesystem, never per mount.
    pub disks: Vec<DiskUsage>,
    /// Per-metric reasons, for the card's inline hint. Empty when everything
    /// read cleanly.
    pub unavailable: Vec<String>,
}

// --- the cached CPU predecessor ----------------------------------------------

/// Past this and the delta is no longer what the card claims to show. The
/// dashboard is mount-gated, so a long gap between polls is normal rather than
/// exceptional — a window averaged over an hour is stale, not wrong, but it is
/// not "CPU usage now".
const STALE_AFTER: Duration = Duration::from_secs(600);

/// Below this the delta is noise: several browsers polling one bridge produce
/// sub-100ms windows, and a jiffy counter barely moves in one.
const MIN_WINDOW: Duration = Duration::from_secs(1);

/// One CPU reading. Both variants are monotonic counters — the number the card
/// shows is always the delta between two of these over a known window.
#[derive(Debug, Clone, Copy, PartialEq)]
enum CpuSample {
    /// Host jiffies from the aggregate `/proc/stat` line.
    Host { busy: u64, total: u64 },
    /// cgroup `cpu.stat usage_usec`, plus the quota it is measured against.
    Container { usage_usec: u64, quota_cpus: f64 },
}

#[derive(Debug, Default)]
struct TrackerState {
    /// The previous reading and when it was taken.
    prev: Option<(CpuSample, Instant)>,
    /// The last percentage actually computed, replayed for polls that land
    /// inside [`MIN_WINDOW`] of each other.
    last_pct: Option<f64>,
}

/// The cached predecessor CPU sample, held in `AppState`.
///
/// It is state rather than a second read inside the handler because the only
/// alternatives are sleeping in the handler (which blocks the response) or
/// running a background sampler (which would poll `/proc/stat` for users
/// sitting in a workspace, breaking the mount-gated discipline the dashboard
/// is built on).
#[derive(Clone, Default)]
pub struct CpuTracker(Arc<Mutex<TrackerState>>);

impl std::fmt::Debug for CpuTracker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("CpuTracker")
    }
}

impl CpuTracker {
    /// Fold a fresh reading in and return the percentage to report, or the
    /// reason there is none. `now` is a parameter so the staleness and
    /// re-baseline rules are testable without sleeping.
    fn fold(&self, next: CpuSample, now: Instant) -> Result<f64, &'static str> {
        // A poisoned lock must not take the overview down with it: the critical
        // section is arithmetic, so whatever is behind it is intact.
        let mut state = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some((prev, at)) = state.prev else {
            state.prev = Some((next, now));
            return Err("no sample to compare against yet");
        };
        let window = now.saturating_duration_since(at);
        if window >= STALE_AFTER {
            // Re-baseline instead of averaging across the gap. The card shows
            // "—" for one refresh and resolves on the next.
            state.prev = Some((next, now));
            state.last_pct = None;
            return Err("re-baselining after a gap in polling");
        }
        if window < MIN_WINDOW {
            // Deliberately do NOT advance the baseline here: doing so would
            // keep every window sub-second and never produce a number at all.
            return state.last_pct.ok_or("no sample to compare against yet");
        }
        let pct = sample_delta_pct(prev, next, window);
        state.prev = Some((next, now));
        state.last_pct = pct;
        pct.ok_or("the CPU counters did not advance")
    }
}

/// The percentage between two readings.
///
/// `None` when the counters did not advance or went backwards — a reboot, a
/// counter wrap, or a limit appearing under us, none of which is a percentage.
fn sample_delta_pct(prev: CpuSample, next: CpuSample, window: Duration) -> Option<f64> {
    match (prev, next) {
        (
            CpuSample::Host {
                busy: was_busy,
                total: was_total,
            },
            CpuSample::Host { busy, total },
        ) => {
            let d_total = total.checked_sub(was_total)?;
            let d_busy = busy.checked_sub(was_busy)?;
            if d_total == 0 {
                return None;
            }
            clamp_pct(d_busy as f64 * 100.0 / d_total as f64)
        }
        (
            CpuSample::Container {
                usage_usec: was_usec,
                ..
            },
            // The *current* quota is the denominator: a resize takes effect now.
            CpuSample::Container {
                usage_usec,
                quota_cpus,
            },
        ) => {
            let d_usec = usage_usec.checked_sub(was_usec)?;
            let capacity = window.as_micros() as f64 * quota_cpus;
            if capacity <= 0.0 {
                return None;
            }
            clamp_pct(d_usec as f64 * 100.0 / capacity)
        }
        // A limit appeared or disappeared between the two reads, so they are
        // not comparable. This one becomes the new baseline.
        _ => None,
    }
}

/// Clamp to 0–100 and round to one decimal.
///
/// `None` for anything non-finite: `serde_json` refuses to serialise NaN, so an
/// unguarded division would fail the whole `/api/overview` response — the exact
/// failure this module is supposed to make impossible.
fn clamp_pct(value: f64) -> Option<f64> {
    if !value.is_finite() {
        return None;
    }
    Some((value.clamp(0.0, 100.0) * 10.0).round() / 10.0)
}

// --- pure parsers -------------------------------------------------------------

/// The aggregate `cpu` line of `/proc/stat`, plus the number of `cpuN` lines.
///
/// `busy = total - (idle + iowait)`. Only the first eight fields are summed:
/// `guest`/`guest_nice` are already counted inside `user`/`nice`, so adding
/// them would inflate the denominator and understate load.
fn parse_proc_stat(text: &str) -> Option<(CpuSample, u32)> {
    let mut aggregate = None;
    let mut cores = 0u32;
    for line in text.lines() {
        let mut fields = line.split_ascii_whitespace();
        let Some(label) = fields.next() else { continue };
        if label == "cpu" {
            let values: Vec<u64> = fields.take(8).map(|f| f.parse().unwrap_or(0)).collect();
            // user nice system idle iowait … — anything shorter is not a cpu line.
            if values.len() < 5 {
                return None;
            }
            let total: u64 = values.iter().sum();
            let idle = values[3] + values[4];
            aggregate = Some(CpuSample::Host {
                busy: total.saturating_sub(idle),
                total,
            });
        } else if label
            .strip_prefix("cpu")
            .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
        {
            cores += 1;
        }
    }
    Some((aggregate?, cores))
}

/// `MemTotal` and `MemAvailable` from `/proc/meminfo`, in bytes.
///
/// `MemAvailable`, not `MemFree`: it is the kernel's own estimate of what a new
/// allocation can have, so it discounts reclaimable page cache. `MemTotal -
/// MemAvailable` is therefore the host's view of "in use" — the figure the
/// machine itself would quote.
fn parse_meminfo(text: &str) -> Option<(u64, u64)> {
    let mut total = None;
    let mut available = None;
    for line in text.lines() {
        let Some((key, rest)) = line.split_once(':') else {
            continue;
        };
        let kb = rest
            .split_ascii_whitespace()
            .next()
            .and_then(|v| v.parse::<u64>().ok());
        match key {
            "MemTotal" => total = kb,
            "MemAvailable" => available = kb,
            _ => {}
        }
    }
    let total = total?.checked_mul(1024)?;
    let available = available?.checked_mul(1024)?;
    // Available can exceed total on a nonsense file; used must not go negative.
    Some((total, available.min(total)))
}

/// A cgroup v2 limit file (`memory.max`): the limit in bytes, or `None` for the
/// literal `max` — no limit, so no denominator, so the host figures are the
/// only coherent basis.
fn parse_memory_max(text: &str) -> Option<u64> {
    match text.trim() {
        "max" => None,
        value => value.parse().ok().filter(|bytes| *bytes > 0),
    }
}

/// `cpu.max` is `<quota|max> <period>`; the quota expressed in whole CPUs.
///
/// A malformed file reads the same as `max` (no quota). Both mean "there is no
/// container denominator", and falling back to the host is the safe answer.
fn parse_cpu_max(text: &str) -> Option<f64> {
    let mut fields = text.split_ascii_whitespace();
    let quota: u64 = match fields.next()? {
        "max" => return None,
        quota => quota.parse().ok()?,
    };
    let period: u64 = fields
        .next()
        .and_then(|p| p.parse().ok())
        .unwrap_or(100_000);
    if quota == 0 || period == 0 {
        return None;
    }
    Some(quota as f64 / period as f64)
}

/// A `key value` line out of a cgroup stat file (`cpu.stat`, `memory.stat`).
fn parse_cgroup_stat(text: &str, key: &str) -> Option<u64> {
    text.lines()
        .filter_map(|line| line.split_once(' '))
        .find(|(name, _)| *name == key)
        .and_then(|(_, value)| value.trim().parse().ok())
}

/// A single mount: where it is and what kind of filesystem it is.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Mount {
    point: String,
    fstype: String,
}

/// Filesystems with no bytes of their own to report.
///
/// `overlay` is deliberately **absent** — it is `/` in this container, and it
/// reports the `statvfs` of the filesystem its upperdir lives on, which is a
/// real number. `fuse.*` is absent too: a fuse mount can be a real filesystem,
/// and the ones that are not (`fuse.portal` here) fail `statvfs` and drop out
/// on their own rather than needing a rule.
const PSEUDO_FSTYPES: &[&str] = &[
    "autofs",
    "binfmt_misc",
    "bpf",
    "cgroup",
    "cgroup2",
    "configfs",
    "debugfs",
    "devpts",
    "devtmpfs",
    "efivarfs",
    "fusectl",
    "hugetlbfs",
    "mqueue",
    "nsfs",
    "proc",
    "pstore",
    "ramfs",
    "securityfs",
    "selinuxfs",
    "shm",
    "sysfs",
    "tmpfs",
    "tracefs",
];

/// Parse `/proc/self/mountinfo`, dropping pseudo filesystems.
///
/// Format: `id parent major:minor root point options… - fstype source super`.
/// The tail is located by the ` - ` separator rather than by field index,
/// because the optional fields before it (`shared:`, `master:`) vary in number.
fn parse_mountinfo(text: &str) -> Vec<Mount> {
    let mut mounts = Vec::new();
    for line in text.lines() {
        let Some((head, tail)) = line.split_once(" - ") else {
            continue;
        };
        let point = head.split_ascii_whitespace().nth(4).map(unescape_octal);
        let fstype = tail.split_ascii_whitespace().next();
        let (Some(point), Some(fstype)) = (point, fstype) else {
            continue;
        };
        if PSEUDO_FSTYPES.contains(&fstype) {
            continue;
        }
        mounts.push(Mount {
            point,
            fstype: fstype.to_owned(),
        });
    }
    mounts
}

/// mountinfo escapes space, tab, newline and backslash as `\0NN` octal, which
/// is also why splitting the line on whitespace is safe.
fn unescape_octal(field: &str) -> String {
    let mut out = String::with_capacity(field.len());
    let mut chars = field.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        let digits: String = chars.clone().take(3).collect();
        match u8::from_str_radix(&digits, 8) {
            Ok(byte) if digits.len() == 3 => {
                out.push(char::from(byte));
                chars.nth(2);
            }
            // Not an escape after all — a literal backslash in a mount path.
            _ => out.push(c),
        }
    }
    out
}

// --- disks --------------------------------------------------------------------

/// One mount's figures as `statvfs` reports them, before duplicates collapse.
#[derive(Debug, Clone, PartialEq, Eq)]
struct RawDisk {
    point: String,
    fstype: String,
    /// `(f_blocks, f_frsize, f_files)` — the identity two mounts of one
    /// filesystem agree on.
    ///
    /// Deduping on the **device id** does not work: `/` is an overlay with a
    /// device id of its own, whose upperdir happens to live on the same btrfs
    /// as `/home/overseer`. A device-id dedupe therefore still emits `/` as a
    /// second full-size row — the same double-count, 2x instead of 3x. overlay
    /// *does* report the underlying filesystem's `statvfs`, so this fingerprint
    /// collapses the pair. (Two genuinely distinct filesystems with identical
    /// total blocks *and* identical inode counts collapse too. Accepted: it is
    /// a dashboard, and the failure is a missing row rather than a wrong
    /// number.)
    fingerprint: (u64, u64, u64),
    total_bytes: u64,
    used_bytes: u64,
}

/// Collapse mounts that are the same filesystem, and pick each row's label.
///
/// Label preference: the workspaces dir (the named volume where everything
/// persistent lives), then `/`, then the shortest mount path. Without a
/// preference the row is named after whichever mount came first in the file,
/// which on this machine is the bind-mounted *file* `/usr/bin/docker-init` —
/// not a label to put on a user-facing card. Rows come out sorted by label so
/// the card does not reshuffle between refreshes.
fn dedupe_disks(raw: Vec<RawDisk>, workspaces_dir: &Path) -> Vec<DiskUsage> {
    let mut groups: Vec<(u64, u64, u64)> = Vec::new();
    let mut members: Vec<Vec<RawDisk>> = Vec::new();
    for disk in raw {
        match groups.iter().position(|f| *f == disk.fingerprint) {
            Some(i) => members[i].push(disk),
            None => {
                groups.push(disk.fingerprint);
                members.push(vec![disk]);
            }
        }
    }
    let mut rows: Vec<DiskUsage> = members
        .into_iter()
        .filter_map(|group| {
            let best = group
                .iter()
                .min_by_key(|d| label_rank(&d.point, workspaces_dir))?;
            Some(DiskUsage {
                label: best.point.clone(),
                mount: best.point.clone(),
                fstype: best.fstype.clone(),
                used_bytes: best.used_bytes,
                total_bytes: best.total_bytes,
                used_pct: clamp_pct(best.used_bytes as f64 * 100.0 / best.total_bytes as f64)
                    .unwrap_or(0.0),
            })
        })
        .collect();
    rows.sort_by(|a, b| a.label.cmp(&b.label));
    rows
}

/// Sort key for the label preference above; lower wins.
///
/// The workspaces dir is matched by *containment*, not equality: it is a config
/// path (`~/workspaces` by default), and a config path is almost never itself a
/// mount point — here the volume is mounted at `/home/overseer` and holds
/// `/home/overseer/workspaces`. An equality test therefore never fires, and the
/// row falls through to `/`, which is the overlay rootfs rather than the named
/// volume the ticket asks the card to name.
///
/// Among the mounts that *do* contain it, the most specific one wins, so `/`
/// (which contains everything) cannot outrank `/home/overseer`.
fn label_rank<'a>(point: &'a str, workspaces_dir: &Path) -> (u8, usize, &'a str) {
    if workspaces_dir.starts_with(point) {
        // Longest ancestor first: `usize` sorts ascending, so invert the length.
        return (0, usize::MAX - point.len(), point);
    }
    let tier = if point == "/" { 1 } else { 2 };
    // Path length then the path itself, so two equal-length candidates still
    // resolve the same way on every refresh.
    (tier, point.len(), point)
}

/// `statvfs(2)` for one path, or `None` when the kernel refuses (a fuse mount
/// this process has no permission on) — one mount dropping out is not fatal.
fn statvfs(path: &Path) -> Option<libc::statvfs> {
    let c_path = CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut buf = std::mem::MaybeUninit::<libc::statvfs>::zeroed();
    // SAFETY: `c_path` is a live NUL-terminated string and `buf` is a valid,
    // correctly sized allocation for the duration of the call. The struct is
    // read only after statvfs reports success, and it is fully initialised then.
    unsafe {
        if libc::statvfs(c_path.as_ptr(), buf.as_mut_ptr()) != 0 {
            return None;
        }
        Some(buf.assume_init())
    }
}

/// One mount's figures, or `None` when `statvfs` refuses or the filesystem
/// reports no blocks at all (which is every pseudo filesystem the fstype list
/// did not already catch).
fn raw_disk(mount: &Mount) -> Option<RawDisk> {
    let sv = statvfs(Path::new(&mount.point))?;
    // The statvfs counters are used unconverted: they are already `u64` on the
    // 64-bit Linux targets this bridge is built for, and a `u64::from`/`as u64`
    // that would also cover a 32-bit `c_ulong` is a clippy error here.
    let (blocks, frsize) = (sv.f_blocks, sv.f_frsize);
    if blocks == 0 || frsize == 0 {
        return None;
    }
    Some(RawDisk {
        point: mount.point.clone(),
        fstype: mount.fstype.clone(),
        fingerprint: (blocks, frsize, sv.f_files),
        total_bytes: blocks.saturating_mul(frsize),
        // Total used, root-reserved blocks included; `f_bavail` is what is
        // available to *us*, which is a different (smaller) number. The
        // percentage is against `f_blocks` so it matches what `df` prints.
        used_bytes: blocks.saturating_sub(sv.f_bfree).saturating_mul(frsize),
    })
}

// --- collection ---------------------------------------------------------------

/// Where the readers look.
///
/// Split out so a test can point them at a directory that does not exist and
/// prove every metric degrades to "unavailable" instead of erroring.
#[derive(Debug, Clone)]
pub struct ResourceRoots {
    /// `/proc`.
    pub proc: PathBuf,
    /// This process's cgroup v2 directory, `/sys/fs/cgroup`.
    pub cgroup: PathBuf,
}

impl Default for ResourceRoots {
    fn default() -> Self {
        Self {
            proc: PathBuf::from("/proc"),
            cgroup: PathBuf::from("/sys/fs/cgroup"),
        }
    }
}

/// Read every metric. Never fails — see the module header.
pub fn collect(
    roots: &ResourceRoots,
    workspaces_dir: &Path,
    tracker: &CpuTracker,
) -> OverviewResources {
    collect_at(roots, workspaces_dir, tracker, Instant::now())
}

/// [`collect`] with the clock passed in, for the CPU-window tests.
fn collect_at(
    roots: &ResourceRoots,
    workspaces_dir: &Path,
    tracker: &CpuTracker,
    now: Instant,
) -> OverviewResources {
    let mut unavailable = Vec::new();
    let cpu = match cpu_usage(roots, tracker, now) {
        Ok(cpu) => Some(cpu),
        Err(reason) => {
            unavailable.push(format!("CPU: {reason}"));
            None
        }
    };
    let memory = match memory_usage(roots) {
        Ok(memory) => Some(memory),
        Err(reason) => {
            unavailable.push(format!("Memory: {reason}"));
            None
        }
    };
    let disks = match disk_usage(roots, workspaces_dir) {
        Ok(disks) => disks,
        Err(reason) => {
            unavailable.push(format!("Disk: {reason}"));
            Vec::new()
        }
    };
    OverviewResources {
        cpu,
        memory,
        disks,
        unavailable,
    }
}

fn cpu_usage(
    roots: &ResourceRoots,
    tracker: &CpuTracker,
    now: Instant,
) -> Result<CpuUsage, &'static str> {
    let quota = read_file(&roots.cgroup.join("cpu.max")).and_then(|text| parse_cpu_max(&text));
    let (sample, cores, scope) = match quota {
        Some(quota_cpus) => {
            let text = read_file(&roots.cgroup.join("cpu.stat"))
                .ok_or("this cgroup's cpu.stat is unreadable")?;
            let usage_usec =
                parse_cgroup_stat(&text, "usage_usec").ok_or("cpu.stat reports no usage_usec")?;
            (
                CpuSample::Container {
                    usage_usec,
                    quota_cpus,
                },
                quota_cpus,
                ResourceScope::Container,
            )
        }
        None => {
            let text = read_file(&roots.proc.join("stat")).ok_or("/proc/stat is unreadable")?;
            let (sample, cores) = parse_proc_stat(&text).ok_or("/proc/stat has no cpu line")?;
            (sample, f64::from(cores), ResourceScope::Host)
        }
    };
    Ok(CpuUsage {
        used_pct: tracker.fold(sample, now)?,
        cores,
        scope,
    })
}

fn memory_usage(roots: &ResourceRoots) -> Result<MemUsage, &'static str> {
    let limit =
        read_file(&roots.cgroup.join("memory.max")).and_then(|text| parse_memory_max(&text));
    let (used_bytes, total_bytes, scope) = match limit {
        // A limit is set, so "% of limit" is the question — and it has to be
        // asked of the cgroup's own usage, not the host's. `inactive_file` is
        // reclaimable page cache: charged to `memory.current`, but not memory
        // the workload is actually holding.
        Some(total_bytes) => {
            let current = read_file(&roots.cgroup.join("memory.current"))
                .and_then(|text| text.trim().parse::<u64>().ok())
                .ok_or("this cgroup's memory.current is unreadable")?;
            let inactive_file = read_file(&roots.cgroup.join("memory.stat"))
                .and_then(|text| parse_cgroup_stat(&text, "inactive_file"))
                .unwrap_or(0);
            (
                current.saturating_sub(inactive_file).min(total_bytes),
                total_bytes,
                ResourceScope::Container,
            )
        }
        None => {
            let text =
                read_file(&roots.proc.join("meminfo")).ok_or("/proc/meminfo is unreadable")?;
            let (total, available) =
                parse_meminfo(&text).ok_or("/proc/meminfo has no MemTotal/MemAvailable")?;
            (total - available, total, ResourceScope::Host)
        }
    };
    if total_bytes == 0 {
        return Err("the machine reports no total memory");
    }
    Ok(MemUsage {
        used_bytes,
        total_bytes,
        used_pct: clamp_pct(used_bytes as f64 * 100.0 / total_bytes as f64)
            .ok_or("the memory figures do not divide")?,
        scope,
    })
}

fn disk_usage(
    roots: &ResourceRoots,
    workspaces_dir: &Path,
) -> Result<Vec<DiskUsage>, &'static str> {
    let text = read_file(&roots.proc.join("self/mountinfo"))
        .ok_or("/proc/self/mountinfo is unreadable")?;
    let raw: Vec<RawDisk> = parse_mountinfo(&text).iter().filter_map(raw_disk).collect();
    if raw.is_empty() {
        return Err("no mounted filesystem reported a size");
    }
    Ok(dedupe_disks(raw, workspaces_dir))
}

fn read_file(path: &Path) -> Option<String> {
    std::fs::read_to_string(path).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    // --- CPU delta ----------------------------------------------------------

    const PROC_STAT: &str = "\
cpu  100 20 30 1000 40 5 5 0 0 0
cpu0 50 10 15 500 20 2 2 0 0 0
cpu1 50 10 15 500 20 3 3 0 0 0
intr 12345
ctxt 999
";

    fn host(busy: u64, total: u64) -> CpuSample {
        CpuSample::Host { busy, total }
    }

    #[test]
    fn parses_the_aggregate_cpu_line_and_counts_cores() {
        let (sample, cores) = parse_proc_stat(PROC_STAT).unwrap();
        // 100+20+30+1000+40+5+5+0 = 1200 total, idle+iowait = 1040.
        assert_eq!(sample, host(160, 1200));
        assert_eq!(cores, 2);
    }

    #[test]
    fn ignores_guest_fields_so_the_denominator_is_not_inflated() {
        // guest/guest_nice are already inside user/nice; the 9th and 10th
        // fields must not be summed.
        let (sample, _) = parse_proc_stat("cpu  10 0 0 90 0 0 0 0 500 500\n").unwrap();
        assert_eq!(sample, host(10, 100));
    }

    #[test]
    fn rejects_a_proc_stat_with_no_usable_cpu_line() {
        assert!(parse_proc_stat("intr 1\nctxt 2\n").is_none());
        assert!(parse_proc_stat("cpu  1 2\n").is_none());
        // A blank line must not abort the parse.
        assert!(parse_proc_stat("\ncpu  1 2 3 4 5\n\n").is_some());
    }

    #[test]
    fn the_first_sample_is_unavailable_rather_than_zero_percent() {
        // 0% is indistinguishable from a genuinely idle machine.
        let tracker = CpuTracker::default();
        let now = Instant::now();
        assert_eq!(
            tracker.fold(host(0, 100), now),
            Err("no sample to compare against yet")
        );
    }

    #[test]
    fn computes_a_host_percentage_from_two_samples() {
        let tracker = CpuTracker::default();
        let now = Instant::now();
        assert!(tracker.fold(host(0, 1000), now).is_err());
        let later = now + Duration::from_secs(30);
        // 250 of 1000 jiffies busy.
        assert_eq!(tracker.fold(host(250, 2000), later), Ok(25.0));
    }

    #[test]
    fn replays_the_last_percentage_for_a_sub_second_poll() {
        // Several browsers polling one bridge otherwise produce sub-100ms
        // windows that read as noise.
        let tracker = CpuTracker::default();
        let now = Instant::now();
        assert!(tracker.fold(host(0, 1000), now).is_err());
        assert_eq!(
            tracker.fold(host(500, 2000), now + Duration::from_secs(5)),
            Ok(50.0)
        );
        let nudge = now + Duration::from_millis(5_100);
        assert_eq!(tracker.fold(host(500, 2001), nudge), Ok(50.0));
        // The baseline was left alone, so the next real window is measured
        // against the 5 s sample rather than the 5.1 s one.
        assert_eq!(
            tracker.fold(host(1500, 3000), now + Duration::from_secs(10)),
            Ok(100.0)
        );
    }

    #[test]
    fn a_sub_second_poll_before_any_percentage_is_still_unavailable() {
        let tracker = CpuTracker::default();
        let now = Instant::now();
        assert!(tracker.fold(host(0, 1000), now).is_err());
        assert_eq!(
            tracker.fold(host(1, 1001), now + Duration::from_millis(100)),
            Err("no sample to compare against yet")
        );
    }

    #[test]
    fn re_baselines_after_a_ten_minute_gap_instead_of_averaging_over_it() {
        let tracker = CpuTracker::default();
        let now = Instant::now();
        assert!(tracker.fold(host(0, 1000), now).is_err());
        let stale = now + Duration::from_secs(601);
        assert_eq!(
            tracker.fold(host(9_000, 100_000), stale),
            Err("re-baselining after a gap in polling")
        );
        // Resolves on the next refresh, against the new baseline.
        assert_eq!(
            tracker.fold(host(9_500, 101_000), stale + Duration::from_secs(30)),
            Ok(50.0)
        );
    }

    #[test]
    fn counters_going_backwards_are_unavailable_not_a_percentage() {
        let tracker = CpuTracker::default();
        let now = Instant::now();
        assert!(tracker.fold(host(500, 1000), now).is_err());
        assert_eq!(
            tracker.fold(host(0, 100), now + Duration::from_secs(30)),
            Err("the CPU counters did not advance")
        );
    }

    #[test]
    fn identical_counters_are_unavailable_rather_than_zero() {
        let tracker = CpuTracker::default();
        let now = Instant::now();
        assert!(tracker.fold(host(500, 1000), now).is_err());
        assert_eq!(
            tracker.fold(host(500, 1000), now + Duration::from_secs(30)),
            Err("the CPU counters did not advance")
        );
    }

    #[test]
    fn rounds_to_one_decimal_so_the_payload_is_stable() {
        let tracker = CpuTracker::default();
        let now = Instant::now();
        assert!(tracker.fold(host(0, 0), now).is_err());
        // 1 of 3 jiffies busy — a repeating decimal the wire must not carry.
        assert_eq!(
            tracker.fold(host(1, 3), now + Duration::from_secs(30)),
            Ok(33.3)
        );
    }

    #[test]
    fn a_busier_than_full_window_clamps_to_a_hundred() {
        let tracker = CpuTracker::default();
        let now = Instant::now();
        assert!(tracker.fold(host(0, 1000), now).is_err());
        assert_eq!(
            tracker.fold(host(5_000, 2_000), now + Duration::from_secs(30)),
            Ok(100.0)
        );
    }

    #[test]
    fn computes_a_container_percentage_against_the_quota() {
        let tracker = CpuTracker::default();
        let now = Instant::now();
        let sample = |usage_usec| CpuSample::Container {
            usage_usec,
            quota_cpus: 2.0,
        };
        assert!(tracker.fold(sample(0), now).is_err());
        // 10 s of window, 2 CPUs = 20 s of capacity; 5 s used = 25 %.
        assert_eq!(
            tracker.fold(sample(5_000_000), now + Duration::from_secs(10)),
            Ok(25.0)
        );
    }

    #[test]
    fn a_scope_change_re_baselines_instead_of_mixing_the_two() {
        let tracker = CpuTracker::default();
        let now = Instant::now();
        assert!(tracker.fold(host(0, 1000), now).is_err());
        assert_eq!(
            tracker.fold(
                CpuSample::Container {
                    usage_usec: 1_000,
                    quota_cpus: 1.0
                },
                now + Duration::from_secs(30)
            ),
            Err("the CPU counters did not advance")
        );
    }

    // --- memory -------------------------------------------------------------

    // Trimmed from this machine's real /proc/meminfo.
    const MEMINFO: &str = "\
MemTotal:       195421624 kB
MemFree:        40079740 kB
MemAvailable:   173412420 kB
Buffers:            5792 kB
Cached:         127687804 kB
";

    #[test]
    fn reads_memtotal_and_memavailable_in_bytes() {
        let (total, available) = parse_meminfo(MEMINFO).unwrap();
        assert_eq!(total, 195_421_624 * 1024);
        assert_eq!(available, 173_412_420 * 1024);
    }

    #[test]
    fn a_meminfo_missing_either_field_is_unavailable() {
        assert!(parse_meminfo("MemTotal:       100 kB\n").is_none());
        assert!(parse_meminfo("MemAvailable:   100 kB\n").is_none());
        assert!(parse_meminfo("").is_none());
    }

    #[test]
    fn caps_available_at_total_so_used_never_goes_negative() {
        let (total, available) = parse_meminfo("MemTotal: 100 kB\nMemAvailable: 900 kB\n").unwrap();
        assert_eq!(available, total);
    }

    #[test]
    fn the_literal_max_is_no_memory_limit_at_all() {
        assert_eq!(parse_memory_max("max\n"), None);
        assert_eq!(parse_memory_max("0\n"), None);
        assert_eq!(parse_memory_max("nonsense"), None);
        assert_eq!(parse_memory_max("4294967296\n"), Some(4_294_967_296));
    }

    #[test]
    fn the_literal_max_is_no_cpu_quota_at_all() {
        // This machine, verified: unlimited with a 100ms period.
        assert_eq!(parse_cpu_max("max 100000\n"), None);
        assert_eq!(parse_cpu_max("200000 100000\n"), Some(2.0));
        assert_eq!(parse_cpu_max("150000 100000\n"), Some(1.5));
        // A quota with no period defaults to the kernel's 100ms.
        assert_eq!(parse_cpu_max("50000\n"), Some(0.5));
        assert_eq!(parse_cpu_max("0 100000\n"), None);
        assert_eq!(parse_cpu_max("200000 0\n"), None);
        assert_eq!(parse_cpu_max(""), None);
    }

    #[test]
    fn reads_a_named_line_out_of_a_cgroup_stat_file() {
        let text = "anon 3600000000\nfile 27000000000\ninactive_file 25800000000\n";
        assert_eq!(
            parse_cgroup_stat(text, "inactive_file"),
            Some(25_800_000_000)
        );
        assert_eq!(parse_cgroup_stat(text, "anon"), Some(3_600_000_000));
        assert_eq!(parse_cgroup_stat(text, "slab"), None);
        // `file` must not match `inactive_file`.
        assert_eq!(parse_cgroup_stat(text, "file"), Some(27_000_000_000));
        assert_eq!(
            parse_cgroup_stat("usage_usec 123456\nuser_usec 1\n", "usage_usec"),
            Some(123_456)
        );
    }

    fn roots_at(dir: &Path) -> ResourceRoots {
        ResourceRoots {
            proc: dir.join("proc"),
            cgroup: dir.join("cgroup"),
        }
    }

    fn write(path: &Path, body: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }

    #[test]
    fn with_no_cgroup_limit_memory_is_the_hosts_view() {
        let dir = tempfile::tempdir().unwrap();
        let roots = roots_at(dir.path());
        write(&roots.proc.join("meminfo"), MEMINFO);
        write(&roots.cgroup.join("memory.max"), "max\n");
        let mem = memory_usage(&roots).unwrap();
        assert_eq!(mem.scope, ResourceScope::Host);
        assert_eq!(mem.total_bytes, 195_421_624 * 1024);
        assert_eq!(mem.used_bytes, (195_421_624 - 173_412_420) * 1024);
        // ~11 %, the host's own view — NOT the ~14 % that
        // `memory.current / MemTotal` would give.
        assert_eq!(mem.used_pct, 11.3);
    }

    #[test]
    fn with_a_cgroup_limit_memory_is_the_containers_view_less_page_cache() {
        let dir = tempfile::tempdir().unwrap();
        let roots = roots_at(dir.path());
        // Present but unused: the limit path must not reach for the host.
        write(&roots.proc.join("meminfo"), MEMINFO);
        write(&roots.cgroup.join("memory.max"), "8000000000\n");
        write(&roots.cgroup.join("memory.current"), "5000000000\n");
        write(
            &roots.cgroup.join("memory.stat"),
            "anon 1000000000\ninactive_file 3000000000\n",
        );
        let mem = memory_usage(&roots).unwrap();
        assert_eq!(mem.scope, ResourceScope::Container);
        assert_eq!(mem.total_bytes, 8_000_000_000);
        // Reclaimable page cache is charged to memory.current but is not memory
        // the workload holds.
        assert_eq!(mem.used_bytes, 2_000_000_000);
        assert_eq!(mem.used_pct, 25.0);
    }

    #[test]
    fn a_limit_with_no_memory_stat_still_reports_the_cache_inclusive_figure() {
        let dir = tempfile::tempdir().unwrap();
        let roots = roots_at(dir.path());
        write(&roots.cgroup.join("memory.max"), "8000000000\n");
        write(&roots.cgroup.join("memory.current"), "5000000000\n");
        let mem = memory_usage(&roots).unwrap();
        assert_eq!(mem.used_bytes, 5_000_000_000);
    }

    #[test]
    fn memory_is_unavailable_when_nothing_is_readable() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            memory_usage(&roots_at(&dir.path().join("nope"))),
            Err("/proc/meminfo is unreadable")
        );
    }

    // --- mountinfo ----------------------------------------------------------

    // Trimmed from this machine's real /proc/self/mountinfo: one overlay root,
    // one named volume, one bind-mounted *file*, and pseudo filesystems.
    const MOUNTINFO: &str = "\
778 544 0:69 / / rw,relatime - overlay overlay rw,lowerdir=4898/fs,upperdir=x,workdir=y,index=off
780 778 0:87 / /proc rw,nosuid,nodev,noexec,relatime - proc proc rw
781 778 0:88 / /dev rw,nosuid - tmpfs tmpfs rw,size=65536k,mode=755
807 806 0:29 / /sys/fs/cgroup rw,nosuid,nodev,noexec,relatime - cgroup2 cgroup rw,nsdelegate
849 778 0:35 /@/usr/bin/docker-init /usr/bin/docker-init ro,noatime master:1 - btrfs /dev/mapper/luks-830e rw,subvol=/@
852 778 0:35 /@/var/lib/docker/volumes/x/_data /home/overseer rw,noatime master:1 - btrfs /dev/mapper/luks-830e rw,subvol=/@
858 778 0:35 /@/var/lib/docker/volumes/y/_data /var/lib/docker rw,noatime master:1 - btrfs /dev/mapper/luks-830e rw,subvol=/@
539 852 0:74 / /home/overseer/.cache/doc rw,nosuid,nodev,relatime - fuse.portal portal rw,user_id=1000
";

    #[test]
    fn keeps_real_filesystems_and_drops_pseudo_ones() {
        let mounts = parse_mountinfo(MOUNTINFO);
        assert_eq!(
            mounts.iter().map(|m| m.point.as_str()).collect::<Vec<_>>(),
            [
                "/",
                "/usr/bin/docker-init",
                "/home/overseer",
                "/var/lib/docker",
                // Kept here on purpose: a fuse mount can be a real filesystem,
                // and this one drops out at statvfs instead.
                "/home/overseer/.cache/doc",
            ]
        );
        // overlay is `/` and reports real numbers, so it is not pseudo.
        assert_eq!(mounts[0].fstype, "overlay");
        assert_eq!(mounts[1].fstype, "btrfs");
    }

    #[test]
    fn locates_the_tail_by_the_separator_not_a_field_index() {
        // The optional fields before ` - ` vary in number: `shared:1 master:2`
        // here, none on the second line.
        let mounts = parse_mountinfo(
            "1 2 0:3 / /a rw shared:1 master:2 - ext4 /dev/sda1 rw\n2 2 0:4 / /b rw - xfs /dev/sdb rw\n",
        );
        assert_eq!(mounts[0].fstype, "ext4");
        assert_eq!(mounts[1].fstype, "xfs");
    }

    #[test]
    fn unescapes_the_octal_in_a_mount_path() {
        let mounts = parse_mountinfo("1 2 0:3 / /mnt/my\\040disk rw - ext4 /dev/sda1 rw\n");
        assert_eq!(mounts[0].point, "/mnt/my disk");
        // A literal backslash in a path is escaped as \134, not doubled.
        assert_eq!(unescape_octal("/mnt/a\\134b"), "/mnt/a\\b");
        assert_eq!(unescape_octal("/mnt/tab\\011here"), "/mnt/tab\there");
        // A backslash that is not an escape at all stays literal.
        assert_eq!(unescape_octal("/mnt/a\\b"), "/mnt/a\\b");
        assert_eq!(unescape_octal("/plain"), "/plain");
    }

    #[test]
    fn skips_lines_with_no_separator_or_no_mount_point() {
        assert!(parse_mountinfo("garbage\n\n").is_empty());
        assert!(parse_mountinfo("1 2 0:3 - ext4 /dev/sda1 rw\n").is_empty());
    }

    // --- disk dedupe --------------------------------------------------------

    fn disk(point: &str, fstype: &str, fingerprint: (u64, u64, u64)) -> RawDisk {
        RawDisk {
            point: point.into(),
            fstype: fstype.into(),
            fingerprint,
            total_bytes: 4_000_000_000_000,
            used_bytes: 1_600_000_000_000,
        }
    }

    #[test]
    fn collapses_every_mount_of_one_filesystem_into_a_single_row() {
        // This machine, measured: all four report blocks=975676877
        // frsize=4096 files=0, including the overlay `/` whose *device id*
        // differs. One row, not four — and no triple-counted 1.5 TiB.
        let fp = (975_676_877, 4_096, 0);
        let rows = dedupe_disks(
            vec![
                disk("/", "overlay", fp),
                disk("/usr/bin/docker-init", "btrfs", fp),
                disk("/home/overseer", "btrfs", fp),
                disk("/var/lib/docker", "btrfs", fp),
            ],
            Path::new("/home/overseer"),
        );
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].label, "/home/overseer");
        assert_eq!(rows[0].used_bytes, 1_600_000_000_000);
        assert_eq!(rows[0].used_pct, 40.0);
    }

    #[test]
    fn names_the_volume_that_holds_the_workspaces_dir_not_the_dir_itself() {
        // The shape this machine actually has, and the one an equality test got
        // wrong: `workspaces_dir` is `~/workspaces`, which is not a mount point
        // at all — the named volume is mounted one level up at `/home/overseer`.
        // `/` is an ancestor too, so the *most specific* ancestor has to win or
        // the row gets labelled after the overlay rootfs instead of the volume.
        let fp = (975_676_877, 4_096, 0);
        let rows = dedupe_disks(
            vec![
                disk("/", "overlay", fp),
                disk("/usr/bin/docker-init", "btrfs", fp),
                disk("/home/overseer", "btrfs", fp),
                disk("/var/lib/docker", "btrfs", fp),
            ],
            Path::new("/home/overseer/workspaces"),
        );
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].label, "/home/overseer");
    }

    #[test]
    fn matches_the_workspaces_dir_by_path_component_not_string_prefix() {
        // `/home/overseer-old` must not count as holding `/home/overseer/...`.
        let fp = (100, 4_096, 10);
        let rows = dedupe_disks(
            vec![
                disk("/home/overseer-old", "btrfs", fp),
                disk("/", "overlay", fp),
            ],
            Path::new("/home/overseer/workspaces"),
        );
        assert_eq!(rows[0].label, "/");
    }

    #[test]
    fn prefers_the_root_when_the_workspaces_dir_is_not_in_the_group() {
        let fp = (100, 4_096, 10);
        let rows = dedupe_disks(
            vec![
                disk("/usr/bin/docker-init", "btrfs", fp),
                disk("/", "overlay", fp),
                disk("/var/lib/docker", "btrfs", fp),
            ],
            Path::new("/home/overseer"),
        );
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].label, "/");
    }

    #[test]
    fn falls_back_to_the_shortest_mount_path() {
        let fp = (100, 4_096, 10);
        let rows = dedupe_disks(
            vec![
                disk("/mnt/aaaaaaaa/deep", "ext4", fp),
                disk("/mnt/data", "ext4", fp),
            ],
            Path::new("/home/overseer"),
        );
        assert_eq!(rows[0].label, "/mnt/data");
    }

    #[test]
    fn keeps_genuinely_distinct_filesystems_apart_and_sorts_them() {
        let rows = dedupe_disks(
            vec![
                disk("/mnt/second", "xfs", (200, 4_096, 20)),
                disk("/mnt/first", "ext4", (100, 4_096, 10)),
            ],
            Path::new("/home/overseer"),
        );
        assert_eq!(
            rows.iter().map(|r| r.label.as_str()).collect::<Vec<_>>(),
            ["/mnt/first", "/mnt/second"]
        );
    }

    // --- the whole block ----------------------------------------------------

    #[test]
    fn every_metric_degrades_when_nothing_is_readable() {
        // A non-Linux dev host, a locked-down container, or cgroup v1: the
        // route must still answer, with the Agents and Tasks cards intact.
        let dir = tempfile::tempdir().unwrap();
        let out = collect_at(
            &roots_at(&dir.path().join("nope")),
            Path::new("/home/overseer"),
            &CpuTracker::default(),
            Instant::now(),
        );
        assert!(out.cpu.is_none());
        assert!(out.memory.is_none());
        assert!(out.disks.is_empty());
        assert_eq!(
            out.unavailable,
            [
                "CPU: /proc/stat is unreadable",
                "Memory: /proc/meminfo is unreadable",
                "Disk: /proc/self/mountinfo is unreadable",
            ]
        );
        // And it serialises — a NaN percentage would fail the whole response.
        assert!(serde_json::to_string(&out).is_ok());
    }

    #[test]
    fn reports_cpu_and_memory_from_a_fake_proc_on_the_second_read() {
        let dir = tempfile::tempdir().unwrap();
        let roots = roots_at(dir.path());
        write(&roots.proc.join("stat"), PROC_STAT);
        write(&roots.proc.join("meminfo"), MEMINFO);
        let tracker = CpuTracker::default();
        let now = Instant::now();

        let first = collect_at(&roots, Path::new("/home/overseer"), &tracker, now);
        assert!(first.cpu.is_none());
        assert_eq!(
            first.unavailable,
            [
                "CPU: no sample to compare against yet",
                "Disk: /proc/self/mountinfo is unreadable",
            ]
        );
        // Memory needs no predecessor, so it is there on the first read.
        assert!(first.memory.is_some());

        write(
            &roots.proc.join("stat"),
            "cpu  700 20 30 1400 40 5 5 0 0 0\ncpu0 1 1 1 1 1 1 1\ncpu1 1 1 1 1 1 1 1\n",
        );
        let second = collect_at(
            &roots,
            Path::new("/home/overseer"),
            &tracker,
            now + Duration::from_secs(30),
        );
        let cpu = second.cpu.unwrap();
        assert_eq!(cpu.scope, ResourceScope::Host);
        // total 1200 → 2200, busy 160 → 760: 600 of 1000 jiffies busy.
        assert_eq!(cpu.used_pct, 60.0);
        assert_eq!(cpu.cores, 2.0);
        // The fake proc has no self/mountinfo, so only disk is unavailable.
        assert_eq!(
            second.unavailable,
            ["Disk: /proc/self/mountinfo is unreadable"]
        );
    }

    // The one test here that touches the real filesystem; every other one takes
    // its text and numbers as parameters. Linux-gated because it is the /proc
    // contract it is checking, and on a macOS dev host the only thing it could
    // prove is that the readers degrade — which
    // `every_metric_degrades_when_nothing_is_readable` already proves portably.
    #[cfg(target_os = "linux")]
    #[test]
    fn reads_this_machine_end_to_end_without_erroring() {
        // The real /proc and /sys/fs/cgroup. Deliberately asserts only the
        // invariants — the values move — but it is what proves the readers
        // agree with the files this machine actually has.
        let tracker = CpuTracker::default();
        let out = collect(
            &ResourceRoots::default(),
            Path::new("/home/overseer"),
            &tracker,
        );
        let memory = out.memory.expect("this machine reports memory");
        assert!(memory.total_bytes > 0);
        assert!(memory.used_bytes <= memory.total_bytes);
        assert!((0.0..=100.0).contains(&memory.used_pct));
        assert!(!out.disks.is_empty(), "at least one filesystem");
        for row in &out.disks {
            assert!(row.total_bytes > 0);
            assert!(row.used_bytes <= row.total_bytes);
            assert!((0.0..=100.0).contains(&row.used_pct));
        }
        // No mount point is reported twice. (That two *distinct* filesystems
        // never collapse is what `dedupe_disks`'s own tests cover; this only
        // pins that the label choice is unique per row.)
        let mut labels: Vec<&str> = out.disks.iter().map(|d| d.label.as_str()).collect();
        labels.sort_unstable();
        let count = labels.len();
        labels.dedup();
        assert_eq!(labels.len(), count, "a filesystem was counted twice");
        // CPU has no predecessor on a fresh tracker, and says so rather than
        // reporting 0 %.
        assert!(out.cpu.is_none());
        assert_eq!(out.unavailable, ["CPU: no sample to compare against yet"]);
    }
}
