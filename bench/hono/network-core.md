# Native networking core

## Current boundary

`src/builtins/net/socket.rs` binds and registers TCP listeners, owns the socket
setup, and handles peer errors separately from read EOF. The socket must remain
writable after a clean read half-close. The transport runs on the owning
isolate's Tokio `current_thread` runtime; it does not enter V8 from an I/O task.

`Oden.serve` uses a native HTTP/1.1 codec (`src/builtins/serve/http1.rs`) over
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
2. **`node:http`**: builds on `node:net` sockets and shares the native
   HTTP/1.1 head parser and chunk codec with `Oden.serve`. Node's
   `IncomingMessage`, `ServerResponse`, `ClientRequest`, and Agent socket pool
   retain the stream and connection lifecycle in JavaScript. See the
   [Node HTTP benchmark](../http/README.md).
3. **`node:tls`**: upgrades the shared TCP connection to rustls with AWS-LC,
   keeping the stream and connection lifecycle in the same socket layer.
   The [TLS echo benchmark](../net/README.md#tls-echo) measures encrypted
   traffic separately. **`node:https`** uses the same HTTP/1.1 server and
   client paths over TLSSocket. Its Agent pool separates TLS trust and
   server identity settings. See the [HTTPS benchmark](../http/README.md#https).
4. **`node:dgram`** uses the shared native socket layer with portable socket
   setup and a reusable per-socket receive buffer. Receive completions can
   deliver multiple packets at once, but each packet keeps its boundaries,
   source metadata, and independent bytes. Sends are never coalesced.
   See the [UDP echo benchmark](../net/README.md#udp-echo).

Compare each migration against its own baseline before moving to the next API.
Use the same [Hono benchmark](README.md) after changes that affect
`Oden.serve`.
