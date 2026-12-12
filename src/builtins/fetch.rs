use crate::{
    Runtime,
    host::{byte_array, bytes, string},
    js_string,
};
use reqwest::{
    Client, Method, Proxy, Response, Url,
    header::{self, HeaderMap, HeaderName, HeaderValue},
};
use std::{collections::HashMap, net::Ipv4Addr, sync::Arc};
use tokio::sync::{Mutex, OnceCell};
use tokio_util::sync::CancellationToken;
use v8::{Global, Local, PinScope, Value};

#[derive(Default)]
pub struct Fetch {
    client: Arc<OnceCell<Client>>,
    transfers: HashMap<u32, Transfer>,
    next: u32,
}

struct Transfer {
    cancel: CancellationToken,
    body: Option<Arc<Mutex<Response>>>,
}

type Result<T> = std::result::Result<T, String>;

fn failed(error: impl std::fmt::Display) -> String {
    error.to_string()
}

struct Request {
    url: String,
    method: String,
    headers: Vec<(String, Vec<u8>)>,
    body: Option<Vec<u8>>,
    redirect: String,
    proxies: Option<(String, String, String)>,
}

enum Head {
    Response(Response, bool),
    OpaqueRedirect,
}

fn unbracket(host: &str) -> &str {
    host.strip_prefix('[')
        .and_then(|host| host.strip_suffix(']'))
        .unwrap_or(host)
}

fn bypass_proxy(rules: &str, hostname: &str, port: u16) -> bool {
    let host = unbracket(hostname);
    let ipv4 = host.parse::<Ipv4Addr>();
    rules
        .split(',')
        .filter(|rule| !rule.is_empty())
        .any(|rule| {
            if rule == "*" {
                return true;
            }
            if let Ok(ip) = ipv4
                && let Some((start, end)) = rule.split_once('-')
                && let (Ok(start), Ok(end)) = (start.parse::<Ipv4Addr>(), end.parse::<Ipv4Addr>())
                && (start..=end).contains(&ip)
            {
                return true;
            }
            let mut name = rule;
            if let Some((target, digits)) = rule.rsplit_once(':')
                && ((!target.is_empty() && !target.contains(':'))
                    || target.starts_with('[') && target.ends_with(']'))
                && !digits.is_empty()
                && digits.bytes().all(|byte| byte.is_ascii_digit())
            {
                if digits.parse::<u16>() != Ok(port) {
                    return false;
                }
                name = target;
            }
            let name = unbracket(name);
            let name = name.strip_prefix("*.").map_or(name, |_| &name[1..]);
            name == host
                || name
                    .strip_prefix('.')
                    .is_some_and(|base| base == host || host.ends_with(name))
        })
}

async fn send(client: &OnceCell<Client>, input: Request) -> Result<Head> {
    let proxied;
    let configured = input.proxies.is_some();
    let client = if let Some((http, https, bypass)) = input.proxies {
        let parse = |value: &str| {
            if value.is_empty() {
                Ok(None)
            } else {
                Url::parse(value)
                    .map(Some)
                    .map_err(|_| "Invalid fetch proxy configuration".to_owned())
            }
        };
        let http = parse(&http)?;
        let https = parse(&https)?;
        proxied = Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .user_agent("node")
            .no_proxy()
            .proxy(Proxy::custom(move |url| {
                let proxy = match url.scheme() {
                    "http" => &http,
                    "https" => &https,
                    _ => return None,
                };
                let port = url.port_or_known_default()?;
                (!bypass_proxy(&bypass, url.host_str()?, port))
                    .then(|| proxy.clone())
                    .flatten()
            }))
            .build()
            .map_err(|_| "Invalid fetch proxy configuration".to_owned())?;
        &proxied
    } else {
        client
            .get_or_try_init(|| async {
                Client::builder()
                    .redirect(reqwest::redirect::Policy::none())
                    .user_agent(concat!("oden3/", env!("CARGO_PKG_VERSION")))
                    .no_proxy()
                    .build()
            })
            .await
            .map_err(failed)?
    };
    let mut url = Url::parse(&input.url).map_err(failed)?;
    let mut method = Method::from_bytes(input.method.as_bytes()).map_err(failed)?;
    let mut headers = HeaderMap::new();
    for (name, value) in input.headers {
        headers.append(
            HeaderName::from_bytes(name.as_bytes()).map_err(failed)?,
            HeaderValue::from_bytes(&value).map_err(failed)?,
        );
    }
    if configured {
        for (name, value) in [
            ("connection", "keep-alive"),
            ("accept", "*/*"),
            ("accept-language", "*"),
            ("sec-fetch-mode", "cors"),
            ("accept-encoding", "gzip, deflate"),
        ] {
            headers
                .entry(name)
                .or_insert(HeaderValue::from_static(value));
        }
    }
    let mut body = input.body;
    for redirects in 0..=20 {
        if !matches!(url.scheme(), "http" | "https")
            || !url.username().is_empty()
            || url.password().is_some()
        {
            return Err("Invalid HTTP URL".into());
        }
        let mut request = client
            .request(method.clone(), url.clone())
            .headers(headers.clone());
        if let Some(body) = &body {
            request = request.body(body.clone());
        }
        let response = request.send().await.map_err(failed)?;
        let status = response.status().as_u16();
        if !matches!(status, 301 | 302 | 303 | 307 | 308) {
            return Ok(Head::Response(response, redirects != 0));
        }
        match input.redirect.as_str() {
            "error" => return Err("Unexpected redirect".into()),
            "manual" => return Ok(Head::OpaqueRedirect),
            _ => {}
        }
        let Some(location) = response.headers().get(header::LOCATION) else {
            return Ok(Head::Response(response, redirects != 0));
        };
        if redirects == 20 {
            return Err("Too many redirects".into());
        }
        let mut next = url
            .join(std::str::from_utf8(location.as_bytes()).map_err(failed)?)
            .map_err(failed)?;
        if next.fragment().is_none() {
            next.set_fragment(url.fragment());
        }
        if url.origin() != next.origin() {
            headers.remove(header::AUTHORIZATION);
            headers.remove(header::COOKIE);
        }
        if matches!(status, 301 | 302) && method == Method::POST
            || status == 303 && method != Method::GET && method != Method::HEAD
        {
            method = Method::GET;
            body = None;
            for name in [
                "content-encoding",
                "content-language",
                "content-location",
                "content-type",
                "content-length",
            ] {
                headers.remove(name);
            }
        }
        url = next;
    }
    unreachable!()
}

type Settled<'s> = Option<std::result::Result<Local<'s, Value>, Local<'s, Value>>>;

fn error<'s>(scope: &mut PinScope<'s, '_>, message: &str) -> Local<'s, Value> {
    let message = js_string(scope, message);
    v8::Exception::type_error(scope, message.try_into().unwrap())
}

fn finish_head<'s>(scope: &mut PinScope<'s, '_>, (id, head): (u32, Result<Head>)) -> Settled<'s> {
    let fetch = &mut scope.get_slot_mut::<Runtime>()?.fetch;
    let Some(transfer) = fetch.transfers.get_mut(&id) else {
        return Some(Err(error(scope, "Fetch aborted")));
    };
    let response = match head {
        Ok(Head::Response(response, redirected)) => (response, redirected),
        Ok(Head::OpaqueRedirect) => {
            fetch.transfers.remove(&id);
            return Some(Ok(v8::null(scope).into()));
        }
        Err(message) => {
            fetch.transfers.remove(&id);
            return Some(Err(error(scope, &message)));
        }
    };
    let (response, redirected) = response;
    let status = response.status();
    let mut url = response.url().clone();
    url.set_fragment(None);
    let headers = response.headers().clone();
    transfer.body = Some(Arc::new(Mutex::new(response)));
    let mut entries = Vec::new();
    for (name, value) in &headers {
        let name = js_string(scope, name.as_str());
        let value =
            v8::String::new_from_one_byte(scope, value.as_bytes(), v8::NewStringType::Normal)?;
        entries.push(v8::Array::new_with_elements(scope, &[name, value.into()]).into());
    }
    let entries = v8::Array::new_with_elements(scope, &entries).into();
    let status_text = js_string(scope, status.canonical_reason().unwrap_or(""));
    let status = v8::Integer::new_from_unsigned(scope, status.as_u16().into()).into();
    let url = js_string(scope, url.as_str());
    let redirected = v8::Boolean::new(scope, redirected).into();
    Some(Ok(v8::Array::new_with_elements(
        scope,
        &[status, status_text, entries, url, redirected],
    )
    .into()))
}

fn finish_chunk<'s>(
    scope: &mut PinScope<'s, '_>,
    (id, chunk): (u32, Result<Option<Vec<u8>>>),
) -> Settled<'s> {
    let fetch = &mut scope.get_slot_mut::<Runtime>()?.fetch;
    if !fetch.transfers.contains_key(&id) {
        return Some(Err(error(scope, "Fetch aborted")));
    }
    if !matches!(chunk, Ok(Some(_))) {
        fetch.transfers.remove(&id);
    }
    Some(match chunk {
        Ok(Some(bytes)) => Ok(byte_array(scope, bytes)?),
        Ok(None) => Ok(v8::null(scope).into()),
        Err(message) => Err(error(scope, &message)),
    })
}

pub fn dispatch<'s>(
    scope: &mut PinScope<'s, '_>,
    args: &v8::FunctionCallbackArguments<'s>,
) -> Option<Local<'s, Value>> {
    let op = string(scope, args.get(1))?;
    if op == "bypassProxy" {
        let rules = string(scope, args.get(2))?;
        let host = string(scope, args.get(3))?;
        let port = args.get(4).uint32_value(scope)? as u16;
        return Some(v8::Boolean::new(scope, bypass_proxy(&rules, &host, port)).into());
    }
    if op == "start" {
        let url = string(scope, args.get(2))?;
        let method = string(scope, args.get(3))?;
        let pairs = Local::<v8::Array>::try_from(args.get(4)).ok()?;
        let mut headers = Vec::new();
        for index in 0..pairs.length() {
            let pair = Local::<v8::Array>::try_from(pairs.get_index(scope, index)?).ok()?;
            let name = pair.get_index(scope, 0)?;
            let value = pair.get_index(scope, 1)?;
            headers.push((string(scope, name)?, bytes(scope, value)?));
        }
        let input = Request {
            url,
            method,
            headers,
            body: if args.get(5).is_null() {
                None
            } else {
                Some(bytes(scope, args.get(5))?)
            },
            redirect: string(scope, args.get(6))?,
            proxies: if let Ok(proxies) = Local::<v8::Array>::try_from(args.get(7)) {
                let http = proxies.get_index(scope, 0)?;
                let https = proxies.get_index(scope, 1)?;
                let bypass = proxies.get_index(scope, 2)?;
                Some((
                    string(scope, http)?,
                    string(scope, https)?,
                    string(scope, bypass)?,
                ))
            } else {
                None
            },
        };
        let resolver = v8::PromiseResolver::new(scope)?;
        let promise = resolver.get_promise(scope).into();
        let resolver = Global::new(scope, resolver);
        let runtime = scope.get_slot_mut::<Runtime>()?;
        let id = runtime.fetch.next;
        runtime.fetch.next = id.checked_add(1)?;
        let cancel = CancellationToken::new();
        runtime.fetch.transfers.insert(
            id,
            Transfer {
                cancel: cancel.clone(),
                body: None,
            },
        );
        let client = runtime.fetch.client.clone();
        runtime.io.submit(
            resolver,
            async move {
                let head = tokio::select! {
                    _ = cancel.cancelled() => Err("Fetch aborted".into()),
                    result = send(&client, input) => result,
                };
                (id, head)
            },
            finish_head,
        );
        let id = v8::Integer::new_from_unsigned(scope, id).into();
        return Some(v8::Array::new_with_elements(scope, &[id, promise]).into());
    }
    let id = args.get(2).uint32_value(scope)?;
    if op == "cancel" {
        let runtime = scope.get_slot_mut::<Runtime>()?;
        if let Some(transfer) = runtime.fetch.transfers.remove(&id) {
            transfer.cancel.cancel();
        }
        return Some(v8::undefined(scope).into());
    }
    if op != "read" {
        return None;
    }
    let resolver = v8::PromiseResolver::new(scope)?;
    let promise = resolver.get_promise(scope).into();
    let resolver = Global::new(scope, resolver);
    let runtime = scope.get_slot_mut::<Runtime>()?;
    let transfer = runtime.fetch.transfers.get(&id);
    let body =
        transfer.and_then(|transfer| Some((transfer.body.clone()?, transfer.cancel.clone())));
    runtime.io.submit(resolver, async move {
        let chunk = if let Some((body, cancel)) = body {
            tokio::select! {
                _ = cancel.cancelled() => Err("Fetch aborted".into()),
                result = async { body.lock().await.chunk().await } => result.map(|chunk| chunk.map(|bytes| bytes.to_vec())).map_err(failed),
            }
        } else {
            Err("Fetch body is closed".into())
        };
        (id, chunk)
    }, finish_chunk);
    Some(promise)
}
