# OpenMoHAA

[![Build](https://github.com/brainbudt/openmohaa/actions/workflows/branches-build.yml/badge.svg?branch=main)](https://github.com/brainbudt/openmohaa/actions/workflows/branches-build.yml) [![Release](https://img.shields.io/github/v/release/brainbudt/openmohaa)](https://github.com/brainbudt/openmohaa/releases) [![Downloads](https://img.shields.io/github/downloads/brainbudt/openmohaa/total)](https://github.com/brainbudt/openmohaa/releases)

![License](https://img.shields.io/github/license/brainbudt/openmohaa) ![Commits](https://img.shields.io/github/commit-activity/t/brainbudt/openmohaa)

![Discord](https://img.shields.io/discord/596049712579215361?logo=discord&logoColor=white&color=5865F2)

![logo](misc/openmohaa-text-sm.png)

## What is OpenMoHAA?

OpenMoHAA is an open-source project aimed at preserving and enhancing **Medal of Honor: Allied Assault** (including Spearhead and Breakthrough expansions) by providing more features and bugfixes, across modern platforms and architectures.

Powered by [ioquake3](https://github.com/ioquake/ioq3) and the [F.A.K.K SDK](https://code.idtech.space/ritual/fakk2-sdk), OpenMoHAA provides:
- Full compatibility with the original game: assets, scripts and multiplayer
- Better support for modern systems
- Cross-platform support (Linux, Windows, macOS)
- Support for both single-player and multiplayer modes
- Includes all fixes from Spearhead 2.15 and Breakthrough 2.40b
- More fixes and features, such as bots and a ban system

*OpenMoHAA is an independent project and is not affiliated with or endorsed by Electronic Arts.*

## What's New in This Port

This public fork builds on upstream [OpenMoHAA](https://github.com/openmoh/openmohaa) with a **hybrid architecture**: the renderer and performance-critical engine hotspots are rewritten in **Rust + WGSL** (`rust/`), while upstream OpenMoHAA's C/C++ gameplay, AI, and Morpheus script VM remain intact for 100% compatibility with original **Allied Assault**, **Spearhead**, and **Breakthrough** maps, saves, scripts, and mods.

### Measured Gains vs. Upstream OpenMoHAA

| Area | Upstream OpenMoHAA | This Port |
|---|---|---|
| **GPU Backend** | Legacy OpenGL 1 / OpenGL 2 (deprecated on macOS) | Native **Metal** (macOS), **Vulkan** (Linux), and **DirectX 12** (Windows) via `renderer_wgpu` |
| **Map & Server Startup** *(Apple M4)* | `dm/mohdm1`: 344.8 ms · `m3l1a`: 712.4 ms | `dm/mohdm1`: **205.1 ms (−40.5%)** · `m3l1a`: **445.9 ms (−37.4%)** (`mohaa-pak` parallel decompression & lock-free BSP cache) |
| **Menu / UI Click Latency** | 13.4 ms (+1 frame delay) | **1.8 ms (0 extra frames)** via UI flush before `Cbuf_Execute` |
| **High-FPS Pacing & Jump Input** | Missed short jump taps & +50 ms delay at 120–240 FPS | Monotonic fractional frame limiter (**119.8 / 144.0 / 240.1 Hz** verified), zero missed jump taps, Metal `frame_latency = 1`, end-to-end click-to-hit **36–51 ms** (24/24 hits) |
| **Image Quality (`cl_renderer wgpu`)** | Classic OpenGL output | 4× MSAA, 16× anisotropic filtering, alpha-weighted mipmaps, FidelityFX CAS sharpening, quarter-res HDR bloom, live GPU `r_gamma`, plus optional experimental GPU BVH raytracing (`r_wgpu_rt 1`) |
| **Skeletal Skinning & Collision** | Scalar C/C++ paths | **AArch64 NEON SIMD** skinning + pose cache (`mohaa-skeletor`, ASan-verified on all 1,448 SKD/SKB models) and Rust collision (`mohaa-cm`, 0 mismatches across 176,400 box/sight traces) |

### Key Improvements

- **Native `wgpu` Renderer (`cl_renderer wgpu`):** Runs natively on **Metal** (macOS / Apple Silicon), **Vulkan** (Linux), and **DirectX 12** (Windows) via `renderer_wgpu` dynamic plugin loading. Integrated directly into CMake (`-DBUILD_RENDERER_WGPU=ON` with `-DUSE_RENDERER_DLOPEN=ON`) and release builds; `cl_renderer` defaults to `wgpu` on all platforms and automatically falls back to `opengl1` for the session if `renderer_wgpu` is unavailable.
  - **Modern Native Image Quality:** 4× MSAA (`r_wgpu_msaa`, default `4`), 16× anisotropic filtering (`r_wgpu_anisotropy`, default `16`), alpha-weighted mipmaps, FidelityFX CAS sharpening (`r_wgpu_sharpen`, default `0.35`), quarter-res HDR bloom (`r_wgpu_bloom`, default `0.25`), and live GPU brightness (`r_gamma`).
  - **Full Expansion & UI Parity:** Accurate `.jpg`/`.tga`/`.dds` asset precedence and shader resolution for Allied Assault, Spearhead, and Breakthrough menus, HUD, cinematics, and seamless in-game `vid_restart` / Video Options changes. Visually verified against OpenGL 1 (`misc/tests/compare_renderers.py`).
  - **Optional Experimental Hybrid Raytracing (`r_wgpu_rt`, default `0`):** GPU BVH raytraced sun shadows, AO, reflections, and GI can be enabled via `+set r_wgpu_rt 1` (see [wgpu Renderer Configuration](docs/markdown/03-configuration/01-configuration.md#wgpu-renderer-configuration)).
- **Rust-Accelerated Core Subsystems (`USE_RUST_CORE=ON`):** Modular Rust workspace (`rust/crates/mohaa-*`) accelerating PAK archive I/O, LZ77, Huffman, collision/trace (`cm`), skeletor bone pose & skinning (with NEON SIMD), networking snapshots, audio decoding/mixing, simulation, and rendering helpers via `mohaa-ffi`.
- **Audio, Singleplayer & Stability Fixes Beyond Upstream:**
  - **Audio & Cinematics:** Wired OpenAL EFX reverb (`qalSource3i`), smooth music fades, accurate WAV loop points & validation (1,205 WAVs + 6 IMA ADPCM verified), macOS OpenAL fallback, and RoQ playback/embedded PCM fixes.
  - **Campaign & Script Fixes:** Fixed `Player::Archive`/`LoadStateTable` `PAIN` check & `NextPainTime` NULL derefs, `.sav` write-failure reporting, `getentarray` crash/read-after-free, Breakthrough `e1l4` GL2 `tcMod` crash, Spearhead `t1l2` Flak88 `explosionoffset`, `SetAnimatedFarplaneBias`, and overlapping earthquakes.
- **macOS & Input Polish:** Universal (`arm64` + `x86_64`) `.app` bundle support, HiDPI (`Info.plist`), reliable SDL2 window/fullscreen handling (`SDL_HINT_VIDEO_MAC_FULLSCREEN_SPACES = "0"` and `m_filter 0` defaults on macOS), raw mouse/hotplug/UI scroll-drag fixes, and 64 KiB clipboard support.

> [!IMPORTANT]
> **Retail game files are not included in this repository.** Just like upstream OpenMoHAA, you must supply your own legal copy of the Medal of Honor: Allied Assault (`main/`, `mainta/`, `maintt/`) game data via `+set fs_basepath /path/to/gamedata`.

### Quick Launch (`wgpu` Renderer)

```sh
# Allied Assault (0 = Allied Assault, 1 = Spearhead, 2 = Breakthrough)
# cl_renderer defaults to wgpu on all platforms (with automatic session fallback to opengl1)
openmohaa +set fs_basepath /path/to/gamedata +set com_target_game 0
```

## Getting started

- 📦 [Installing OpenMoHAA](docs/markdown/01-intro/01-installation.md)
- ▶️ [How to play: Launching the game, expansions & file locations](docs/markdown/02-running/01-running.md)
- ❓ [FAQ & Troubleshooting](docs/markdown/02-running/03-faq.md)
- 🌐 [Setting up a game server](docs/markdown/02-running/02-running-server.md)

## Reporting Issues

> [!NOTE]
> OpenMoHAA hasn't hit version 1.0.0 yet. Think of it like a beta build from the golden age of LAN parties. Features are being added, bugs are getting squashed, and more things are being tweaked. Things might change, break, or get even better over time.
> 
> If that sounds like your kind of mission, gear up, frag some bots, and help level up OpenMoHAA!

If you encounter a bug or a problem in this fork (including anything related to the `wgpu` renderer or Rust core subsystems), please report it here rather than upstream:
- Submit an [issue on this fork](https://github.com/brainbudt/openmohaa/issues) on GitHub (use the template).
- For upstream OpenMoHAA community help, join the [OpenMoHAA Discord](https://discord.gg/NYtH58R) or visit upstream [openmoh/openmohaa](https://github.com/openmoh/openmohaa).

## Additional documentation

- 📖 [Upstream Documentation](https://openmoh.github.io/openmohaa)
- ⚙️ [Game settings & configuration](docs/markdown/03-configuration/01-configuration.md)
- 📝 [Code & Scripting reference](docs/markdown/04-coding/02-coding.md)
- 📜 [Contributing guidelines](CONTRIBUTING.md)

## Current state

- 🧰 [List of differences](docs/markdown/01-intro/04-differences.md)

### Single-player

The entire single-player campaign should work (Allied Assault, Spearhead and Breakthrough). If you encounter any bug, please create a new [GitHub issue](https://github.com/brainbudt/openmohaa/issues) describing it.

### Multiplayer

- Almost fully stable
- All official game modes are supported, including those from Spearhead and Breakthrough:
  - Free-For-All
  - Team-Deathmatch
  - Round-based match
  - Objective match
  - Tug-of-War (Spearhead)
  - Liberation (Breakthrough)
- Popular mods like **Freeze-Tag** are supported
- Built-in bots for offline practice and for testing
  - 🔧 [Setting up bots](docs/markdown/02-running/01-running.md#Playing-with-bots)

You can host your own [OpenMoHAA server](docs/markdown/02-running/02-running-server.md#) or join others using OpenMoHAA.

## Screenshots

|                                                                                   |                                                                            |
|-----------------------------------------------------------------------------------|----------------------------------------------------------------------------|
| ![](docs/assets/images/v0.60.0-x86_64/mohdm1_1.png)                                      | ![](docs/assets/images/v0.60.0-x86_64/training_1.png)                               |
| ![](docs/assets/images/v0.60.0-x86_64/flughafen_1.png)                                   | ![](docs/assets/images/v0.60.0-x86_64/flughafen_2.png)                            |
| ![](docs/assets/images/v0.60.0-x86_64/mohdm2_1.png "Playing Freeze-Tag mode with bots")  | ![](docs/assets/images/v0.60.0-x86_64/training_3.png "Single-Player training")    |

*More screenshots [here](docs/assets/images)*

## Development & Compiling

- 💻 [Building from source](docs/markdown/04-coding/01-compiling.md)

## Third party librairies

The following third party tools and libraries are used by the project

- [Flex](https://github.com/westes/flex)
- [Bison](https://savannah.gnu.org/projects/bison/)
- [SDL](http://www.libsdl.org/)
- [OpenAL](https://www.openal.org/)
- [LibMAD](http://www.underbit.com/products/mad/)
- [cURL](https://curl.se/)
- [Libogg](https://github.com/gcp/libogg)
- [Libvorbis](https://xiph.org/vorbis/)
- [Libopus](https://opus-codec.org/)

## Resources

- 🔗 [GitHub Repository (this fork)](https://github.com/brainbudt/openmohaa)
- 📦 [Releases (this fork)](https://github.com/brainbudt/openmohaa/releases)
- ⬆️ [Upstream OpenMoHAA](https://github.com/openmoh/openmohaa)
- 🌐 [MOH-DB](https://www.moh-db.com/)
- 🕹️ [333networks](https://333networks.com/)
- 📂 [ModDB](https://www.moddb.com/games/medal-of-honor-allied-assault)
- 📂 [GameBanana](https://gamebanana.com/games/720)
- 💬 [Join upstream OpenMoHAA on Discord](https://discord.gg/NYtH58R)
