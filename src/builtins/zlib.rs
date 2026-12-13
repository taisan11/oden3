use super::{blocking_job, byte_result};
use crate::{
    Runtime,
    host::{bytes, string},
};
use brotli::enc::backward_references::BrotliEncoderMode;
use brotli::{CompressorWriter, DecompressorWriter, enc::BrotliEncoderParams};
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

type Decoded = (Vec<u8>, bool, usize);
type RunResult = Result<(Vec<u8>, usize), (&'static str, String)>;

fn brotli_params<'s>(
    scope: &mut PinScope<'s, '_>,
    value: Local<'s, Value>,
) -> Option<BrotliEncoderParams> {
    let values = Local::<v8::Array>::try_from(value).ok()?;
    let get = |index| values.get_index(scope, index)?.uint32_value(scope);
    Some(BrotliEncoderParams {
        mode: match get(0)? {
            1 => BrotliEncoderMode::BROTLI_MODE_TEXT,
            2 => BrotliEncoderMode::BROTLI_MODE_FONT,
            _ => BrotliEncoderMode::BROTLI_MODE_GENERIC,
        },
        quality: get(1)? as i32,
        lgwin: get(2)? as i32,
        lgblock: get(3)? as i32,
        disable_literal_context_modeling: get(4)? as i32,
        size_hint: get(5)? as usize,
        ..Default::default()
    })
}

impl Gunzip {
    fn process(&mut self, mut data: &[u8], finish: bool, flush: bool) -> io::Result<Decoded> {
        let input_length = data.len();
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
        Ok((output, self.padded, input_length - data.len()))
    }
}

macro_rules! codecs {
    ($($name:ident: $decoder:literal),+ $(,)?) => {
        enum Codec {
            Gunzip(Gunzip),
            BrotliCompress(Option<Box<CompressorWriter<Output>>>),
            BrotliDecompress(Box<DecompressorWriter<Output>>),
            $($name($name<Output>)),+
        }
        impl Codec {
            fn process(&mut self, mut data: &[u8], finish: bool, flush: bool) -> io::Result<Decoded> {
                let input_length = data.len();
                match self {
                    Self::Gunzip(codec) => codec.process(data, finish, flush),
                    Self::BrotliCompress(codec) => {
                        let writer = codec.as_mut().ok_or(io::ErrorKind::BrokenPipe)?;
                        writer.write_all(data)?;
                        if finish {
                            return Ok((codec.take().unwrap().finish()?.data, false, input_length));
                        }
                        if flush { writer.flush()?; }
                        Ok((mem::take(&mut writer.get_mut().data), false, input_length))
                    }
                    Self::BrotliDecompress(codec) => {
                        let length = if data.is_empty() { 0 } else { codec.write(data)? };
                        if finish {
                            codec.close().map_err(|error| {
                                if error.kind() == io::ErrorKind::InvalidData {
                                    io::Error::new(io::ErrorKind::UnexpectedEof, error)
                                } else { error }
                            })?;
                        } else if flush {
                            loop {
                                let pending = codec.get_ref().data.len();
                                let _ = codec.write(&[])?;
                                if codec.get_ref().data.len() == pending { break; }
                            }
                        }
                        Ok((mem::take(&mut codec.get_mut().data), length < data.len(), length))
                    }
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
                        let consumed = if $decoder { input_length - data.len() } else { input_length };
                        Ok((mem::take(&mut codec.get_mut().data), $decoder && !data.is_empty(), consumed))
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
    GzDecoder: true,
    DeflateEncoder: false,
    DeflateDecoder: true,
);

impl Codec {
    fn new(kind: u32, level: i32, remaining: usize, params: Option<BrotliEncoderParams>) -> Self {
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
            6 => Self::BrotliCompress(Some(Box::new(CompressorWriter::with_params(
                output,
                0,
                &params.unwrap_or_default(),
            )))),
            7 => Self::BrotliDecompress(Box::new(DecompressorWriter::new(output, 0))),
            8 => Self::GzDecoder(GzDecoder::new(output)),
            _ => Self::DeflateDecoder(DeflateDecoder::new(output)),
        }
    }
}

fn result<T>(output: io::Result<T>) -> Result<T, (&'static str, String)> {
    output.map_err(|cause| {
        let code = match cause.kind() {
            io::ErrorKind::UnexpectedEof | io::ErrorKind::WriteZero => "Z_BUF_ERROR",
            io::ErrorKind::FileTooLarge => "ERR_BUFFER_TOO_LARGE",
            _ => "Z_DATA_ERROR",
        };
        (code, cause.to_string())
    })
}

fn zlib_error<'s>(
    scope: &mut PinScope<'s, '_>,
    (code, message): (&'static str, String),
) -> Option<Local<'s, Value>> {
    if code != "ERR_BUFFER_TOO_LARGE" {
        return byte_result(scope, Err((code, message)))?.err();
    }
    let message = v8::String::new(scope, &message)?;
    let error = v8::Exception::range_error(scope, message);
    let object = Local::<v8::Object>::try_from(error).ok()?;
    let key = crate::js_string(scope, "code");
    let value = crate::js_string(scope, code);
    object.set(scope, key, value.into())?;
    Some(error)
}

fn run_result<'s>(
    scope: &mut PinScope<'s, '_>,
    result: RunResult,
) -> Option<Result<Local<'s, Value>, Local<'s, Value>>> {
    match result {
        Ok((data, consumed)) => {
            let data = crate::host::byte_array(scope, data)?;
            let consumed = v8::Number::new(scope, consumed as f64).into();
            Some(Ok(
                v8::Array::new_with_elements(scope, &[data, consumed]).into()
            ))
        }
        Err(error) => Some(Err(zlib_error(scope, error)?)),
    }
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
            let params = if id == 6 {
                Some(brotli_params(scope, args.get(7))?)
            } else {
                None
            };
            blocking_job(
                scope,
                args.get(6).is_true(),
                move || {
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
                                    return Ok((output.data, data.len() - input.len()));
                                }
                            }
                        })());
                    }
                    result(
                        Codec::new(id, level, limit, params)
                            .process(&data, true, false)
                            .map(|(data, _, consumed)| (data, consumed)),
                    )
                },
                run_result,
            )
        }
        "new" => {
            let level = args.get(3).int32_value(scope)?;
            let limit = match args.get(4).uint32_value(scope)? {
                0 => usize::MAX,
                n => n as usize,
            };
            let params = if id == 6 {
                Some(brotli_params(scope, args.get(5))?)
            } else {
                None
            };
            let zlib = &mut scope.get_slot_mut::<Runtime>()?.zlib;
            let next = zlib.next;
            zlib.next = next.checked_add(1)?;
            zlib.codecs
                .insert(next, Codec::new(id, level, limit, params));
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
            match result(output) {
                Ok((data, ended, consumed)) => {
                    let bytes = crate::host::byte_array(scope, data)?;
                    let ended = v8::Boolean::new(scope, ended).into();
                    let consumed = v8::Number::new(scope, consumed as f64).into();
                    Some(v8::Array::new_with_elements(scope, &[bytes, ended, consumed]).into())
                }
                Err(error) => {
                    let error = zlib_error(scope, error)?;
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
