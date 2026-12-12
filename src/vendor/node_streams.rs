macro_rules! modules {
    ($($file:literal,)*) => {
        concat!(
            include_str!("node_streams.js"),
            "({",
            $(stringify!($file), ": function(require, module, exports) {\n", include_str!($file), "\n},",)*
            "})"
        )
    };
}

pub const SOURCE: &str = modules!(
    "readable-stream/lib/internal/shims/process.js",
    "readable-stream/lib/internal/streams/add-abort-signal.js",
    "readable-stream/lib/internal/streams/buffer_list.js",
    "readable-stream/lib/internal/streams/compose.js",
    "readable-stream/lib/internal/streams/destroy.js",
    "readable-stream/lib/internal/streams/duplex.js",
    "readable-stream/lib/internal/streams/duplexify.js",
    "readable-stream/lib/internal/streams/end-of-stream.js",
    "readable-stream/lib/internal/streams/from.js",
    "readable-stream/lib/internal/streams/legacy.js",
    "readable-stream/lib/internal/streams/operators.js",
    "readable-stream/lib/internal/streams/passthrough.js",
    "readable-stream/lib/internal/streams/pipeline.js",
    "readable-stream/lib/internal/streams/readable.js",
    "readable-stream/lib/internal/streams/state.js",
    "readable-stream/lib/internal/streams/transform.js",
    "readable-stream/lib/internal/streams/utils.js",
    "readable-stream/lib/internal/streams/writable.js",
    "readable-stream/lib/internal/validators.js",
    "readable-stream/lib/ours/errors.js",
    "readable-stream/lib/ours/primordials.js",
    "readable-stream/lib/ours/util.js",
    "readable-stream/lib/ours/util/inspect.js",
    "readable-stream/lib/stream.js",
    "readable-stream/lib/stream/promises.js",
    "string_decoder/lib/string_decoder.js",
);
