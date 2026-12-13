# TCP echo: Bun vs. Oden

`echo.mjs` uses `node:net` in both runtimes. It measures a loopback TCP echo
with 32 persistent connections and one 1 KiB message in flight per connection.
The client warms up for 2 seconds, then reports echoes/s, echoed MiB/s (one
direction), and p50/p99 round-trip latency over 10 seconds. The server honors
stream backpressure and both ends request `TCP_NODELAY`.

Build Oden with `cargo build --release --locked --bin oden3`, then run one
server at a time from the repository root:

```sh
bun bench/net/echo.mjs server
# or, using your release executable:
target/release/oden3 bench/net/echo.mjs server
```

In a second terminal, use the same Bun load generator for either server,
passing the ephemeral port the server printed:

```sh
bun bench/net/echo.mjs client PORT 32 10 1024
```

The last three arguments are connections, measurement seconds, and message
size in bytes. Client and server share one machine; these are end-to-end
loopback results, not raw socket bandwidth or isolated server CPU timings.

## Results

Linux x86-64, Bun 1.4.5, release Oden, default workload. Each column is the
median across three 10-second trials per build, in rotating runtime order.

| Server | Echoes/s | Echoed MiB/s | p50 (ms) | p99 (ms) |
| --- | ---: | ---: | ---: | ---: |
| Bun | 119,327 | 116.53 | 0.244 | 0.858 |
| Oden before migration (`4a8445a`) | 35,661 | 34.83 | 0.797 | 2.060 |
| Oden on the shared socket core | 49,173 | 48.02 | 0.574 | 1.402 |

Oden handled 38% more echoes per second and reached 41% of Bun throughput in
this workload. The baseline runtime's `setNoDelay()` was a no-op; the
migration also implements that option, so this table measures the combined
change rather than isolating buffering or batching.

## TLS echo

Pass `--tls` to run the same workload through `node:tls`. Both runtimes serve
the same localhost certificate, and the common Bun client verifies it
against the test CA. This measures persistent TLS connections after
handshake, not TLS handshakes per second.

```sh
bun bench/net/echo.mjs --tls server
# or
target/release/oden3 bench/net/echo.mjs --tls server
# in another terminal
bun bench/net/echo.mjs --tls client PORT 32 10 1024
```

Linux x86-64, Bun 1.4.5, release Oden. Each column is the median of
three 10-second trials per server, with server order alternated.

| TLS server | Echoes/s | Echoed MiB/s | p50 (ms) | p99 (ms) |
| --- | ---: | ---: | ---: | ---: |
| Bun | 78,815 | 76.97 | 0.315 | 1.739 |
| Oden | 38,994 | 38.08 | 0.690 | 2.971 |

Oden delivered about half of Bun's throughput in this workload.

## UDP echo

`udp.mjs` runs the same `node:dgram` echo server on both runtimes and uses
a common Bun client. Each of 32 connected UDP sockets sends one 1 KiB
datagram at a time. The client warms up for 2 seconds and measures for
10 seconds on IPv4 loopback.

```sh
bun bench/net/udp.mjs server
# or
target/release/oden3 bench/net/udp.mjs server
# in another terminal, using the port the server printed
bun bench/net/udp.mjs client PORT 32 10
```

Linux x86-64, Bun 1.4.5, release Oden. Each column is the median of
three trials per server. The Oden baseline is commit `199dbf5`.

| UDP server | Echoes/s | Echoed MiB/s | p50 (ms) | p99 (ms) |
| --- | ---: | ---: | ---: | ---: |
| Bun | 82,046 | 80.12 | 0.279 | 1.908 |
| Oden baseline | 31,163 | 30.43 | 0.883 | 2.289 |
| Oden shared UDP core | 66,009 | 64.46 | 0.414 | 1.239 |
