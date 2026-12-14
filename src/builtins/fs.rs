use crate::{
    Runtime,
    host::{byte_array, bytes, string},
    js_string,
};
use std::{
    collections::HashMap,
    ffi::OsString,
    fs::{self, File, Metadata, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use v8::{Global, Local, PinScope, Value};

#[cfg(unix)]
use std::os::unix::{
    ffi::{OsStrExt, OsStringExt},
    fs::{FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt},
};

#[cfg(unix)]
const OPEN: [i32; 9] = [
    libc::O_RDONLY,
    libc::O_WRONLY,
    libc::O_RDWR,
    libc::O_CREAT,
    libc::O_EXCL,
    libc::O_TRUNC,
    libc::O_APPEND,
    libc::O_SYNC,
    libc::O_ACCMODE,
];
#[cfg(not(unix))]
const OPEN: [i32; 9] = [0, 1, 2, 64, 128, 512, 1024, 1052672, 3];

type Descriptor = Arc<Mutex<File>>;

pub struct Files {
    handles: HashMap<u32, Descriptor>,
    next: u32,
}

impl Default for Files {
    fn default() -> Self {
        Self {
            handles: HashMap::new(),
            next: 3,
        }
    }
}

impl Files {
    pub(crate) fn is_terminal(&self, fd: u32) -> bool {
        use std::io::IsTerminal;
        match fd {
            0 => io::stdin().is_terminal(),
            1 => io::stdout().is_terminal(),
            2 => io::stderr().is_terminal(),
            _ => self
                .handles
                .get(&fd)
                .and_then(|file| file.lock().ok())
                .is_some_and(|file| file.is_terminal()),
        }
    }

    pub(crate) fn try_clone(&self, fd: u32) -> io::Result<File> {
        self.handles
            .get(&fd)
            .ok_or_else(|| io::Error::from_raw_os_error(9))?
            .lock()
            .map_err(|error| io::Error::other(error.to_string()))?
            .try_clone()
    }

    fn insert(&mut self, file: File) -> u32 {
        let fd = self.next;
        self.next += 1;
        self.handles.insert(fd, Arc::new(Mutex::new(file)));
        fd
    }
}

enum Target {
    Path(PathBuf),
    Fd(Option<Descriptor>),
}

impl Target {
    fn path(&self) -> Option<&Path> {
        match self {
            Self::Path(path) => Some(path),
            Self::Fd(_) => None,
        }
    }

    fn with_file<T>(&self, run: impl FnOnce(&mut File) -> io::Result<T>) -> io::Result<T> {
        let Self::Fd(Some(file)) = self else {
            return Err(io::Error::from_raw_os_error(9));
        };
        let mut file = file
            .lock()
            .map_err(|error| io::Error::other(error.to_string()))?;
        run(&mut file)
    }

    fn open(&self, flags: i32, mode: u32) -> io::Result<File> {
        let [
            _,
            write,
            read_write,
            create,
            exclusive,
            truncate,
            append,
            sync,
            access,
        ] = OPEN;
        let mut open = OpenOptions::new();
        let access = flags & access;
        open.read(access != write)
            .write(access == write || access == read_write)
            .append(flags & append != 0)
            .truncate(flags & truncate != 0)
            .create(flags & create != 0)
            .create_new(flags & create != 0 && flags & exclusive != 0);
        #[cfg(unix)]
        open.mode(mode).custom_flags(
            flags & !(OPEN[8] | create | exclusive | truncate | append) | (flags & sync),
        );
        #[cfg(not(unix))]
        let _ = sync;
        let path = self.path().ok_or_else(|| io::Error::from_raw_os_error(9))?;
        #[cfg(windows)]
        let existed = path.exists();
        let file = open.open(path)?;
        #[cfg(windows)]
        if !existed && flags & create != 0 && mode & 0o200 == 0 {
            let mut perms = file.metadata()?.permissions();
            perms.set_readonly(true);
            file.set_permissions(perms)?;
        }
        #[cfg(not(any(unix, windows)))]
        let _ = mode;
        Ok(file)
    }
}

enum Output {
    Unit,
    Boolean(bool),
    Bytes(Vec<u8>),
    Text(String),
    Count(usize),
    Opened(File),
    Stats(Metadata, bool),
    Entries(Vec<(OsString, u8)>, bool),
}

struct Error {
    op: String,
    path: Option<String>,
    dest: Option<String>,
    cause: io::Error,
}

type Result = std::result::Result<Output, Error>;

#[cfg(not(unix))]
fn positioned<T>(
    file: &mut File,
    position: Option<u64>,
    run: impl FnOnce(&mut File) -> io::Result<T>,
) -> io::Result<T> {
    use std::io::{Seek, SeekFrom};
    let Some(position) = position else {
        return run(file);
    };
    let old = file.stream_position()?;
    file.seek(SeekFrom::Start(position))?;
    let result = run(file);
    let restore = file.seek(SeekFrom::Start(old));
    result.and_then(|value| restore.map(|_| value))
}

fn kind(kind: fs::FileType) -> u8 {
    #[cfg(unix)]
    let special = [
        kind.is_block_device(),
        kind.is_char_device(),
        kind.is_fifo(),
        kind.is_socket(),
    ];
    #[cfg(not(unix))]
    let special = [false; 4];
    [kind.is_file(), kind.is_dir(), kind.is_symlink()]
        .into_iter()
        .chain(special)
        .position(|matched| matched)
        .map_or(0, |index| index as u8 + 1)
}

fn ms(time: io::Result<SystemTime>) -> f64 {
    time.map_or(0.0, |time| match time.duration_since(UNIX_EPOCH) {
        Ok(duration) => duration.as_secs_f64() * 1e3,
        Err(error) => -error.duration().as_secs_f64() * 1e3,
    })
}

fn ns(time: io::Result<SystemTime>) -> i128 {
    time.map_or(0, |time| match time.duration_since(UNIX_EPOCH) {
        Ok(duration) => duration.as_nanos() as i128,
        Err(error) => -(error.duration().as_nanos() as i128),
    })
}

fn bigint_stats<'s>(scope: &mut PinScope<'s, '_>, meta: &Metadata) -> Option<Local<'s, Value>> {
    #[cfg(unix)]
    let extra = [
        meta.mode() as i128,
        meta.dev() as i128,
        meta.ino() as i128,
        meta.nlink() as i128,
        meta.uid() as i128,
        meta.gid() as i128,
        meta.rdev() as i128,
        meta.blksize() as i128,
        meta.blocks() as i128,
        meta.ctime() as i128 * 1_000_000_000 + meta.ctime_nsec() as i128,
    ];
    #[cfg(windows)]
    let extra = [windows_mode(meta) as i128, 0, 0, 0, 0, 0, 0, 0, 0, 0];
    #[cfg(not(any(unix, windows)))]
    let extra = [0; 10];
    let fields = [
        meta.len() as i128,
        0,
        ns(meta.accessed()),
        ns(meta.modified()),
        ns(meta.created()),
    ];
    let mut values = Vec::with_capacity(15);
    for (index, number) in fields.into_iter().chain(extra).enumerate() {
        values.push(if index == 1 {
            v8::Integer::new_from_unsigned(scope, kind(meta.file_type()).into()).into()
        } else {
            let absolute = number.unsigned_abs();
            let words = [absolute as u64, (absolute >> 64) as u64];
            v8::BigInt::new_from_words(scope, number < 0, &words)?.into()
        });
    }
    Some(v8::Array::new_with_elements(scope, &values).into())
}

fn timestamp(seconds: f64) -> io::Result<SystemTime> {
    let duration = Duration::try_from_secs_f64(seconds.abs()).map_err(io::Error::other)?;
    (if seconds < 0.0 {
        UNIX_EPOCH.checked_sub(duration)
    } else {
        UNIX_EPOCH.checked_add(duration)
    })
    .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))
}

fn utimes(path: &Path, atime: f64, mtime: f64) -> io::Result<()> {
    let atime = timestamp(atime)?;
    let mtime = timestamp(mtime)?;
    #[cfg(unix)]
    {
        fn timespec(time: SystemTime) -> io::Result<libc::timespec> {
            let nanos = ns(Ok(time));
            let seconds = nanos.div_euclid(1_000_000_000);
            Ok(libc::timespec {
                tv_sec: seconds
                    .try_into()
                    .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?,
                tv_nsec: nanos.rem_euclid(1_000_000_000) as _,
            })
        }
        let path = std::ffi::CString::new(path.as_os_str().as_bytes())?;
        let times = [timespec(atime)?, timespec(mtime)?];
        // Both pointers remain valid until utimensat returns.
        if unsafe { libc::utimensat(libc::AT_FDCWD, path.as_ptr(), times.as_ptr(), 0) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;

        const FILE_WRITE_ATTRIBUTES: u32 = 0x0100;
        const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x02000000;
        let file = File::options()
            .access_mode(FILE_WRITE_ATTRIBUTES)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(path)?;
        file.set_times(fs::FileTimes::new().set_accessed(atime).set_modified(mtime))
    }
}

fn list(path: &Path, raw: bool) -> io::Result<Output> {
    let mut entries = fs::read_dir(path)?
        .map(|entry| {
            let entry = entry?;
            Ok((entry.file_name(), kind(entry.file_type()?)))
        })
        .collect::<io::Result<Vec<_>>>()?;
    entries.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    Ok(Output::Entries(entries, raw))
}

fn link(from: &Path, to: &Path, directory: bool) -> io::Result<()> {
    #[cfg(unix)]
    {
        let _ = directory;
        std::os::unix::fs::symlink(from, to)
    }
    #[cfg(windows)]
    {
        if directory {
            std::os::windows::fs::symlink_dir(from, to)
        } else {
            std::os::windows::fs::symlink_file(from, to)
        }
    }
}

struct CopyOptions {
    recursive: bool,
    force: bool,
    exclusive: bool,
    shallow: bool,
}

fn copy(
    from: &Path,
    to: &Path,
    options: &CopyOptions,
    conflict: &mut Option<PathBuf>,
) -> io::Result<bool> {
    let source = fs::symlink_metadata(from)?;
    let kind = source.file_type();
    let dest = fs::symlink_metadata(to).ok();
    if kind.is_dir() {
        if !options.recursive {
            return Err(io::Error::from(io::ErrorKind::IsADirectory));
        }
        if dest.as_ref().is_some_and(|meta| !meta.is_dir()) {
            return Err(io::Error::from(io::ErrorKind::NotADirectory));
        }
        let source = from.canonicalize()?;
        for ancestor in to.ancestors() {
            let ancestor = if ancestor.as_os_str().is_empty() {
                Path::new(".")
            } else {
                ancestor
            };
            if ancestor
                .canonicalize()
                .is_ok_and(|path| path.starts_with(&source))
            {
                return Err(io::Error::from(io::ErrorKind::InvalidInput));
            }
        }
        fs::create_dir_all(to)?;
        if !options.shallow {
            for entry in fs::read_dir(from)? {
                let entry = entry?;
                copy(
                    &entry.path(),
                    &to.join(entry.file_name()),
                    options,
                    conflict,
                )?;
            }
        }
    } else {
        if let Some(dest) = &dest {
            if kind.is_symlink() && dest.is_symlink() {
                #[cfg(unix)]
                let same = source.dev() == dest.dev() && source.ino() == dest.ino();
                #[cfg(not(unix))]
                let same = {
                    let parent = |path: &Path| {
                        path.parent()
                            .filter(|parent| !parent.as_os_str().is_empty())
                            .unwrap_or(Path::new("."))
                            .canonicalize()
                    };
                    from.file_name() == to.file_name() && parent(from)? == parent(to)?
                };
                if same {
                    return Err(io::Error::from(io::ErrorKind::InvalidInput));
                }
            }
            if !options.force {
                if options.exclusive {
                    *conflict = Some(to.to_owned());
                    return Err(io::Error::from(io::ErrorKind::AlreadyExists));
                }
                return Ok(false);
            }
        }
        if let Some(parent) = to.parent().filter(|p| !p.as_os_str().is_empty()) {
            fs::create_dir_all(parent)?;
        }
        let source_link = kind.is_symlink().then(|| fs::read_link(from)).transpose()?;
        let link_directory = source_link.is_some() && from.is_dir();
        if let Some(dest) = dest
            && (kind.is_symlink() || (kind.is_file() && dest.is_symlink()))
        {
            let file = if kind.is_file() {
                if same_copy_file(from, to)? {
                    return Err(io::Error::from(io::ErrorKind::InvalidInput));
                }
                let file = File::open(from)?;
                let permissions = file.metadata()?.permissions();
                Some((file, permissions))
            } else {
                None
            };
            #[cfg(windows)]
            {
                use std::os::windows::fs::FileTypeExt;
                if dest.file_type().is_symlink_dir() {
                    fs::remove_dir(to)?;
                } else {
                    fs::remove_file(to)?;
                }
            }
            #[cfg(not(windows))]
            fs::remove_file(to)?;
            if let Some((mut file, permissions)) = file {
                let mut dest = create_copy_destination(to, &permissions)?;
                io::copy(&mut file, &mut dest)?;
                return dest.set_permissions(permissions).map(|_| false);
            }
        }
        if let Some(source_link) = source_link {
            link(&source_link, to, link_directory)?;
        } else if kind.is_file() {
            copy_file(from, to)?;
        } else {
            return Err(io::Error::from(io::ErrorKind::Unsupported));
        }
    }
    Ok(kind.is_dir())
}

fn create_copy_destination(path: &Path, permissions: &fs::Permissions) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    options.mode(permissions.mode() & 0o777);
    #[cfg(not(unix))]
    let _ = permissions;
    options.open(path)
}

fn same_copy_file(from: &Path, to: &Path) -> io::Result<bool> {
    if let (Ok(_source), Ok(_target)) = (from.metadata(), to.metadata()) {
        #[cfg(unix)]
        let same = _source.dev() == _target.dev() && _source.ino() == _target.ino();
        #[cfg(not(unix))]
        let same = from.canonicalize()? == to.canonicalize()?;
        return Ok(same);
    }
    Ok(false)
}

fn copy_file(from: &Path, to: &Path) -> io::Result<()> {
    if same_copy_file(from, to)? {
        return Err(io::Error::from(io::ErrorKind::InvalidInput));
    }
    fs::copy(from, to).map(|_| ())
}

fn access(path: &Path, mode: u32) -> io::Result<()> {
    #[cfg(unix)]
    {
        let path = std::ffi::CString::new(path.as_os_str().as_bytes())?;
        // The CString owns the null-terminated pathname for the duration of access().
        if unsafe { libc::access(path.as_ptr(), mode as i32) } != 0 {
            return Err(io::Error::last_os_error());
        }
    }
    #[cfg(not(unix))]
    if fs::metadata(path)?.permissions().readonly() && mode & 2 != 0 {
        return Err(io::Error::from(io::ErrorKind::PermissionDenied));
    }
    Ok(())
}

fn chmod(path: &Path, mode: u32) -> io::Result<()> {
    #[cfg(unix)]
    let permissions = fs::Permissions::from_mode(mode);
    #[cfg(not(unix))]
    let permissions = {
        let mut permissions = fs::metadata(path)?.permissions();
        permissions.set_readonly(mode & 0o222 == 0);
        permissions
    };
    fs::set_permissions(path, permissions)
}

fn mkdtemp(path: &Path) -> io::Result<Output> {
    let text = path.to_string_lossy();
    let trailing = text.ends_with(std::path::is_separator);
    let (dir, prefix) = if trailing {
        (path, std::ffi::OsStr::new(""))
    } else {
        (
            path.parent().unwrap_or(Path::new("")),
            path.file_name().unwrap_or_default(),
        )
    };
    let tmp = tempfile::Builder::new()
        .prefix(prefix)
        .rand_bytes(6)
        .tempdir_in(if dir.as_os_str().is_empty() {
            Path::new(".")
        } else {
            dir
        })?;
    let tail = tmp.path().file_name().unwrap().to_string_lossy();
    let name = format!("{text}{}", &tail[prefix.to_string_lossy().len()..]);
    let _ = tmp.keep();
    Ok(Output::Text(name))
}

fn file_error<'s>(scope: &mut PinScope<'s, '_>, error: Error) -> Local<'s, Value> {
    let raw = error.cause.raw_os_error();
    let (code, errno) = match error.cause.kind() {
        io::ErrorKind::NotFound => ("ENOENT", -2),
        io::ErrorKind::PermissionDenied if raw == Some(1) => ("EPERM", -1),
        io::ErrorKind::PermissionDenied => ("EACCES", -13),
        io::ErrorKind::AlreadyExists => ("EEXIST", -17),
        io::ErrorKind::InvalidInput => ("EINVAL", -22),
        io::ErrorKind::IsADirectory => ("EISDIR", -21),
        io::ErrorKind::NotADirectory => ("ENOTDIR", -20),
        io::ErrorKind::DirectoryNotEmpty => ("ENOTEMPTY", -39),
        io::ErrorKind::CrossesDevices => ("EXDEV", -18),
        _ if raw == Some(9) => ("EBADF", -9),
        _ => ("EIO", -5),
    };
    let mut message = format!("{code}: {}, {}", error.cause, error.op);
    if let Some(path) = &error.path {
        message.push_str(&format!(" '{path}'"));
    }
    if let Some(dest) = &error.dest {
        message.push_str(&format!(" -> '{dest}'"));
    }
    let message = js_string(scope, &message);
    let value = v8::Exception::error(scope, message.try_into().unwrap());
    let object = Local::<v8::Object>::try_from(value).unwrap();
    let errno = v8::Integer::new(scope, errno).into();
    let key = js_string(scope, "errno");
    object.set(scope, key, errno);
    for (key, text) in [
        ("code", Some(code)),
        ("syscall", Some(&error.op)),
        ("path", error.path.as_deref()),
        ("dest", error.dest.as_deref()),
    ] {
        if let Some(text) = text {
            let key = js_string(scope, key);
            let text = js_string(scope, text);
            object.set(scope, key, text);
        }
    }
    value
}

fn finish<'s>(
    scope: &mut PinScope<'s, '_>,
    result: Result,
) -> Option<std::result::Result<Local<'s, Value>, Local<'s, Value>>> {
    let output = match result {
        Ok(output) => output,
        Err(error) => return Some(Err(file_error(scope, error))),
    };
    let value = match output {
        Output::Unit => v8::undefined(scope).into(),
        Output::Boolean(value) => v8::Boolean::new(scope, value).into(),
        Output::Bytes(data) => byte_array(scope, data)?,
        Output::Text(text) => js_string(scope, &text),
        Output::Count(count) => v8::Number::new(scope, count as f64).into(),
        Output::Opened(file) => {
            let fd = scope.get_slot_mut::<Runtime>()?.files.insert(file);
            v8::Integer::new_from_unsigned(scope, fd).into()
        }
        Output::Stats(meta, true) => bigint_stats(scope, &meta)?,
        Output::Stats(meta, false) => {
            #[cfg(unix)]
            let extra = [
                meta.mode() as f64,
                meta.dev() as f64,
                meta.ino() as f64,
                meta.nlink() as f64,
                meta.uid() as f64,
                meta.gid() as f64,
                meta.rdev() as f64,
                meta.blksize() as f64,
                meta.blocks() as f64,
                meta.ctime() as f64 * 1e3 + meta.ctime_nsec() as f64 / 1e6,
            ];
            #[cfg(windows)]
            let extra = [
                windows_mode(&meta) as f64,
                0.0,
                0.0,
                0.0,
                0.0,
                0.0,
                0.0,
                0.0,
                0.0,
                0.0,
            ];
            #[cfg(not(any(unix, windows)))]
            let extra = [0.0; 10];
            let fields = [
                meta.len() as f64,
                kind(meta.file_type()) as f64,
                ms(meta.accessed()),
                ms(meta.modified()),
                ms(meta.created()),
            ];
            let fields = fields
                .into_iter()
                .chain(extra)
                .map(|n| v8::Number::new(scope, n).into())
                .collect::<Vec<_>>();
            v8::Array::new_with_elements(scope, &fields).into()
        }
        Output::Entries(entries, raw) => {
            let entries = entries
                .into_iter()
                .map(|(name, kind)| {
                    let name = if raw {
                        #[cfg(unix)]
                        let bytes = name.into_vec();
                        #[cfg(not(unix))]
                        let bytes = name.to_string_lossy().into_owned().into_bytes();
                        byte_array(scope, bytes)?
                    } else {
                        js_string(scope, &name.to_string_lossy())
                    };
                    let kind = v8::Integer::new(scope, i32::from(kind)).into();
                    Some(v8::Array::new_with_elements(scope, &[name, kind]).into())
                })
                .collect::<Option<Vec<_>>>()?;
            v8::Array::new_with_elements(scope, &entries).into()
        }
    };
    Some(Ok(value))
}

fn path_argument(scope: &mut PinScope<'_, '_>, value: Local<Value>) -> Option<PathBuf> {
    if value.is_uint8_array() {
        let bytes = bytes(scope, value)?;
        #[cfg(unix)]
        return Some(std::ffi::OsString::from_vec(bytes).into());
        #[cfg(not(unix))]
        return Some(String::from_utf8_lossy(&bytes).as_ref().into());
    }
    string(scope, value).map(PathBuf::from)
}

pub fn dispatch<'s>(
    scope: &mut PinScope<'s, '_>,
    args: &v8::FunctionCallbackArguments<'s>,
) -> Option<Local<'s, Value>> {
    let op = string(scope, args.get(1))?;
    if op == "constants" {
        #[cfg(target_os = "linux")]
        let extra = [libc::O_NOATIME];
        #[cfg(not(target_os = "linux"))]
        let extra = [];
        let values = OPEN[..8]
            .iter()
            .chain(&extra)
            .map(|&n| v8::Integer::new(scope, n).into())
            .collect::<Vec<_>>();
        return Some(v8::Array::new_with_elements(scope, &values).into());
    }
    let asynchronous = args.get(2).is_true();
    let from = args.get(3);
    if op == "exists" {
        let exists = path_argument(scope, from)?.exists();
        return Some(v8::Boolean::new(scope, exists).into());
    }
    let target = if from.is_number() {
        let fd = from.uint32_value(scope)?;
        let files = &mut scope.get_slot_mut::<Runtime>()?.files.handles;
        Target::Fd(if op == "close" {
            files.remove(&fd)
        } else {
            files.get(&fd).cloned()
        })
    } else {
        Target::Path(path_argument(scope, from)?)
    };
    let dest = matches!(op.as_str(), "rename" | "symlink" | "copyfile" | "cp")
        .then(|| path_argument(scope, args.get(4)))
        .flatten();
    let flags = if matches!(
        op.as_str(),
        "open" | "readFile" | "writeFile" | "appendFile"
    ) {
        args.get(4).int32_value(scope)?
    } else {
        0
    };
    let mode = if matches!(
        op.as_str(),
        "open"
            | "readFile"
            | "writeFile"
            | "appendFile"
            | "mkdir"
            | "access"
            | "chmod"
            | "copyfile"
    ) {
        args.get(5).uint32_value(scope)?
    } else {
        0
    };
    let data = if matches!(op.as_str(), "write" | "writeFile" | "appendFile") {
        bytes(scope, args.get(6))?
    } else {
        Vec::new()
    };
    let count = if matches!(op.as_str(), "read" | "truncate" | "ftruncate") {
        args.get(6).number_value(scope)? as u64
    } else {
        0
    };
    let position = if matches!(op.as_str(), "read" | "write") && args.get(7).is_number() {
        Some(args.get(7).number_value(scope)? as u64)
    } else {
        None
    };
    let time = if op == "utimes" {
        (
            args.get(6).number_value(scope)?,
            args.get(7).number_value(scope)?,
        )
    } else {
        (0.0, 0.0)
    };
    let recursive = args.get(8).is_true();
    let flag = args.get(9).is_true();
    let exclusive = args.get(10).is_true();
    let shallow = args.get(11).is_true();
    let bigint = args.get(4).is_true();
    let syscall = match op.as_str() {
        "readFile" => "open",
        "writeFile" | "appendFile" => "open",
        "readdir" => "scandir",
        op => op,
    }
    .to_owned();
    let path = target.path().map(Path::to_owned);
    let job = move || {
        let mut conflict = None;
        let mut execute = || -> io::Result<Output> {
            let p = path.as_deref().unwrap_or(Path::new(""));
            let d = dest.as_deref().unwrap_or(Path::new(""));
            match op.as_str() {
                "open" => target.open(flags, mode).map(Output::Opened),
                "close" => target.with_file(|_| Ok(Output::Unit)),
                "read" => target.with_file(|file| {
                    let mut buffer = vec![0; count as usize];
                    #[cfg(unix)]
                    let read = match position {
                        Some(pos) => std::os::unix::fs::FileExt::read_at(file, &mut buffer, pos)?,
                        None => file.read(&mut buffer)?,
                    };
                    #[cfg(not(unix))]
                    let read = positioned(file, position, |file| file.read(&mut buffer))?;
                    buffer.truncate(read);
                    Ok(Output::Bytes(buffer))
                }),
                "write" => target.with_file(|file| {
                    #[cfg(unix)]
                    let written = match position {
                        Some(pos) => std::os::unix::fs::FileExt::write_at(file, &data, pos)?,
                        None => file.write(&data)?,
                    };
                    #[cfg(not(unix))]
                    let written = positioned(file, position, |file| file.write(&data))?;
                    Ok(Output::Count(written))
                }),
                "readFile" => {
                    let read = |file: &mut File| {
                        let mut data = Vec::new();
                        file.read_to_end(&mut data)?;
                        Ok(Output::Bytes(data))
                    };
                    if path.is_some() {
                        read(&mut target.open(flags, mode)?)
                    } else {
                        target.with_file(read)
                    }
                }
                "writeFile" | "appendFile" => {
                    let write = |file: &mut File| file.write_all(&data).map(|_| Output::Unit);
                    if path.is_some() {
                        write(&mut target.open(flags, mode)?)
                    } else {
                        target.with_file(write)
                    }
                }
                "stat" => fs::metadata(p).map(|meta| Output::Stats(meta, bigint)),
                "lstat" => fs::symlink_metadata(p).map(|meta| Output::Stats(meta, bigint)),
                "fstat" => {
                    target.with_file(|f| f.metadata().map(|meta| Output::Stats(meta, bigint)))
                }
                "readdir" | "opendir" => list(p, bigint),
                "mkdir" => {
                    let first = recursive
                        .then(|| {
                            p.ancestors()
                                .take_while(|parent| {
                                    !parent.as_os_str().is_empty() && !parent.exists()
                                })
                                .last()
                        })
                        .flatten();
                    let mut builder = fs::DirBuilder::new();
                    builder.recursive(recursive);
                    #[cfg(unix)]
                    std::os::unix::fs::DirBuilderExt::mode(&mut builder, mode);
                    builder.create(p).map(|_| {
                        first.map_or(Output::Unit, |p| {
                            Output::Text(p.to_string_lossy().into_owned())
                        })
                    })
                }
                "rmdir" if !recursive => fs::remove_dir(p).map(|_| Output::Unit),
                "rmdir" | "rm" => {
                    let removed = fs::symlink_metadata(p).and_then(|meta| {
                        if meta.is_dir() && recursive {
                            fs::remove_dir_all(p)
                        } else if meta.is_dir() {
                            Err(io::Error::from(io::ErrorKind::IsADirectory))
                        } else if op == "rm" {
                            fs::remove_file(p)
                        } else {
                            Err(io::Error::from(io::ErrorKind::NotADirectory))
                        }
                    });
                    match removed {
                        Err(e) if flag && e.kind() == io::ErrorKind::NotFound => Ok(Output::Unit),
                        result => result.map(|_| Output::Unit),
                    }
                }
                "unlink" => fs::remove_file(p).map(|_| Output::Unit),
                "rename" => fs::rename(p, d).map(|_| Output::Unit),
                "copyfile" => {
                    if mode & 1 != 0 {
                        let mut target = OpenOptions::new().write(true).create_new(true).open(d)?;
                        let result = File::open(p).and_then(|mut source| {
                            io::copy(&mut source, &mut target)?;
                            target.set_permissions(source.metadata()?.permissions())
                        });
                        if result.is_err() {
                            drop(target);
                            let _ = fs::remove_file(d);
                        }
                        result.map(|_| Output::Unit)
                    } else {
                        copy_file(p, d).map(|_| Output::Unit)
                    }
                }
                "cp" => copy(
                    p,
                    d,
                    &CopyOptions {
                        recursive,
                        force: flag,
                        exclusive,
                        shallow,
                    },
                    &mut conflict,
                )
                .map(|directory| {
                    if shallow {
                        Output::Boolean(directory)
                    } else {
                        Output::Unit
                    }
                }),
                "symlink" => link(p, d, flag).map(|_| Output::Unit),
                "readlink" => fs::read_link(p).map(path_text),
                "realpath" => realpath(p).map(path_text),
                "access" => access(p, mode).map(|_| Output::Unit),
                "chmod" => chmod(p, mode).map(|_| Output::Unit),
                "utimes" => utimes(p, time.0, time.1).map(|_| Output::Unit),
                "truncate" => OpenOptions::new()
                    .write(true)
                    .open(p)?
                    .set_len(count)
                    .map(|_| Output::Unit),
                "ftruncate" => target.with_file(|f| f.set_len(count).map(|_| Output::Unit)),
                "fsync" => target.with_file(|f| f.sync_all().map(|_| Output::Unit)),
                "fdatasync" => target.with_file(|f| f.sync_data().map(|_| Output::Unit)),
                "mkdtemp" => mkdtemp(p),
                _ => Err(io::Error::from(io::ErrorKind::Unsupported)),
            }
        };
        let result = execute();
        result.map_err(|cause| Error {
            op: syscall,
            path: conflict
                .or(path)
                .map(|path| path.to_string_lossy().into_owned()),
            dest: dest.map(|path| path.to_string_lossy().into_owned()),
            cause,
        })
    };
    if asynchronous {
        let resolver = v8::PromiseResolver::new(scope)?;
        let global = Global::new(scope, resolver);
        scope.get_slot_mut::<Runtime>()?.io.submit(
            global,
            async move {
                tokio::task::spawn_blocking(job)
                    .await
                    .unwrap_or_else(|error| {
                        Err(Error {
                            op: "fs".to_owned(),
                            path: None,
                            dest: None,
                            cause: io::Error::other(error),
                        })
                    })
            },
            finish,
        );
        Some(resolver.get_promise(scope).into())
    } else {
        match finish(scope, job())? {
            Ok(value) => Some(value),
            Err(error) => {
                scope.throw_exception(error);
                None
            }
        }
    }
}

fn path_text(path: PathBuf) -> Output {
    Output::Text(crate::display_path(path).to_string_lossy().into_owned())
}

#[cfg(windows)]
fn windows_mode(meta: &Metadata) -> u32 {
    let ft = meta.file_type();
    let kind_bits = if ft.is_dir() {
        0o040000
    } else if ft.is_symlink() {
        0o120000
    } else {
        0o100000
    };
    let perm_bits = if ft.is_dir() {
        0o777
    } else if meta.permissions().readonly() {
        0o444
    } else {
        0o666
    };
    kind_bits | perm_bits
}

#[cfg(windows)]
pub(crate) fn realpath(path: &Path) -> io::Result<PathBuf> {
    use std::path::Component;

    let mut pending = std::path::absolute(path)?;
    let mut hops = 0u32;
    loop {
        let mut resolved = PathBuf::new();
        let mut has_root = false;
        let mut components = pending.components();
        let mut expanded = None;
        while let Some(component) = components.next() {
            match component {
                Component::Prefix(prefix) => resolved.push(prefix.as_os_str()),
                Component::RootDir => {
                    has_root = true;
                    resolved.push(component.as_os_str());
                }
                Component::CurDir => {}
                Component::ParentDir => {
                    resolved.pop();
                }
                Component::Normal(part) => {
                    resolved.push(part);
                    let meta = fs::symlink_metadata(&resolved)?;
                    if meta.file_type().is_symlink() {
                        hops += 1;
                        if hops > 40 {
                            return Err(io::Error::from_raw_os_error(1921));
                        }
                        let target = crate::display_path(fs::read_link(&resolved)?);
                        let mut next = if target.is_absolute() {
                            target
                        } else {
                            let mut base = resolved.clone();
                            base.pop();
                            base.push(target);
                            base
                        };
                        for rest in components {
                            next.push(rest.as_os_str());
                        }
                        expanded = Some(std::path::absolute(next)?);
                        break;
                    }
                }
            }
        }
        if let Some(next) = expanded {
            pending = next;
        } else {
            if !has_root {
                resolved.push(r"\");
            }
            fs::symlink_metadata(&resolved)?;
            return Ok(resolved);
        }
    }
}

#[cfg(not(windows))]
fn realpath(path: &Path) -> io::Result<PathBuf> {
    fs::canonicalize(path)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn copy_destination_is_private_at_creation() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("dest");
        let file = create_copy_destination(&path, &fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(file.metadata().unwrap().mode() & 0o177, 0);
    }
}
