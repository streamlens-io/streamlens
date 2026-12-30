# StreamLens
<img width="1280" height="726" alt="StreamLens playing a clip, with QP, block type and motion vector overlays, block details, reconstruction stages and headers" src="assets/demo.gif" />

<sub>Clip: [Big Buck Bunny](https://peach.blender.org), © Blender Foundation, [CC BY 3.0](https://creativecommons.org/licenses/by/3.0/).</sub>

StreamLens is an H.264/H.265 bitstream analyzer. It shows frame sizes and types, per-block overlays (QP, prediction modes, motion vectors, partitioning, bit allocation), and the prediction, residual, and predeblocking pictures. Every header is available as a full syntax tree. 
Opens local files, HTTP(S) URLs, and HLS playlists.

Built in Rust. FFmpeg's libavformat handles demuxing; patched FFmpeg (H.264)
and libde265 (H.265) decoders, statically linked, expose the per-block
decoder internals. The UI is [iced](https://iced.rs) with wgpu.

## Install

Grab a package from [Releases](../../releases). Nothing else needs to be
installed.

- **macOS** (11+, Apple silicon or Intel): open the `.dmg` and drag
  StreamLens to Applications. The app is not notarized, so the first launch
  needs right-click → Open (or `xattr -d com.apple.quarantine
  /Applications/StreamLens.app`).
- **Linux** (x86_64/aarch64, glibc 2.35+, e.g. Ubuntu 22.04+): the
  `.AppImage` (`chmod +x` and run) or the `.tar.gz` with the bare binary.
- **Windows** (x86_64): unzip and run `streamlens.exe`.

## Command line

`streamlens-cli` gives the same data in the terminal, for scripts and for
agents. `--json` prints JSON with the same names.

```sh
streamlens-cli info video.mp4                     # what the stream is
streamlens-cli check video.mp4                    # what is wrong with it
streamlens-cli frames video.mp4 --sort size       # the largest frames
streamlens-cli frames video.mp4 1:20..1:25 --show size,slice_qp,qp_mean,skip
streamlens-cli frames video.mp4 --by gop          # bitrate and more per GOP
streamlens-cli frame video.mp4 132                # everything about frame 132
streamlens-cli headers video.mp4 key:1 --nal SPS  # the SPS, field by field
streamlens-cli blocks video.mp4 132 --map qp      # the QP of each part of the picture
streamlens-cli blocks video.mp4 132 --at 640,360  # everything about one block
streamlens-cli image video.mp4 132 --overlay qp -o qp.png
```

`--help` of a command lists its columns and the ways to select frames.

## Build from source

Build dependencies: Rust (stable), git, curl, cmake, a C/C++ toolchain,
clang (for bindgen), and nasm on x86_64. The tests also need the `ffmpeg` CLI
(pixel reference) and the C smoke tests `pkg-config`.

```sh
# macOS
brew install nasm cmake pkg-config ffmpeg

# Debian/Ubuntu
sudo apt install clang libclang-dev nasm cmake pkg-config ffmpeg

# Windows (MSYS2 MINGW64 shell; MSYS2's Rust targets x86_64-pc-windows-gnu)
pacman -S git make diffutils mingw-w64-x86_64-{toolchain,cmake,ninja,nasm,pkg-config,clang,rust,ffmpeg}
```

```sh
./vendor/build-decoders.sh      # fetch + patch + build the analysis decoders (once)
cargo run --release -p streamlens -- video.mp4
cargo run --release -p streamlens-cli -- info video.mp4
```

On macOS, `just bundle` assembles `target/StreamLens.app` (proper Dock name
and icon). `just check` runs fmt, clippy and the tests;
`vendor/smoke/run.sh` runs the C smoke tests of the decoder patches.

The script downloads FFmpeg (a pinned release) and libde265 (a pinned
commit), applies the patches from `vendor/patches/` (which add per-block
analysis export), and installs static libraries into `vendor/`. Nothing is
installed system-wide.

## AI usage transparency
This project started out quite humble, as an attempt to add debug information to the decoders. But it was something I really needed, and I couldn't find anything open source that did what I wanted.
More and more of the code in this repository is AI-written, and parts of it are bloated. I want to come back and clean that up.

## License

streamlens is licensed under [MIT](LICENSE-MIT) or
[Apache-2.0](LICENSE-APACHE), at your option. Binaries statically link
modified FFmpeg (LGPL-2.1+) and libde265 (LGPL-3.0+) — the modifications
are the patches in `vendor/patches/`. See
[THIRD-PARTY-NOTICES.md](THIRD-PARTY-NOTICES.md).
