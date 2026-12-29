# streamlens architecture

This document explains how the analyzer is built, why it is shaped the way
it is, and in what order to read the code.

## The one-paragraph version

Opening a file starts an **index pass** on a background thread:
libavformat demuxes any container, length-prefixed samples (MP4/MKV) are
rewritten as Annex-B access units, and every AU is fed through a pure-Rust
**syntax analyzer** that parses headers, computes POC, emulates the DPB and
produces one compact `FrameRecord` per frame. The index is published in
growing snapshots, so a long file can be viewed and played while it is
still indexed. Nothing is copied: decoding seeks the file and reads the
frames back, matching packets by file position and size. Display decoding
runs through one of two **analysis decoders** (a patched FFmpeg H.264
decoder, a patched libde265) on a decoder thread; each picture comes back
with a `FrameAnalysis` — per-block QP, types, motion vectors, partitions,
bit counts, and optional reconstruction-stage planes. A worker thread owns
the session; the iced UI renders frames and overlays with instanced wgpu
pipelines and talks to the worker through channels.

## Crate map

```
crates/
  types/    streamlens-types    — pure data model, no deps on FFI/iced
  syntax/   streamlens-syntax   — bitstream parsing, POC/DPB models
  media/    streamlens-media    — all FFI: libavformat demuxer + the two
                                  analysis decoders
  core/     streamlens-core     — indexing, decode service, playback, cache,
                                  metrics; the only crate app and cli talk to
  app/      streamlens (bin)    — iced application
  cli/      streamlens-cli (bin) — the same data in the terminal
vendor/     patched-decoder prefixes (gitignored) + C smoke tests
fixtures/   small committed test streams + generate.sh
packaging/  macOS .app/.dmg and Linux AppImage scripts
```

Dependency direction: `types ← syntax ← core ← app, cli` and
`types ← media ← core`. Nothing below `app` knows about iced; no crate but
`media` calls C.

## Data model (`crates/types`)

- `FrameRecord` — one frame as the *indexer* sees it: decode/display index,
  size and position in the analyzed file (`size_bytes`, `file_offset` —
  what the UI shows, equal to ffprobe's packet size/pos; also how the
  source reader finds the frame), type, keyframe flags, PTS/DTS, POC, slice
  QP, reference lists. Kept small (streams can have 100k+ frames).
- `FrameAnalysis` — one frame as the *decoder* sees it. Block storage is
  **arena-style**: flat `Vec<CodingUnit>`, `Vec<PredictionUnit>`,
  `Vec<TransformUnit>`, with superblocks/CUs holding index ranges
  (`ArenaRange`). A 4K frame has ~32k macroblocks; nested per-block `Vec`s
  cost ~100k allocations per frame and dominated decode time before
  flattening. Access via `analysis.cus_of(sb)` / `pus_of(cu)` / `tus_of(cu)`.
  An H.264 macroblock is a `SuperBlock` with one depth-0 `CodingUnit`; an
  HEVC CTU holds its quadtree leaves.
- `StagePlanes` — optional predicted/unfiltered planes (`PlanarImage`) and
  residual (`SignedImage`).
- `LoopFilter` — optional: the deblocking strengths of every 4x4 luma unit
  and the SAO parameters per CTU. The units are aligned in the coded picture;
  read them through `edge_strengths_at` / `deblocked_edges` / `sao_at`.
- `CoefficientPlane` — optional, one per plane: the non-zero transform
  coefficients in compressed rows. Read a block with `transform_block` and
  `in_rect`.
- `Capture` — which of the optional parts to capture.
- `PlanarImage` — tightly packed planar YUV owned by the analysis layer, so
  FFmpeg/libde265 types never leak past `crates/media`.

## Syntax layer (`crates/syntax`)

`BitReader<S: FieldSink>` is a big-endian RBSP reader whose read methods are
*named* (`r.ue("pic_order_cnt_lsb")`). The sink is generic: `NoRecord`
compiles recording away (the indexer parses every slice header of the
stream), `Recorder` builds a `FieldTree` with per-field bit offsets/widths —
that tree *is* the Headers panel. The offsets count without the emulation
prevention bytes; `RecordedNal` maps between a field and the raw bytes of its
NAL (`nal.rs`), which links the Headers and Bytes panels.

Per codec (`h264/`, `h265/`): parameter-set/SEI/slice-header parsers with
spec-exact field names, plus the stateful models — POC computation and DPB
emulation (reference lists per frame → BarChart arrows). Everything is
driven through one trait:

```rust
trait AuAnalyzer {
    fn analyze(&mut self, decode_index, au, diags) -> Option<AuSummary>;
    fn stream_props(&self) -> Option<StreamProps>;
    fn record_au(&self, au) -> Vec<RecordedNal>;   // Headers and Bytes panels
}
```

`parameter_sets_to_insert` keeps keyframes self-contained: for a keyframe
AU that carries no VPS/SPS/PPS in-band, the index records the last-seen
ones and where to insert them, and the source reader inserts them, so a
decode can start at any keyframe.

A new codec = a new `AuAnalyzer` implementation.

## Demuxer and decoders (`crates/media`) and the vendored patches

Stock decoders emit pixels only; the analyzer needs decoder internals. Two
patched builds are vendored as static prefixes and bindgen'd by
`crates/media/build.rs`. `vendor/build-decoders.sh` reproduces them from
pinned upstream releases plus `vendor/patches/`:

- **FFmpeg** (branch `streamlens-analysis`): the H.264 decoder exports one
  `SLH264MBRecord` per MB (mb_type, sub-types, MVs for both lists per 4x4,
  ref indices, intra modes, QP, transform-8x8, slice id, coded bits) as
  frame side data, plus optional predicted/unfiltered stage planes
  (`export_sl_stages`), deblocking strengths (`export_sl_loop_filter`) and
  transform coefficients (`export_sl_coefficients`).
- **libde265** (branch `streamlens-internals`): a YUView-style internals API
  (CB/PB/TU grids, intra dirs, per-CB QP) extended with stage-plane capture,
  per-CTB bit counts, deblocking strengths, SAO parameters, transform
  coefficients and a POC getter.

`Demuxer` (`demux.rs`) opens a file with libavformat, picks the first
H.264/H.265 track and yields Annex-B access units with container
timestamps, keyframe flags and the packet's size and position in the file.
For MP4/MKV/FLV tracks, `annexb.rs` parses the avcC/hvcC record (its
parameter sets go to the analyzer once, via `config_nals()`) and rewrites
each length-prefixed sample with start codes.

`Decoder` (`decode.rs`) is the decoder interface: `decode(au, tag, out)`
and `finish(out)`. The tag (the decode index) rides through the decoder on
the packet PTS and comes back on the picture decoded from that AU, so every
picture is labelled exactly. `h264.rs` / `h265.rs` map the decoder output
into `FrameAnalysis`. `open_decoder(codec, capture)`: stage-plane capture
costs ~25 MB of copies per 4K frame, so the app enables it only while a
reconstruction-stage tab is open. The other parts of `Capture` are off during
playback, too.

The FFmpeg analysis export is frame-thread-safe (proven by a differential
smoke test: threads=1 vs threads=4 produce byte-identical pixels, analysis
records, stage planes, deblocking strengths and coefficients); the H.264
decoder uses auto frame threading (4K ≈ 1.8 ms/frame vs 9.8 single-threaded).

## Core (`crates/core`)

- `indexer.rs` — the index pass described above, as a blocking call
  (`Indexer`) or on a background thread (`start`). Snapshots are published
  only at clean cuts — every frame before the cut sorts before every frame
  after it, with 32 frames known past it — so display positions never
  change once published. `chunked.rs` stores the frame lists in shared
  chunks, so a snapshot copies only the last partial chunk. `IndexHandle`
  holds the newest snapshot for every reader.
- `source.rs` — `AuReader`: seeks the file to a frame (by timestamp, or by
  byte position for raw ES), then reads forward in decode order and applies
  the parameter-set insertions.
- `decode.rs` — `DecodeService`, the **streaming decoder**: a decoder
  thread reading through an `AuReader`, across GOP boundaries (decoders
  take mid-stream keyframes in stride), within a window ahead of the
  target.
  Restarted only on real seeks. Decoding continues between calls, so
  playback can hide long decodes in idle gaps. A picture the decoder drops
  (e.g. an open-GOP leading picture after a fresh start) is just missing;
  a target that never comes out is detected by draining the decoder.
- `cache.rs` — the decoded frames around the playhead, up to a memory limit
  (Settings dialog; default 2 GB). The farthest frames are dropped first;
  what playback still needs is never dropped.
- `playback.rs` — the paced **playback engine** used by both the app worker
  and the benchmarks: waits between frames as long as their timestamps say
  (the SPS frame rate counts only for streams without timestamps),
  pre-buffers on start, then during each frame-interval
  gap decodes ahead (cost-predicted per keyframe/non-keyframe EMA) so
  I-frame spikes land off the deadline. Never skips frames — decode-bound
  streams degrade to smooth slow-motion. `measure_playback()` returns
  smoothness stats (fps, p99/max gap, late count) and backs
  `tests/playback_smoothness.rs` and `examples/play_bench.rs`.
- `session.rs` — ties index + decode + cache; the worker-facing API
  (`open_progressive()`, `frame()`, `headers()`, `set_capture()`,
  `set_memory_limit()`, `share()` for the sweep).
- `sweep.rs` — background pass that decodes every frame for the bits chart
  and PSNR; it shares the session's index and follows it while it grows.
- `checks.rs` — problems that only the whole stream shows: gaps in the
  timestamps, a wrong frame rate in the SPS, a missing end, and why a
  picture is missing or damaged.
- `problems.rs` — the problems of the stream, equal ones in one group.
- `goto.rs` — reads a time or a frame number and finds its frame.
- `block_stats.rs` — QP, prediction modes and motion of one picture.
- `coefficients.rs` — the transform block and its coefficients at a pixel.
- `overlays.rs` — the shapes and colors that are drawn over the picture.
- `color.rs` — matrix and range that turn the samples into RGB.
- `metrics.rs` — PSNR/SSIM/MSE/MSAD/DELTA kernels (8/10-bit).

## App (`crates/app`)

Standard Elm loop (iced 0.14). The `app` module holds the state, messages
and top-level view (`mod.rs`), message handling (`update.rs`), the toolbar,
chart strip and status bar (`chrome.rs`) and the pane contents
(`panes.rs`). `worker.rs` runs the blocking `Session` on
its own thread: commands in via `std::sync::mpsc`, events out via a futures
channel surfaced as a `Subscription`. Frame-request bursts coalesce to the
newest; idle time prefetches ahead of the playhead; playback is
worker-driven (the worker pushes paced frames, the UI follows).

Rendering: three custom wgpu pipelines inside iced `shader` widgets —

- `frame_view.rs` + `frame_view.wgsl` — planar YUV textures converted in the
  fragment shader (BT.601/709/2020, 8/10-bit), zoom/pan owned by the app
  (Fit or Manual, pan clamped so the image can't leave the viewport).
- `overlay.wgsl` — every overlay primitive is an instanced "segment" (a
  quad oriented p0→p1 with thickness): fills, grid lines, deblocked edges
  and MV arrows in one pipeline. Segments are zoom-independent (stroke width scales in the
  shader) and cached per frame in the app — rebuilt on frame/overlay
  changes, not per redraw.
- `glyphs.wgsl` — instanced 5x7 digit sprites for on-video block values
  (QP or bits), hidden below a readability zoom in the vertex shader.
- `barchart.rs`/`barchart.wgsl` — one instanced quad per visible bar plus
  keyframe ticks, QP steps and the selection cursor; 100k frames is one
  draw call.

`panels/` holds one module per panel, with its own state and messages where
it has any: the side panels (Info/Stream/Headers/Stats), the Block Info view
shown in its own pane with a cursor-following magnifier (and, on request,
the coefficient table of `coefficients.rs`), and the tabs of the
dock at the bottom (Errors, DPB, Bytes), which the status bar opens and
closes. Bytes shows one NAL through `widgets/hex_view.rs`, a canvas that
scrolls by itself and draws only the visible rows.
`stages.rs` the stage/diff image conversions.

## Command line tool (`crates/cli`)

`streamlens-cli` is a second front end on `streamlens-core`, without a window.
A command returns a `Report` (`output.rs`), which prints itself as text or as
JSON, so both have the same names. `columns.rs` holds what a column is; the
lists in `frames.rs` give `--show`, `--sort`, the output and the help.
`select.rs` reads the frames that a command works on. `stream.rs` opens the
stream and decodes only the frames that a command needs.
`image.rs` draws the shapes of `overlays.rs` on the CPU, as the shaders of the
app do on the GPU.

## Reading order

1. `crates/types/src/analysis.rs` — the data model everything meets at.
2. `crates/syntax/src/bitread.rs`, then `h264/analyzer.rs` top to bottom —
   the parse-side world view.
3. `crates/core/src/indexer.rs`, `index.rs` and `source.rs` — the
   progressive index and how frames are read back from the file.
4. `crates/core/src/decode.rs` — the streaming decoder (the subtlest file;
   read the module comment first), then `playback.rs`.
5. `crates/media/src/h264.rs` — decoder→`FrameAnalysis` mapping
   (`build_analysis_from_avframe` down).
6. `crates/app/src/worker.rs`, then `app/mod.rs` (state, messages, view)
   and `app/update.rs`, then `app/chrome.rs`, `app/panes.rs` and the
   widgets.

## Testing

- `fixtures/` — small x264/x265 streams in several containers, regenerated
  by `generate.sh`; committed so tests are hermetic (given the decoders).
- `crates/syntax/tests` — parser vs real streams (POC uniqueness, ref
  lists, geometry).
- `crates/media/tests/decoders.rs` — every frame bit-exact vs the ffmpeg
  CLI, every tag comes back, analysis content assertions per codec.
- `crates/media/tests/loop_filter.rs` — every sample that the loop filters
  changed is explained by the captured strengths and SAO parameters.
- `crates/media/tests/coefficients.rs` — the inverse transforms of the
  specifications, applied to the captured coefficients, give the residual.
- `crates/core/tests` — indexing across containers, session decode
  (pixels vs ffmpeg CLI after a seek to every keyframe and leading
  picture), analysis flow, playback smoothness (`playback_smoothness.rs`;
  `just bench` runs the ignored 4K60 stress).
- C smoke tests (`vendor/smoke/run.sh`) validate the decoder patches
  independently of Rust.

## Conventions

- Never block the UI thread; anything slow lives behind the worker.
- Big per-frame data is `Arc`-shared, never cloned across threads.
- GPU work: rebuild instance buffers only when inputs change (generation
  counters), one draw call per primitive class.
- Syntax field names match the spec exactly — they render in the UI.
- Known gaps and TODOs are tracked as GitHub issues, not as code TODOs.
