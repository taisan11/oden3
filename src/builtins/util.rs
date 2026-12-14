use super::{code_units, js_units};
use crate::js_string;
use v8::{Local, PinScope, Value};

type Text = Vec<u16>;

fn append(output: &mut Text, text: &str) {
    output.extend(text.encode_utf16());
}

fn call<'s>(
    scope: &mut PinScope<'s, '_>,
    func: Local<'s, v8::Function>,
    args: &[Local<'s, Value>],
) -> Option<Local<'s, Value>> {
    let receiver = v8::undefined(scope).into();
    func.call(scope, receiver, args)
}

fn units(scope: &mut PinScope<'_, '_>, value: Local<Value>) -> Option<Text> {
    let value = value.to_string(scope)?;
    Some(code_units(scope, value))
}

fn quoted(input: &[u16]) -> Text {
    let quote = if !input.contains(&39) {
        39
    } else if !input.contains(&34) {
        34
    } else if !input.contains(&96) && !input.windows(2).any(|p| p == [36, 123]) {
        96
    } else {
        39
    };
    let mut out = vec![quote];
    for &unit in input {
        match unit {
            c if c == quote || c == 92 => out.extend([92, c]),
            8 => append(&mut out, "\\b"),
            9 => append(&mut out, "\\t"),
            10 => append(&mut out, "\\n"),
            11 => append(&mut out, "\\v"),
            12 => append(&mut out, "\\f"),
            13 => append(&mut out, "\\r"),
            0..=31 | 127 => append(&mut out, &format!("\\x{unit:02x}")),
            _ => out.push(unit),
        }
    }
    out.push(quote);
    out
}

fn collection(mut out: Text, close: u16, entries: Vec<Text>, level: usize, width: f64) -> Text {
    if !entries.is_empty() {
        let length = out.len() + 1 + entries.iter().map(|e| e.len() + 2).sum::<usize>();
        let split = width.is_nan()
            || (length + level * 2) as f64 > width
            || entries.iter().any(|entry| entry.contains(&10));
        for (i, entry) in entries.into_iter().enumerate() {
            if i != 0 {
                out.push(44);
            }
            out.push(if split { 10 } else { 32 });
            if split {
                out.extend(std::iter::repeat_n(32, (level + 1) * 2));
            }
            out.extend(entry);
        }
        if close != u16::from(b'>') {
            out.push(if split { 10 } else { 32 });
            if split {
                out.extend(std::iter::repeat_n(32, level * 2));
            }
        }
    }
    out.push(close);
    out
}

struct Inspector<'s> {
    adapt: Local<'s, v8::Function>,
    depth: f64,
    limit: Local<'s, Value>,
    width: f64,
    colors: bool,
    show_proxy: bool,
    break_length: f64,
    split_strings: bool,
    remaining: usize,
    active: Vec<Local<'s, Value>>,
    refs: Vec<Local<'s, Value>>,
}

impl<'s> Inspector<'s> {
    fn style(
        &self,
        scope: &mut PinScope<'s, '_>,
        item: Local<'s, Value>,
        text: Text,
    ) -> Option<Text> {
        if !self.colors {
            return Some(text);
        }
        let op = v8::Integer::new(scope, 4).into();
        let text = js_units(scope, &text)?;
        let styled = call(scope, self.adapt, &[op, item, text])?;
        units(scope, styled)
    }

    fn info(
        &self,
        scope: &mut PinScope<'s, '_>,
        op: i32,
        item: Local<'s, Value>,
    ) -> Option<Local<'s, Value>> {
        let native_name = if (op == 1 || op == 3)
            && let Ok(object) = Local::<v8::Object>::try_from(item)
            && object.get_prototype(scope)?.is_null()
        {
            let name = object.get_constructor_name().to_rust_string_lossy(scope);
            js_string(scope, &name).into()
        } else {
            v8::undefined(scope).into()
        };
        let op = v8::Integer::new(scope, op).into();
        call(scope, self.adapt, &[op, item, self.limit, native_name])
    }

    fn repr(
        &mut self,
        scope: &mut PinScope<'s, '_>,
        item: Local<'s, Value>,
        level: usize,
    ) -> Option<Text> {
        let receiver = item;
        let mut item = item;
        self.remaining = self.remaining.saturating_sub(1);
        while let Ok(proxy) = Local::<v8::Proxy>::try_from(item) {
            if proxy.is_revoked() {
                return Some("<Revoked Proxy>".encode_utf16().collect());
            }
            if self.show_proxy {
                if level >= 512 || self.remaining == 0 || level as f64 > self.depth {
                    return Some("Proxy [Array]".encode_utf16().collect());
                }
                let target = self.repr(scope, proxy.get_target(scope), level + 1)?;
                let handler = self.repr(scope, proxy.get_handler(scope), level + 1)?;
                return Some(collection(
                    "Proxy [".encode_utf16().collect(),
                    93,
                    vec![target, handler],
                    level,
                    self.width,
                ));
            }
            item = proxy.get_target(scope);
        }
        if let Ok(string) = Local::<v8::String>::try_from(item) {
            let text = code_units(scope, string);
            if self.split_strings
                && text.len() > 16
                && text.len() as f64 > self.break_length - (level * 2 + 4) as f64
                && text.contains(&10)
            {
                let mut out = Vec::new();
                for line in text.split_inclusive(|&unit| unit == 10) {
                    if !out.is_empty() {
                        append(&mut out, " +\n");
                        out.extend(std::iter::repeat_n(32, (level + 1) * 2));
                    }
                    out.extend(self.style(scope, item, quoted(line))?);
                }
                return Some(out);
            }
            return self.style(scope, item, quoted(&text));
        }
        let reference =
            |items: &[Local<'s, Value>]| items.iter().position(|value| value.strict_equals(item));
        if reference(&self.active).is_some() {
            let index = reference(&self.refs).unwrap_or_else(|| {
                self.refs.push(item);
                self.refs.len() - 1
            });
            return Some(
                format!("[Circular *{}]", index + 1)
                    .encode_utf16()
                    .collect(),
            );
        }
        if item.is_object() && !item.is_proxy() && self.active.len() < 512 && self.remaining != 0 {
            let op = v8::Integer::new(scope, 2).into();
            let depth = v8::Number::new(scope, self.depth - level as f64).into();
            let custom = call(scope, self.adapt, &[op, item, depth, receiver])?;
            if let Ok(result) = Local::<v8::Array>::try_from(custom) {
                let value = result.get_index(scope, 0)?;
                if let Ok(string) = Local::<v8::String>::try_from(value) {
                    let mut text = Vec::new();
                    for unit in code_units(scope, string) {
                        text.push(unit);
                        if unit == 10 {
                            text.extend(std::iter::repeat_n(32, level * 2));
                        }
                    }
                    return Some(text);
                }
                self.active.push(item);
                let output = self.repr(scope, value, level);
                self.active.pop();
                return output;
            }
        }
        let scalar = self.info(scope, 0, item)?;
        if !scalar.is_undefined() {
            let text = units(scope, scalar)?;
            return self.style(scope, item, text);
        }
        if level >= 512 || self.remaining == 0 || level as f64 > self.depth {
            let placeholder = self.info(scope, 1, item)?;
            return units(scope, placeholder);
        }
        let scalar = self.info(scope, 5, item)?;
        if !scalar.is_undefined() {
            return units(scope, scalar);
        }
        self.active.push(item);
        let info: Local<v8::Array> = self.info(scope, 3, item)?.try_into().ok()?;
        let next: Local<v8::Function> = info.get_index(scope, 0)?.try_into().ok()?;
        let mut entries = Vec::new();
        loop {
            let entry = call(scope, next, &[])?;
            if entry.is_undefined() {
                break;
            }
            let entry: Local<v8::Array> = entry.try_into().ok()?;
            let tag = entry.get_index(scope, 0)?.int32_value(scope)?;
            let value = entry.get_index(scope, 1)?;
            self.remaining = self.remaining.saturating_sub(1);
            entries.push(match tag {
                0 => units(scope, value)?,
                1 => self.repr(scope, value, level + 1)?,
                2 => {
                    let mut output = self.repr(scope, value, level + 1)?;
                    append(&mut output, " => ");
                    let value = entry.get_index(scope, 2)?;
                    output.extend(self.repr(scope, value, level + 1)?);
                    output
                }
                5 | 6 => {
                    let mut output = if value.is_undefined() {
                        Vec::new()
                    } else {
                        let label = units(scope, value)?;
                        let mut label = if tag == 6 { quoted(&label) } else { label };
                        append(&mut label, ": ");
                        label
                    };
                    let value = entry.get_index(scope, 2)?;
                    let label = entry.get_index(scope, 3)?;
                    let mut label = units(scope, label)?;
                    if value.is_object() {
                        label.push(32);
                        output.extend(label);
                        output.extend(self.repr(scope, value, level + 1)?);
                    } else {
                        label.pop();
                        output.extend(label);
                        append(&mut output, ": ");
                        output.extend(self.repr(scope, value, level + 1)?);
                        output.push(93);
                    }
                    output
                }
                _ => {
                    let label = units(scope, value)?;
                    let mut output = if tag == 4 { quoted(&label) } else { label };
                    append(&mut output, ": ");
                    let value = entry.get_index(scope, 2)?;
                    let rendered = if entry.length() == 4 {
                        units(scope, value)?
                    } else {
                        self.repr(scope, value, level + 1)?
                    };
                    if value.is_native_error() {
                        for unit in rendered {
                            output.push(unit);
                            if unit == 10 {
                                output.extend(std::iter::repeat_n(32, 2));
                            }
                        }
                    } else {
                        output.extend(rendered);
                    }
                    output
                }
            });
            if self.remaining == 0 {
                entries.push("...".encode_utf16().collect());
                break;
            }
        }
        self.active.pop();
        let mut open = Vec::new();
        if let Some(i) = reference(&self.refs) {
            append(&mut open, &format!("<ref *{}> ", i + 1));
        }
        let get_open = info.get_index(scope, 1)?.try_into().ok()?;
        let opening = call(scope, get_open, &[])?;
        open.extend(units(scope, opening)?);
        let close = info.get_index(scope, 2)?.uint32_value(scope)? as u16;
        let width = if info.get_index(scope, 3)?.is_true() && open.contains(&10) {
            0.0
        } else {
            self.width
        };
        Some(collection(open, close, entries, level, width))
    }
}

pub fn dispatch<'s>(
    scope: &mut PinScope<'s, '_>,
    args: &v8::FunctionCallbackArguments<'s>,
) -> Option<Local<'s, Value>> {
    let value = args.get(2);
    let adapter: Local<v8::Function> = args.get(3).try_into().ok()?;
    if args.get(1).is_true() {
        let mut inspector = Inspector {
            adapt: adapter,
            depth: args.get(4).number_value(scope)?,
            limit: args.get(5),
            width: args.get(6).number_value(scope)?,
            colors: args.get(7).boolean_value(scope),
            show_proxy: args.get(8).boolean_value(scope),
            break_length: args.get(9).number_value(scope)?,
            split_strings: args.get(10).boolean_value(scope),
            remaining: 16_384,
            active: Vec::new(),
            refs: Vec::new(),
        };
        let text = inspector.repr(scope, value, 0)?;
        return js_units(scope, &text);
    }
    let values: Local<v8::Array> = value.try_into().ok()?;
    let mut out = Vec::new();
    let mut index = 0;
    if values.length() > 1
        && let Ok(template) = Local::<v8::String>::try_from(values.get_index(scope, 0)?)
    {
        index = 1;
        let template = code_units(scope, template);
        let mut chunks = template.as_slice();
        while let [head, rest @ ..] = chunks {
            chunks = rest;
            if *head == 37
                && let Some((&unit, rest)) = chunks.split_first()
                && let Ok(token) = u8::try_from(unit)
            {
                if token == b'%' {
                    chunks = rest;
                } else if b"sdifjoOc".contains(&token) && index < values.length() {
                    let value = values.get_index(scope, index)?;
                    let token = js_string(scope, &char::from(token).to_string());
                    let text = call(scope, adapter, &[token, value])?;
                    out.extend(units(scope, text)?);
                    index += 1;
                    chunks = rest;
                    continue;
                }
            }
            out.push(*head);
        }
    }
    while index < values.length() {
        if index != 0 {
            out.push(32);
        }
        let value = values.get_index(scope, index)?;
        let token = v8::undefined(scope).into();
        let text = call(scope, adapter, &[token, value])?;
        out.extend(units(scope, text)?);
        index += 1;
    }
    js_units(scope, &out)
}
