# Native networking core

## Current boundary

`src/builtins/socket.rs` binds and registers TCP listeners, owns the socket
setup, and handles peer errors separately from read EOF. The socket must remain
writable after a clean read half-close. The transport runs on the owning
isolate's Tokio `current_thread` runtime; it does not enter V8 from an I/O task.

`Oden.serve` uses a native HTTP/1.1 codec (`src/builtins/serve_http1.rs`) over
the socket core. It uses `httparse` for request headers and chunk framing, one
reusable read buffer for headers and uploads, and one reusable serialization
buffer for response headers and body. Buffered responses normally take a
single send; partial writes are retried and streaming responses flush as chunks
arrive. Pipelined requests are processed in response order. An interim
`100 Continue` is sent when the application starts reading the upload. The
server closes after an early response to an unread upload rather than blocking
on draining an upload the client may never send.

The server returns request arrivals and exchange closures in bounded batches
to one receive loop, including closures during shutdown. Request admission and
streaming body writes retain backpressure. Closures do not wait for another
HTTP request to arrive.

Keep transport, codec, and JavaScript API separate. A socket API should share
the transport, not the HTTP request/response bridge. Keep buffer ownership with
the layer that consumes it so the same bytes do not pass through two buffers.
A transport replacement must retain clean half-close, reset, backpressure,
listener shutdown, and per-handle ordering.

## Migration order

1. **`node:net`**: accepted and outbound TCP connections now use the shared
   transport. Listener completions can deliver multiple accepts, reads drain
   into a bounded reusable buffer, and writable-stream batches are coalesced
   before sending. Each delivered JS chunk owns its bytes independently of
   the receive buffer. EOF and errors still pass through the stream lifecycle
   and its backpressure, pause, half-close, and callback handling. See the
   [TCP echo benchmark](../net/README.md) for before/after measurements.
2. **`node:http`**: share the HTTP framing layer over the same transport while
   preserving Node's stream and connection API. Cover pipelining, partial
   headers and bodies, framing errors, keep-alive, chunked bodies, interim
   responses, and upgrades before replacing the current implementation.
   `Oden.serve` has no upgrade API today; Node's upgrade hooks belong at the
   boundary between the codec and the stream API.
3. **`node:tls` and `node:https`**: add real TLS handshakes over TCP using a
   maintained TLS library with protocol and certificate validation intact.
   Reuse the HTTP layer over the encrypted transport. Verify handshake failures,
   shutdown, certificate validation, and stream backpressure; benchmark plain
   and encrypted traffic separately.
4. **`node:dgram`**: share the same isolate event-batching model but keep UDP
   datagram boundaries and source metadata. Do not use TCP's stream-style
   write coalescing for UDP.

Compare each migration against its own baseline before moving to the next API.
Use the same [Hono benchmark](README.md) after changes that affect
`Oden.serve`.
