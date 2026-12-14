use super::{code_units, js_units};
use crate::{js_string, throw_error};
use v8::{Local, PinScope, Value};

const SLASH: u16 = b'/' as u16;
const BACKSLASH: u16 = b'\\' as u16;
const COLON: u16 = b':' as u16;
const DOT: u16 = b'.' as u16;
const DOT_DOT: &[u16] = &[DOT, DOT];

fn argument(scope: &mut PinScope<'_, '_>, value: Local<Value>) -> Option<Vec<u16>> {
    match Local::<v8::String>::try_from(value) {
        Ok(value) => Some(code_units(scope, value)),
        Err(_) => {
            let message = v8::String::new(scope, "Expected a string")?;
            let error = v8::Exception::type_error(scope, message);
            let object = Local::<v8::Object>::try_from(error).ok()?;
            let key = js_string(scope, "code");
            let code = js_string(scope, "ERR_INVALID_ARG_TYPE");
            object.set(scope, key, code)?;
            scope.throw_exception(error);
            None
        }
    }
}

fn windows_sep(unit: u16) -> bool {
    matches!(unit, SLASH | BACKSLASH)
}

fn drive_letter(unit: u16) -> bool {
    (u16::from(b'a')..=u16::from(b'z')).contains(&unit)
        || (u16::from(b'A')..=u16::from(b'Z')).contains(&unit)
}

fn has_drive(value: &[u16]) -> bool {
    matches!(value, [first, COLON, ..] if drive_letter(*first))
}

fn is_windows_device_name(value: &[u16]) -> bool {
    let [a, b, c, suffix @ ..] = value else {
        return false;
    };
    let name = [*a, *b, *c].map(|unit| u8::try_from(unit).unwrap_or_default().to_ascii_uppercase());
    match (&name, suffix) {
        (b"CON" | b"PRN" | b"AUX" | b"NUL", []) => true,
        (b"COM" | b"LPT", [49..=57 | 0xb9 | 0xb2 | 0xb3]) => true,
        _ => false,
    }
}

struct WindowsParts<'a> {
    device: Vec<u16>,
    absolute: bool,
    rest: &'a [u16],
}

impl<'a> WindowsParts<'a> {
    fn new(value: &'a [u16]) -> Self {
        let mut device = Vec::new();
        let mut rest = value;
        let mut unc = false;
        if matches!(value, [a, b, c, ..] if windows_sep(*a) && windows_sep(*b) && !windows_sep(*c))
            && let Some(server_end) = value[2..].iter().position(|&c| windows_sep(c))
        {
            let server_end = server_end + 2;
            let share_start = value[server_end..]
                .iter()
                .position(|&c| !windows_sep(c))
                .map_or(value.len(), |start| server_end + start);
            if share_start < value.len() {
                let share = value[share_start..]
                    .split(|&c| windows_sep(c))
                    .next()
                    .unwrap();
                device.extend([BACKSLASH, BACKSLASH]);
                device.extend(&value[2..server_end]);
                device.push(BACKSLASH);
                device.extend(share);
                rest = &value[share_start + share.len()..];
                unc = true;
            }
        } else if has_drive(value) {
            device.extend(&value[..2]);
            rest = &value[2..];
        }
        let absolute = unc || rest.first().is_some_and(|&c| windows_sep(c));
        Self {
            device,
            absolute,
            rest,
        }
    }

    fn root(&self) -> Vec<u16> {
        let mut root = self.device.clone();
        if self.absolute {
            root.push(BACKSLASH);
        }
        root
    }
}

#[derive(Clone, Copy)]
enum Style {
    Posix,
    Windows,
}

impl Style {
    fn separator(self) -> u16 {
        match self {
            Self::Posix => SLASH,
            Self::Windows => BACKSLASH,
        }
    }

    fn is_separator(self, unit: u16) -> bool {
        match self {
            Self::Posix => unit == SLASH,
            Self::Windows => windows_sep(unit),
        }
    }

    fn is_absolute(self, path: &[u16]) -> bool {
        match self {
            Self::Posix => path.starts_with(&[SLASH]),
            Self::Windows => WindowsParts::new(path).absolute,
        }
    }

    fn normalized_parts(self, path: &[u16], allow_above: bool) -> Vec<u16> {
        let mut parts: Vec<&[u16]> = Vec::new();
        for part in path.split(|&c| self.is_separator(c)) {
            match part {
                [] | [DOT] => {}
                [DOT, DOT] if parts.last().is_some_and(|&part| part != DOT_DOT) => {
                    parts.pop();
                }
                [DOT, DOT] if !allow_above => {}
                _ => parts.push(part),
            }
        }
        parts.join(&self.separator())
    }

    fn normalize(self, path: &[u16]) -> Vec<u16> {
        let device = if matches!(self, Self::Windows) {
            path.iter()
                .position(|&c| c == COLON)
                .filter(|&i| is_windows_device_name(&path[..i]))
                .map(|i| path.split_at(i + 1))
        } else {
            None
        };
        let (mut root, absolute, rest) = match self {
            Self::Posix if path.starts_with(&[SLASH]) => (vec![SLASH], true, path),
            Self::Posix => (vec![], false, path),
            Self::Windows if let Some((device, rest)) = device => {
                let mut root = vec![DOT, BACKSLASH];
                root.extend(device);
                (root, false, rest)
            }
            Self::Windows => {
                let parts = WindowsParts::new(path);
                (parts.root(), parts.absolute, parts.rest)
            }
        };
        let mut body = self.normalized_parts(rest, !absolute);
        if body.is_empty() && !absolute {
            body.push(DOT);
        }
        if !body.is_empty() && path.last().is_some_and(|&c| self.is_separator(c)) {
            body.push(self.separator());
        }
        if matches!(self, Self::Windows)
            && root.is_empty()
            && (has_drive(&body)
                || path
                    .split_last()
                    .is_some_and(|(_, name)| is_windows_device_name(name))
                || path.iter().enumerate().any(|(i, &c)| {
                    c == COLON && path.get(i + 1).is_none_or(|&next| windows_sep(next))
                })
                || matches!(body.as_slice(), [a, b, BACKSLASH, ..] if *a == u16::from(b'?') && *b == u16::from(b'?')))
        {
            root.extend([DOT, BACKSLASH]);
        }
        root.extend(body);
        root
    }

    fn join(self, parts: &[Vec<u16>]) -> Vec<u16> {
        let mut parts = parts.iter().filter(|part| !part.is_empty());
        let Some(first) = parts.next() else {
            return vec![DOT];
        };
        let mut joined = first.clone();
        for part in parts {
            joined.push(self.separator());
            joined.extend(part);
        }
        if matches!(self, Self::Windows)
            && !matches!(first.as_slice(), [a, b, c, ..] if windows_sep(*a) && windows_sep(*b) && !windows_sep(*c))
        {
            let leading = joined.iter().take_while(|&&c| windows_sep(c)).count();
            if leading > 1 {
                joined.drain(..leading - 1);
            }
        }
        self.normalize(&joined)
    }

    fn resolve<E>(self, parts: impl Iterator<Item = Result<Vec<u16>, E>>) -> Result<Vec<u16>, E> {
        let mut device = Vec::new();
        let mut absolute = false;
        let mut tails = Vec::new();
        for part in parts {
            let part = part?;
            match self {
                Self::Posix => {
                    absolute = self.is_absolute(&part);
                    tails.push(part);
                    if absolute {
                        break;
                    }
                }
                Self::Windows => {
                    let parts = WindowsParts::new(&part);
                    if !parts.device.is_empty() {
                        if device.is_empty() {
                            device = parts.device;
                        } else if !windows_equal(&device, &parts.device) {
                            continue;
                        }
                    }
                    if !absolute {
                        tails.push(parts.rest.to_vec());
                        absolute = parts.absolute;
                    }
                    if absolute && !device.is_empty() {
                        break;
                    }
                }
            }
        }
        tails.reverse();
        let tail = tails.join(&self.separator());
        if absolute || !device.is_empty() {
            device.push(self.separator());
        }
        device.extend(self.normalized_parts(&tail, device.is_empty()));
        if device.is_empty() {
            device.push(DOT);
        }
        Ok(device)
    }

    fn basename(self, path: &[u16]) -> &[u16] {
        let path = match self {
            Self::Posix => path,
            Self::Windows => WindowsParts::new(path).rest,
        };
        path.rsplit(|&c| self.is_separator(c))
            .find(|part| !part.is_empty())
            .unwrap_or_default()
    }

    fn parse(self, path: &[u16]) -> [Vec<u16>; 5] {
        let base = self.basename(path);
        let trimmed = path
            .iter()
            .rposition(|&c| c != SLASH)
            .map_or(&path[..0], |i| &path[..=i]);
        let ext = if matches!(self, Self::Posix) && trimmed == [SLASH, DOT, DOT] {
            &[DOT]
        } else {
            extension(base)
        };
        let (root, dir) = match self {
            Self::Posix => {
                let root = if self.is_absolute(path) {
                    vec![SLASH]
                } else {
                    vec![]
                };
                let dir = (!base.is_empty())
                    .then(|| path.windows(base.len()).rposition(|part| part == base))
                    .flatten()
                    .and_then(|i| i.checked_sub(1));
                (
                    root.clone(),
                    dir.filter(|&i| i > 0).map_or(root, |i| path[..i].to_vec()),
                )
            }
            Self::Windows => {
                let parts = WindowsParts::new(path);
                let root = parts.root();
                let start = path.len() - parts.rest.len()
                    + usize::from(parts.rest.first().is_some_and(|&c| windows_sep(c)));
                let body = &path[start..];
                let end = body
                    .iter()
                    .rposition(|&c| !windows_sep(c))
                    .map_or(0, |i| i + 1);
                let root = if root.is_empty() || start == 0 {
                    root
                } else {
                    path[..start].to_vec()
                };
                let dir = body[..end]
                    .iter()
                    .rposition(|&c| windows_sep(c))
                    .map_or_else(|| root.clone(), |i| path[..start + i].to_vec());
                (root, dir)
            }
        };
        [
            root,
            dir,
            base.to_vec(),
            ext.to_vec(),
            base[..base.len() - ext.len()].to_vec(),
        ]
    }

    fn relative(self, from: &[u16], to: &[u16], cwd: &[u16]) -> Vec<u16> {
        let resolve = |path: &[u16]| {
            self.resolve([Ok::<_, ()>(path.to_vec()), Ok(cwd.to_vec())].into_iter())
                .unwrap()
        };
        let from = resolve(from);
        let to = resolve(to);
        let separator = self.separator();
        let (a, b) = match self {
            Self::Posix => (&from[1..], &to[1..]),
            Self::Windows => (from.as_slice(), to.as_slice()),
        };
        let a: Vec<_> = a.split(|&c| c == separator).collect();
        let b: Vec<_> = b.split(|&c| c == separator).collect();
        let common = a
            .iter()
            .zip(&b)
            .take_while(|(a, b)| match self {
                Self::Posix => a == b,
                Self::Windows => windows_equal(a, b),
            })
            .count();
        if common == 0 && matches!(self, Self::Windows) {
            return to;
        }
        let mut rest = Vec::new();
        rest.extend(
            a[common..]
                .iter()
                .filter(|part| !part.is_empty())
                .map(|_| DOT_DOT),
        );
        rest.extend(b[common..].iter().copied().filter(|part| !part.is_empty()));
        rest.join(&separator)
    }
}

fn windows_equal(a: &[u16], b: &[u16]) -> bool {
    fn folded(units: &[u16]) -> Vec<u16> {
        char::decode_utf16(units.iter().copied())
            .flat_map(|character| match character {
                Ok(character) => character
                    .to_lowercase()
                    .flat_map(|c| c.encode_utf16(&mut [0; 2]).to_vec())
                    .collect(),
                Err(surrogate) => vec![surrogate.unpaired_surrogate()],
            })
            .collect()
    }
    a == b || folded(a) == folded(b)
}

fn extension(base: &[u16]) -> &[u16] {
    match base.iter().rposition(|&c| c == DOT) {
        Some(index) if index > 0 && base != DOT_DOT => &base[index..],
        _ => &[],
    }
}

fn posix_dirname(path: &[u16]) -> &[u16] {
    let end = path.iter().rposition(|&c| c != SLASH).map_or(0, |i| i + 1);
    match path[..end].iter().rposition(|&c| c == SLASH) {
        Some(1) if path.starts_with(&[SLASH, SLASH]) => &path[..2],
        Some(i) if i > 0 => &path[..i],
        _ if path.starts_with(&[SLASH]) => &[SLASH],
        _ => &[DOT],
    }
}

fn cwd(scope: &mut PinScope<'_, '_>, getter: Local<Value>, style: Style) -> Option<Vec<u16>> {
    let units = if let Ok(function) = Local::<v8::Function>::try_from(getter) {
        let undefined = v8::undefined(scope).into();
        let value = function.call(scope, undefined, &[])?;
        argument(scope, value)?
    } else {
        match std::env::current_dir() {
            Ok(cwd) => cwd.to_string_lossy().encode_utf16().collect(),
            Err(error) => {
                throw_error(scope, &error.to_string());
                return None;
            }
        }
    };
    if cfg!(windows) && matches!(style, Style::Posix) {
        let mut converted: Vec<u16> = units
            .into_iter()
            .map(|c| if c == BACKSLASH { SLASH } else { c })
            .collect();
        if let Some(index) = converted.iter().position(|&c| c == SLASH) {
            converted.drain(..index);
        }
        return Some(converted);
    }
    Some(units)
}

pub fn dispatch<'s>(
    scope: &mut PinScope<'s, '_>,
    args: &v8::FunctionCallbackArguments<'s>,
) -> Option<Local<'s, Value>> {
    let style = if args.get(1).is_true() {
        Style::Windows
    } else {
        Style::Posix
    };
    let op = args.get(2).to_string(scope)?.to_rust_string_lossy(scope);
    let value = args.get(3);
    if matches!(op.as_str(), "join" | "resolve") {
        let values = Local::<v8::Array>::try_from(value).ok()?;
        if op == "join" {
            let parts: Vec<_> = (0..values.length())
                .map(|i| {
                    let arg = values.get_index(scope, i)?;
                    argument(scope, arg)
                })
                .collect::<Option<_>>()?;
            return js_units(scope, &style.join(&parts));
        }
        let mut index = values.length();
        let mut read_cwd = false;
        let cwd_getter = args.get(4);
        let reverse = std::iter::from_fn(|| {
            if index > 0 {
                index -= 1;
                let part = values
                    .get_index(scope, index)
                    .and_then(|part| argument(scope, part));
                Some(part.ok_or(()))
            } else if !read_cwd {
                read_cwd = true;
                Some(cwd(scope, cwd_getter, style).ok_or(()))
            } else {
                None
            }
        });
        let resolved = style.resolve(reverse).ok()?;
        return js_units(scope, &resolved);
    }
    let path = argument(scope, value)?;
    match op.as_str() {
        "normalize" => js_units(scope, &style.normalize(&path)),
        "isAbsolute" => Some(v8::Boolean::new(scope, style.is_absolute(&path)).into()),
        "dirname" => match style {
            Style::Posix => js_units(scope, posix_dirname(&path)),
            Style::Windows => {
                let [_, dir, ..] = style.parse(&path);
                js_units(scope, if dir.is_empty() { &[DOT] } else { &dir })
            }
        },
        "basename" => {
            let base = style.basename(&path);
            let suffix = args.get(4);
            if suffix.is_undefined() {
                return js_units(scope, base);
            }
            let suffix = argument(scope, suffix)?;
            let compared = match style {
                Style::Posix => path.clone(),
                Style::Windows => WindowsParts::new(&path)
                    .rest
                    .iter()
                    .map(|&c| if windows_sep(c) { SLASH } else { c })
                    .collect(),
            };
            let end = if compared == suffix {
                0
            } else if suffix != base && base.ends_with(&suffix) {
                base.len() - suffix.len()
            } else {
                base.len()
            };
            js_units(scope, &base[..end])
        }
        "extname" => js_units(scope, extension(style.basename(&path))),
        "parse" => {
            let parts = style.parse(&path);
            let object = v8::Object::new(scope);
            for (name, value) in ["root", "dir", "base", "ext", "name"]
                .into_iter()
                .zip(parts)
            {
                let key = js_string(scope, name);
                let value = js_units(scope, &value)?;
                object.create_data_property(scope, key.try_into().ok()?, value)?;
            }
            Some(object.into())
        }
        "relative" => {
            let to = argument(scope, args.get(4))?;
            let cwd = cwd(scope, args.get(5), style)?;
            js_units(scope, &style.relative(&path, &to, &cwd))
        }
        "glob" => {
            let pattern = argument(scope, args.get(4))?;
            let windows = matches!(style, Style::Windows);
            let normalize = |units: &[u16]| {
                let text = String::from_utf16_lossy(units);
                if windows {
                    text.replace('\\', "/")
                } else {
                    text
                }
            };
            let path = normalize(&path);
            let pattern = normalize(&pattern);
            let matched = globset::GlobBuilder::new(&pattern)
                .literal_separator(true)
                .backslash_escape(!windows)
                .allow_unclosed_class(true)
                .build()
                .and_then(|glob| globset::GlobSetBuilder::new().add(glob).build())
                .is_ok_and(|set| set.is_match(path));
            Some(v8::Boolean::new(scope, matched).into())
        }
        "namespace" => {
            let resolved = style
                .resolve(
                    [
                        Ok::<_, ()>(path.clone()),
                        cwd(scope, args.get(4), style).ok_or(()),
                    ]
                    .into_iter(),
                )
                .ok()?;
            if matches!(resolved.as_slice(), [BACKSLASH, BACKSLASH, third, ..] if *third != DOT && *third != u16::from(b'?'))
            {
                let result = "\\\\?\\UNC\\"
                    .encode_utf16()
                    .chain(resolved[2..].iter().copied())
                    .collect::<Vec<_>>();
                js_units(scope, &result)
            } else if has_drive(&resolved) && resolved.get(2) == Some(&BACKSLASH) {
                let result = "\\\\?\\".encode_utf16().chain(resolved).collect::<Vec<_>>();
                js_units(scope, &result)
            } else if resolved.len() <= 2 {
                Some(value)
            } else {
                js_units(scope, &resolved)
            }
        }
        _ => None,
    }
}
