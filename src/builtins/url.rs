use super::{code_units, js_units, querystring};
use crate::js_string;
use ada_url::Url as WebUrl;
use deno_core::cppgc::{GarbageCollected, make_cppgc_object, try_unwrap_cppgc_object};
use std::cell::RefCell;
use url::{Host, Url};
use urlpattern::{
    RegexSyntax, UrlPatternOptions,
    quirks::{self, StringOrInit, UrlPatternInit},
    regexp::RegExp,
};
use v8::{Local, PinScope, Value};

fn has_idna_input(text: &str) -> bool {
    !text.is_ascii() || text.contains('%')
}

fn parse_idna_url(url: &Url) -> Option<WebUrl> {
    // The Rust IDNA tables can support newer Unicode characters than Ada's bundled tables.
    if matches!(
        url.scheme(),
        "http" | "https" | "ws" | "wss" | "ftp" | "file"
    ) && url
        .host_str()?
        .split('.')
        .any(|label| label.starts_with("xn--"))
    {
        WebUrl::parse(url.as_str(), None).ok()
    } else {
        None
    }
}

fn parse_idna_fallback(input: &str, base: Option<&str>) -> Option<WebUrl> {
    if !has_idna_input(input) && !base.is_some_and(has_idna_input) {
        return None;
    }
    let base = base.map(Url::parse).transpose().ok()?;
    if let Some(canonical_base) = base.as_ref().and_then(parse_idna_url)
        && let Ok(url) = WebUrl::parse(input, Some(canonical_base.href()))
    {
        return Some(url);
    }
    let url = Url::options().base_url(base.as_ref()).parse(input).ok()?;
    parse_idna_url(&url)
}

pub(super) fn parse_url(input: &str, base: Option<&str>) -> Option<WebUrl> {
    WebUrl::parse(input, base)
        .ok()
        .or_else(|| parse_idna_fallback(input, base))
}

struct UrlRecord(RefCell<WebUrl>);

// The record holds no references into the V8 heap.
unsafe impl GarbageCollected for UrlRecord {
    fn trace(&self, _: &mut v8::cppgc::Visitor) {}

    fn get_name(&self) -> &'static std::ffi::CStr {
        c"URL record"
    }
}

fn parts<'s>(
    scope: &mut PinScope<'s, '_>,
    url: &WebUrl,
    record: Local<'s, Value>,
) -> Local<'s, Value> {
    let origin = url.origin();
    let mut fields = [
        url.href(),
        &origin,
        url.protocol(),
        url.username(),
        url.password(),
        url.hostname(),
        url.port(),
        url.pathname(),
        url.search(),
        url.hash(),
    ]
    .map(|part| js_string(scope, part))
    .to_vec();
    fields.push(record);
    v8::Array::new_with_elements(scope, &fields).into()
}

fn set_url<'s>(
    scope: &mut PinScope<'s, '_>,
    args: &v8::FunctionCallbackArguments<'s>,
) -> Option<Local<'s, Value>> {
    let record = args.get(2);
    let field = args.get(3).uint32_value(scope)?;
    let value = args.get(4).to_string(scope)?.to_rust_string_lossy(scope);
    let native = try_unwrap_cppgc_object::<UrlRecord>(scope, record)?;
    // The local handle roots the URL record throughout the mutation.
    let mut url = unsafe { native.as_ref() }.0.borrow_mut();
    let result = match field {
        0 => {
            url.set_search(Some(&value));
            Ok(())
        }
        1 => {
            url.set_hash(Some(&value));
            Ok(())
        }
        2 => url.set_pathname(Some(&value)),
        3 => url.set_protocol(&value),
        4 => url.set_username(Some(&value)),
        5 => url.set_password(Some(&value)),
        6 => url.set_hostname(Some(&value)),
        7 => url.set_port(Some(&value)),
        8 => url.set_host(Some(&value)),
        _ => return None,
    };
    if result.is_err() && matches!(field, 6 | 8) && has_idna_input(&value) {
        let fallback = Url::parse(url.href()).ok().and_then(|mut parsed| {
            if field == 6 {
                url::quirks::set_hostname(&mut parsed, &value).ok()?;
            } else {
                url::quirks::set_host(&mut parsed, &value).ok()?;
            }
            parse_idna_url(&parsed)
        });
        if let Some(fallback) = fallback {
            *url = fallback;
        }
    }
    Some(parts(scope, &url, record))
}

struct PatternRegexp<const PROTECTED: bool> {
    source: String,
    ignore_case: bool,
}

impl<const PROTECTED: bool> RegExp for PatternRegexp<PROTECTED> {
    fn syntax() -> RegexSyntax {
        RegexSyntax::EcmaScript
    }

    fn parse(source: &str, flags: &str, _: bool) -> Result<Self, ()> {
        Ok(Self {
            source: if PROTECTED {
                restore_segment_wildcards(source)
            } else {
                source.to_owned()
            },
            ignore_case: flags.contains('i'),
        })
    }

    fn matches<'a>(&self, text: &'a str) -> Option<Vec<Option<&'a str>>> {
        // Only the parser's special-scheme check runs here; V8 validates and runs user matches.
        let flags = if self.ignore_case { "vi" } else { "v" };
        let captures = regress::Regex::with_flags(&self.source, flags)
            .ok()?
            .find(text)?
            .captures;
        Some(
            captures
                .into_iter()
                .map(|span| span.map(|span| &text[span]))
                .collect(),
        )
    }

    fn pattern_string(&self) -> &str {
        &self.source
    }
}

fn pattern_input<'s>(
    scope: &mut PinScope<'s, '_>,
    value: Local<'s, Value>,
) -> Option<StringOrInit<'static>> {
    if value.is_string() {
        return Some(StringOrInit::String(
            value.to_rust_string_lossy(scope).into(),
        ));
    }
    let fields = Local::<v8::Array>::try_from(value).ok()?;
    let [
        protocol,
        username,
        password,
        hostname,
        port,
        pathname,
        search,
        hash,
        base_url,
    ] = std::array::from_fn(|index| {
        let value = fields.get_index(scope, index as u32)?;
        value.is_string().then(|| value.to_rust_string_lossy(scope))
    });
    Some(StringOrInit::Init(UrlPatternInit {
        protocol,
        username,
        password,
        hostname,
        port,
        pathname,
        search,
        hash,
        base_url,
    }))
}

fn protect_pattern_regexps(pattern: &mut String, delimiterless: bool) {
    if !(pattern.contains(".+?")
        || pattern.contains('\0')
        || delimiterless && pattern.contains("([^]+?)"))
    {
        return;
    }

    let mut output = String::with_capacity(pattern.len());
    let mut chars = pattern.char_indices();
    let (mut depth, mut start, mut copied) = (0, 0, 0);
    while let Some((index, ch)) = chars.next() {
        match ch {
            '\\' => {
                chars.next();
            }
            '(' => {
                if depth == 0 {
                    start = index + 1;
                }
                depth += 1;
            }
            ')' if depth > 0 => {
                depth -= 1;
                if depth == 0 {
                    output.push_str(&pattern[copied..start]);
                    let regexp = &pattern[start..index];
                    if delimiterless && regexp == "[^]+?" {
                        output.push_str(".+?");
                    } else {
                        output.push_str(&regexp.replace('\0', "\0n").replace(".+?", "\0d"));
                    }
                    copied = index;
                }
            }
            _ => {}
        }
    }
    output.push_str(&pattern[copied..]);
    *pattern = output;
}

fn restore_segment_wildcards(text: &str) -> String {
    // URL literals cannot contain a raw NUL after canonicalization.
    text.replace(".+?", "[^]+?")
        .replace("\0d", ".+?")
        .replace("\0n", "\0")
}

fn resolve_pattern_pathname(init: &mut urlpattern::UrlPatternInit) {
    let (Some(base), Some(pathname)) = (&init.base_url, &mut init.pathname) else {
        return;
    };
    if base.cannot_be_a_base()
        || pathname.starts_with('/')
        || pathname.starts_with("\\/")
        || pathname.starts_with("{/")
    {
        return;
    }
    let Some(slash) = base.path().rfind('/') else {
        return;
    };
    let mut resolved = String::new();
    for c in base.path()[..=slash].chars() {
        if matches!(c, '+' | '*' | '?' | ':' | '{' | '}' | '(' | ')' | '\\') {
            resolved.push('\\');
        }
        resolved.push(c);
    }
    resolved.push_str(pathname);
    *pathname = resolved;
}

fn has_special_protocol(
    init: &urlpattern::UrlPatternInit,
    options: &UrlPatternOptions,
    leading_slash: bool,
) -> Result<bool, urlpattern::Error> {
    const SPECIAL_SCHEMES: [&str; 6] = ["ftp", "file", "http", "https", "ws", "wss"];
    let is_special = if let Some(protocol) = &init.protocol {
        let parsed = urlpattern::UrlPattern::<PatternRegexp<false>>::parse(
            urlpattern::UrlPatternInit {
                protocol: Some(protocol.clone()),
                ..Default::default()
            },
            options.clone(),
        )?
        .protocol;
        matches!(protocol.as_str(), "" | ":")
            || leading_slash && parsed.pattern_string.is_empty()
            || SPECIAL_SCHEMES
                .iter()
                .any(|scheme| parsed.matcher.matches(scheme).is_some())
    } else {
        init.base_url
            .as_ref()
            .is_none_or(|base| SPECIAL_SCHEMES.contains(&base.scheme()))
    };
    Ok(is_special)
}

fn compile_pattern(
    mut init: urlpattern::UrlPatternInit,
    options: UrlPatternOptions,
) -> Result<quirks::UrlPattern, urlpattern::Error> {
    resolve_pattern_pathname(&mut init);
    let leading_slash = init
        .pathname
        .as_ref()
        .is_some_and(|path| path.starts_with('/'));
    let opaque = (leading_slash
        || init
            .pathname
            .as_ref()
            .is_some_and(|path| path.contains("([^]+?)")))
        && !has_special_protocol(&init, &options, leading_slash)?;
    // The crate uses .+? for delimiterless segments. Keep authored regexps
    // distinct while the crate recognizes and canonicalizes its wildcard.
    for field in [
        &mut init.protocol,
        &mut init.username,
        &mut init.password,
        &mut init.port,
        &mut init.search,
        &mut init.hash,
    ]
    .into_iter()
    .flatten()
    {
        protect_pattern_regexps(field, true);
    }
    if let Some(pattern) = &mut init.hostname {
        protect_pattern_regexps(pattern, false);
    }
    if let Some(pattern) = &mut init.pathname {
        protect_pattern_regexps(pattern, opaque);
    }
    if !(opaque && leading_slash) {
        return quirks::parse_pattern::<PatternRegexp<true>>(init, options);
    }

    let pathname = init.pathname.replace("/".into()).unwrap();
    let mut compiled = quirks::parse_pattern::<PatternRegexp<true>>(init, options.clone())?;
    // A leading slash selects the crate's slash-delimited mode. A fixed prefix
    // forces opaque mode and keeps the opaque canonicalizer from escaping the slash.
    let mut opaque = quirks::parse_pattern::<PatternRegexp<true>>(
        urlpattern::UrlPatternInit {
            protocol: Some("dummy".into()),
            pathname: Some(format!("-{pathname}")),
            ..Default::default()
        },
        options,
    )?;
    opaque.pathname.pattern_string.remove(0);
    opaque.pathname.regexp_string.remove(1);
    compiled.pathname = opaque.pathname;
    compiled.has_regexp_groups |= opaque.has_regexp_groups;
    Ok(compiled)
}

fn pattern<'s>(
    scope: &mut PinScope<'s, '_>,
    args: &v8::FunctionCallbackArguments<'s>,
    compile: bool,
) -> Option<Local<'s, Value>> {
    let input = pattern_input(scope, args.get(2))?;
    let base = args.get(3);
    let base = base.is_string().then(|| base.to_rust_string_lossy(scope));
    let base = base.as_deref();
    if compile {
        let init = match input {
            StringOrInit::String(text) => base
                .map(Url::parse)
                .transpose()
                .map_err(urlpattern::Error::Url)
                .and_then(|base| {
                    urlpattern::UrlPatternInit::parse_constructor_string::<PatternRegexp<false>>(
                        &text, base,
                    )
                }),
            input => quirks::process_construct_pattern_input(input, base),
        };
        let options = UrlPatternOptions {
            regex_syntax: RegexSyntax::EcmaScript,
            ignore_case: args.get(4).is_true(),
        };
        let compiled = init.and_then(|init| compile_pattern(init, options));
        let Ok(compiled) = compiled else {
            return Some(v8::null(scope).into());
        };
        let components = [
            compiled.protocol,
            compiled.username,
            compiled.password,
            compiled.hostname,
            compiled.port,
            compiled.pathname,
            compiled.search,
            compiled.hash,
        ];
        let components = components.map(|component| {
            let source = js_string(scope, &component.regexp_string);
            let pattern = js_string(scope, &restore_segment_wildcards(&component.pattern_string));
            let groups: Vec<_> = component
                .group_name_list
                .iter()
                .map(|name| js_string(scope, name))
                .collect();
            let groups = v8::Array::new_with_elements(scope, &groups).into();
            v8::Array::new_with_elements(scope, &[pattern, source, groups]).into()
        });
        let components = v8::Array::new_with_elements(scope, &components).into();
        let has_groups = v8::Boolean::new(scope, compiled.has_regexp_groups).into();
        return Some(v8::Array::new_with_elements(scope, &[components, has_groups]).into());
    }

    let fields = match input {
        StringOrInit::String(input) => parse_url(input.as_ref(), base).map(|url| {
            [
                url.protocol().strip_suffix(':').unwrap_or_default(),
                url.username(),
                url.password(),
                url.hostname(),
                url.port(),
                url.pathname(),
                url.search().strip_prefix('?').unwrap_or_default(),
                url.hash().strip_prefix('#').unwrap_or_default(),
            ]
            .map(|part| js_string(scope, part))
        }),
        input => quirks::process_match_input(input, base)
            .ok()
            .flatten()
            .and_then(|(input, _)| quirks::parse_match_input(input))
            .map(|input| {
                [
                    input.protocol,
                    input.username,
                    input.password,
                    input.hostname,
                    input.port,
                    input.pathname,
                    input.search,
                    input.hash,
                ]
                .map(|part| js_string(scope, &part))
            }),
    };
    Some(match fields {
        Some(fields) => v8::Array::new_with_elements(scope, &fields).into(),
        None => v8::null(scope).into(),
    })
}

fn encode_file_url_path(units: &[u16], windows: bool) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut encoded = String::with_capacity(units.len());
    let mut utf8 = [0u8; 4];
    for ch in char::decode_utf16(units.iter().copied()) {
        let ch = ch.unwrap_or('\u{FFFD}');
        if windows && ch == '\\' {
            encoded.push('/');
        } else if ch.is_ascii() {
            let byte = ch as u8;
            if byte > 0x20
                && byte <= 0x7A
                && !matches!(
                    byte,
                    b'"' | b'#' | b'%' | b'<' | b'>' | b'?' | b'[' | b'\\' | b']' | b'^' | b'`'
                )
            {
                encoded.push(ch);
            } else {
                encoded.push('%');
                encoded.push(HEX[(byte >> 4) as usize].into());
                encoded.push(HEX[(byte & 15) as usize].into());
            }
        } else {
            for &byte in ch.encode_utf8(&mut utf8).as_bytes() {
                encoded.push('%');
                encoded.push(HEX[(byte >> 4) as usize].into());
                encoded.push(HEX[(byte & 15) as usize].into());
            }
        }
    }
    encoded
}

fn path_to_file_url(
    resolved: &[u16],
    raw: &[u16],
    trailing: bool,
    windows: bool,
) -> Result<String, i32> {
    const BS: u16 = b'\\' as u16;
    const SL: u16 = b'/' as u16;
    if !windows {
        let mut path = encode_file_url_path(resolved, false);
        if trailing && !path.ends_with('/') {
            path.push('/');
        }
        return Ok(format!("file://{path}"));
    }
    if raw.starts_with(&[BS, BS]) {
        let unc_prefix = [
            BS,
            BS,
            b'?' as u16,
            BS,
            b'U' as u16,
            b'N' as u16,
            b'C' as u16,
            BS,
        ];
        let ext_prefix = [BS, BS, b'?' as u16, BS];
        if raw.starts_with(&unc_prefix) {
            let rest = resolved
                .strip_prefix(&unc_prefix)
                .unwrap_or(&raw[unc_prefix.len()..]);
            let Some(sep) = rest.iter().position(|&u| u == BS || u == SL) else {
                return Err(2);
            };
            if sep == 0 {
                return Err(1);
            }
            let host = String::from_utf16_lossy(&rest[..sep]);
            let mut path = encode_file_url_path(&rest[sep..], true);
            if trailing && !path.ends_with('/') {
                path.push('/');
            }
            return Ok(format!("file://{host}{path}"));
        }
        if raw.starts_with(&ext_prefix) {
            let local = resolved
                .strip_prefix(&ext_prefix)
                .unwrap_or(&raw[ext_prefix.len()..]);
            let mut path = encode_file_url_path(local, true);
            if trailing && !path.ends_with('/') {
                path.push('/');
            }
            return Ok(if path.starts_with('/') {
                format!("file://{path}")
            } else {
                format!("file:///{path}")
            });
        }
        let raw_rest = &raw[2..];
        let Some(raw_sep) = raw_rest.iter().position(|&u| u == BS || u == SL) else {
            return Err(2);
        };
        if raw_sep == 0 {
            return Err(1);
        }
        let rest = resolved.strip_prefix(&[BS, BS]).unwrap_or(raw_rest);
        let Some(sep) = rest.iter().position(|&u| u == BS || u == SL) else {
            return Err(2);
        };
        let host = String::from_utf16_lossy(&rest[..sep]);
        let mut path = encode_file_url_path(&rest[sep..], true);
        if trailing && !path.ends_with('/') {
            path.push('/');
        }
        return Ok(format!("file://{host}{path}"));
    }
    let mut path = encode_file_url_path(resolved, true);
    if trailing && !path.ends_with('/') {
        path.push('/');
    }
    Ok(if path.starts_with('/') {
        format!("file://{path}")
    } else {
        format!("file:///{path}")
    })
}

pub fn dispatch<'s>(
    scope: &mut PinScope<'s, '_>,
    args: &v8::FunctionCallbackArguments<'s>,
) -> Option<Local<'s, Value>> {
    let op = args.get(1).uint32_value(scope)?;
    if op == 8 || op == 9 {
        return pattern(scope, args, op == 8);
    }
    if op == 6 {
        return set_url(scope, args);
    }
    let input = args.get(2).to_string(scope)?;
    let extra = args.get(3);
    if op == 1 {
        let resolved = code_units(scope, input);
        let windows = args.get(4).is_true();
        let raw = args.get(5).to_string(scope)?;
        let raw = code_units(scope, raw);
        return Some(
            match path_to_file_url(&resolved, &raw, extra.is_true(), windows) {
                Ok(url) => js_string(scope, &url),
                Err(code) => v8::Integer::new(scope, code).into(),
            },
        );
    }
    if op == 2 {
        let pathname = input.to_rust_string_lossy(scope);
        let hostname = extra.to_string(scope)?.to_rust_string_lossy(scope);
        let windows = args.get(5).is_true();
        let error = if args.get(4).is_false() {
            1
        } else if !windows && !hostname.is_empty() {
            2
        } else if pathname.as_bytes().windows(3).any(|part| {
            matches!(part, b"%2f" | b"%2F") || (windows && matches!(part, b"%5c" | b"%5C"))
        }) {
            3
        } else if let Some(path) = querystring::unescape_strict(&code_units(scope, input)) {
            if windows {
                let mut units = Vec::with_capacity(path.len() + hostname.len() + 2);
                if !hostname.is_empty() {
                    if pathname.trim_start_matches('/').is_empty() {
                        return Some(v8::Integer::new(scope, 5).into());
                    }
                    let host = idna::domain_to_unicode(&hostname).0;
                    units.extend([b'\\' as u16, b'\\' as u16]);
                    units.extend(host.encode_utf16());
                    units.extend(
                        path.iter()
                            .map(|&u| if u == b'/' as u16 { b'\\' as u16 } else { u }),
                    );
                    return js_units(scope, &units);
                }
                if path.len() >= 3
                    && path[0] == b'/' as u16
                    && u8::try_from(path[1]).is_ok_and(|b| b.is_ascii_alphabetic())
                    && path[2] == b':' as u16
                {
                    units.extend(
                        path[1..]
                            .iter()
                            .map(|&u| if u == b'/' as u16 { b'\\' as u16 } else { u }),
                    );
                    return js_units(scope, &units);
                }
                return Some(v8::Integer::new(scope, 5).into());
            }
            return js_units(scope, &path);
        } else {
            4
        };
        return Some(v8::Integer::new(scope, error).into());
    }
    let input = input.to_rust_string_lossy(scope);
    if op == 3 || op == 4 {
        let host = Host::parse(&input)
            .ok()
            .map(|host| match host {
                Host::Domain(domain) if op == 4 => idna::domain_to_unicode(&domain).0,
                host => host.to_string(),
            })
            .unwrap_or_default();
        return Some(js_string(scope, &host));
    }
    if op == 5 {
        let mut url = WebUrl::parse(&input, None).ok()?;
        if !args.get(3).is_true() {
            let _ = url.set_password(None);
            let _ = url.set_username(None);
        }
        if !args.get(4).is_true() {
            url.set_search(None);
        }
        if !args.get(5).is_true() {
            url.set_hash(None);
        }
        if args.get(6).is_true()
            && url.host_type() == ada_url::HostType::Domain
            && !url.hostname().is_empty()
        {
            let href = url.href();
            let end = url.components().host_end as usize;
            return Some(js_string(
                scope,
                &format!(
                    "{}{}{}",
                    &href[..end - url.hostname().len()],
                    idna::domain_to_unicode(url.hostname()).0,
                    &href[end..],
                ),
            ));
        }
        return Some(js_string(scope, url.as_str()));
    }
    let base = if extra.is_undefined() {
        None
    } else {
        Some(extra.to_string(scope)?.to_rust_string_lossy(scope))
    };
    if op == 7 {
        return Some(
            v8::Boolean::new(
                scope,
                WebUrl::can_parse(&input, base.as_deref())
                    || parse_idna_fallback(&input, base.as_deref()).is_some(),
            )
            .into(),
        );
    }
    Some(match parse_url(&input, base.as_deref()) {
        Some(url) => {
            let record = make_cppgc_object(scope, UrlRecord(RefCell::new(url.clone()))).into();
            parts(scope, &url, record)
        }
        None => v8::null(scope).into(),
    })
}
