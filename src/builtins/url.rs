use super::{code_units, js_units, querystring};
use crate::js_string;
use url::Url;
use v8::{Local, PinScope, Value};

fn parts<'s>(scope: &mut PinScope<'s, '_>, url: &Url) -> Local<'s, Value> {
    let origin = url.origin().ascii_serialization();
    let port = url.port().map(|port| port.to_string());
    let fields = [
        url.as_str(),
        &origin,
        url.scheme(),
        url.username(),
        url.password().unwrap_or_default(),
        url.host_str().unwrap_or_default(),
        port.as_deref().unwrap_or_default(),
        url.path(),
        url.query().unwrap_or_default(),
        url.fragment().unwrap_or_default(),
    ]
    .map(|part| js_string(scope, part));
    v8::Array::new_with_elements(scope, &fields).into()
}

pub fn dispatch<'s>(
    scope: &mut PinScope<'s, '_>,
    args: &v8::FunctionCallbackArguments<'s>,
) -> Option<Local<'s, Value>> {
    let input = args.get(2).to_string(scope)?;
    let extra = args.get(3);
    let op = args.get(1).uint32_value(scope)?;
    if op == 1 {
        let input = code_units(scope, input);
        let Some(mut path) = querystring::escape(&input, true) else {
            return Some(v8::null(scope).into());
        };
        if extra.is_true() && path != "/" {
            path.push('/');
        }
        return Some(js_string(scope, &format!("file://{path}")));
    }
    if op == 2 {
        let pathname = input.to_rust_string_lossy(scope);
        let error = if args.get(4).is_false() {
            1
        } else if extra.is_true() {
            2
        } else if pathname
            .as_bytes()
            .windows(3)
            .any(|part| matches!(part, b"%2f" | b"%2F"))
        {
            3
        } else if let Some(path) = querystring::unescape_strict(&code_units(scope, input)) {
            return js_units(scope, &path);
        } else {
            4
        };
        return Some(v8::Integer::new(scope, error).into());
    }
    let input = input.to_rust_string_lossy(scope);
    let parsed = if extra.is_undefined() {
        Url::parse(&input)
    } else {
        let base = extra.to_string(scope)?.to_rust_string_lossy(scope);
        Url::parse(&base).and_then(|base| base.join(&input))
    };
    Some(match parsed {
        Ok(url) => parts(scope, &url),
        Err(_) => v8::null(scope).into(),
    })
}
