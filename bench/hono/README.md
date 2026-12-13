# Hono: Bun.serve vs. Oden.serve

Both servers run the same Hono app and dependency version. The app has three GET
routes: `/text` (plain text), `/json` (JSON), and `/users/42` (parameter lookup
and JSON).

## Run

Install [Bun](https://bun.sh/), [oha](https://github.com/hatoo/oha) (tested with
1.17.0), and the [Oden build prerequisites](../../README.md#ビルドと実行--build-and-run).
From the repository root:

```sh
(cd bench/hono && bun install --frozen-lockfile)
bun bench/hono/run.mjs
```

The runner builds Oden in release mode and starts one server at a time on an
ephemeral loopback port. It checks the status, content type, and body on every
route before generating load. It then warms up and measures each route using
oha over HTTP/1.1 with keep-alive, rejecting non-200 responses and transport
errors. The table reports requests per second and end-to-end response latency.

Defaults are 50 concurrent connections, a 2-second warmup, and a 10-second
measurement per route. For a shorter run:

```sh
CONNECTIONS=10 WARMUP=1s DURATION=2s bun bench/hono/run.mjs
```

Client and servers share one machine. This measures the full local HTTP stack,
not just Hono routing; host load and connection settings can change the results.

## Example results

Default runs on an Ubuntu 22.04.5 x86-64 VM with 8 vCPUs (Intel Xeon).
Bun 1.4.5, Oden release builds, Hono 4.13.26, oha 1.17.0.
The baseline (`9acfe01`) already had `TCP_NODELAY` enabled.

| Runtime | Route | Requests/s | p50 (ms) | p99 (ms) |
| --- | --- | ---: | ---: | ---: |
| Oden.serve baseline | /text | 7171.38 | 6.346 | 19.887 |
| Oden.serve baseline | /json | 8092.22 | 5.851 | 14.566 |
| Oden.serve baseline | /users/42 | 8120.33 | 5.845 | 13.091 |
| Oden.serve optimized | /text | 29095.29 | 1.550 | 6.935 |
| Oden.serve optimized | /json | 27868.05 | 1.494 | 11.498 |
| Oden.serve optimized | /users/42 | 27255.25 | 1.574 | 8.029 |
| Bun.serve (same run as optimized Oden) | /text | 82947.59 | 0.546 | 1.447 |
| Bun.serve (same run as optimized Oden) | /json | 74338.38 | 0.618 | 1.521 |
| Bun.serve (same run as optimized Oden) | /users/42 | 73305.21 | 0.597 | 1.589 |

Oden throughput by cumulative change (requests/s):

| Change | /text | /json | /users/42 |
| --- | ---: | ---: | ---: |
| Baseline | 7171.38 | 8092.22 | 8120.33 |
| Send buffered responses directly with a known length | 15845.71 | 15462.48 | 14755.73 |
| Defer request header construction and reduce header/URL conversions | 18125.88 | 17019.37 | 16486.88 |
| Batch queued requests across the Rust/JavaScript bridge | 29095.29 | 27868.05 | 27255.25 |

A Linux `perf` CPU-clock profile under release-build `/text` load showed time
in socket I/O, V8 garbage collection, bridge calls, and Tokio polling. Direct
buffered responses avoid per-chunk bridge calls; request batches share a
native completion and do not wait for more requests to arrive. After the
changes, the Hyper/Tokio vectored-write stack still accounted for about 19%
of sampled CPU time (inclusive), and V8 scavenging remained visible. Oden
improved by 3.4–4.1× but reached only 35–38% of Bun's throughput in this run.
Further gains warrant profiling changes to the I/O and isolate scheduling
paths rather than tuning the Hono app.

Before enabling `TCP_NODELAY`, Oden measured about 1,200 requests/s and 41 ms
p50 on all three routes. A loopback packet trace showed that the server sent
the response headers promptly, but the small body and chunk terminator went out
only after the client ACKed the headers about 40 ms later.

## Second optimization round

Same VM, versions, and default settings as above, starting from the merged
first round (`68e6557`). Oden throughput per experiment (requests/s):

| Change | /text | /json | /users/42 |
| --- | ---: | ---: | ---: |
| Merged baseline | 29024.65 | 27181.31 | 27909.09 |
| Baseline with Hyper `writev(false)` (not retained) | 28384.73 | 27504.62 | 28083.57 |
| Complete exchange close notifications without spawning a Tokio task | 33399.39 | 32333.93 | 31311.60 |
| Also encode buffered response strings directly at the native boundary | 34961.16 | 36131.59 | 33626.47 |
| Also allocate request abort signals on demand for bodyless requests | 39616.34 | 37663.16 | 36962.45 |

Final run, both runtimes:

| Runtime | Route | Requests/s | p50 (ms) | p99 (ms) |
| --- | --- | ---: | ---: | ---: |
| Bun.serve | /text | 82900.59 | 0.530 | 1.434 |
| Bun.serve | /json | 76591.96 | 0.583 | 1.519 |
| Bun.serve | /users/42 | 72514.35 | 0.607 | 1.617 |
| Oden.serve | /text | 39616.34 | 1.188 | 4.633 |
| Oden.serve | /json | 37663.16 | 1.247 | 4.772 |
| Oden.serve | /users/42 | 36962.45 | 1.292 | 4.433 |

Oden throughput rose 32–39% from the merged baseline and was 48–51% of Bun's
in the final run. Flattening writes into a single buffer did not consistently
help, so the retained changes use Hyper's default write strategy. The
benchmark does not pipeline requests, and its small messages do not approach
Hyper's buffer limit; neither pipelined flushes nor buffer limits were changed.

The accept loop and Hyper connections already run on the V8 thread's Tokio
`current_thread` runtime. The retained scheduling change removes a per-request
Tokio task, not a cross-thread hop. A final Linux `perf` CPU-clock profile of
`/text` (50 connections, 4,532 samples) attributed about 22% inclusive to
`writev`, 8% to the Tokio `block_on(yield_now())` path, and 8% to the V8
scavenger worker task. These are overlapping call-stack measurements, not
additive costs. No V8 heap flags were changed. The remaining gap calls for
measuring architectural changes such as coalescing more isolate completions
and reducing per-connection transport work; flattening writes alone did not
close it.

## Native transport round

Same benchmark settings, starting from merged round two (`ed16f8e`).
See the [native networking design](network-core.md) for the transport
boundary and the migration plan for Node-compatible networking.

| Oden change (cumulative requests/s) | /text | /json | /users/42 |
| --- | ---: | ---: | ---: |
| Merged baseline | 38933.37 | 39086.23 | 36926.11 |
| Shared TCP transport with small-write coalescing | 38188.29 | 37996.14 | 36463.29 |
| Also batch request arrivals and response closures together | 41618.01 | 38073.03 | 40581.74 |
| Also defer Unix peer read-readiness polling until the first upload (not retained) | 35894.67 | 38027.80 | 39299.86 |

Small-write coalescing alone did not increase throughput in this run. These
are single runs; the simultaneous variation in Bun throughput makes small
differences inconclusive.

Final run of the retained changes:

| Runtime | Route | Requests/s | p50 (ms) | p99 (ms) |
| --- | --- | ---: | ---: | ---: |
| Bun.serve | /text | 93735.07 | 0.467 | 1.255 |
| Bun.serve | /json | 83884.91 | 0.531 | 1.351 |
| Bun.serve | /users/42 | 71393.00 | 0.611 | 1.704 |
| Oden.serve | /text | 40957.95 | 1.126 | 5.621 |
| Oden.serve | /json | 38249.56 | 1.177 | 5.632 |
| Oden.serve | /users/42 | 40284.57 | 1.182 | 4.490 |

Oden reached 44–56% of Bun throughput and did not reach parity.
In a separate Linux `perf` CPU-clock profile of `/text` with 50 connections
(5,860 samples), about 22% of samples were in the `send` call stack and 10%
were in the V8 scavenger job. These are inclusive samples, not additive
costs. The small-response path moved from `writev` to `send` without
eliminating the socket syscall or closing the throughput gap. This transport
prototype still used Hyper.

## Native HTTP/1 codec

Oden now parses and frames HTTP/1 over the socket core without Hyper in the
serve path. Each connection reuses its receive and serialization buffers.
Two buffered GETs on one keep-alive connection produced two `sendto` calls
under `strace`, one per complete response. Streaming and socket backpressure
can require additional writes.

| Oden change (cumulative requests/s) | /text | /json | /users/42 |
| --- | ---: | ---: | ---: |
| Previous Hyper-based transport | 40957.95 | 38249.56 | 40284.57 |
| Native codec | 35105.89 | 37160.85 | 39588.47 |
| Also reduce Fetch header and body-state allocations (retained) | 43922.20 | 42461.31 | 41108.58 |
| Also skip empty parses and cache normalized origins (not retained) | 41035.11 | 36188.63 | 41880.92 |

Final retained run:

| Runtime | Route | Requests/s | p50 (ms) | p99 (ms) |
| --- | --- | ---: | ---: | ---: |
| Bun.serve | /text | 92138.87 | 0.480 | 1.293 |
| Bun.serve | /json | 71418.00 | 0.605 | 1.808 |
| Bun.serve | /users/42 | 76161.50 | 0.588 | 1.496 |
| Oden.serve | /text | 43922.20 | 1.074 | 4.582 |
| Oden.serve | /json | 42461.31 | 1.104 | 4.285 |
| Oden.serve | /users/42 | 41108.58 | 1.157 | 4.315 |

Oden reached 48–59% of Bun's throughput. The native codec alone did not
improve throughput. The retained Fetch changes improved all three routes
in this run, but the runs are noisy, and the origin-cache experiment did
not earn its complexity.

Linux `/text` CPU-clock profile at 50 connections (sampled leaf instructions):

| Build | Samples | JIT JS | Native V8 and builtins | Rust/Oden | Kernel | System libs | Unresolved/vDSO |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Codec only | 5432 | 4.1% | 31.6% | 20.0% | 30.5% | 8.3% | 5.6% |
| Final retained | 5567 | 3.4% | 33.3% | 19.2% | 30.0% | 8.5% | 5.6% |

V8 includes background work and is not all JavaScript execution. In the
final profile, inclusive stacks included the send path (24%), microtask and
async-await frames (17%), and the V8 scavenger job (12%); these can overlap.
Hono dispatch/context construction and the runtime's Response constructor
were visible in the JIT samples. The Request parser and URL/IDNA work were
visible on the Rust side. The runtime changes avoid allocating body state
for bodyless server requests and avoid temporary arrays for common Headers
operations.
The remaining gap is not just a write-count problem: even after coalescing
responses, the kernel and V8 each account for substantial CPU time. Hono
and the handler promise semantics were left unchanged.

To collect a comparable Linux profile, start the release executable with
`--perf-basic-prof` before the path to `bench/hono/oden.mjs`. Warm up the
printed loopback port, then collect `perf record -e cpu-clock -F 499 -g -p
PID -- sleep 10` while running `oha --no-tui -z 10s -c 50 URL/text`.
Read the recording with `perf script` on the same host so it can resolve V8's
JIT code map. CPU samples do not measure wall-clock wait time.
