use crate::{
    Runtime,
    host::{byte_array, bytes, string},
    js_string,
};
use encoding_rs::{Decoder, DecoderResult, Encoding};
use std::{cell::RefCell, collections::HashMap, rc::Rc};
use v8::{Global, Local, PinScope, Value, ValueDeserializerHelper, ValueSerializerHelper};

#[derive(Default)]
pub struct Web {
    next: u32,
    decoders: HashMap<u32, Decoder>,
}

#[derive(Default)]
struct CloneData {
    objects: Vec<Global<v8::Object>>,
    buffers: Vec<v8::SharedRef<v8::BackingStore>>,
}

type SharedCloneData = Rc<RefCell<CloneData>>;

struct Serializer {
    exception: Global<v8::Function>,
    ports: Global<Value>,
    data: SharedCloneData,
}

fn clone_slot<'s>(scope: &mut PinScope<'s, '_>) -> Local<'s, v8::Private> {
    let name = v8::String::new(scope, "oden3:structuredClone").unwrap();
    v8::Private::for_api(scope, Some(name))
}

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
        let exception = Local::new(scope, &self.exception);
        clone_error(scope, exception, message.into());
    }

    fn has_custom_host_object(&self, _isolate: &v8::Isolate) -> bool {
        true
    }

    fn is_host_object<'s>(
        &self,
        scope: &mut PinScope<'s, '_>,
        object: Local<'s, v8::Object>,
    ) -> Option<bool> {
        let slot = clone_slot(scope);
        object.has_private(scope, slot)
    }

    fn write_host_object<'s>(
        &self,
        scope: &mut PinScope<'s, '_>,
        object: Local<'s, v8::Object>,
        serializer: &dyn ValueSerializerHelper,
    ) -> Option<bool> {
        let slot = clone_slot(scope);
        let callback = object.get_private(scope, slot)?;
        let Ok(clone) = Local::<v8::Function>::try_from(callback) else {
            let message = v8::String::new(scope, "Unsupported object type")?;
            self.throw_data_clone_error(scope, message);
            return None;
        };
        let ports = Local::new(scope, &self.ports);
        let cloned: Local<v8::Object> = clone
            .call(scope, object.into(), &[ports])?
            .try_into()
            .ok()?;
        let mut data = self.data.borrow_mut();
        serializer.write_uint32(u32::try_from(data.objects.len()).ok()?);
        data.objects.push(Global::new(scope, cloned));
        Some(true)
    }

    fn get_shared_array_buffer_id<'s>(
        &self,
        _scope: &mut PinScope<'s, '_>,
        buffer: Local<'s, v8::SharedArrayBuffer>,
    ) -> Option<u32> {
        let mut data = self.data.borrow_mut();
        let id = u32::try_from(data.buffers.len()).ok()?;
        data.buffers.push(buffer.get_backing_store());
        Some(id)
    }
}

struct Deserializer(SharedCloneData);
impl v8::ValueDeserializerImpl for Deserializer {
    fn read_host_object<'s>(
        &self,
        scope: &mut PinScope<'s, '_>,
        deserializer: &dyn ValueDeserializerHelper,
    ) -> Option<Local<'s, v8::Object>> {
        let mut id = 0;
        if !deserializer.read_uint32(&mut id) {
            return None;
        }
        Some(Local::new(scope, self.0.borrow().objects.get(id as usize)?))
    }

    fn get_shared_array_buffer_from_id<'s>(
        &self,
        scope: &mut PinScope<'s, '_>,
        id: u32,
    ) -> Option<Local<'s, v8::SharedArrayBuffer>> {
        let data = self.0.borrow();
        let store = data.buffers.get(id as usize)?;
        Some(v8::SharedArrayBuffer::with_backing_store(scope, store))
    }
}

fn clone_value<'s>(
    scope: &mut PinScope<'s, '_>,
    value: Local<'s, Value>,
    exception: Local<'s, v8::Function>,
    transfer: Local<'s, v8::Array>,
    transfer_buffer: Local<'s, v8::Function>,
    ports: Local<'s, Value>,
    validate_ports: Option<Local<'s, v8::Function>>,
) -> Option<Local<'s, Value>> {
    let context = scope.get_current_context();
    let mut buffers = Vec::new();
    let pool_marker = super::buffer::pool_marker(scope);
    for i in 0..transfer.length() {
        let entry = transfer.get_index(scope, i)?;
        if let Ok(buffer) = Local::<v8::ArrayBuffer>::try_from(entry)
            && buffer.is_detachable()
            && !buffer.was_detached()
            && !buffer.has_private(scope, pool_marker)?
        {
            buffers.push(buffer);
        } else {
            let message = js_string(scope, "Value is not transferable");
            clone_error(scope, exception, message);
            return None;
        }
    }
    let data = SharedCloneData::default();
    let serialized = {
        let delegate = Serializer {
            exception: Global::new(scope, exception),
            ports: Global::new(scope, ports),
            data: data.clone(),
        };
        let serializer = v8::ValueSerializer::new(scope, Box::new(delegate));
        for (index, buffer) in buffers.iter().enumerate() {
            serializer.transfer_array_buffer(index as u32, *buffer);
        }
        serializer.write_header();
        serializer.write_value(context, value).filter(|ok| *ok)?;
        serializer.release()
    };
    if let Some(validate) = validate_ports {
        let undefined = v8::undefined(scope).into();
        validate.call(scope, undefined, &[])?;
    }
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
    let deserializer = v8::ValueDeserializer::new(scope, Box::new(Deserializer(data)), &serialized);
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
        "registerClone" => {
            let object: Local<v8::Object> = value.try_into().ok()?;
            let clone: Local<v8::Function> = args.get(3).try_into().ok()?;
            let slot = clone_slot(scope);
            object.set_private(scope, slot, clone.into())?;
            None
        }
        "clone" => clone_value(
            scope,
            value,
            args.get(3).try_into().ok()?,
            args.get(4).try_into().ok()?,
            args.get(5).try_into().ok()?,
            args.get(6),
            args.get(7).try_into().ok(),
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
            let fresh = !scope.get_slot::<Runtime>()?.web.decoders.contains_key(&id);
            if encoding == encoding_rs::UTF_8 && !stream && fresh {
                let input = match input.strip_prefix(b"\xEF\xBB\xBF") {
                    Some(rest) if !ignore_bom => rest,
                    _ => &input[..],
                };
                if fatal && simdutf8::basic::from_utf8(input).is_err() {
                    return Some(v8::null(scope).into());
                }
                return crate::builtins::buffer::utf8_string(scope, input);
            }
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
