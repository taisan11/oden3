use super::{ByteResult, byte_job};
use crate::{
    Runtime,
    host::{bytes, string},
};
use flate2::{Compression, write::*};
use std::{
    collections::HashMap,
    io::{self, Write},
    mem,
};
use v8::{Local, PinScope, Value};

struct Output {
    data: Vec<u8>,
    remaining: usize,
}

impl Write for Output {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if data.len() > self.remaining {
            return Err(io::Error::new(
                io::ErrorKind::FileTooLarge,
                "Cannot create a Buffer larger than maxOutputLength",
            ));
        }
        self.data.extend_from_slice(data);
        self.remaining -= data.len();
        Ok(data.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

macro_rules! codecs {
    ($($name:ident: $decoder:literal),+ $(,)?) => {
        enum Codec { $($name($name<Output>)),+ }
        impl Codec {
            fn process(&mut self, data: &[u8], finish: bool, flush: bool) -> io::Result<Vec<u8>> {
                match self {
                    $(Self::$name(codec) => {
                        if !data.is_empty() {
                            codec.write_all(data)?;
                        }
                        if finish { codec.try_finish()?; }
                        else if flush || ($decoder && !data.is_empty()) { codec.flush()?; }
                        Ok(mem::take(&mut codec.get_mut().data))
                    }),+
                }
            }
        }
    };
}
codecs!(
    ZlibEncoder: false,
    ZlibDecoder: true,
    GzEncoder: false,
    MultiGzDecoder: true,
    DeflateEncoder: false,
    DeflateDecoder: true,
);

impl Codec {
    fn new(kind: u32, level: i32, remaining: usize) -> Self {
        let output = Output {
            data: Vec::new(),
            remaining,
        };
        let level = if level < 0 {
            Compression::default()
        } else {
            Compression::new(level as u32)
        };
        match kind {
            0 => Self::ZlibEncoder(ZlibEncoder::new(output, level)),
            1 => Self::ZlibDecoder(ZlibDecoder::new(output)),
            2 => Self::GzEncoder(GzEncoder::new(output, level)),
            3 => Self::MultiGzDecoder(MultiGzDecoder::new(output)),
            4 => Self::DeflateEncoder(DeflateEncoder::new(output, level)),
            _ => Self::DeflateDecoder(DeflateDecoder::new(output)),
        }
    }
}

fn result(output: io::Result<Vec<u8>>) -> ByteResult {
    output.map_err(|cause| {
        let code = match cause.kind() {
            io::ErrorKind::UnexpectedEof | io::ErrorKind::WriteZero => "Z_BUF_ERROR",
            io::ErrorKind::FileTooLarge => "ERR_BUFFER_TOO_LARGE",
            _ => "Z_DATA_ERROR",
        };
        (code, cause.to_string())
    })
}

#[derive(Default)]
pub struct Zlib {
    next: u32,
    codecs: HashMap<u32, Codec>,
}

pub fn dispatch<'s>(
    scope: &mut PinScope<'s, '_>,
    args: &v8::FunctionCallbackArguments<'s>,
) -> Option<Local<'s, Value>> {
    let op = string(scope, args.get(1))?;
    let id = args.get(2).uint32_value(scope)?;
    match op.as_str() {
        "run" => {
            let level = args.get(3).int32_value(scope)?;
            let limit = args.get(4).uint32_value(scope)? as usize;
            let data = bytes(scope, args.get(5))?;
            byte_job(scope, args.get(6).is_true(), move || {
                if id == 3 {
                    let mut reader = flate2::read::MultiGzDecoder::new(data.as_slice());
                    let mut output = Output {
                        data: Vec::new(),
                        remaining: limit,
                    };
                    return result(io::copy(&mut reader, &mut output).map(|_| output.data));
                }
                result(Codec::new(id, level, limit).process(&data, true, false))
            })
        }
        "new" => {
            let level = args.get(3).int32_value(scope)?;
            let limit = args.get(4).uint32_value(scope)? as usize;
            let zlib = &mut scope.get_slot_mut::<Runtime>()?.zlib;
            let next = zlib.next;
            zlib.next = next.checked_add(1)?;
            zlib.codecs.insert(next, Codec::new(id, level, limit));
            Some(v8::Integer::new_from_unsigned(scope, next).into())
        }
        "process" => {
            let data = bytes(scope, args.get(3))?;
            let finish = args.get(4).is_true();
            let flush = args.get(5).is_true();
            let codecs = &mut scope.get_slot_mut::<Runtime>()?.zlib.codecs;
            let output = if finish {
                codecs.remove(&id)?.process(&data, true, false)
            } else {
                codecs.get_mut(&id)?.process(&data, false, flush)
            };
            byte_job(scope, false, move || result(output))
        }
        "drop" => {
            scope.get_slot_mut::<Runtime>()?.zlib.codecs.remove(&id);
            None
        }
        _ => None,
    }
}
