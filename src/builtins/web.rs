use crate::{
    Runtime,
    host::{byte_array, bytes, string},
    js_string,
};
use encoding_rs::{Decoder, DecoderResult, Encoding};
use std::collections::HashMap;
use v8::{Global, Local, PinScope, Value, ValueDeserializerHelper, ValueSerializerHelper};

#[derive(Default)]
pub struct Web {
    next: u32,
    decoders: HashMap<u32, Decoder>,
}

struct Serializer(Global<v8::Function>);
fn clone_error<'s>(
    scope: &mut PinScope<'s, '_>,
    exception: Local<'s, v8::Function>,
    message: Local<'s, Value>,
) {
    let name = js_string(scope, "DataCloneError");
    if let Some(error) = exception.new_instance(scope, &[message, name]) {
        scope.throw_exception(error.into());
    }
}

impl v8::ValueSerializerImpl for Serializer {
    fn throw_data_clone_error<'s>(
        &self,
        scope: &mut PinScope<'s, '_>,
        message: Local<'s, v8::String>,
    ) {
        let exception = Local::new(scope, &self.0);
        clone_error(scope, exception, message.into());
    }
}

struct Deserializer;
impl v8::ValueDeserializerImpl for Deserializer {}

fn clone_value<'s>(
    scope: &mut PinScope<'s, '_>,
    value: Local<'s, Value>,
    exception: Local<'s, v8::Function>,
    transfer: Local<'s, v8::Array>,
    transfer_buffer: Local<'s, v8::Function>,
) -> Option<Local<'s, Value>> {
    let context = scope.get_current_context();
    let mut buffers = Vec::new();
    for i in 0..transfer.length() {
        let entry = transfer.get_index(scope, i)?;
        if let Ok(buffer) = Local::<v8::ArrayBuffer>::try_from(entry)
            && buffer.is_detachable()
            && !buffer.was_detached()
        {
            buffers.push(buffer);
        } else {
            let message = js_string(scope, "Value is not a transferable ArrayBuffer");
            clone_error(scope, exception, message);
            return None;
        }
    }
    let serialized = {
        let delegate = Serializer(Global::new(scope, exception));
        let serializer = v8::ValueSerializer::new(scope, Box::new(delegate));
        for (index, buffer) in buffers.iter().enumerate() {
            serializer.transfer_array_buffer(index as u32, *buffer);
        }
        serializer.write_header();
        serializer.write_value(context, value).filter(|ok| *ok)?;
        serializer.release()
    };
    if buffers.iter().any(|buffer| buffer.was_detached()) {
        let message = js_string(scope, "ArrayBuffer is detached");
        clone_error(scope, exception, message);
        return None;
    }
    let mut received = Vec::new();
    for buffer in buffers {
        let replacement = transfer_buffer.call(scope, buffer.into(), &[])?;
        received.push(Local::<v8::ArrayBuffer>::try_from(replacement).ok()?);
    }
    let deserializer = v8::ValueDeserializer::new(scope, Box::new(Deserializer), &serialized);
    for (index, buffer) in received.into_iter().enumerate() {
        deserializer.transfer_array_buffer(index as u32, buffer);
    }
    deserializer.read_header(context).filter(|ok| *ok)?;
    deserializer.read_value(context)
}

pub fn dispatch<'s>(
    scope: &mut PinScope<'s, '_>,
    args: &v8::FunctionCallbackArguments<'s>,
) -> Option<Local<'s, Value>> {
    let op = string(scope, args.get(1))?;
    let value = args.get(2);
    match op.as_str() {
        "clone" => clone_value(
            scope,
            value,
            args.get(3).try_into().ok()?,
            args.get(4).try_into().ok()?,
            args.get(5).try_into().ok()?,
        ),
        "random" => {
            let mut data = vec![0; value.uint32_value(scope)?.min(65536) as usize];
            if let Err(error) = getrandom::fill(&mut data) {
                let message = js_string(scope, &error.to_string());
                let error = v8::Exception::error(scope, message.try_into().ok()?);
                return Some(scope.throw_exception(error));
            }
            byte_array(scope, data)
        }
        "encoding" => {
            let name = string(scope, value)?;
            Some(match Encoding::for_label_no_replacement(name.as_bytes()) {
                Some(encoding) => js_string(scope, &encoding.name().to_ascii_lowercase()),
                None => v8::null(scope).into(),
            })
        }
        "decode" => {
            let id = value.uint32_value(scope)?;
            let input = bytes(scope, args.get(3))?;
            let name = string(scope, args.get(4))?;
            let encoding = Encoding::for_label_no_replacement(name.as_bytes())?;
            let fatal = args.get(5).is_true();
            let ignore_bom = args.get(6).is_true();
            let stream = args.get(7).is_true();
            let web = &mut scope.get_slot_mut::<Runtime>()?.web;
            let mut decoder = web.decoders.remove(&id).unwrap_or_else(|| {
                if ignore_bom {
                    encoding.new_decoder_without_bom_handling()
                } else {
                    encoding.new_decoder_with_bom_removal()
                }
            });
            let mut output = String::with_capacity(decoder.max_utf8_buffer_length(input.len())?);
            if fatal {
                let (result, _) =
                    decoder.decode_to_string_without_replacement(&input, &mut output, !stream);
                if result != DecoderResult::InputEmpty {
                    return Some(v8::null(scope).into());
                }
            } else {
                let _ = decoder.decode_to_string(&input, &mut output, !stream);
            }
            if stream {
                web.decoders.insert(id, decoder);
            }
            Some(js_string(scope, &output))
        }
        "decoderId" => {
            let web = &mut scope.get_slot_mut::<Runtime>()?.web;
            let id = web.next;
            web.next = id.checked_add(1)?;
            Some(v8::Integer::new_from_unsigned(scope, id).into())
        }
        "forgetDecoder" => {
            let id = value.uint32_value(scope)?;
            scope.get_slot_mut::<Runtime>()?.web.decoders.remove(&id);
            Some(v8::undefined(scope).into())
        }
        _ => None,
    }
}
