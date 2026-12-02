# File layout

| Path                         | Description                                                                                                                |
|------------------------------|----------------------------------------------------------------------------------------------------------------------------|
| `cmake/`                     | CMake build modules, platform definitions, and deployment rules                                                            |
| `cmake/rust.cmake`           | Cargo/CMake integration for the Rust core (`mohaa-ffi`) static library and cross-target resolution                         |
| `cmake/renderer_wgpu.cmake`  | Integrated Cargo build, universal macOS bundling, and installation rules for the `renderer_wgpu` plugin                    |
| `code/`                      | OpenMoHAA C/C++ source code                                                                                                |
| `code/Launcher`              | Game launcher wrappers for Allied Assault, Spearhead, and Breakthrough                                                     |
| `code/cgame`                 | Client game code                                                                                                           |
| `code/client`                | Client (network, snapshots, audio, input, UI integration)                                                                  |
| `code/corepp`                | Core C++ runtime (`Listener`/Event system, containers, `const_str`)                                                        |
| `code/fgame`                 | Server game code (gameplay logic, entities, AI, navigation)                                                                |
| `code/gamespy`               | Gamespy SDK                                                                                                                |
| `code/null`                  | Null redirector (used by the OpenMoHAA Dedicated Server)                                                                   |
| `code/parser`                | Flex/Bison parser                                                                                                          |
| `code/qcommon`               | Global shared subsystems (math, filesystem, collision, networking, memory)                                                 |
| `code/renderercommon`        | Shared OpenGL renderer utilities (image decoding, skeletal transform helpers)                                              |
| `code/renderergl1`           | Legacy OpenGL 1 renderer (`renderer_opengl1`)                                                                              |
| `code/renderergl2`           | Modern OpenGL 2 shader renderer (`renderer_opengl2`)                                                                       |
| `code/script`                | Morpheus script compiler and VM                                                                                            |
| `code/sdl`                   | SDL2 windowing, input, and OpenGL context backend                                                                          |
| `code/server`                | Server code (networking, snapshots, client handling)                                                                       |
| `code/skeletor`              | Skeleton model and animation engine                                                                                        |
| `code/sys`                   | Main application entry points and platform-specific code (Windows, Unix/Linux, macOS)                                      |
| `code/thirdparty`            | Vendored third-party libraries (SDL2, zlib, jpeg, ogg/vorbis/opus, libmad, Recast, etc.)                                   |
| `code/tiki`                  | Complete TIKI model/definition engine                                                                                      |
| `code/uilib`                 | UI library (Ubertools widgets)                                                                                             |
| `container/`                 | Dockerfiles for development and dedicated server container images                                                          |
| `docs/`                      | Markdown user/developer guides and Doxygen configuration                                                                   |
| `misc/`                      | Project assets, icons, platform setup files, and helper scripts                                                            |
| `misc/tests/`                | Verification and benchmark harnesses (`compare_renderers.py`, `measure_hit_latency.py`, `run_ffi_engine_checks.py`, `bench_*.py`) |
| `rust/`                      | Rust workspace and native GPU renderer                                                                                     |
| `rust/crates/mohaa-*`        | Core Rust crates (`mohaa-pak`, `mohaa-lz77`, `mohaa-huff`, `mohaa-cm`, `mohaa-skeletor`, `mohaa-net`, `mohaa-render`, `mohaa-sim`, `mohaa-audio`, `mohaa-ffi`) |
| `rust/include/`              | C/C++ FFI header files bridging `mohaa-ffi` into the C/C++ engine                                                          |
| `rust/renderer-wgpu/`        | Native `wgpu` + WGSL renderer plugin (`renderer_wgpu`) targeting Metal (macOS), Vulkan (Linux), and DirectX 12 (Windows)   |
