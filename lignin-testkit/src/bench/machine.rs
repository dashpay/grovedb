//! What the harness learns from the machine it runs on: its description,
//! the commit, CPU counters beside wall time, and how to make a read cold.
//!
//! Everything here goes through files, commands and the safe calls of
//! `rustix`, so the crate stays free of unsafe code. What a machine does
//! not offer comes back as `None` and is reported as missing, not guessed.

use std::{
    fs::{File, OpenOptions},
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus, Stdio},
    sync::mpsc,
    time::{Duration, Instant},
};

use serde::{Deserialize, Serialize};

/// The machine a run was made on.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Machine {
    /// A label given on the command line, such as `linux-box`.
    pub label: Option<String>,
    /// `std::env::consts::OS`.
    pub os: String,
    /// `std::env::consts::ARCH`.
    pub arch: String,
    /// The processor's name.
    pub cpu: Option<String>,
    /// Logical processors available to the process.
    pub logical_cpus: usize,
    /// Memory the system reports (in a container, its limit).
    pub memory_bytes: Option<u64>,
}

impl Machine {
    /// Describes this machine.
    pub fn detect(label: Option<String>) -> Self {
        Machine {
            label,
            os: std::env::consts::OS.to_string(),
            arch: std::env::consts::ARCH.to_string(),
            cpu: cpu_name(),
            logical_cpus: std::thread::available_parallelism().map_or(0, usize::from),
            memory_bytes: memory_bytes(),
        }
    }
}

/// The processor's name: on Linux the first non-empty `model name` of
/// `/proc/cpuinfo`. An aarch64 kernel writes no such line for a 64-bit
/// process, only the processor's codes, so there it is `lscpu`'s model name,
/// which knows the names of the codes, or the codes themselves.
fn cpu_name() -> Option<String> {
    let Ok(cpuinfo) = std::fs::read_to_string("/proc/cpuinfo") else {
        return command_output("sysctl", &["-n", "machdep.cpu.brand_string"]);
    };
    field(&cpuinfo, "model name")
        .map(str::to_string)
        .or_else(|| command_output("lscpu", &[]).and_then(|text| lscpu_model_name(&text)))
        .or_else(|| arm_cpu_name(&cpuinfo))
}

/// The first non-empty value of a line `key: value` of `text`.
fn field<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    text.lines().find_map(|line| {
        let (name, value) = line.split_once(':')?;
        let value = value.trim();
        (name.trim() == key && !value.is_empty()).then_some(value)
    })
}

/// `lscpu` writes `-` where it does not know the model.
fn lscpu_model_name(text: &str) -> Option<String> {
    field(text, "Model name")
        .filter(|name| *name != "-")
        .map(str::to_string)
}

/// The maker and part of an Arm processor, from the `CPU implementer` and
/// `CPU part` lines of an aarch64 `/proc/cpuinfo` (written by `c_show` in the
/// kernel's `arch/arm64/kernel/cpuinfo.c`), such as `Arm part 0xd0c` for a
/// Neoverse N1.
fn arm_cpu_name(cpuinfo: &str) -> Option<String> {
    let implementer = field(cpuinfo, "CPU implementer")?;
    let part = field(cpuinfo, "CPU part")?;
    let code = u8::from_str_radix(implementer.strip_prefix("0x")?, 16).ok()?;
    let maker = match code {
        0x41 => "Arm",
        0x42 => "Broadcom",
        0x46 => "Fujitsu",
        0x48 => "HiSilicon",
        0x4e => "NVIDIA",
        0x51 => "Qualcomm",
        0x61 => "Apple",
        0xc0 => "Ampere",
        _ => return Some(format!("implementer {implementer} part {part}")),
    };
    Some(format!("{maker} part {part}"))
}

fn memory_bytes() -> Option<u64> {
    if let Ok(meminfo) = std::fs::read_to_string("/proc/meminfo") {
        return meminfo
            .lines()
            .find_map(|line| line.strip_prefix("MemTotal:"))
            .and_then(|rest| rest.trim().strip_suffix("kB"))
            .and_then(|kib| kib.trim().parse::<u64>().ok())
            .map(|kib| kib * 1024);
    }
    command_output("sysctl", &["-n", "hw.memsize"]).and_then(|bytes| bytes.parse().ok())
}

/// The system's load averages over 1, 5 and 15 minutes.
pub fn load_average() -> Option<[f64; 3]> {
    let text = std::fs::read_to_string("/proc/loadavg")
        .ok()
        .or_else(|| command_output("sysctl", &["-n", "vm.loadavg"]))?;
    parse_load_average(&text)
}

fn parse_load_average(text: &str) -> Option<[f64; 3]> {
    let mut numbers = text
        .split(|c: char| c.is_whitespace() || c == '{' || c == '}')
        .filter(|word| !word.is_empty())
        .map(|word| word.parse::<f64>());
    let mut next = || numbers.next()?.ok();
    Some([next()?, next()?, next()?])
}

/// The commit of the source tree at `dir`, with `-dirty` appended when it
/// has uncommitted changes.
pub fn source_commit(dir: &Path) -> Option<String> {
    let dir = dir.to_str()?;
    let head = command_output("git", &["-C", dir, "rev-parse", "HEAD"])?;
    let dirty = Command::new("git")
        .args(["-C", dir, "status", "--porcelain", "--untracked-files=no"])
        .output()
        .ok()
        .is_some_and(|output| !output.stdout.is_empty());
    Some(if dirty { format!("{head}-dirty") } else { head })
}

/// What a command prints, in the C locale, whose labels are the ones parsed
/// here (`lscpu` translates its own).
fn command_output(program: &str, args: &[&str]) -> Option<String> {
    let output = Command::new(program)
        .args(args)
        .env("LC_ALL", "C")
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8(output.stdout).ok()?.trim().to_string();
    (!text.is_empty()).then_some(text)
}

/// Nanoseconds the calling thread has spent on a CPU, from
/// `/proc/thread-self/schedstat` (Linux only).
pub fn thread_cpu_ns() -> Option<u64> {
    let text = std::fs::read_to_string("/proc/thread-self/schedstat").ok()?;
    text.split_whitespace().next()?.parse().ok()
}

/// The CPU clocks of the process and of the calling thread, read one after
/// the other on that thread. Two readings on one thread give what the
/// process's other threads ran between them ([`CpuClocks::others_since`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CpuClocks {
    /// Nanoseconds the threads of the process have run on a CPU, those that
    /// have ended among them, by the process's CPU clock.
    pub process: u64,
    /// Nanoseconds the calling thread has run on a CPU, by its own clock.
    pub thread: u64,
}

impl CpuClocks {
    /// Both clocks, now: the process's first, then the thread's.
    ///
    /// The process's clock goes first so that a reading stands at the
    /// instant of the call: nothing that the other threads run while it is
    /// made is in it, however long the calling thread waits for a CPU
    /// between the two reads. An engine makes the reading that ends a write
    /// phase's count at its last look that found background work going on,
    /// or at the first that found none, and what its threads run behind
    /// that look is to be in no row.
    ///
    /// What the calling thread itself runs between the two reads is in the
    /// reading's time of the thread and not in its time of the process. By
    /// that run a reading has the other threads' time, `process - thread`,
    /// too low. So a count of [`CpuClocks::others_since`] is too low by the
    /// run inside its later reading and too high by the run inside its
    /// earlier one, and two counts of which one's span lies within the
    /// other's are ordered only up to those runs.
    pub fn now() -> CpuClocks {
        let nanos = |clock| {
            let time = rustix::time::clock_gettime(clock);
            (time.tv_sec as u64) * 1_000_000_000 + time.tv_nsec as u64
        };
        CpuClocks {
            process: nanos(rustix::time::ClockId::ProcessCPUTime),
            thread: nanos(rustix::time::ClockId::ThreadCPUTime),
        }
    }

    /// Nanoseconds the process's threads other than the reading one ran
    /// from `earlier` to `self`, both read on the same thread: the process's
    /// time less that thread's. What that thread ran inside each of the two
    /// readings is in the count as [`CpuClocks::now`] says.
    pub fn others_since(&self, earlier: &CpuClocks) -> u64 {
        let process = self.process.saturating_sub(earlier.process);
        process.saturating_sub(self.thread.saturating_sub(earlier.thread))
    }
}

/// The calling thread's id, from `/proc/thread-self` (Linux only).
pub fn thread_id() -> Option<u32> {
    let link = std::fs::read_link("/proc/thread-self").ok()?;
    link.file_name()?.to_str()?.parse().ok()
}

/// A counter of `/proc/self/io` (Linux only), such as `read_bytes`: bytes
/// the process caused to be read from storage.
pub fn process_io(field: &str) -> Option<u64> {
    io_count("/proc/self/io", field)
}

/// The same counter of the calling thread alone.
pub fn thread_io(field: &str) -> Option<u64> {
    io_count("/proc/thread-self/io", field)
}

fn io_count(path: &str, field: &str) -> Option<u64> {
    let text = std::fs::read_to_string(path).ok()?;
    text.lines()
        .find_map(|line| line.strip_prefix(field)?.strip_prefix(':'))
        .and_then(|value| value.trim().parse().ok())
}

/// What the operating system has counted of the process's reads at one
/// moment (Linux only). The harness reads it before and after a phase or
/// a kind of read and subtracts ([`StorageReads::since`]).
///
/// A count is `None` where the system does not give it. The two counts of
/// the cgroup need cgroup v2 with the `io` controller on for the cgroup
/// the process runs in, which a systemd unit with `IOAccounting=yes` has.
/// They are of every process of that cgroup. Under a memory limit on the
/// cgroup that leaves the kernel's page cache little room, they say how
/// often a read reached the device; with the page cache free, a page that
/// was read or written before is read from memory and counted nowhere
/// here but in `process_calls`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StorageReads {
    /// `/proc/self/io` `read_bytes`: bytes the process caused to be read
    /// from storage, read-ahead included.
    pub process_bytes: Option<u64>,
    /// `/proc/self/io` `syscr`: the process's read system calls, whatever
    /// they read and wherever it came from.
    pub process_calls: Option<u64>,
    /// `io.stat` `rios` of the process's cgroup, summed over its devices:
    /// read requests that reached a device.
    pub device_reads: Option<u64>,
    /// `io.stat` `rbytes`, summed the same way: the bytes of those
    /// requests.
    pub device_bytes: Option<u64>,
}

impl StorageReads {
    /// No read, counted.
    pub fn nothing() -> StorageReads {
        StorageReads {
            process_bytes: Some(0),
            process_calls: Some(0),
            device_reads: Some(0),
            device_bytes: Some(0),
        }
    }

    /// The counts now.
    pub fn now() -> StorageReads {
        let device = cgroup_io_stat().map(|text| device_reads(&text));
        StorageReads {
            process_bytes: process_io("read_bytes"),
            process_calls: process_io("syscr"),
            device_reads: device.map(|(reads, _)| reads),
            device_bytes: device.map(|(_, bytes)| bytes),
        }
    }

    /// The counts of both, a count that either lacks `None`.
    pub fn and(&self, other: &StorageReads) -> StorageReads {
        let sum = |one: Option<u64>, two: Option<u64>| Some(one? + two?);
        StorageReads {
            process_bytes: sum(self.process_bytes, other.process_bytes),
            process_calls: sum(self.process_calls, other.process_calls),
            device_reads: sum(self.device_reads, other.device_reads),
            device_bytes: sum(self.device_bytes, other.device_bytes),
        }
    }

    /// What was counted between `earlier` and `self`. A count that either
    /// reading lacks is `None`.
    pub fn since(&self, earlier: &StorageReads) -> StorageReads {
        let since = |now: Option<u64>, then: Option<u64>| {
            now.zip(then).map(|(now, then)| now.saturating_sub(then))
        };
        StorageReads {
            process_bytes: since(self.process_bytes, earlier.process_bytes),
            process_calls: since(self.process_calls, earlier.process_calls),
            device_reads: since(self.device_reads, earlier.device_reads),
            device_bytes: since(self.device_bytes, earlier.device_bytes),
        }
    }
}

/// The `io.stat` file of the cgroup this process runs in (cgroup v2), or
/// nothing where the cgroup's directory is not known, the file cannot be
/// read, or the file that was opened is not on the mount the mount table
/// named: a mount that covers a directory above that one gives a file of
/// the same path that is another's.
fn cgroup_io_stat() -> Option<String> {
    cgroup_file("io.stat")
}

/// The file `name` of the cgroup this process runs in, as
/// `cgroup_io_stat` says of its own.
fn cgroup_file(name: &str) -> Option<String> {
    use std::{io::Read, os::fd::AsRawFd};

    let groups = std::fs::read_to_string("/proc/self/cgroup").ok()?;
    let mounts = std::fs::read_to_string("/proc/self/mountinfo").ok()?;
    let (mount, dir) = cgroup_dir(&mounts, membership(&groups)?)?;
    let mut file = std::fs::File::open(dir.join(name)).ok()?;
    let opened = std::fs::read_to_string(format!("/proc/self/fdinfo/{}", file.as_raw_fd())).ok()?;
    if mount_of(&opened)? != mount {
        return None;
    }
    let mut text = String::new();
    file.read_to_string(&mut text).ok()?;
    Some(text)
}

/// The path of the process's cgroup in the cgroup v2 hierarchy, from the
/// text of `/proc/self/cgroup`: what follows `0::` in its line, to the
/// line feed and no further, since a group's name can end in a carriage
/// return.
/// The memory of the process's cgroup at one moment, in bytes (Linux,
/// cgroup v2 with the `memory` controller).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CgroupMemory {
    /// `memory.max`; none where there is no limit.
    pub limit: Option<u64>,
    /// `memory.peak`: the most it held since it was made, clean file cache
    /// among it.
    pub peak: Option<u64>,
    /// What cannot be taken back where no swap is allowed: `anon` and
    /// `shmem` of `memory.stat`.
    pub held: Option<u64>,
}

/// Where the memory of an engine's process lies, for a reader who judges
/// whether two engines had alike.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct InMemory {
    /// The most its own cache of its files may hold
    /// ([`Engine::cache_capacity`](super::Engine::cache_capacity)).
    pub cache: Option<u64>,
    /// The memory of the process that is no file, its cache among it:
    /// `RssAnon` of `/proc/self/status`.
    pub process: Option<u64>,
    /// What of its files is in memory: all of them on tmpfs, and elsewhere
    /// the file cache that its cgroup is charged for.
    pub files: Option<u64>,
}

impl InMemory {
    /// The memory now of a process whose database is in `dir`.
    pub fn now(cache: Option<u64>, dir: &Path) -> InMemory {
        let status = std::fs::read_to_string("/proc/self/status").ok();
        let files = match file_system(dir).as_deref() {
            Some("tmpfs") => files_under(dir).ok().map(|files| {
                let length = |path: PathBuf| std::fs::metadata(path).map_or(0, |one| one.len());
                files.into_iter().map(length).sum()
            }),
            _ => cgroup_file("memory.stat").and_then(|text| cached_bytes(&text)),
        };
        InMemory {
            cache,
            process: status.as_deref().and_then(anonymous_bytes),
            files,
        }
    }
}

/// The bytes of the line `RssAnon:    1234 kB`.
fn anonymous_bytes(status: &str) -> Option<u64> {
    let line = (status.lines()).find_map(|line| line.strip_prefix("RssAnon:"))?;
    let kilobytes: u64 = line.trim().strip_suffix("kB")?.trim().parse().ok()?;
    Some(kilobytes * 1024)
}

/// The file cache of a `memory.stat` that has a file on a disk behind it.
fn cached_bytes(stat: &str) -> Option<u64> {
    let of = |name: &str| -> Option<u64> {
        let line = (stat.lines()).find_map(|line| line.strip_prefix(name)?.strip_prefix(' '))?;
        line.parse().ok()
    };
    Some(of("file")?.saturating_sub(of("shmem")?))
}

impl CgroupMemory {
    /// The memory now.
    pub fn now() -> CgroupMemory {
        let number = |name| cgroup_file(name)?.trim().parse().ok();
        CgroupMemory {
            limit: number("memory.max"),
            peak: number("memory.peak"),
            held: cgroup_file("memory.stat").and_then(|text| held_bytes(&text)),
        }
    }
}

/// `anon` and `shmem` of a `memory.stat`, both or none.
fn held_bytes(stat: &str) -> Option<u64> {
    let of = |name: &str| -> Option<u64> {
        let line = stat
            .lines()
            .find(|line| line.split(' ').next() == Some(name))?;
        line.split(' ').nth(1)?.parse().ok()
    };
    of("anon")?.checked_add(of("shmem")?)
}

/// The type of the file system that `path` is on, such as `tmpfs`.
pub fn file_system(path: &Path) -> Option<String> {
    let path = path.canonicalize().ok()?;
    file_system_of(&std::fs::read_to_string("/proc/self/mounts").ok()?, &path)
}

fn file_system_of(mounts: &str, path: &Path) -> Option<String> {
    let mut found: Option<(usize, &str)> = None;
    for line in mounts.lines() {
        let mut fields = line.split(' ').skip(1);
        let (Some(at), Some(kind)) = (fields.next(), fields.next()) else {
            continue;
        };
        // A later mount on the same place covers the earlier.
        if path.starts_with(at) && found.is_none_or(|(length, _)| at.len() >= length) {
            found = Some((at.len(), kind));
        }
    }
    found.map(|(_, kind)| kind.to_string())
}

fn membership(groups: &str) -> Option<&str> {
    groups.split('\n').find_map(|line| line.strip_prefix("0::"))
}

/// The id of the mount an open file is on, from the text of its file in
/// `/proc/self/fdinfo`.
fn mount_of(fdinfo: &str) -> Option<u64> {
    let id = fdinfo
        .split('\n')
        .find_map(|line| line.strip_prefix("mnt_id:"))?;
    id.trim().parse().ok()
}

/// The directory of the cgroup `group` (its path in `/proc/self/cgroup`)
/// by `mountinfo` (the text of `/proc/self/mountinfo`), with the id of
/// the mount it is on, in the one layout this reads: the cgroup v2
/// hierarchy mounted whole, once, at `/sys/fs/cgroup`, with nothing else
/// mounted there or under it. The directory is then that one and the
/// group's path.
///
/// In every other layout there is none, and a run has no counts of its
/// cgroup: a part of the hierarchy mounted there, a second mount over it,
/// a mount of anything under it, the hierarchy mounted elsewhere only, a
/// table this cannot read, or a group whose path climbs (`..`). A path
/// built in one of those could be another group's. A mount that covers a
/// directory above `/sys/fs/cgroup` is not seen here: the caller checks
/// the mount of the file it opens against the id.
fn cgroup_dir(mountinfo: &str, group: &str) -> Option<(u64, PathBuf)> {
    const AT: &str = "/sys/fs/cgroup";
    let climbs = Path::new(group)
        .components()
        .any(|part| part == std::path::Component::ParentDir);
    if !group.starts_with('/') || climbs {
        return None;
    }
    let mut found = None;
    for line in mountinfo.split('\n').filter(|line| !line.is_empty()) {
        // The fields of a line are parted by one space each, and a space
        // in a path is written as an escape.
        let (mount, filesystem) = line.split_once(" - ")?;
        let mut fields = mount.split(' ');
        let id = fields.next()?.parse::<u64>().ok()?;
        let mut fields = fields.skip(2);
        let (mount_root, mount_point) = (fields.next()?, fields.next()?);
        let under = mount_point
            .strip_prefix(AT)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'));
        if !under {
            continue;
        }
        let whole = mount_point == AT
            && mount_root == "/"
            && filesystem.split(' ').next() == Some("cgroup2");
        if !whole || found.is_some() {
            return None;
        }
        found = Some(id);
    }
    Some((found?, Path::new(AT).join(group.trim_start_matches('/'))))
}

/// The read requests and the bytes read of every device in the text of
/// an `io.stat` file, summed. A line is a device's numbers and then
/// `key=value` fields; a field that is not a number counts as nothing.
fn device_reads(io_stat: &str) -> (u64, u64) {
    let sum = |key: &str| {
        io_stat
            .split_whitespace()
            .filter_map(|field| field.strip_prefix(key)?.strip_prefix('='))
            .filter_map(|value| value.parse::<u64>().ok())
            .sum()
    };
    (sum("rios"), sum("rbytes"))
}

/// How a cold read is made cold.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ColdMethod {
    /// The database is closed and opened again, which empties the engine's
    /// own caches. The operating system's page cache keeps the files.
    Reopen,
    /// As [`ColdMethod::Reopen`], and while it is closed every file of the
    /// database is dropped from the page cache with
    /// `posix_fadvise(POSIX_FADV_DONTNEED)` (through Python's
    /// `os.posix_fadvise`, the crate having no unsafe code), which drops a
    /// file's clean pages without privilege, unlike
    /// `/proc/sys/vm/drop_caches`. Chosen only where a probe file was seen
    /// to be read from storage again after the drop.
    ReopenAndDropFileCache,
}

const COLD_PROBE_BYTES: usize = 4 << 20;

impl ColdMethod {
    /// The strongest method this machine allows: dropping files from the
    /// page cache where that is shown to work, reopening only elsewhere.
    pub fn detect(scratch: &Path) -> ColdMethod {
        let probe = scratch.join("cold-probe");
        let works = cache_drop_works(&probe);
        let _ = std::fs::remove_file(&probe);
        if works {
            ColdMethod::ReopenAndDropFileCache
        } else {
            ColdMethod::Reopen
        }
    }
}

/// Whether dropping `probe` from the page cache makes reading it again
/// read storage: a cached read reads less than half the file from
/// storage, a read after the drop more than half.
fn cache_drop_works(probe: &Path) -> bool {
    let written = File::create(probe).and_then(|mut file| {
        // Bytes a compressing file system cannot shrink.
        let mut state = 0x9E37_79B9_7F4A_7C15u64;
        let bytes: Vec<u8> = (0..COLD_PROBE_BYTES)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                state as u8
            })
            .collect();
        file.write_all(&bytes)?;
        file.sync_all()
    });
    let storage_read = || -> Option<u64> {
        let before = process_io("read_bytes")?;
        std::fs::read(probe).ok()?;
        Some(process_io("read_bytes")?.saturating_sub(before))
    };
    let half = COLD_PROBE_BYTES as u64 / 2;
    written.is_ok()
        && storage_read().is_some()
        && storage_read().is_some_and(|cached| cached < half)
        && drop_files_from_cache(&[probe.to_path_buf()])
        && storage_read().is_some_and(|cold| cold > half)
}

const FADVISE_SCRIPT: &str = "import os, sys
for path in sys.argv[1:]:
    try:
        fd = os.open(path, os.O_RDONLY)
    except FileNotFoundError:
        continue
    os.posix_fadvise(fd, 0, 0, os.POSIX_FADV_DONTNEED)
    os.close(fd)
";

/// Drops `files` from the page cache. A file that no longer exists is
/// skipped. Returns false if the drop could not be made.
pub fn drop_files_from_cache(files: &[PathBuf]) -> bool {
    Command::new("python3")
        .args(["-I", "-c", FADVISE_SCRIPT])
        .args(files)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

/// Every file under `dir`, in its subdirectories too. A file or directory
/// the engine deletes while it is being listed is left out.
pub fn files_under(dir: &Path) -> std::io::Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    let root = dir;
    let mut pending = vec![root.to_path_buf()];
    while let Some(dir) = pending.pop() {
        let entries = match std::fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound && dir != root => {
                continue;
            }
            Err(error) => return Err(error),
        };
        for entry in entries {
            let entry = entry?;
            match entry.file_type() {
                Ok(kind) if kind.is_dir() => pending.push(entry.path()),
                Ok(kind) if kind.is_file() => files.push(entry.path()),
                _ => {}
            }
        }
    }
    files.sort();
    Ok(files)
}

/// Copies the directory `from`, with every file and every directory under
/// it, to `to`, which must not exist yet. What is neither a file nor a
/// directory is left out. If the copy fails after `to` was made, what was
/// copied is removed again, so that a copy is whole or is not there; where
/// that removal fails too, the error says so, with the path.
pub fn copy_tree(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::create_dir(to)?;
    copy_into(from, to).map_err(|error| match std::fs::remove_dir_all(to) {
        Ok(()) => error,
        Err(left) => std::io::Error::new(
            error.kind(),
            format!(
                "{error}; and what was copied to {} could not be removed: {left}",
                to.display()
            ),
        ),
    })
}

/// Copies what is in the directory `from` into the directory `to`.
fn copy_into(from: &Path, to: &Path) -> std::io::Result<()> {
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let target = to.join(entry.file_name());
        let kind = entry.file_type()?;
        if kind.is_dir() {
            std::fs::create_dir(&target)?;
            copy_into(&entry.path(), &target)?;
        } else if kind.is_file() {
            std::fs::copy(entry.path(), &target)?;
        }
    }
    Ok(())
}

/// Drops every file under `dir` from the page cache. Returns false if the
/// directory cannot be listed or the drop could not be made.
pub fn drop_dir_cache(dir: &Path) -> bool {
    files_under(dir).is_ok_and(|files| drop_files_from_cache(&files))
}

/// User-space instructions retired by one thread, counted by `perf stat`
/// attached to it, only while enabled.
///
/// `perf` starts with counting off and is switched through its control
/// FIFO, so only the measured sections count. Counts accumulate over every
/// enabled section until [`Perf::finish`].
///
/// A measurement that looks for where time goes can name more events in
/// the variable [`MORE_EVENTS`]. They are given to the same `perf` after
/// the instructions, and what a `perf` printed is then written to
/// standard error where it is stopped and its output is read
/// (`counter_output`); a write that fails is not tried again. Nothing of
/// the events goes into a report.
pub struct Perf {
    child: Child,
    control: File,
    acks: Acks,
    silent: bool,
    output: PathBuf,
    dir: PathBuf,
}

impl Drop for Perf {
    /// Leaves no `perf` behind, whatever became of the measurement.
    fn drop(&mut self) {
        self.abandon();
    }
}

/// What `perf` answers, line by line, read by a thread of its own. The
/// thread ends with this and not when `perf` does, since it has the pipe
/// open for writing too.
struct Acks {
    lines: mpsc::Receiver<String>,
    reader: Option<std::thread::JoinHandle<()>>,
    pipe: File,
}

/// The line that ends the thread of [`Acks`].
const END_OF_ACKS: &str = "end";

impl Acks {
    /// Reads `pipe`, which is open for reading and writing. None where there
    /// is no thread for it.
    fn read(pipe: File) -> Option<Acks> {
        let (sender, lines) = mpsc::channel();
        let from = pipe.try_clone().ok()?;
        let reader = std::thread::Builder::new()
            .spawn(move || {
                for line in BufReader::new(from).lines().map_while(Result::ok) {
                    if line == END_OF_ACKS {
                        return;
                    }
                    let _ = sender.send(line);
                }
            })
            .ok()?;
        Some(Acks {
            lines,
            reader: Some(reader),
            pipe,
        })
    }
}

impl Drop for Acks {
    fn drop(&mut self) {
        // `perf` may have left a part of a line there.
        let ended = write!(self.pipe, "\n{END_OF_ACKS}\n").is_ok();
        if let Some(reader) = self.reader.take().filter(|_| ended) {
            let _ = reader.join();
        }
    }
}

const PERF_ACK_TIMEOUT: Duration = Duration::from_secs(10);

/// The variable of the environment that names more events for `perf` to
/// count, as `perf stat -e` takes them
/// (`cycles:u,cache-misses,dTLB-load-misses`). Unset, or with nothing
/// but blanks in it, it changes nothing.
pub const MORE_EVENTS: &str = "LIGNIN_BENCH_PERF_EVENTS";

/// The events that [`MORE_EVENTS`] names in this process, if it names
/// any.
pub fn more_events() -> Option<String> {
    named_events(std::env::var(MORE_EVENTS).ok().as_deref())
}

fn named_events(value: Option<&str>) -> Option<String> {
    let named = value.map(str::trim).filter(|named| !named.is_empty());
    named.map(str::to_owned)
}

/// The events `perf` is asked to count: the instructions, then `more`.
pub fn perf_events(more: Option<&str>) -> String {
    match more {
        Some(more) => format!("instructions:u,{more}"),
        None => "instructions:u".to_string(),
    }
}

/// Why a run does not count the events `more` beside the instructions,
/// if it does not: the word `instructions` is in them. The count of a
/// row is read from the first line of what `perf` printed that holds that
/// word and whose first field is a number (`parse_perf_csv`), and the
/// line of an event that is named so could be taken for it. A second
/// line with the word that `perf` prints where the list has none is met
/// where the count is read (`instructions_beside_more`).
pub fn more_events_refused(more: &str) -> Option<String> {
    more.contains("instructions").then(|| {
        format!(
            "--perf: {MORE_EVENTS} names `{more}`, which has the word `instructions` in it: \
             the instructions of a row are read from the line of `perf`'s output that holds \
             that word. Name the other events alone; `instructions:u` is always asked for"
        )
    })
}

/// The instructions of what `perf` printed while it counted more events:
/// the count that `parse_perf_csv` reads, where exactly one line of the
/// output holds the word `instructions` and the third field of that
/// line, the event's name, is `instructions:u`; and none otherwise.
///
/// So there is no count where `perf` prints the word in a second line,
/// whatever event that line is of, and none where the only line with
/// the word has another third field, whether it is the harness's own
/// event under another name (`cpu_core/instructions:u/`, or with
/// another modifier) or another event's line. The row then has no
/// count, as where `perf` fails.
fn instructions_beside_more(text: &str) -> Option<u64> {
    let mut with_the_word = text.lines().filter(|line| line.contains("instructions"));
    let line = with_the_word.next()?;
    let alone = with_the_word.next().is_none();
    let named = line.split(',').nth(2) == Some("instructions:u");
    (alone && named).then(|| parse_perf_csv(text)).flatten()
}

/// What a [`Perf`] counted while it was enabled.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PerfCounts {
    /// `instructions:u`.
    pub instructions: u64,
    /// `cycles:u` and `cycles:k` together, where [`MORE_EVENTS`] names both.
    pub cycles: Option<u64>,
}

/// The two events whose sum is a row's cycles: the thread's own and the
/// kernel's for it.
const CYCLES: [&str; 2] = ["cycles:u", "cycles:k"];

/// The cycles of what `perf` printed (`text`) while it counted the events
/// `more` beside the instructions: the sum of [`CYCLES`], where `more`
/// names each of them and `text` has exactly one line of each, with a
/// count. None otherwise, so that a part of the cycles is never taken for
/// all of them.
fn cycles_beside(more: &str, text: &str) -> Option<u64> {
    CYCLES.into_iter().try_fold(0u64, |sum, event| {
        more.split(',').find(|named| named.trim() == event)?;
        let mut of_event = (text.lines()).filter(|line| line.split(',').nth(2) == Some(event));
        let line = of_event.next()?;
        if of_event.next().is_some() {
            return None;
        }
        sum.checked_add(line.split(',').next()?.trim().parse().ok()?)
    })
}

/// What is written to standard error for a counter that finished while
/// [`MORE_EVENTS`] names events: a line `# counter NAME`, where `NAME` is
/// the name of the counter's directory (`perf-load-apply-PID`, `perf-probe-PID`),
/// then `text`, which is what `perf stat -x ,` printed for it, ending in
/// a line break.
fn counter_output(dir: &Path, text: &str) -> String {
    let name = dir.file_name().unwrap_or(dir.as_os_str()).to_string_lossy();
    let end = if text.ends_with('\n') { "" } else { "\n" };
    format!("# counter {name}\n{text}{end}")
}

impl Perf {
    /// Attaches `perf stat -e instructions:u` to thread `tid`, keeping its
    /// files in a new directory `dir`. Returns `None` where `perf` is
    /// missing or refuses.
    pub fn attach(tid: u32, dir: &Path) -> Option<Perf> {
        std::fs::create_dir_all(dir).ok()?;
        let control_path = dir.join("control");
        let ack_path = dir.join("ack");
        for fifo in [&control_path, &ack_path] {
            let _ = std::fs::remove_file(fifo);
            let made = Command::new("mkfifo").arg(fifo).status().ok()?;
            if !made.success() {
                return None;
            }
        }
        let output = dir.join("perf.csv");
        // Opened read-write so neither open waits for perf to open its end.
        let control = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&control_path)
            .ok()?;
        let ack = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&ack_path)
            .ok()?;
        // Whatever can fail is done before there is a process to leave behind.
        let acks = Acks::read(ack)?;
        let child = Command::new("perf")
            // Else a thread that the measured one starts is counted with it.
            .args(["stat", "--no-inherit", "-x", ",", "-e"])
            .arg(perf_events(more_events().as_deref()))
            .arg("--delay=-1")
            .arg(format!(
                "--control=fifo:{},{}",
                control_path.display(),
                ack_path.display()
            ))
            .args(["-t", &tid.to_string(), "-o"])
            .arg(&output)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        let mut perf = Perf {
            child,
            control,
            acks,
            silent: false,
            output,
            dir: dir.to_path_buf(),
        };
        if perf.command("ping") {
            Some(perf)
        } else {
            perf.abandon();
            None
        }
    }

    /// Whether `perf` counts the calling thread's instructions here.
    pub fn works(scratch: &Path) -> bool {
        let Some(tid) = thread_id() else {
            return false;
        };
        let Some(mut perf) = Perf::attach(
            tid,
            &scratch.join(format!("perf-probe-{}", std::process::id())),
        ) else {
            return false;
        };
        let switched = perf.enable() && perf.disable();
        perf.finish().is_some() && switched
    }

    /// Whether nothing is to be had of this `perf` any more: it ended though
    /// nobody stopped it, or it did not answer a command, so that an answer
    /// that comes late would be taken for that of the next.
    pub fn is_lost(&mut self) -> bool {
        self.silent = self.silent || !matches!(self.child.try_wait(), Ok(None));
        self.silent
    }

    /// Ends `perf` as something else on the machine would.
    #[cfg(test)]
    pub(super) fn end(&mut self) {
        let mut end = Command::new("kill");
        end.arg(self.child.id().to_string());
        assert!(end.status().unwrap().success());
        self.child.wait().unwrap();
    }

    fn command(&mut self, command: &str) -> bool {
        self.silent = self.silent || !self.answered(command);
        !self.silent
    }

    fn answered(&mut self, command: &str) -> bool {
        if writeln!(self.control, "{command}").is_err() {
            return false;
        }
        // perf writes each "ack\n" with its C string terminator.
        matches!(
            self.acks.lines.recv_timeout(PERF_ACK_TIMEOUT),
            Ok(line) if line.trim_matches(|c: char| c.is_whitespace() || c == '\0') == "ack"
        )
    }

    /// Starts counting.
    pub fn enable(&mut self) -> bool {
        self.command("enable")
    }

    /// Stops counting.
    pub fn disable(&mut self) -> bool {
        self.command("disable")
    }

    /// Stops `perf` and returns what it counted while enabled.
    pub fn finish(mut self) -> Option<PerfCounts> {
        let stopped = Command::new("kill")
            .args(["-INT", &self.child.id().to_string()])
            .status()
            .is_ok_and(|status| status.success());
        if !stopped {
            self.abandon();
            return None;
        }
        if !matches!(ended_within(&mut self.child, PERF_ACK_TIMEOUT), Ok(Some(_))) {
            self.abandon();
            return None;
        }
        let text = std::fs::read_to_string(&self.output).ok();
        let _ = std::fs::remove_dir_all(&self.dir);
        let text = text?;
        let Some(more) = more_events() else {
            return parse_perf_csv(&text).map(|instructions| PerfCounts {
                instructions,
                cycles: None,
            });
        };
        let shown = counter_output(&self.dir, &text);
        let _ = std::io::stderr().write_all(shown.as_bytes());
        instructions_beside_more(&text).map(|instructions| PerfCounts {
            instructions,
            cycles: cycles_beside(&more, &text),
        })
    }

    fn abandon(&mut self) {
        let _ = self.child.kill();
        let _ = ended_within(&mut self.child, PERF_ACK_TIMEOUT);
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// How `child` ended, or none where it still runs after `limit`.
pub(super) fn ended_within(
    child: &mut Child,
    limit: Duration,
) -> std::io::Result<Option<ExitStatus>> {
    let began = Instant::now();
    loop {
        let ended = child.try_wait()?;
        if ended.is_some() || began.elapsed() >= limit {
            return Ok(ended);
        }
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// The count of the `instructions:u` line of `perf stat -x ,` output.
fn parse_perf_csv(text: &str) -> Option<u64> {
    text.lines()
        .filter(|line| line.contains("instructions"))
        .find_map(|line| line.split(',').next()?.trim().parse().ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_copy_of_a_directory_is_whole_or_not_there() {
        let dir = tempfile::tempdir().unwrap();
        let from = dir.path().join("from");
        std::fs::create_dir_all(from.join("inner")).unwrap();
        std::fs::write(from.join("a"), b"one").unwrap();
        std::fs::write(from.join("inner").join("b"), b"two").unwrap();

        let to = dir.path().join("to");
        copy_tree(&from, &to).unwrap();
        assert_eq!(std::fs::read(to.join("a")).unwrap(), b"one");
        assert_eq!(std::fs::read(to.join("inner").join("b")).unwrap(), b"two");

        // A copy onto what is there is refused, and what is there stays.
        let refused = copy_tree(&from, &to).unwrap_err();
        assert_eq!(refused.kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read(to.join("a")).unwrap(), b"one");

        // A copy that fails after its directory was made leaves none.
        let partial = dir.path().join("partial");
        assert!(copy_tree(&dir.path().join("missing"), &partial).is_err());
        assert!(!partial.exists());
    }

    #[test]
    fn the_cgroup_of_the_process_and_the_mount_of_a_file_are_read_to_the_line_feed() {
        // A group's name can end in a carriage return, which is no end of
        // a line here: the group beside it without one is another group.
        assert_eq!(membership("1:name=x:/y\n0::/run\r\n"), Some("/run\r"));
        assert_eq!(membership("0::/run\n"), Some("/run"));
        assert_eq!(membership("1:cpu:/run\n"), None);
        assert_eq!(
            mount_of("pos:\t0\nflags:\t0100000\nmnt_id:\t35\nino:\t77\n"),
            Some(35)
        );
        assert_eq!(mount_of("pos:\t0\n"), None);
        assert_eq!(mount_of("mnt_id:\tnone\n"), None);
    }

    #[test]
    fn the_directory_of_a_cgroup_is_known_in_one_layout_of_the_mounts() {
        let dir = |mountinfo: &str, group: &str| {
            cgroup_dir(mountinfo, group)
                .map(|(_, dir)| dir.to_string_lossy().trim_end_matches('/').to_owned())
        };
        let found = |path: &str| Some(path.to_owned());
        let sys = "24 30 0:22 / /sys rw,nosuid - sysfs sysfs rw\n";
        let whole = "35 24 0:30 / /sys/fs/cgroup rw,nosuid,nodev - cgroup2 cgroup2 rw,nsdelegate\n";
        let usual = format!("{sys}{whole}36 24 0:31 / /sys/fs/bpf rw - bpf bpf rw\n");
        assert_eq!(
            dir(&usual, "/system.slice/run.service"),
            found("/sys/fs/cgroup/system.slice/run.service")
        );
        assert_eq!(dir(&usual, "/"), found("/sys/fs/cgroup"));
        // With the id of the mount, which the opened file is checked by.
        assert_eq!(cgroup_dir(&usual, "/run").map(|(mount, _)| mount), Some(35));
        assert_eq!(dir(&usual, "/run\r"), found("/sys/fs/cgroup/run\r"));
        // A path that climbs, or that is none, names no directory.
        assert_eq!(dir(&usual, "/../sibling"), None);
        assert_eq!(dir(&usual, "/a/../../b"), None);
        assert_eq!(dir(&usual, "run"), None);

        // A part of the hierarchy mounted there: its paths are not the
        // group's.
        let part = "35 24 0:30 /team /sys/fs/cgroup rw - cgroup2 cgroup2 rw\n";
        assert_eq!(dir(part, "/team/run"), None);
        // A second mount there covers the first, and a mount under it
        // covers a part of it: whichever is seen is not known.
        assert_eq!(dir(&format!("{part}{whole}"), "/team/run"), None);
        assert_eq!(dir(&format!("{whole}{whole}"), "/run"), None);
        let over = "40 35 0:40 / /sys/fs/cgroup/run rw - tmpfs tmpfs rw\n";
        assert_eq!(dir(&format!("{whole}{over}"), "/run"), None);
        let hybrid = "35 24 0:30 / /sys/fs/cgroup ro - tmpfs tmpfs ro\n\
                      36 35 0:31 / /sys/fs/cgroup/unified rw - cgroup2 cgroup2 rw\n";
        assert_eq!(dir(hybrid, "/run"), None);
        // The hierarchy mounted elsewhere only, or not at all.
        let elsewhere = "35 24 0:30 / /mnt/cg rw - cgroup2 cgroup2 rw\n";
        assert_eq!(dir(elsewhere, "/run"), None);
        assert_eq!(dir(sys, "/run"), None);
        assert_eq!(dir("", "/run"), None);
        // A line that is no line of the table.
        assert_eq!(dir(&format!("{whole}nonsense\n"), "/run"), None);

        // A path beside it whose name only begins alike is another place,
        // also where it holds a space that is no ASCII space, which the
        // table writes as it is.
        let beside = "41 24 0:41 / /sys/fs/cgroup2 rw - cgroup2 cgroup2 rw\n\
                      42 24 0:42 / /sys/fs/cgroup\u{a0}one rw - cgroup2 cgroup2 rw\n";
        assert_eq!(
            dir(&format!("{whole}{beside}"), "/run"),
            found("/sys/fs/cgroup/run")
        );
    }

    #[test]
    fn load_averages_parse_from_both_systems() {
        assert_eq!(
            parse_load_average("0.52 0.58 0.59 1/467 12345\n"),
            Some([0.52, 0.58, 0.59])
        );
        assert_eq!(
            parse_load_average("{ 3.10 2.85 2.70 }"),
            Some([3.10, 2.85, 2.70])
        );
        assert_eq!(parse_load_average("1.0 x 2.0"), None);
        assert_eq!(parse_load_average("1.0"), None);
    }

    #[test]
    fn perf_csv_gives_the_instruction_count() {
        let text =
            "# started on Wed Nov 18 10:00:00 2026\n\n123456789,,instructions:u,1000,100.00,,\n";
        assert_eq!(parse_perf_csv(text), Some(123_456_789));
        assert_eq!(
            parse_perf_csv("<not counted>,,instructions:u,0,0.00,,\n"),
            None
        );
        assert_eq!(parse_perf_csv(""), None);
        // More events follow the instructions, whose line is the count.
        let more = "# started\n\n123,,instructions:u,5,100.00,0.5,insn per cycle\n\
                    9,,cycles:u,5,100.00,,\n";
        assert_eq!(parse_perf_csv(more), Some(123));
    }

    #[test]
    fn more_events_are_those_the_variable_names_after_the_instructions() {
        assert_eq!(named_events(None), None);
        assert_eq!(named_events(Some("")), None);
        assert_eq!(named_events(Some(" \n")), None);
        let named = named_events(Some(" cycles:u,cache-misses\n"));
        assert_eq!(named.as_deref(), Some("cycles:u,cache-misses"));
        assert_eq!(perf_events(None), "instructions:u");
        assert_eq!(
            perf_events(named.as_deref()),
            "instructions:u,cycles:u,cache-misses"
        );
        // The variable of this process is read through the same rule.
        assert_eq!(
            more_events(),
            named_events(std::env::var(MORE_EVENTS).ok().as_deref())
        );
    }

    #[test]
    fn events_with_the_word_instructions_are_refused() {
        assert_eq!(more_events_refused("cycles:u,cycles:k,cache-misses"), None);
        for named in [
            "instructions:k",
            "cycles:u,instructions:u",
            "cpu/event=0x3c,name=instructions:u/",
        ] {
            let why = more_events_refused(named).expect("refused");
            assert!(
                why.starts_with("--perf: LIGNIN_BENCH_PERF_EVENTS names `") && why.contains(named),
                "{why}"
            );
        }
        // What the rule is for: such a line would be read as the count.
        let taken = "<not counted>,,instructions:u,0,0.00,,\n9,,instructions:k,5,100.00,,\n";
        assert_eq!(parse_perf_csv(taken), Some(9));
    }

    #[test]
    fn a_count_beside_more_events_is_of_the_one_line_with_the_word() {
        let plain = "# started\n\n123,,instructions:u,5,100.00,0.5,insn per cycle\n\
                     9,,cycles:u,5,100.00,,\n";
        assert_eq!(instructions_beside_more(plain), Some(123));
        let none = "<not counted>,,instructions:u,0,0.00,,\n9,,cycles:u,5,100.00,,\n";
        assert_eq!(instructions_beside_more(none), None);
        // A second line with the word, of whatever event and in either
        // order, with a count of the instructions and without one: an
        // event with the word in its name, one under the very name, and
        // the line of one counting unit beside the plain line.
        let others = [
            "probe:instructions_done",
            "instructions:u",
            "instructions:k",
            "cpu_core/instructions:u/",
            "cycles:u,5,100.00,1.0,per instructions",
        ];
        for other in others {
            for instructions in ["<not supported>", "123"] {
                let own = format!("{instructions},,instructions:u,5,100.00,,\n");
                let second = format!("9,,{other},5,100.00,,\n");
                for text in [format!("{own}{second}"), format!("{second}{own}")] {
                    assert_eq!(instructions_beside_more(&text), None, "{text}");
                }
            }
        } // The lines of two counting units, with no plain line.
        let units = "<not counted>,,cpu_atom/instructions:u/,0,0.00,,\n\
                     55,,cpu_core/instructions:u/,5,100.00,,\n";
        assert_eq!(parse_perf_csv(units), Some(55));
        assert_eq!(instructions_beside_more(units), None);
        // One line with the word that is not named `instructions:u`.
        for name in [
            "instructions:uH",
            "instructions:k",
            "cpu_core/instructions:u/",
            "cpu_core/instructions/u",
            "probe:instructions_done",
        ] {
            let text = format!("9,,{name},5,100.00,,\n7,,cycles:u,5,100.00,,\n");
            assert_eq!(parse_perf_csv(&text), Some(9), "{name}");
            assert_eq!(instructions_beside_more(&text), None, "{name}");
        }
        assert_eq!(instructions_beside_more("instructions\n"), None);
        assert_eq!(instructions_beside_more("9,,cycles:u,5,100.00,,\n"), None);
        assert_eq!(instructions_beside_more(""), None);
    }

    #[test]
    fn the_file_system_is_of_the_nearest_mount_and_what_is_held_is_both_counts() {
        let mounts =
            "/dev/a / xfs rw 0 0\ntmpfs /dev/shm tmpfs rw 0 0\n/dev/b /dev/shm ext4 rw 0 0\n";
        let of = |path: &str| file_system_of(mounts, Path::new(path));
        assert_eq!(of("/work/x").as_deref(), Some("xfs"));
        assert_eq!(of("/dev/shmem").as_deref(), Some("xfs"));
        assert_eq!(of("/dev/shm/x").as_deref(), Some("ext4"));
        assert_eq!(file_system_of("", Path::new("/")), None);
        assert_eq!(held_bytes("anon 5\nfile 9\nshmem 7\n"), Some(12));
        assert_eq!(held_bytes("anon 5\nanon_thp 9\n"), None);
    }

    /// The cycles of a row are the thread's own and the kernel's, or none:
    /// never one of the two alone.
    #[test]
    fn the_cycles_are_both_counts_or_none() {
        let both = "9,,instructions:u,1,100.00,,\n5,,cycles:u,1,100.00,,\n2,,cycles:k,1,100.00,,\n";
        assert_eq!(cycles_beside("cycles:u,cycles:k", both), Some(7));
        assert_eq!(
            cycles_beside("cycles:k, task-clock ,cycles:u", both),
            Some(7)
        );
        assert_eq!(cycles_beside("cycles:u", both), None);
        let uncounted = "5,,cycles:u,1,100.00,,\n<not counted>,,cycles:k,0,0.00,,\n";
        assert_eq!(cycles_beside("cycles:u,cycles:k", uncounted), None);
        let twice = format!("{both}1,,cycles:u,1,100.00,,\n");
        assert_eq!(cycles_beside("cycles:u,cycles:k", &twice), None);
    }

    #[test]
    fn what_perf_printed_is_shown_under_the_counters_name() {
        let dir = Path::new("/scratch/perf-load-apply");
        assert_eq!(
            counter_output(dir, "1,,instructions:u,2,100.00,,\n"),
            "# counter perf-load-apply\n1,,instructions:u,2,100.00,,\n"
        );
        assert_eq!(
            counter_output(dir, "1,,cycles:u"),
            "# counter perf-load-apply\n1,,cycles:u\n"
        );
        assert_eq!(counter_output(Path::new("/"), ""), "# counter /\n\n");
    }

    #[test]
    fn an_aarch64_cpu_is_named_by_its_codes() {
        let neoverse_n1 = "processor\t: 0\nBogoMIPS\t: 243.75\nFeatures\t: fp asimd evtstrm \
            aes pmull sha1 sha2 crc32 atomics fphp asimdhp cpuid asimdrdm lrcpc dcpop asimddp\n\
            CPU implementer\t: 0x41\nCPU architecture: 8\nCPU variant\t: 0x3\n\
            CPU part\t: 0xd0c\nCPU revision\t: 1\n\n";
        assert_eq!(field(neoverse_n1, "model name"), None);
        assert_eq!(arm_cpu_name(neoverse_n1).as_deref(), Some("Arm part 0xd0c"));
        let unknown_maker = "CPU implementer\t: 0x99\nCPU part\t: 0x001\n";
        assert_eq!(
            arm_cpu_name(unknown_maker).as_deref(),
            Some("implementer 0x99 part 0x001")
        );
        assert_eq!(arm_cpu_name("CPU implementer\t: 0x41\n"), None);
        assert_eq!(
            arm_cpu_name("CPU implementer\t: 41\nCPU part\t: 0xd0c\n"),
            None
        );
        assert_eq!(arm_cpu_name(""), None);
    }

    #[test]
    fn a_model_name_is_taken_from_cpuinfo_or_lscpu() {
        let x86 = "processor\t: 0\nvendor_id\t: AuthenticAMD\n\
            model name\t: AMD Ryzen AI Max+ 395\nflags\t\t: fpu vme\n";
        assert_eq!(field(x86, "model name"), Some("AMD Ryzen AI Max+ 395"));
        assert_eq!(field("model name\t:\n", "model name"), None);
        let lscpu = "Architecture:             aarch64\n  CPU op-mode(s):         64-bit\n\
            Vendor ID:                ARM\n  Model name:             Neoverse-N1\n";
        assert_eq!(lscpu_model_name(lscpu).as_deref(), Some("Neoverse-N1"));
        assert_eq!(lscpu_model_name("Model name: -\n"), None);
        assert_eq!(lscpu_model_name("Vendor ID: ARM\n"), None);
    }

    #[test]
    fn the_machine_describes_itself() {
        let machine = Machine::detect(Some("test".to_string()));
        assert_eq!(machine.label.as_deref(), Some("test"));
        assert_eq!(machine.os, std::env::consts::OS);
        assert!(machine.logical_cpus > 0);
        if cfg!(target_os = "linux") {
            assert!(machine.cpu.is_some());
            assert!(machine.memory_bytes.is_some());
            assert!(load_average().is_some());
            assert!(thread_cpu_ns().is_some());
            assert!(thread_id().is_some());
        }
    }

    /// A thread that runs 20 ms of CPU and ends is counted among the
    /// others. The reading thread's own run between the two clocks of one
    /// reading is microseconds, so half of the 20 ms is a bound that only
    /// a reading that missed the thread could fail.
    #[test]
    fn the_other_threads_cpu_is_what_they_ran() {
        let before = CpuClocks::now();
        let spun = std::thread::spawn(|| {
            let start = CpuClocks::now().thread;
            let mut ran = 0;
            while ran < 20_000_000 {
                ran = CpuClocks::now().thread - start;
            }
            ran
        })
        .join()
        .expect("the spinning thread");
        let after = CpuClocks::now();
        assert!(spun >= 20_000_000);
        assert!(after.others_since(&before) >= spun / 2);

        let earlier = CpuClocks {
            process: 1_000,
            thread: 400,
        };
        let later = CpuClocks {
            process: 1_900,
            thread: 600,
        };
        assert_eq!(later.others_since(&earlier), 700);
        assert_eq!(earlier.others_since(&later), 0);
        let behind = CpuClocks {
            process: 1_100,
            thread: 900,
        };
        assert_eq!(behind.others_since(&earlier), 0);

        // A run of the reading thread inside a reading, behind the read of
        // the process's clock: off the count where the reading is the later
        // one, on it where the reading is the earlier one.
        let run_inside = |reading: CpuClocks| CpuClocks {
            thread: reading.thread + 50,
            ..reading
        };
        assert_eq!(run_inside(later).others_since(&earlier), 650);
        assert_eq!(later.others_since(&run_inside(earlier)), 750);
    }

    #[test]
    fn the_commit_is_read_from_git_or_missing() {
        let here = Path::new(env!("CARGO_MANIFEST_DIR"));
        if let Some(commit) = source_commit(here) {
            assert!(commit.len() >= 40);
        }
        assert_eq!(source_commit(Path::new("/nonexistent/lignin")), None);
        assert_eq!(command_output("false", &[]), None);
    }

    /// Whether `dir` is on a file system that keeps its files in memory, a
    /// `tmpfs` or a `ramfs`, as `statfs` names the file system of the
    /// directory itself.
    fn in_memory(dir: &Path) -> bool {
        const TMPFS: i128 = 0x0102_1994;
        const RAMFS: i128 = 0x8584_58f6;
        let of_dir = rustix::fs::statfs(dir).expect("the file system of the directory");
        // The kind is a signed word on some machines.
        matches!(i128::from(of_dir.f_type) & 0xffff_ffff, TMPFS | RAMFS)
    }

    #[test]
    fn file_cache_drops_are_checked_before_they_are_used() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a"), b"data").unwrap();
        std::fs::create_dir(dir.path().join("sub")).unwrap();
        let method = ColdMethod::detect(dir.path());
        assert!(!dir.path().join("cold-probe").exists());
        if method == ColdMethod::ReopenAndDropFileCache {
            assert!(drop_dir_cache(dir.path()));
            assert!(drop_files_from_cache(&[dir.path().join("missing")]));
            assert!(process_io("read_bytes").is_some());
        }
        // Files that are kept in memory have no storage to be read from
        // again, so nothing is claimed of the method there.
        if cfg!(target_os = "linux")
            && Path::new("/usr/bin/python3").exists()
            && !in_memory(dir.path())
        {
            assert_eq!(method, ColdMethod::ReopenAndDropFileCache);
        }
        assert!(!drop_dir_cache(&dir.path().join("missing")));
        std::fs::write(dir.path().join("sub").join("b"), b"nested").unwrap();
        assert_eq!(
            files_under(dir.path()).unwrap(),
            vec![dir.path().join("a"), dir.path().join("sub").join("b")]
        );
        assert!(files_under(&dir.path().join("missing")).is_err());
        assert!(!cache_drop_works(&dir.path().join("missing").join("probe")));
        assert_eq!(process_io("no_such_field"), None);
    }

    #[test]
    fn a_tree_is_copied_with_its_directories() {
        let dir = tempfile::tempdir().unwrap();
        let from = dir.path().join("from");
        std::fs::create_dir_all(from.join("sub").join("empty")).unwrap();
        std::fs::write(from.join("a"), b"one").unwrap();
        std::fs::write(from.join("sub").join("b"), b"two").unwrap();
        let to = dir.path().join("to");
        copy_tree(&from, &to).unwrap();
        assert_eq!(std::fs::read(to.join("a")).unwrap(), b"one");
        assert_eq!(std::fs::read(to.join("sub").join("b")).unwrap(), b"two");
        assert!(to.join("sub").join("empty").is_dir());
        // A copy over what is there, and of what is not, is refused.
        assert!(copy_tree(&from, &to).is_err());
        assert!(copy_tree(&dir.path().join("missing"), &dir.path().join("other")).is_err());
    }

    #[test]
    fn the_reads_of_a_cgroup_are_summed_over_its_devices() {
        let text = "253:0 rbytes=4096 wbytes=8192 rios=1 wios=2 dbytes=0 dios=0\n\
                    8:16 rbytes=1000 wbytes=0 rios=3 wios=0 dbytes=0 dios=0\n";
        assert_eq!(device_reads(text), (4, 5_096));
        assert_eq!(device_reads(""), (0, 0));
        assert_eq!(device_reads("253:0 rios=many rbytes=7"), (0, 7));
    }

    #[test]
    fn storage_reads_are_differences_of_the_counts_both_readings_have() {
        let earlier = StorageReads {
            process_bytes: Some(10),
            process_calls: Some(4),
            device_reads: None,
            device_bytes: Some(100),
        };
        let later = StorageReads {
            process_bytes: Some(30),
            process_calls: Some(3),
            device_reads: Some(9),
            device_bytes: None,
        };
        assert_eq!(
            later.since(&earlier),
            StorageReads {
                process_bytes: Some(20),
                process_calls: Some(0),
                device_reads: None,
                device_bytes: None,
            }
        );
        // A reading takes the process's counts from the file `process_io`
        // reads, and both counts of the cgroup from one file.
        let now = StorageReads::now();
        assert_eq!(now.process_calls.is_some(), process_io("syscr").is_some());
        assert_eq!(now.device_reads.is_some(), now.device_bytes.is_some());
    }

    #[test]
    fn the_memory_of_a_process_is_told_apart_from_its_files() {
        let status = "Name:\tx\nRssAnon:\t  300 kB\nRssFile:\t 10 kB\n";
        assert_eq!(anonymous_bytes(status), Some(300 * 1024));
        assert_eq!(anonymous_bytes("VmRSS: 1 kB"), None);
        let stat = "anon 5\nfile 1000\nfile_mapped 7\nshmem 400\n";
        assert_eq!(cached_bytes(stat), Some(600));
        assert_eq!(cached_bytes("file 1000"), None);
        if cfg!(target_os = "linux") {
            let dir = tempfile::tempdir().unwrap();
            std::fs::write(dir.path().join("a"), [1; 5_000]).unwrap();
            let now = InMemory::now(Some(3), dir.path());
            assert_eq!(now.cache, Some(3));
            assert!(now.process.unwrap() > 100_000, "{now:?}");
            if file_system(dir.path()).as_deref() == Some("tmpfs") {
                assert_eq!(now.files, Some(5_000));
            }
        }
    }

    /// A thread that the measured one starts while it is counted, as an
    /// engine does that is opened then, is not in the count.
    #[test]
    fn a_counter_counts_no_thread_that_the_measured_one_starts() {
        let dir = tempfile::tempdir().unwrap();
        let spin = |rounds: u64| (0..rounds).fold(1u64, |sum, one| std::hint::black_box(sum ^ one));
        let Some(mut perf) =
            thread_id().and_then(|tid| Perf::attach(tid, &dir.path().join("perf-own")))
        else {
            println!("`perf` counts nothing here");
            return;
        };
        assert!(perf.enable());
        std::thread::spawn(move || spin(20_000_000)).join().unwrap();
        assert!(perf.disable());
        let Some(counts) = perf.finish() else {
            println!("`perf` gave no count here");
            return;
        };
        // The other thread ran 20 million rounds of several each.
        assert!(counts.instructions < 5_000_000, "{}", counts.instructions);
    }

    /// A `perf` that something ended is seen without a command, also after
    /// its last answer, and is waited for no more.
    #[test]
    fn a_counter_whose_perf_was_ended_is_lost() {
        let (Some(tid), Ok(dir)) = (thread_id(), tempfile::tempdir()) else {
            return;
        };
        let Some(mut perf) = Perf::attach(tid, &dir.path().join("perf-ended")) else {
            return;
        };
        assert!(perf.enable() && perf.disable() && !perf.is_lost());
        perf.end();
        assert!(perf.is_lost());
        let asked = Instant::now();
        assert!((0..100).all(|_| !perf.enable()));
        assert!(asked.elapsed() < PERF_ACK_TIMEOUT / 2);
    }

    /// A measurement that ends in an error leaves no `perf` running.
    #[test]
    fn a_counter_that_is_dropped_ends_its_perf() {
        let (Some(tid), Ok(dir)) = (thread_id(), tempfile::tempdir()) else {
            return;
        };
        let files = dir.path().join("perf-dropped");
        let Some(perf) = Perf::attach(tid, &files) else {
            return;
        };
        let process = PathBuf::from(format!("/proc/{}", perf.child.id()));
        assert!(process.exists() && files.exists());
        drop(perf);
        assert!(!process.exists() && !files.exists());
    }

    /// A counter leaves no thread behind: a sitting makes some hundreds.
    #[test]
    fn a_counter_ends_the_thread_that_reads_its_answers() {
        let (Some(tid), Ok(dir)) = (thread_id(), tempfile::tempdir()) else {
            return;
        };
        let Some(perf) = Perf::attach(tid, &dir.path().join("perf-ends")) else {
            return;
        };
        let reader = perf.acks.reader.as_ref().unwrap();
        let (sender, ended) = mpsc::channel();
        let watched = reader.thread().id();
        assert!(!reader.is_finished());
        std::thread::spawn(move || {
            let _ = perf.finish();
            let _ = sender.send(watched);
        });
        assert_eq!(ended.recv_timeout(Duration::from_secs(60)), Ok(watched));
    }

    #[test]
    fn perf_counts_only_enabled_sections_where_it_works() {
        let (Some(tid), Ok(dir)) = (thread_id(), tempfile::tempdir()) else {
            return;
        };
        let Some(mut perf) = Perf::attach(tid, &dir.path().join("perf")) else {
            return;
        };
        assert!(perf.enable());
        let mut sum = 0u64;
        for n in 0..1_000_000u64 {
            sum = std::hint::black_box(sum.wrapping_add(n * n));
        }
        assert!(perf.disable());
        let count = perf.finish().expect("perf counted").instructions;
        assert!(
            count > 1_000_000,
            "{count} instructions for a million steps"
        );
    }
}
