use std::{
    ffi::{CStr, CString, c_char},
    io, ptr,
};

pub const SIGNALS: &[(&str, i32)] = &[
    ("SIGHUP", libc::SIGHUP),
    ("SIGINT", libc::SIGINT),
    ("SIGQUIT", libc::SIGQUIT),
    ("SIGILL", libc::SIGILL),
    ("SIGTRAP", libc::SIGTRAP),
    ("SIGABRT", libc::SIGABRT),
    ("SIGIOT", libc::SIGIOT),
    ("SIGBUS", libc::SIGBUS),
    ("SIGFPE", libc::SIGFPE),
    ("SIGKILL", libc::SIGKILL),
    ("SIGUSR1", libc::SIGUSR1),
    ("SIGSEGV", libc::SIGSEGV),
    ("SIGUSR2", libc::SIGUSR2),
    ("SIGPIPE", libc::SIGPIPE),
    ("SIGALRM", libc::SIGALRM),
    ("SIGTERM", libc::SIGTERM),
    ("SIGCHLD", libc::SIGCHLD),
    ("SIGCONT", libc::SIGCONT),
    ("SIGSTOP", libc::SIGSTOP),
    ("SIGTSTP", libc::SIGTSTP),
    ("SIGTTIN", libc::SIGTTIN),
    ("SIGTTOU", libc::SIGTTOU),
    ("SIGURG", libc::SIGURG),
    ("SIGXCPU", libc::SIGXCPU),
    ("SIGXFSZ", libc::SIGXFSZ),
    ("SIGVTALRM", libc::SIGVTALRM),
    ("SIGPROF", libc::SIGPROF),
    ("SIGWINCH", libc::SIGWINCH),
    ("SIGIO", libc::SIGIO),
    #[cfg(target_os = "linux")]
    ("SIGPOLL", libc::SIGPOLL),
    #[cfg(target_os = "linux")]
    ("SIGPWR", libc::SIGPWR),
    #[cfg(all(
        target_os = "linux",
        not(any(
            target_arch = "mips",
            target_arch = "mips64",
            target_arch = "sparc",
            target_arch = "sparc64"
        ))
    ))]
    ("SIGSTKFLT", libc::SIGSTKFLT),
    ("SIGSYS", libc::SIGSYS),
];

pub fn execve(path: &CStr, args: &[CString], env: &[CString]) -> io::Error {
    fn pointers(items: &[CString]) -> Vec<*const c_char> {
        items
            .iter()
            .map(|item| item.as_ptr())
            .chain([ptr::null()])
            .collect()
    }
    let argv = pointers(args);
    let envp = pointers(env);
    unsafe { libc::execve(path.as_ptr(), argv.as_ptr(), envp.as_ptr()) };
    io::Error::last_os_error()
}

pub fn groups() -> io::Result<Vec<libc::gid_t>> {
    loop {
        let size = unsafe { libc::getgroups(0, ptr::null_mut()) };
        if size < 0 {
            return Err(io::Error::last_os_error());
        }
        let mut groups = vec![0; size.max(1) as usize];
        let count = unsafe { libc::getgroups(groups.len() as _, groups.as_mut_ptr()) };
        if count < 0 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() == Some(libc::EINVAL) {
                continue;
            }
            return Err(error);
        }
        groups.truncate(count as usize);
        let effective = unsafe { libc::getegid() };
        if !groups.contains(&effective) {
            groups.push(effective);
        }
        return Ok(groups);
    }
}

fn lookup<T, U>(
    size_key: libc::c_int,
    mut query: impl FnMut(*mut T, *mut c_char, usize, *mut *mut T) -> libc::c_int,
    read: impl FnOnce(&T) -> U,
) -> io::Result<Option<U>> {
    let size = unsafe { libc::sysconf(size_key) };
    let mut buf = vec![0u8; usize::try_from(size).unwrap_or(1024).max(1024)];
    loop {
        let mut record = std::mem::MaybeUninit::uninit();
        let mut found = ptr::null_mut();
        let status = query(
            record.as_mut_ptr(),
            buf.as_mut_ptr().cast(),
            buf.len(),
            &mut found,
        );
        match status {
            0 if found.is_null() => return Ok(None),
            0 => return Ok(Some(read(unsafe { &*found }))),
            libc::ERANGE => buf.resize(buf.len() * 2, 0),
            error => return Err(io::Error::from_raw_os_error(error)),
        }
    }
}

pub fn user_id(name: &CStr) -> io::Result<Option<u32>> {
    lookup(
        libc::_SC_GETPW_R_SIZE_MAX,
        |record, buf, len, result| unsafe {
            libc::getpwnam_r(name.as_ptr(), record, buf, len, result)
        },
        |record| record.pw_uid,
    )
}

pub fn group_id(name: &CStr) -> io::Result<Option<u32>> {
    lookup(
        libc::_SC_GETGR_R_SIZE_MAX,
        |record, buf, len, result| unsafe {
            libc::getgrnam_r(name.as_ptr(), record, buf, len, result)
        },
        |record| record.gr_gid,
    )
}

pub fn user_name(id: libc::uid_t) -> io::Result<Option<CString>> {
    lookup(
        libc::_SC_GETPW_R_SIZE_MAX,
        |record, buf, len, result| unsafe { libc::getpwuid_r(id, record, buf, len, result) },
        |record| unsafe { CStr::from_ptr(record.pw_name) }.to_owned(),
    )
}

pub fn set_groups(groups: &[libc::gid_t]) -> io::Result<()> {
    if unsafe { libc::setgroups(groups.len() as _, groups.as_ptr()) } == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}
