use crate::{
    Runtime,
    host::{byte_array, bytes, string},
    js_string, throw_error,
};
use std::{
    collections::HashMap,
    io::{self, Write},
    net::{SocketAddr, TcpListener as StdTcpListener},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU32, Ordering},
    },
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::watch,
};
use v8::{Global, Local, PinScope, Value};

const REQUEST_READ_TIMEOUT: Duration = Duration::from_secs(60);

struct ListenerEntry {
    listener: Arc<TcpListener>,
    close: watch::Sender<bool>,
}

pub struct Http {
    listeners: HashMap<u32, ListenerEntry>,
    streams: Arc<Mutex<HashMap<u32, TcpStream>>>,
    next_id: Arc<AtomicU32>,
}

impl Default for Http {
    fn default() -> Self {
        Self {
            listeners: HashMap::new(),
            streams: Arc::new(Mutex::new(HashMap::new())),
            next_id: Arc::new(AtomicU32::new(1)),
        }
    }
}

async fn read_http_request(stream: &mut TcpStream) -> io::Result<Vec<u8>> {
    let mut buf = Vec::with_capacity(1024);
    let mut chunk = [0u8; 4096];
    let header_end;
    loop {
        let n = stream.read(&mut chunk).await?;
        if n == 0 {
            return Ok(buf);
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            header_end = pos + 4;
            break;
        }
        if buf.len() > 65536 {
            return Ok(buf);
        }
    }
    let headers_str = String::from_utf8_lossy(&buf[..header_end]);
    let content_length = headers_str
        .lines()
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.eq_ignore_ascii_case("content-length")
                .then(|| value.trim().parse::<usize>().ok())
                .flatten()
        })
        .unwrap_or(0);
    while buf.len() < header_end + content_length {
        let n = stream.read(&mut chunk).await?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
    }
    Ok(buf)
}

pub fn dispatch<'s>(
    scope: &mut PinScope<'s, '_>,
    args: &v8::FunctionCallbackArguments<'s>,
) -> Option<Local<'s, Value>> {
    let op = string(scope, args.get(1))?;
    match op.as_str() {
        "listen" => {
            let host = if args.get(2).is_string() {
                string(scope, args.get(2))?
            } else {
                "127.0.0.1".into()
            };
            let port = args.get(3).uint32_value(scope).unwrap_or(0) as u16;
            let std_listener = match StdTcpListener::bind((host.as_str(), port)) {
                Ok(l) => l,
                Err(err) => return Some(throw_error(scope, &err.to_string())),
            };
            if let Err(err) = std_listener.set_nonblocking(true) {
                return Some(throw_error(scope, &err.to_string()));
            }
            let addr = match std_listener.local_addr() {
                Ok(a) => a,
                Err(err) => return Some(throw_error(scope, &err.to_string())),
            };
            let runtime = scope.get_slot_mut::<Runtime>()?;
            let listener = {
                let _guard = runtime.io.enter();
                match TcpListener::from_std(std_listener) {
                    Ok(l) => Arc::new(l),
                    Err(err) => return Some(throw_error(scope, &err.to_string())),
                }
            };
            let id = runtime.http.next_id.fetch_add(1, Ordering::Relaxed);
            let (close, _) = watch::channel(false);
            runtime
                .http
                .listeners
                .insert(id, ListenerEntry { listener, close });
            let family = match addr {
                SocketAddr::V4(_) => "IPv4",
                SocketAddr::V6(_) => "IPv6",
            };
            let id_val: Local<Value> = v8::Integer::new_from_unsigned(scope, id).into();
            let addr_val = js_string(scope, &addr.ip().to_string());
            let family_val = js_string(scope, family);
            let port_val: Local<Value> =
                v8::Integer::new_from_unsigned(scope, u32::from(addr.port())).into();
            Some(
                v8::Array::new_with_elements(scope, &[id_val, addr_val, family_val, port_val])
                    .into(),
            )
        }
        "accept" => {
            let id = args.get(2).uint32_value(scope)?;
            let (listener, mut close_rx, streams, next_id) = {
                let runtime = scope.get_slot::<Runtime>()?;
                let Some(entry) = runtime.http.listeners.get(&id) else {
                    return Some(v8::null(scope).into());
                };
                (
                    entry.listener.clone(),
                    entry.close.subscribe(),
                    runtime.http.streams.clone(),
                    runtime.http.next_id.clone(),
                )
            };

            let resolver = v8::PromiseResolver::new(scope)?;
            let promise = resolver.get_promise(scope);
            let global = Global::new(scope, resolver);

            scope.get_slot_mut::<Runtime>()?.io.submit(
                global,
                async move {
                    if *close_rx.borrow() {
                        return Ok(None);
                    }
                    let stream = tokio::select! {
                        _ = close_rx.changed() => return Ok(None),
                        res = listener.accept() => match res {
                            Ok((s, _)) => s,
                            Err(err) => return Err(err.to_string()),
                        },
                    };
                    let stream_id = next_id.fetch_add(1, Ordering::Relaxed);
                    streams.lock().unwrap().insert(stream_id, stream);
                    Ok(Some(stream_id))
                },
                |scope, result| match result {
                    Ok(None) => Some(Ok(v8::null(scope).into())),
                    Ok(Some(stream_id)) => {
                        let id_val: Local<Value> =
                            v8::Integer::new_from_unsigned(scope, stream_id).into();
                        Some(Ok(id_val))
                    }
                    Err(msg) => {
                        let message = v8::String::new(scope, &msg)?;
                        Some(Err(v8::Exception::error(scope, message)))
                    }
                },
            );
            Some(promise.into())
        }
        "readRequest" => {
            let stream_id = args.get(2).uint32_value(scope)?;
            let (stream, streams) = {
                let runtime = scope.get_slot::<Runtime>()?;
                let stream = runtime.http.streams.lock().unwrap().remove(&stream_id);
                (stream, runtime.http.streams.clone())
            };
            let resolver = v8::PromiseResolver::new(scope)?;
            let promise = resolver.get_promise(scope);
            let global = Global::new(scope, resolver);

            scope.get_slot_mut::<Runtime>()?.io.submit(
                global,
                async move {
                    let Some(mut stream) = stream else {
                        return Err("Connection closed".into());
                    };
                    let req_bytes = match tokio::time::timeout(
                        REQUEST_READ_TIMEOUT,
                        read_http_request(&mut stream),
                    )
                    .await
                    {
                        Ok(Ok(bytes)) => bytes,
                        Ok(Err(err)) => return Err(err.to_string()),
                        Err(_) => return Err("Request read timed out".into()),
                    };
                    if !req_bytes.is_empty() {
                        streams.lock().unwrap().insert(stream_id, stream);
                    }
                    Ok::<Vec<u8>, String>(req_bytes)
                },
                |scope, result| match result {
                    Ok(data) => Some(Ok(byte_array(scope, data)?)),
                    Err(msg) => {
                        let message = v8::String::new(scope, &msg)?;
                        Some(Err(v8::Exception::error(scope, message)))
                    }
                },
            );
            Some(promise.into())
        }
        "respond" => {
            let stream_id = args.get(2).uint32_value(scope)?;
            let data = bytes(scope, args.get(3))?;
            let stream = scope
                .get_slot::<Runtime>()?
                .http
                .streams
                .lock()
                .unwrap()
                .remove(&stream_id);
            let resolver = v8::PromiseResolver::new(scope)?;
            let promise = resolver.get_promise(scope);
            let global = Global::new(scope, resolver);
            scope.get_slot_mut::<Runtime>()?.io.submit(
                global,
                async move {
                    if let Some(mut stream) = stream {
                        stream.write_all(&data).await.map_err(|e| e.to_string())?;
                        let _ = stream.shutdown().await;
                    }
                    Ok::<(), String>(())
                },
                |scope, result| match result {
                    Ok(()) => Some(Ok(v8::undefined(scope).into())),
                    Err(msg) => {
                        let message = v8::String::new(scope, &msg)?;
                        Some(Err(v8::Exception::error(scope, message)))
                    }
                },
            );
            Some(promise.into())
        }
        "closeServer" => {
            let id = args.get(2).uint32_value(scope)?;
            if let Some(entry) = scope.get_slot_mut::<Runtime>()?.http.listeners.remove(&id) {
                let _ = entry.close.send(true);
            }
            Some(v8::undefined(scope).into())
        }
        "request" => {
            let host = string(scope, args.get(2))?;
            let port = args.get(3).uint32_value(scope)? as u16;
            let req_bytes = bytes(scope, args.get(4))?;

            let resolver = v8::PromiseResolver::new(scope)?;
            let promise = resolver.get_promise(scope);
            let global = Global::new(scope, resolver);

            scope.get_slot_mut::<Runtime>()?.io.submit(
                global,
                async move {
                    let mut stream = TcpStream::connect((host.as_str(), port))
                        .await
                        .map_err(|e| e.to_string())?;
                    stream
                        .write_all(&req_bytes)
                        .await
                        .map_err(|e| e.to_string())?;
                    let mut response = Vec::new();
                    stream
                        .read_to_end(&mut response)
                        .await
                        .map_err(|e| e.to_string())?;
                    Ok::<Vec<u8>, String>(response)
                },
                |scope, result| match result {
                    Ok(data) => Some(Ok(byte_array(scope, data)?)),
                    Err(msg) => {
                        let message = v8::String::new(scope, &msg)?;
                        Some(Err(v8::Exception::error(scope, message)))
                    }
                },
            );
            Some(promise.into())
        }
        "parserConsumeAbort" => {
            let mut stderr = io::stderr().lock();
            let _ = writeln!(
                stderr,
                "Assertion failed: HTTPParser::Consume requires a stream"
            );
            let _ = stderr.flush();
            drop(stderr);
            #[cfg(windows)]
            std::process::exit(134);
            #[cfg(not(windows))]
            std::process::abort();
        }
        _ => Some(throw_error(scope, "Unknown http operation")),
    }
}
