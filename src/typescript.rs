use crate::js_string;
use swc_common::{
    GLOBALS, Globals, SourceMap,
    errors::{HANDLER, Handler},
    sync::Lrc,
};
use swc_ts_fast_strip::{ErrorCode, Mode, Options, operate};
use v8::{Local, PinScope, Value};

pub(crate) fn strip<'s>(
    scope: &mut PinScope<'s, '_>,
    args: &v8::FunctionCallbackArguments<'s>,
) -> Option<Local<'s, Value>> {
    let source = Local::<v8::String>::try_from(args.get(1))
        .ok()?
        .to_rust_string_lossy(scope);
    let filename = Local::<v8::String>::try_from(args.get(2))
        .ok()
        .map(|value| value.to_rust_string_lossy(scope));
    let transform = args.get(3).is_true();
    let source_map = args.get(4).is_true();
    let cm = Lrc::new(SourceMap::default());
    let handler = Handler::with_emitter_writer(Box::new(std::io::sink()), Some(cm.clone()));
    let result = GLOBALS.set(&Globals::new(), || {
        HANDLER.set(&handler, || {
            operate(
                &cm,
                &handler,
                source,
                Options {
                    filename,
                    mode: if transform {
                        Mode::Transform
                    } else {
                        Mode::StripOnly
                    },
                    source_map,
                    ..Default::default()
                },
            )
        })
    });
    match result {
        Ok(output) => {
            let code = js_string(scope, &output.code);
            let map = match output.map {
                Some(map) => js_string(scope, &map),
                None => v8::undefined(scope).into(),
            };
            Some(v8::Array::new_with_elements(scope, &[code, map]).into())
        }
        Err(error) => {
            let message = v8::String::new(scope, &error.message)?;
            let exception = v8::Exception::syntax_error(scope, message);
            let exception_object = Local::<v8::Object>::try_from(exception).ok()?;
            let key = js_string(scope, "code");
            let code = js_string(
                scope,
                match error.code {
                    ErrorCode::UnsupportedSyntax => "ERR_UNSUPPORTED_TYPESCRIPT_SYNTAX",
                    _ => "ERR_INVALID_TYPESCRIPT_SYNTAX",
                },
            );
            exception_object.set(scope, key, code)?;
            scope.throw_exception(exception);
            None
        }
    }
}
