# Rust engine

Implement the [broadcast invariants](../docs/architecture.md). Keep real-time work
bounded. No blocking I/O, unbounded queues or per-frame heap churn in the render
path. Benchmark before and after on constrained ARM64, not only a workstation.
When the crate exists, run fmt, Clippy with warnings denied, tests, cross builds,
fake-clock drift/recovery tests and loopback measurements. Check teardown for
leaked subscribers, buffers, tasks and clocks.
