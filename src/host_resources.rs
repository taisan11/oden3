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
    fn GetTickCount64() -> u64;
}

pub(super) struct UserInfo {
    pub uid: i64,
    pub gid: i64,
    pub username: Vec<u8>,
    pub home: Vec<u8>,
    pub shell: Option<Vec<u8>>,
}

#[cfg(unix)]
pub(super) fn user_info() -> io::Result<UserInfo> {
    use std::{ffi::CStr, mem::MaybeUninit, ptr};

    let uid = unsafe { libc::geteuid() };
    let mut buffer = vec![0u8; 1024];
    loop {
        let mut entry = MaybeUninit::<libc::passwd>::uninit();
        let mut result = ptr::null_mut();
        // SAFETY: getpwuid_r writes into the supplied entry and buffer. Copy the resulting strings before dropping the buffer.
        let status = unsafe {
            libc::getpwuid_r(
                uid,
                entry.as_mut_ptr(),
                buffer.as_mut_ptr().cast(),
                buffer.len(),
                &mut result,
            )
        };
        if status == libc::ERANGE {
            buffer.resize(buffer.len() * 2, 0);
            continue;
        }
        if status != 0 {
            return Err(io::Error::from_raw_os_error(status));
        }
        if result.is_null() {
            return Err(io::Error::from_raw_os_error(libc::ENOENT));
        }
        let entry = unsafe { entry.assume_init() };
        let bytes = |value: *const libc::c_char| {
            if value.is_null() {
                Vec::new()
            } else {
                unsafe { CStr::from_ptr(value) }.to_bytes().to_vec()
            }
        };
        return Ok(UserInfo {
            uid: i64::from(entry.pw_uid),
            gid: i64::from(entry.pw_gid),
            username: bytes(entry.pw_name),
            home: bytes(entry.pw_dir),
            shell: Some(bytes(entry.pw_shell)),
        });
    }
}

#[cfg(windows)]
pub(super) fn user_info() -> io::Result<UserInfo> {
    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn GetUserNameW(buffer: *mut u16, size: *mut u32) -> i32;
    }
    let mut name = [0u16; 257];
    let mut size = name.len() as u32;
    if unsafe { GetUserNameW(name.as_mut_ptr(), &mut size) } == 0 {
        return Err(io::Error::last_os_error());
    }
    #[allow(deprecated)]
    let home = std::env::home_dir().ok_or(io::ErrorKind::NotFound)?;
    Ok(UserInfo {
        uid: -1,
        gid: -1,
        username: String::from_utf16_lossy(&name[..size.saturating_sub(1) as usize]).into_bytes(),
        home: home.to_string_lossy().into_owned().into_bytes(),
        shell: None,
    })
}

#[cfg(windows)]
pub(super) fn windows_version() -> io::Result<(u32, u32, u32)> {
    #[repr(C)]
    struct OsVersion {
        size: u32,
        major: u32,
        minor: u32,
        build: u32,
        platform: u32,
        service_pack: [u16; 128],
    }
    #[link(name = "ntdll")]
    unsafe extern "system" {
        fn RtlGetVersion(version: *mut OsVersion) -> i32;
    }
    let mut version = OsVersion {
        size: size_of::<OsVersion>() as u32,
        major: 0,
        minor: 0,
        build: 0,
        platform: 0,
        service_pack: [0; 128],
    };
    if unsafe { RtlGetVersion(&mut version) } != 0 {
        return Err(io::Error::other("RtlGetVersion failed"));
    }
    Ok((version.major, version.minor, version.build))
}

pub(super) fn load_average() -> [f64; 3] {
    let mut values = [0.0; 3];
    #[cfg(unix)]
    unsafe {
        libc::getloadavg(values.as_mut_ptr(), values.len() as i32);
    }
    values
}

pub(super) fn os_uptime() -> io::Result<f64> {
    #[cfg(target_os = "linux")]
    {
        let mut time = std::mem::MaybeUninit::<libc::timespec>::uninit();
        if unsafe { libc::clock_gettime(libc::CLOCK_BOOTTIME, time.as_mut_ptr()) } != 0 {
            return Err(io::Error::last_os_error());
        }
        let time = unsafe { time.assume_init() };
        Ok(time.tv_sec as f64 + time.tv_nsec as f64 / 1e9)
    }
    #[cfg(any(target_os = "macos", target_os = "freebsd"))]
    {
        let mut time = std::mem::MaybeUninit::<libc::timeval>::uninit();
        let mut size = size_of::<libc::timeval>();
        let status = unsafe {
            libc::sysctlbyname(
                c"kern.boottime".as_ptr(),
                time.as_mut_ptr().cast(),
                &mut size,
                std::ptr::null_mut(),
                0,
            )
        };
        if status != 0 {
            return Err(io::Error::last_os_error());
        }
        let time = unsafe { time.assume_init() };
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(io::Error::other)?;
        Ok((now.as_secs_f64() - time.tv_sec as f64 - time.tv_usec as f64 / 1e6).max(0.0))
    }
    #[cfg(windows)]
    {
        Ok(unsafe { GetTickCount64() } as f64 / 1000.0)
    }
    #[cfg(not(any(
        target_os = "linux",
        target_os = "macos",
        target_os = "freebsd",
        windows
    )))]
    Err(io::ErrorKind::Unsupported.into())
}

pub(super) struct Cpu {
    pub model: String,
    pub speed: f64,
    pub times: [f64; 5],
}

#[cfg(target_os = "linux")]
pub(super) fn os_cpus() -> Vec<Cpu> {
    use std::collections::HashMap;

    let mut descriptions = HashMap::new();
    let mut id = None;
    let cpu_info = fs::read_to_string("/proc/cpuinfo").unwrap_or_default();
    for line in cpu_info.lines() {
        if line.is_empty() {
            id = None;
        }
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let value = value.trim();
        match key.trim() {
            "processor" => id = value.parse::<usize>().ok(),
            "model name" if id.is_some() => {
                descriptions.entry(id.unwrap()).or_insert(("", 0.0)).0 = value
            }
            "cpu MHz" if id.is_some() => {
                descriptions.entry(id.unwrap()).or_insert(("", 0.0)).1 =
                    value.parse::<f64>().unwrap_or(0.0).trunc()
            }
            _ => {}
        }
    }
    let tick_rate = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    if tick_rate <= 0 {
        return Vec::new();
    }
    let to_ms = 1000.0 / tick_rate as f64;
    fs::read_to_string("/proc/stat")
        .unwrap_or_default()
        .lines()
        .filter_map(|line| {
            let mut fields = line.strip_prefix("cpu")?.split_whitespace();
            let id = if line.as_bytes().get(3)?.is_ascii_digit() {
                fields.next()?.parse::<usize>().ok()?
            } else {
                return None;
            };
            let counters: Vec<_> = fields
                .take(7)
                .map(|field| field.parse::<u64>().unwrap_or(0))
                .collect();
            let (model, speed) = descriptions.get(&id).copied().unwrap_or(("", 0.0));
            Some(Cpu {
                model: if model.is_empty() {
                    "unknown".into()
                } else {
                    model.into()
                },
                speed,
                times: [0, 1, 2, 3, 5]
                    .map(|index| counters.get(index).copied().unwrap_or(0) as f64 * to_ms),
            })
        })
        .collect()
}

#[cfg(not(target_os = "linux"))]
pub(super) fn os_cpus() -> Vec<Cpu> {
    let count = std::thread::available_parallelism().map_or(1, usize::from);
    (0..count)
        .map(|_| Cpu {
            model: "unknown".into(),
            speed: 0.0,
            times: [0.0; 5],
        })
        .collect()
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

#[cfg(windows)]
pub(super) fn priority(pid: i32, priority: Option<i32>) -> io::Result<i32> {
    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
    const PROCESS_SET_INFORMATION: u32 = 0x0200;
    const IDLE_PRIORITY_CLASS: u32 = 0x0000_0040;
    const BELOW_NORMAL_PRIORITY_CLASS: u32 = 0x0000_4000;
    const NORMAL_PRIORITY_CLASS: u32 = 0x0000_0020;
    const ABOVE_NORMAL_PRIORITY_CLASS: u32 = 0x0000_8000;
    const HIGH_PRIORITY_CLASS: u32 = 0x0000_0080;
    const REALTIME_PRIORITY_CLASS: u32 = 0x0000_0100;

    unsafe extern "system" {
        fn GetCurrentProcess() -> *mut std::ffi::c_void;
        fn OpenProcess(access: u32, inherit: i32, pid: u32) -> *mut std::ffi::c_void;
        fn GetPriorityClass(process: *mut std::ffi::c_void) -> u32;
        fn SetPriorityClass(process: *mut std::ffi::c_void, class: u32) -> i32;
        fn CloseHandle(handle: *mut std::ffi::c_void) -> i32;
    }

    if pid < 0 {
        return Err(io::Error::from_raw_os_error(87));
    }
    let access = if priority.is_some() {
        PROCESS_SET_INFORMATION
    } else {
        PROCESS_QUERY_LIMITED_INFORMATION
    };
    let (handle, owned) = if pid == 0 {
        (unsafe { GetCurrentProcess() }, false)
    } else {
        let handle = unsafe { OpenProcess(access, 0, pid as u32) };
        if handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        (handle, true)
    };
    let result = if let Some(value) = priority {
        let class = if !(-20..=19).contains(&value) {
            Err(io::Error::from(io::ErrorKind::InvalidInput))
        } else if value < -14 {
            Ok(REALTIME_PRIORITY_CLASS)
        } else if value < -7 {
            Ok(HIGH_PRIORITY_CLASS)
        } else if value < 0 {
            Ok(ABOVE_NORMAL_PRIORITY_CLASS)
        } else if value < 10 {
            Ok(NORMAL_PRIORITY_CLASS)
        } else if value < 19 {
            Ok(BELOW_NORMAL_PRIORITY_CLASS)
        } else {
            Ok(IDLE_PRIORITY_CLASS)
        };
        class.and_then(|class| {
            if unsafe { SetPriorityClass(handle, class) } == 0 {
                Err(io::Error::last_os_error())
            } else {
                Ok(0)
            }
        })
    } else {
        match unsafe { GetPriorityClass(handle) } {
            0 => Err(io::Error::last_os_error()),
            REALTIME_PRIORITY_CLASS => Ok(-20),
            HIGH_PRIORITY_CLASS => Ok(-14),
            ABOVE_NORMAL_PRIORITY_CLASS => Ok(-7),
            NORMAL_PRIORITY_CLASS => Ok(0),
            BELOW_NORMAL_PRIORITY_CLASS => Ok(10),
            IDLE_PRIORITY_CLASS => Ok(19),
            _ => Ok(0),
        }
    };
    if owned {
        unsafe { CloseHandle(handle) };
    }
    result
}

#[cfg(not(any(unix, windows)))]
pub(super) fn priority(_: i32, _: Option<i32>) -> io::Result<i32> {
    Err(io::ErrorKind::Unsupported.into())
}
