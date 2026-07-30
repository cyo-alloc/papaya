# `papaya`

[<img alt="crates.io" src="https://img.shields.io/crates/v/papaya?style=for-the-badge" height="25">](https://crates.io/crates/papaya)
[<img alt="github" src="https://img.shields.io/badge/github-papaya-blue?style=for-the-badge" height="25">](https://github.com/ibraheemdev/papaya)
[<img alt="docs.rs" src="https://img.shields.io/docsrs/papaya?style=for-the-badge" height="25">](https://docs.rs/papaya)

A fast and ergonomic concurrent hash-table for read-heavy workloads.

See [the documentation](https://docs.rs/papaya/latest) to get started.

## Features

- An ergonomic lock-free API — no more deadlocks!
- Powerful atomic operations.
- Seamless usage in async contexts.
- Extremely scalable, low-latency reads (see [performance](#performance)).
- Predictable latency across all operations.
- Efficient memory usage, with garbage collection powered by [`seize`].
- Support for [custom allocators], with no aborts on allocation failure.

## Performance

`papaya` is built with read-heavy workloads in mind. As such, read operations are extremely high throughput and provide consistent performance that scales with concurrency, meaning `papaya` will excel in workloads where reads are more common than writes. In write heavy workloads, `papaya` will still provide competitive performance despite not being it's primary use case. See the [benchmarks] for details.

`papaya` aims to provide predictable and consistent latency across all operations. Most operations are lock-free, and those that aren't only block under rare and constrained conditions. `papaya` also features [incremental resizing]. Predictable latency is an important part of performance that doesn't often show up in benchmarks, but has significant implications for real-world usage.

[benchmarks]: ./BENCHMARKS.md
[`seize`]: https://github.com/ibraheemdev/seize
[incremental resizing]: https://docs.rs/papaya/latest/papaya/enum.ResizeMode.html
[custom allocators]: https://docs.rs/papaya/latest/papaya/alloc/index.html

## Allocation

`papaya` never aborts on allocation failure. All memory, including the memory the
garbage collector uses to track retired entries, comes from a configurable
[`Allocator`], and every operation that may allocate returns a `Result`, leaving
the map unchanged on failure. Reads never allocate and stay infallible.

Two caveats. Removing an entry always succeeds, but if the collector cannot
allocate to track the retirement, the entry is leaked and its destructor never
runs; this is counted by `HashMap::leaked`. And the standard library traits that
cannot report an error — `Default`, `Clone`, `FromIterator`, `Extend`,
`IntoIterator`, `Debug`, and `PartialEq` — panic instead.

[`Allocator`]: https://docs.rs/papaya/latest/papaya/alloc/trait.Allocator.html
