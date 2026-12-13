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

One default run on an Ubuntu 22.04.5 x86-64 VM with 8 vCPUs (Intel Xeon).
Bun 1.4.5, Oden release build with `TCP_NODELAY` enabled, Hono 4.13.26, oha 1.17.0:

| Runtime | Route | Requests/s | p50 (ms) | p99 (ms) |
| --- | --- | ---: | ---: | ---: |
| Bun.serve | /text | 96620.30 | 0.453 | 1.198 |
| Bun.serve | /json | 83066.46 | 0.517 | 1.427 |
| Bun.serve | /users/42 | 75868.81 | 0.550 | 1.665 |
| Oden.serve | /text | 8647.04 | 5.159 | 12.894 |
| Oden.serve | /json | 8374.64 | 5.320 | 15.081 |
| Oden.serve | /users/42 | 8656.86 | 5.408 | 12.913 |

Before enabling `TCP_NODELAY`, Oden measured about 1,200 requests/s and 41 ms
p50 on all three routes. A loopback packet trace showed that the server sent
the response headers promptly, but the small body and chunk terminator went out
only after the client ACKed the headers about 40 ms later.
