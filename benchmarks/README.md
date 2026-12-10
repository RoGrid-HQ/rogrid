# RoGrid Networking Benchmarks

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../website/src/content/docs/reference/benchmarks-dark.svg" />
  <source media="(prefers-color-scheme: light)" srcset="../website/src/content/docs/reference/benchmarks-light.svg" />
  <img alt="RoGrid vs Blink vs Zap Benchmarks" src="../website/src/content/docs/reference/benchmarks-dark.svg" width="100%" />
</picture>

Reproducible end-to-end wire-size and CPU benchmarks running **actual unmodified generated Luau code** from:

1. **Raw Roblox `RemoteEvent`** (standard Roblox Variant wire encoding)
2. **RoGrid (`wire = "auto"`, `batch = "auto"`, default)** - zero-IDL typed Luau with compile-time per-endpoint `standard` vs `buffer` selection and adaptive reliable frame-batching
3. **Blink (`0.18.9`)** - compiled from [blink/bench.blink](blink/bench.blink) with hand-tuned `u16`/`u32`/`f32` IDL widths
4. **Zap (`0.6.29`)** - compiled from [zap/bench.zap](zap/bench.zap) with hand-tuned `u16`/`u32`/`f32` IDL widths

## Running

Install Blink and Zap locally inside `benchmarks/` via Rokit (isolated from the root `rokit.toml`), build `rogrid`, and run the Lune harness:

```bash
cd benchmarks && rokit install && cd ..
cargo build --release -p rogrid
lune run benchmarks/run.luau
```

For machine-readable JSON output or a custom number of interleaved rounds (default `7`):

```bash
lune run benchmarks/run.luau --json
lune run benchmarks/run.luau --rounds 11
```

To refresh the published benchmark sections in `README.md` and `website/src/content/docs/reference/benchmarks.mdx` from a single run (e.g., before cutting a release):

```bash
lune run benchmarks/update_docs.luau
```

## Methodology & Honesty Notes

- **Real generated code end-to-end:** `benchmarks/run.luau` compiles and loads the real unmodified `server.luau` and `client.luau` outputs from RoGrid, Blink, and Zap at Luau `--!optimize 2`, wired through an identical mock `RemoteEvent` bridge.
- **Noise-resistant interleaved medians:** After warming up each scenario, `benchmarks/run.luau` runs interleaved rounds across all libraries in rotating start order and reports the median (`us/op`) plus relative MAD spread (`+/- MAD%`), neutralizing OS and GC spikes.
- **Exact Roblox wire overhead included:** Every `buffer` argument sent through a Roblox `RemoteEvent` carries Roblox's outer 1-byte type tag + varint length prefix (+2 B below 128 B, +3 B up to 16 KiB). When a library passes a second empty instances table (`FireServer(buf, {})`, as Blink and Zap do), that adds +2 B on the wire; RoGrid omits the extra argument whenever an endpoint has no Instance/ref fields.
- **Apples-to-apples compact numeric widths (zero IDL):** All three tools encode identical numeric widths (`u16`, `u32`, `f32`, `f64`). Blink and Zap declare these in separate `.blink` / `.zap` IDL files; RoGrid uses opt-in strict Luau type aliases (`RoGrid.u8`..`f32`) directly inside normal `.luau` files, with automatic server-side integer and range validation.
- **Lossless 4-mode `CFrame` vs lossy 24 B `CFrame`:** Blink and Zap serialize every `CFrame` as 24 B (`Position + ToOrientation()`), which silently corrupts skewed/scaled matrices and still spends 24 B on identity or axis-aligned CFrames. RoGrid uses a 4-mode lossless codec (13 B identity, 14 B axis-aligned, 25 B arbitrary orthonormal via allocation-free Rodrigues math, 49 B skewed matrix fallback).
- **Single-call and burst scenarios:** `S1`-`S6` measure single-call per-frame latency and wire bytes (with reliable events flushed on `Heartbeat` for all three libraries). `S7` (`hitBurst`) measures a 20-event client-to-server reliable burst in one frame, and `S8` (`damageBroadcast`) measures a 20-event server-to-all broadcast across 20 connected mock players in one frame.

