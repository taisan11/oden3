use super::{ByteResult, byte_job, byte_result};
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

struct Gunzip {
    member: Option<GzDecoder<Output>>,
    padded: bool,
}

type Decoded = (Vec<u8>, bool);

impl Gunzip {
    fn process(&mut self, mut data: &[u8], finish: bool, flush: bool) -> io::Result<Decoded> {
        let has_data = !data.is_empty();
        let mut member = self
            .member
            .take()
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "gzip decoder has failed"))?;
        while !data.is_empty() && !self.padded {
            let consumed = member.write(data)?;
            if consumed != 0 {
                data = &data[consumed..];
            } else if data[0] == 0 {
                member.try_finish()?;
                self.padded = true;
            } else {
                member = GzDecoder::new(member.finish()?);
            }
        }
        if finish && !self.padded {
            member.try_finish()?;
        } else if !self.padded && (flush || has_data) {
            member.flush()?;
        }
        let output = mem::take(&mut member.get_mut().data);
        self.member = Some(member);
        Ok((output, self.padded))
    }
}

macro_rules! codecs {
    ($($name:ident: $decoder:literal),+ $(,)?) => {
        enum Codec { Gunzip(Gunzip), $($name($name<Output>)),+ }
        impl Codec {
            fn process(&mut self, mut data: &[u8], finish: bool, flush: bool) -> io::Result<Decoded> {
                match self {
                    Self::Gunzip(codec) => codec.process(data, finish, flush),
                    $(Self::$name(codec) => {
                        let has_data = !data.is_empty();
                        if $decoder {
                            while !data.is_empty() {
                                match codec.write(data)? {
                                    0 => break,
                                    n => data = &data[n..],
                                }
                            }
                        } else if has_data {
                            codec.write_all(data)?;
                        }
                        if finish { codec.try_finish()?; }
                        else if flush || ($decoder && has_data) { codec.flush()?; }
                        Ok((mem::take(&mut codec.get_mut().data), $decoder && !data.is_empty()))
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
            3 => Self::Gunzip(Gunzip {
                member: Some(GzDecoder::new(output)),
                padded: false,
            }),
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
                    let mut output = Output {
                        data: Vec::new(),
                        remaining: limit,
                    };
                    let mut input = data.as_slice();
                    return result((|| {
                        loop {
                            let mut reader = flate2::bufread::GzDecoder::new(input);
                            io::copy(&mut reader, &mut output)?;
                            input = reader.into_inner();
                            if matches!(input.first(), None | Some(0)) {
                                return Ok(output.data);
                            }
                        }
                    })());
                }
                result(
                    Codec::new(id, level, limit)
                        .process(&data, true, false)
                        .map(|(data, _)| data),
                )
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
            let ended = output.as_ref().is_ok_and(|(_, ended)| *ended);
            match byte_result(scope, result(output.map(|(data, _)| data)))? {
                Ok(bytes) => {
                    let ended = v8::Boolean::new(scope, ended).into();
                    Some(v8::Array::new_with_elements(scope, &[bytes, ended]).into())
                }
                Err(error) => {
                    scope.throw_exception(error);
                    None
                }
            }
        }
        "drop" => {
            scope.get_slot_mut::<Runtime>()?.zlib.codecs.remove(&id);
            None
        }
        _ => None,
    }
}
