use factory_core::WorkerResources;
use std::path::Path;

#[derive(Default)]
pub(crate) struct ResourceSampler {
    cpu: Option<CpuTimes>,
}

#[derive(Clone, Copy)]
struct CpuTimes {
    busy: u64,
    idle: u64,
}

impl CpuTimes {
    fn usage_since(self, previous: Self) -> Option<f32> {
        let busy = self.busy.checked_sub(previous.busy)? as f64;
        let idle = self.idle.checked_sub(previous.idle)? as f64;
        (busy + idle > 0.0).then(|| (100.0 * busy / (busy + idle)) as f32)
    }
}

impl ResourceSampler {
    pub(crate) fn sample(&mut self, root: &Path) -> Option<WorkerResources> {
        let cpu = cpu_times();
        let previous = std::mem::replace(&mut self.cpu, cpu);
        let worktrees = root.join("worktrees");
        let volume = if worktrees.try_exists().ok()? {
            worktrees.as_path()
        } else {
            root
        };
        let (disk_free_bytes, disk_total_bytes) = disk(volume)?;
        let (mem_used_bytes, mem_total_bytes) = memory()?;
        let sample = WorkerResources {
            cpu_cores: cpu_cores()?,
            cpu_usage_pct: cpu
                .zip(previous)
                .and_then(|(now, then)| now.usage_since(then)),
            mem_used_bytes,
            mem_total_bytes,
            disk_free_bytes,
            disk_total_bytes,
        };
        sample.is_valid().then_some(sample)
    }
}

#[cfg(unix)]
fn cpu_cores() -> Option<u32> {
    // SAFETY: This sysconf query takes no pointers.
    u32::try_from(unsafe { libc::sysconf(libc::_SC_NPROCESSORS_ONLN) }).ok()
}

#[cfg(unix)]
fn disk(path: &Path) -> Option<(u64, u64)> {
    let fs = rustix::fs::statvfs(path).ok()?;
    Some((
        fs.f_bavail.checked_mul(fs.f_frsize)?,
        fs.f_blocks.checked_mul(fs.f_frsize)?,
    ))
}

#[cfg(target_os = "linux")]
use linux::{cpu_times, memory};

#[cfg(target_os = "linux")]
mod linux {
    use super::CpuTimes;
    use std::{
        fs::{File, read_to_string},
        io::{BufRead, BufReader},
    };

    pub(super) fn cpu_times() -> Option<CpuTimes> {
        let stat = BufReader::new(File::open("/proc/stat").ok()?)
            .lines()
            .next()?
            .ok()?;
        parse_cpu(&stat)
    }

    fn parse_cpu(stat: &str) -> Option<CpuTimes> {
        let mut fields = stat.split_ascii_whitespace();
        if fields.next()? != "cpu" {
            return None;
        }
        let mut ticks = [0u64; 8];
        for tick in &mut ticks {
            *tick = fields.next()?.parse().ok()?;
        }
        // Guest time is already included in user and nice.
        let [user, nice, system, idle, iowait, irq, softirq, steal] = ticks;
        Some(CpuTimes {
            busy: [user, nice, system, irq, softirq, steal]
                .into_iter()
                .try_fold(0, u64::checked_add)?,
            idle: idle.checked_add(iowait)?,
        })
    }

    pub(super) fn memory() -> Option<(u64, u64)> {
        parse_memory(&read_to_string("/proc/meminfo").ok()?)
    }

    fn parse_memory(info: &str) -> Option<(u64, u64)> {
        let bytes = |key: &str| {
            let mut row = info
                .lines()
                .find_map(|line| line.strip_prefix(key))?
                .split_ascii_whitespace();
            let kib = row.next()?.parse::<u64>().ok()?;
            (row.next()? == "kB").then_some(())?;
            kib.checked_mul(1024)
        };
        let total = bytes("MemTotal:")?;
        Some((total.checked_sub(bytes("MemAvailable:")?)?, total))
    }

    #[test]
    fn proc_metrics_use_aggregate_cpu_and_available_memory() {
        let before = parse_cpu("cpu 100 10 20 500 25 5 10 1 33 4").unwrap();
        let after = parse_cpu("cpu 130 10 25 550 30 5 10 1 63 4").unwrap();
        assert_eq!(after.usage_since(before), Some((3500.0_f64 / 90.0) as f32));
        assert_eq!(
            parse_memory("MemTotal: 100 kB\nMemFree: 20 kB\nMemAvailable: 60 kB"),
            Some((40960, 102400))
        );
        assert!(parse_memory("MemTotal: 100 kB\nMemAvailable: 110 kB").is_none());
    }
}

#[cfg(target_os = "macos")]
use macos::{cpu_times, memory};

#[cfg(target_os = "macos")]
mod macos {
    use super::CpuTimes;
    use std::{mem::MaybeUninit, ptr};

    unsafe extern "C" {
        fn mach_port_deallocate(
            task: libc::mach_port_t,
            name: libc::mach_port_t,
        ) -> libc::kern_return_t;
    }

    #[allow(deprecated)] // libc marks its Mach port bindings deprecated.
    fn with_host<T>(f: impl FnOnce(libc::mach_port_t) -> T) -> T {
        // SAFETY: The acquired send right is released once after the synchronous query.
        unsafe {
            let host = libc::mach_host_self();
            let result = f(host);
            mach_port_deallocate(libc::mach_task_self(), host);
            result
        }
    }

    pub(super) fn cpu_times() -> Option<CpuTimes> {
        let mut info = MaybeUninit::<libc::host_cpu_load_info>::uninit();
        let mut count = libc::HOST_CPU_LOAD_INFO_COUNT;
        // SAFETY: The buffer has room for the requested number of Mach integers.
        let result = with_host(|host| unsafe {
            libc::host_statistics(
                host,
                libc::HOST_CPU_LOAD_INFO,
                info.as_mut_ptr().cast(),
                &mut count,
            )
        });
        if result != libc::KERN_SUCCESS || count != libc::HOST_CPU_LOAD_INFO_COUNT {
            return None;
        }
        // SAFETY: A successful full-size query initialized the CPU counters.
        let [user, system, idle, nice] = unsafe { info.assume_init() }.cpu_ticks.map(u64::from);
        Some(CpuTimes {
            busy: user + system + nice,
            idle,
        })
    }

    pub(super) fn memory() -> Option<(u64, u64)> {
        let mut info = MaybeUninit::<libc::vm_statistics64>::uninit();
        let mut count = libc::HOST_VM_INFO64_COUNT;
        // SAFETY: The buffer has room for the requested number of Mach integers.
        let result = with_host(|host| unsafe {
            libc::host_statistics64(
                host,
                libc::HOST_VM_INFO64,
                info.as_mut_ptr().cast(),
                &mut count,
            )
        });
        if result != libc::KERN_SUCCESS || count != libc::HOST_VM_INFO64_COUNT {
            return None;
        }
        let mut total = 0u64;
        let mut len = size_of::<u64>();
        // SAFETY: sysctl receives a writable u64 and its size. sysconf takes no pointers.
        let (result, page_size) = unsafe {
            (
                libc::sysctlbyname(
                    c"hw.memsize".as_ptr(),
                    ptr::from_mut(&mut total).cast(),
                    &mut len,
                    ptr::null_mut(),
                    0,
                ),
                libc::sysconf(libc::_SC_PAGESIZE),
            )
        };
        if result != 0 || len != size_of::<u64>() || page_size <= 0 {
            return None;
        }
        // SAFETY: A successful full-size query initialized the VM counters.
        let info = unsafe { info.assume_init() };
        let used_pages = u64::from(info.internal_page_count)
            .saturating_sub(u64::from(info.purgeable_count))
            + u64::from(info.wire_count)
            + u64::from(info.compressor_page_count);
        Some((used_pages.checked_mul(page_size as u64)?.min(total), total))
    }
}

#[cfg(windows)]
use windows::{cpu_cores, cpu_times, disk, memory};

#[cfg(windows)]
mod windows {
    use super::{CpuTimes, Path};
    use std::{os::windows::ffi::OsStrExt, ptr};
    use windows_sys::Win32::{
        Foundation::FILETIME,
        Storage::FileSystem::GetDiskFreeSpaceExW,
        System::{
            SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX},
            Threading::{
                ALL_PROCESSOR_GROUPS, GetActiveProcessorCount, GetActiveProcessorGroupCount,
                GetSystemTimes,
            },
        },
    };

    pub(super) fn cpu_cores() -> Option<u32> {
        // SAFETY: This query takes no pointers.
        Some(unsafe { GetActiveProcessorCount(ALL_PROCESSOR_GROUPS) })
    }

    pub(super) fn cpu_times() -> Option<CpuTimes> {
        let (mut idle, mut kernel, mut user) = (
            FILETIME::default(),
            FILETIME::default(),
            FILETIME::default(),
        );
        // SAFETY: The three output pointers refer to distinct writable FILETIME values.
        unsafe {
            // shortcut: GetSystemTimes is group-local on large hosts, use a host-wide counter if multi-group utilization is needed.
            if GetActiveProcessorGroupCount() != 1
                || GetSystemTimes(&mut idle, &mut kernel, &mut user) == 0
            {
                return None;
            }
        }
        let ticks =
            |time: FILETIME| (u64::from(time.dwHighDateTime) << 32) | u64::from(time.dwLowDateTime);
        let idle = ticks(idle);
        Some(CpuTimes {
            busy: ticks(kernel).checked_sub(idle)?.checked_add(ticks(user))?,
            idle,
        })
    }

    pub(super) fn memory() -> Option<(u64, u64)> {
        let mut info = MEMORYSTATUSEX {
            dwLength: size_of::<MEMORYSTATUSEX>() as u32,
            ..Default::default()
        };
        // SAFETY: info is writable and dwLength is set to its ABI size.
        if unsafe { GlobalMemoryStatusEx(&mut info) } == 0 {
            return None;
        }
        Some((
            info.ullTotalPhys.checked_sub(info.ullAvailPhys)?,
            info.ullTotalPhys,
        ))
    }

    pub(super) fn disk(path: &Path) -> Option<(u64, u64)> {
        let mut path: Vec<_> = path.as_os_str().encode_wide().collect();
        if path.contains(&0) {
            return None;
        }
        if path.last() != Some(&u16::from(b'\\')) {
            path.push(u16::from(b'\\'));
        }
        path.push(0);
        let (mut available, mut total) = (0, 0);
        // SAFETY: The path is NUL-terminated and both output pointers are writable u64s.
        let result = unsafe {
            GetDiskFreeSpaceExW(path.as_ptr(), &mut available, &mut total, ptr::null_mut())
        };
        (result != 0).then_some((available, total))
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn cpu_times() -> Option<CpuTimes> {
    None
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn memory() -> Option<(u64, u64)> {
    None
}

#[cfg(not(any(unix, windows)))]
fn cpu_cores() -> Option<u32> {
    None
}

#[cfg(not(any(unix, windows)))]
fn disk(_: &Path) -> Option<(u64, u64)> {
    None
}

#[cfg(all(test, any(target_os = "macos", target_os = "linux", windows)))]
mod tests {
    use super::*;

    #[test]
    fn samples_native_resources_without_requiring_a_worktrees_directory() {
        let root = tempfile::tempdir().unwrap();
        let sample = ResourceSampler::default().sample(root.path()).unwrap();
        assert!(sample.is_valid());
        assert_eq!(sample.cpu_usage_pct, None);
    }

    #[test]
    fn cpu_percent_requires_monotonic_counters_and_elapsed_ticks() {
        let previous = CpuTimes { busy: 10, idle: 20 };
        assert_eq!(previous.usage_since(previous), None);
        assert_eq!(CpuTimes { busy: 5, idle: 50 }.usage_since(previous), None);
        assert_eq!(
            CpuTimes { busy: 30, idle: 80 }.usage_since(previous),
            Some(25.0)
        );
    }
}
