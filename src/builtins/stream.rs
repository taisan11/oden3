use super::buffer::with_bytes;
use crate::host::{byte_array, string};
use v8::{Local, PinScope, Value};

pub fn dispatch<'s>(
    scope: &mut PinScope<'s, '_>,
    args: &v8::FunctionCallbackArguments<'s>,
) -> Option<Local<'s, Value>> {
    match string(scope, args.get(1))?.as_str() {
        // concat(chunks: Array<ArrayBufferView>, head: u32, count: u32, total: u32) -> Uint8Array
        "concat" => {
            let chunks = Local::<v8::Array>::try_from(args.get(2)).ok()?;
            let head = args.get(3).uint32_value(scope)?;
            let count = args.get(4).uint32_value(scope)?;
            let total = args.get(5).uint32_value(scope)? as usize;
            let mut out = vec![0u8; total];
            let mut offset = 0usize;
            for i in 0..count {
                let Some(item) = chunks.get_index(scope, head + i) else {
                    break;
                };
                with_bytes(item, |bytes| {
                    let take = bytes.len().min(total - offset);
                    out[offset..offset + take].copy_from_slice(&bytes[..take]);
                    offset += take;
                })?;
                if offset >= total {
                    break;
                }
            }
            out.truncate(offset);
            byte_array(scope, out)
        }
        // take(chunks: Array<ArrayBufferView>, head: u32, total: u32) -> Uint8Array
        // Copies `total` bytes starting from chunks[head], advancing across chunks.
        "take" => {
            let chunks = Local::<v8::Array>::try_from(args.get(2)).ok()?;
            let mut index = args.get(3).uint32_value(scope)?;
            let total = args.get(4).uint32_value(scope)? as usize;
            let len = chunks.length();
            let mut out = vec![0u8; total];
            let mut offset = 0usize;
            while offset < total && index < len {
                let item = chunks.get_index(scope, index)?;
                with_bytes(item, |bytes| {
                    let take = bytes.len().min(total - offset);
                    out[offset..offset + take].copy_from_slice(&bytes[..take]);
                    offset += take;
                })?;
                index += 1;
            }
            out.truncate(offset);
            byte_array(scope, out)
        }
        _ => None,
    }
}
