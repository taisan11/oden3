# Node HTTP benchmark

From the repository root, with Bun, Cargo and [oha](https://github.com/hatoo/oha)
installed:

```sh
bun bench/hono/run.mjs --node-http
```

Both runtimes run the same [`node:http` server](server.mjs). The runner builds
Oden in release mode, validates the three route responses, and reuses the
[Hono benchmark's settings](../hono/README.md): HTTP/1.1, 50 concurrent
connections, 2 seconds of warmup and 10 seconds of measurement per route.
Override them with `CONNECTIONS`, `WARMUP` and `DURATION`.

## Measured results

Linux x86-64 VM, Intel Xeon, Bun 1.4.5, oha 1.17.0, default settings.

| Runtime | Route | Requests/s | p50 (ms) | p99 (ms) |
| --- | --- | ---: | ---: | ---: |
| Bun node:http | /text | 64176.76 | 0.647 | 2.500 |
| Bun node:http | /json | 67941.06 | 0.593 | 2.207 |
| Bun node:http | /users/42 | 72114.58 | 0.609 | 1.550 |
| Oden node:http | /text | 19001.52 | 2.313 | 5.003 |
| Oden node:http | /json | 19165.26 | 2.329 | 4.884 |
| Oden node:http | /users/42 | 19187.69 | 2.260 | 4.794 |

This measures the Node server API, not Hono or outbound `http.request()`.
