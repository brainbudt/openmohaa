# Compiling

OpenMoHAA supports any architecture, thanks to the CMake build system and cross-platform code/libraries. While the most common little-Endian architectures (arm, aarch64, x86, x86_64, ppc64le) have been tested and confirmed to work, big-Endian architectures should be supported as well; however, they remain untested.

The following tools are required for all platforms:
- CMake >= 3.25
- Flex (>= 2.6.4) and Bison (>= 3.5.1)
- A C++11 compiler
- [SDL2](https://github.com/libsdl-org/SDL/tree/SDL2)
- [OpenAL SDK](https://github.com/kcat/openal-soft)

The default build also requires a stable **Rust 1.93+** toolchain (MSRV, Rust 2024 edition) with Cargo. Install it with [rustup](https://rustup.rs/) and make sure `rustc` and `cargo` are on your PATH when configuring CMake. To build the C/C++ core alone, configure with `-DUSE_RUST_CORE=OFF`.

Install the Rust standard library for the target before configuring a cross-build. For example, use `rustup target add i686-unknown-linux-gnu` for 32-bit x86 Linux or `rustup target add i686-pc-windows-msvc` for Win32 with MSVC. A universal macOS build requires `rustup target add aarch64-apple-darwin x86_64-apple-darwin`. For a custom toolchain, set `-DMOHAA_RUST_TARGET=<triple>` to the target matching the C compiler and ABI.

The following tools may be useful:
- [cURL](https://github.com/curl/curl)

The installation directory can be set to the MOHAA directory with `-DCMAKE_INSTALL_PREFIX=/path/to/mohaa`.

Compiling debug binaries will result in a `-dbg` suffix appended to the name of the binaries to avoid mixing debug/release code.

> [!NOTE]
> OpenMoHAA is loosely coupled to libcurl, meaning the library is not required for the game to work normally. Currently it only checks for update, it can be used for more features.

## Compiling for Linux

These are the tools required on Linux :
- Clang >= 7.0.1 or GCC >= 9.4.0
- libsdl2-dev
- libopenal-dev
- libcurl4-openssl-dev

**clang-7** and **gcc-9** are the minimum required versions. These are EOLs, the project is built using currently maintained compiler versions, which are recommended.

1 line install command with clang:
```sh
sudo apt-get install -y cmake ninja-build clang lld flex bison libsdl2-dev libopenal-dev libcurl4-openssl-dev
```

Example with **CMake** and **ninja-build** installed:
```sh
mkdir .cmake && cd .cmake
cmake ../
cmake --build .
cmake --install .
```

Usually binaries get installed inside the `/usr/local/lib/openmohaa` directory.

Other compilers can be specified by appending `-DCMAKE_C_COMPILER=/path/to/compiler -DCMAKE_CXX_COMPILER=path/to/compiler` to the CMake command-line.

## Compiling for Windows

Visual Studio (2019-2026) is generally preferred.

- Get Flex/Bison: https://github.com/lexxmark/winflexbison/releases/latest
- Get OpenAL: https://github.com/kcat/openal-soft/releases/latest rename `soft_oal.dll` to `OpenAL64.dll` on 64-bit and `OpenAL32.dll` on 32-bit
- Get cURL: https://github.com/curl/curl

Optionally, The cURL library can be compiled with the following CMake commands:
```
cmake -DCMAKE_INSTALL_PREFIX="C:\source\openmohaa\thirdparty\curl\build\install" -DCURL_USE_LIBPSL=OFF -DCURL_USE_SCHANNEL=ON -B build
cmake --build build --config Release
cmake --install build --config Release
```

Append `-DFLEX_EXECUTABLE=...\win_flex.exe -DBISON_EXECUTABLE=...\win_bison.exe -DOPENAL_INCLUDE_DIR="path/to/oal/include" -DOPENAL_LIBRARY="path/to/oal"` to the CMake command-line to compile the project.

Example after cloning the repository:
```sh
mkdir .cmake && cd .cmake
cmake -DFLEX_EXECUTABLE=path/to/win_flex.exe -DBISON_EXECUTABLE=path/to/win_bison.exe -DOPENAL_INCLUDE_DIR="path/to/oal/include" -DOPENAL_LIBRARY="path/to/oal" ../
cmake --build .
cmake --install .
```

Usually binaries get installed inside the `Program Files (x86)` folder.

afterwards you can can append `-DCURL_ROOT=path\to\curl\install` to specify the install path to cURL.

## Tweaking the build

- `-DBUILD_CLIENT=0` Build without the client program. This will only build the dedicated server binaries alongside the game & cgame modules.
- `-DUSE_RUST_CORE=OFF` Build the C/C++ core without the Rust `mohaa-ffi` acceleration crates.
- `-DBUILD_RENDERER_WGPU=ON` Build and install/bundle the native `renderer_wgpu` plugin alongside the client (requires `-DUSE_RENDERER_DLOPEN=ON`, which is enabled by default).
- `-DCMAKE_LIB_SUFFIX=suffix` Default suffix to use for the default `lib` directory. For example `-DCMAKE_LIB_SUFFIX=64`.

For other options, check `CMakeLists.txt` file at the root of the project.

## Building the `wgpu` Renderer (`renderer_wgpu`)

The native `wgpu` renderer plugin (`rust/renderer-wgpu`) targets **Metal** on macOS, **Vulkan** on Linux, and **DirectX 12** on Windows. It requires **Rust 1.93+** (MSRV, edition 2024) and dynamic renderer loading (`-DUSE_RENDERER_DLOPEN=ON`).

### Integrated CMake Build (Recommended)

Configure OpenMoHAA with `-DBUILD_RENDERER_WGPU=ON` (and `-DUSE_RENDERER_DLOPEN=ON`, enabled by default). CMake invokes Cargo via `cmake/renderer_wgpu.cmake`, builds universal binaries on macOS when multiple `CMAKE_OSX_ARCHITECTURES` are set, and places `renderer_wgpu` next to `openmohaa` (or inside `openmohaa.app/Contents/MacOS/` on macOS):

```sh
cmake -S . -B build -G Ninja \
  -DCMAKE_BUILD_TYPE=Release \
  -DUSE_RUST_CORE=ON \
  -DUSE_RENDERER_DLOPEN=ON \
  -DBUILD_RENDERER_WGPU=ON
cmake --build build
```

#### Custom SDL2 and Windows ARM64

By default, `rust/renderer-wgpu/build.rs` locates SDL2 via `pkg-config` (`sdl2`) on Linux and uses the vendored SDL2 headers/libraries (`code/thirdparty/SDL2-*` and `code/thirdparty/libs/`) on macOS and Windows x86/x64.

When using a custom SDL2 installation or building for **Windows ARM64**, set these environment variables so `build.rs` finds the target SDL2 headers and import library:
- `SDL2_INCLUDE_DIR`: Directory containing `SDL.h`
- `SDL2_LIB_DIR`: Directory containing the target `SDL2` library (e.g. `SDL2.lib`)

### Standalone Cargo Development Workflow

When iterating directly on `rust/renderer-wgpu` without re-running CMake, you can build, test, and lint the plugin crate directly with Cargo:

```sh
cd rust/renderer-wgpu
cargo build --release --locked
cargo test --lib --locked
cargo clippy --all-targets --locked -- -D warnings
```

To test a standalone Cargo build with an existing `openmohaa` client binary, copy the built library next to `openmohaa` (or inside `openmohaa.app/Contents/MacOS/` on macOS):
- **macOS:** `target/release/librenderer_wgpu.dylib` → `renderer_wgpu.dylib`
- **Linux:** `target/release/librenderer_wgpu.so` → `renderer_wgpu.so`
- **Windows:** `target/release/renderer_wgpu.dll` → `renderer_wgpu.dll`

When built with `USE_RENDERER_DLOPEN=ON`, `openmohaa` defaults to `cl_renderer wgpu` on all platforms (automatically falling back to `opengl1` for the session if `renderer_wgpu` is absent or fails to load). Pass `+set cl_renderer opengl1` to force OpenGL 1; see [wgpu Renderer Configuration](../03-configuration/01-configuration.md#wgpu-renderer-configuration) for quality and experimental raytracing cvars.
