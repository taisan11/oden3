#[cfg(target_os = "linux")]
use std::fs;
use std::io;

#[cfg(unix)]
pub(super) fn cpu_usage() -> io::Result<(f64, f64)> {
    let mut usage = std::mem::MaybeUninit::<libc::rusage>::uninit();
    if unsafe { libc::getrusage(libc::RUSAGE_SELF, usage.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let usage = unsafe { usage.assume_init() };
    let micros = |time: libc::timeval| time.tv_sec as f64 * 1_000_000.0 + time.tv_usec as f64;
    Ok((micros(usage.ru_utime), micros(usage.ru_stime)))
}

#[cfg(windows)]
#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetCurrentProcess() -> *mut std::ffi::c_void;
    fn GetProcessTimes(
        process: *mut std::ffi::c_void,
        created: *mut [u32; 2],
        exited: *mut [u32; 2],
        kernel: *mut [u32; 2],
        user: *mut [u32; 2],
    ) -> i32;
    fn GlobalMemoryStatusEx(status: *mut WindowsMemory) -> i32;
}

#[cfg(windows)]
#[repr(C)]
struct WindowsMemory {
    length: u32,
    load: u32,
    total: u64,
    available: u64,
    other: [u64; 5],
}

#[cfg(windows)]
pub(super) fn cpu_usage() -> io::Result<(f64, f64)> {
    let (mut created, mut exited, mut kernel, mut user) = ([0; 2], [0; 2], [0; 2], [0; 2]);
    if unsafe {
        GetProcessTimes(
            GetCurrentProcess(),
            &mut created,
            &mut exited,
            &mut kernel,
            &mut user,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let micros = |[lo, hi]: [u32; 2]| ((u64::from(hi) << 32) | u64::from(lo)) as f64 / 10.0;
    Ok((micros(user), micros(kernel)))
}

#[cfg(target_os = "linux")]
fn memory_info() -> (u64, u64, u64) {
    let data = fs::read_to_string("/proc/meminfo").unwrap_or_default();
    let get = |key: &str| -> u64 {
        data.lines()
            .find_map(|line| {
                line.strip_prefix(key)?
                    .split_whitespace()
                    .next()?
                    .parse::<u64>()
                    .ok()
            })
            .unwrap_or(0)
            .saturating_mul(1024)
    };
    let free = get("MemFree:");
    (get("MemTotal:"), free, get("MemAvailable:").max(free))
}

#[cfg(target_os = "macos")]
fn memory_info() -> (u64, u64, u64) {
    unsafe extern "C" {
        fn mach_port_deallocate(
            task: libc::mach_port_t,
            name: libc::mach_port_t,
        ) -> libc::kern_return_t;
    }
    let mut total = 0u64;
    let mut size = size_of::<u64>();
    unsafe {
        libc::sysctlbyname(
            c"hw.memsize".as_ptr(),
            (&mut total as *mut u64).cast(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    let mut stats = std::mem::MaybeUninit::<libc::vm_statistics64>::uninit();
    let mut count = (size_of::<libc::vm_statistics64>() / size_of::<libc::integer_t>()) as u32;
    let mach = unsafe { libc::mach_host_self() };
    let status = unsafe {
        libc::host_statistics64(
            mach,
            libc::HOST_VM_INFO64,
            stats.as_mut_ptr().cast(),
            &mut count,
        )
    };
    unsafe { mach_port_deallocate(libc::mach_task_self(), mach) };
    let free = if status == 0 {
        let stats = unsafe { stats.assume_init() };
        u64::from(stats.free_count) * unsafe { libc::sysconf(libc::_SC_PAGESIZE) }.max(0) as u64
    } else {
        0
    };
    (total, free, free)
}

#[cfg(windows)]
fn memory_info() -> (u64, u64, u64) {
    let mut status = WindowsMemory {
        length: size_of::<WindowsMemory>() as u32,
        load: 0,
        total: 0,
        available: 0,
        other: [0; 5],
    };
    unsafe { GlobalMemoryStatusEx(&mut status) };
    (status.total, status.available, status.available)
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn memory_info() -> (u64, u64, u64) {
    (0, 0, 0)
}

#[cfg(target_os = "linux")]
fn memory_constraints() -> (u64, u64) {
    use std::path::Path;
    let membership = fs::read_to_string("/proc/self/cgroup").unwrap_or_default();
    let mounts = fs::read_to_string("/proc/self/mountinfo").unwrap_or_default();
    let mut limit = None::<u64>;
    let mut available = u64::MAX;
    for line in membership.lines() {
        let mut fields = line.splitn(3, ':');
        let (Some(_), Some(controllers), Some(group)) =
            (fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        let unified = controllers.is_empty();
        if !unified
            && !controllers
                .split(',')
                .any(|controller| controller == "memory")
        {
            continue;
        }
        for mount in mounts.lines() {
            let Some((mount, filesystem)) = mount.split_once(" - ") else {
                continue;
            };
            let mut filesystem = filesystem.split_whitespace();
            let (Some(kind), Some(_), Some(options)) =
                (filesystem.next(), filesystem.next(), filesystem.next())
            else {
                continue;
            };
            if if unified {
                kind != "cgroup2"
            } else {
                kind != "cgroup" || !options.split(',').any(|option| option == "memory")
            } {
                continue;
            }
            let mut mount = mount.split_whitespace().skip(3);
            let (Some(root), Some(point)) = (mount.next(), mount.next()) else {
                continue;
            };
            let Ok(relative) = Path::new(group).strip_prefix(root) else {
                continue;
            };
            let mut dir = Path::new(point).join(relative);
            loop {
                let number = |name| {
                    fs::read_to_string(dir.join(name))
                        .ok()?
                        .trim()
                        .parse::<u64>()
                        .ok()
                };
                let bounds = if unified {
                    ["memory.max", "memory.high"]
                } else {
                    ["memory.limit_in_bytes", "memory.soft_limit_in_bytes"]
                };
                if let Some(bound) = bounds
                    .into_iter()
                    .filter_map(number)
                    .filter(|&n| n < 1 << 60)
                    .min()
                {
                    limit = Some(limit.map_or(bound, |limit| limit.min(bound)));
                    if let Some(used) = number(if unified {
                        "memory.current"
                    } else {
                        "memory.usage_in_bytes"
                    }) {
                        available = available.min(bound.saturating_sub(used));
                    }
                }
                if dir == Path::new(point) || !dir.pop() {
                    break;
                }
            }
        }
    }
    (limit.unwrap_or(0), available)
}

#[cfg(not(target_os = "linux"))]
fn memory_constraints() -> (u64, u64) {
    (0, u64::MAX)
}

pub(super) fn memory(kind: &str) -> u64 {
    match kind {
        "total" => memory_info().0,
        "free" => memory_info().1,
        "available" => memory_info().2.min(memory_constraints().1),
        "constrained" => memory_constraints().0,
        _ => unreachable!(),
    }
}

#[cfg(unix)]
pub(super) fn priority(pid: i32, priority: Option<i32>) -> io::Result<i32> {
    let pid = pid as _;
    if let Some(priority) = priority {
        return if unsafe { libc::setpriority(libc::PRIO_PROCESS, pid, priority) } == 0 {
            Ok(0)
        } else {
            Err(io::Error::last_os_error())
        };
    }
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "freebsd"))]
    {
        #[cfg(target_os = "linux")]
        let errno = unsafe { libc::__errno_location() };
        #[cfg(any(target_os = "macos", target_os = "freebsd"))]
        let errno = unsafe { libc::__error() };
        unsafe { *errno = 0 };
        let result = unsafe { libc::getpriority(libc::PRIO_PROCESS, pid) };
        let error = unsafe { *errno };
        if result == -1 && error != 0 {
            Err(io::Error::from_raw_os_error(error))
        } else {
            Ok(result)
        }
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "freebsd")))]
    Err(io::ErrorKind::Unsupported.into())
}

#[cfg(not(unix))]
pub(super) fn priority(_: i32, _: Option<i32>) -> io::Result<i32> {
    Err(io::ErrorKind::Unsupported.into())
}
