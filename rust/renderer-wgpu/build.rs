use std::{
    env,
    path::{Path, PathBuf},
    process::Command,
};

fn strip_windows_verbatim(path: PathBuf) -> PathBuf {
    #[cfg(windows)]
    {
        if let Some(s) = path.to_str() {
            if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
                return PathBuf::from(format!(r"\\{rest}"));
            }
            if let Some(rest) = s.strip_prefix(r"\\?\") {
                return PathBuf::from(rest);
            }
        }
    }
    path
}

#[derive(Default)]
struct Sdl2Paths {
    include_dirs: Vec<PathBuf>,
    lib_dirs: Vec<PathBuf>,
}

fn push_unique(paths: &mut Vec<PathBuf>, path: PathBuf) {
    if !paths.contains(&path) {
        paths.push(path);
    }
}

fn add_include_dir(paths: &mut Vec<PathBuf>, dir: PathBuf) {
    let nested = dir.join("SDL2");
    if !dir.join("SDL.h").exists() && nested.join("SDL.h").exists() {
        push_unique(paths, nested);
    }
    push_unique(paths, dir);
}

fn find_macos_sdl2_dylib(dir: &Path) -> Option<PathBuf> {
    for name in ["libSDL2-2.0.0.dylib", "libSDL2.dylib"] {
        let candidate = dir.join(name);
        if candidate.exists() {
            return Some(candidate);
        }
    }
    None
}

fn parse_flag_paths(output: &str, flag: &str) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let mut tokens = output.split_whitespace();
    while let Some(tok) = tokens.next() {
        if tok == flag {
            if let Some(next) = tokens.next() {
                push_unique(&mut dirs, PathBuf::from(next));
            }
        } else if let Some(rest) = tok.strip_prefix(flag).filter(|s| !s.is_empty()) {
            push_unique(&mut dirs, PathBuf::from(rest));
        }
    }
    dirs
}

fn probe_command_sdl2(program: &str, args: &[&str]) -> Option<Sdl2Paths> {
    let out = Command::new(program).args(args).output().ok()?;
    if !out.status.success() {
        return None;
    }
    let text = std::str::from_utf8(&out.stdout).ok()?;
    let mut paths = Sdl2Paths::default();
    for dir in parse_flag_paths(text, "-I") {
        add_include_dir(&mut paths.include_dirs, dir);
    }
    for dir in parse_flag_paths(text, "-L") {
        push_unique(&mut paths.lib_dirs, dir);
    }
    if paths.include_dirs.is_empty() && paths.lib_dirs.is_empty() {
        None
    } else {
        Some(paths)
    }
}

fn probe_macos_sdl2() -> Sdl2Paths {
    println!("cargo:rerun-if-env-changed=PKG_CONFIG_PATH");
    let mut result = Sdl2Paths::default();

    // 1. Probe pkg-config (crate first, then CLI fallback for cross-target builds).
    if let Ok(sdl) = pkg_config::Config::new()
        .cargo_metadata(false)
        .atleast_version("2.0.6")
        .probe("sdl2")
    {
        for dir in sdl.include_paths {
            add_include_dir(&mut result.include_dirs, dir);
        }
        for dir in sdl.link_paths {
            push_unique(&mut result.lib_dirs, dir);
        }
    } else {
        for bin in [
            "pkg-config",
            "/opt/homebrew/bin/pkg-config",
            "/usr/local/bin/pkg-config",
        ] {
            if let Some(pc) = probe_command_sdl2(bin, &["--cflags", "--libs", "sdl2"]) {
                for dir in pc.include_dirs {
                    push_unique(&mut result.include_dirs, dir);
                }
                for dir in pc.lib_dirs {
                    push_unique(&mut result.lib_dirs, dir);
                }
                break;
            }
        }
    }

    // 2. Fall back to sdl2-config if headers or libraries are still missing.
    let mut has_header = result.include_dirs.iter().any(|d| d.join("SDL.h").exists());
    let mut has_dylib = result
        .lib_dirs
        .iter()
        .any(|d| find_macos_sdl2_dylib(d).is_some());
    if !has_header || !has_dylib {
        for bin in [
            "sdl2-config",
            "/opt/homebrew/bin/sdl2-config",
            "/usr/local/bin/sdl2-config",
        ] {
            if let Some(cfg) = probe_command_sdl2(bin, &["--cflags", "--libs"]) {
                if !has_header {
                    for dir in cfg.include_dirs {
                        push_unique(&mut result.include_dirs, dir);
                    }
                    has_header = result.include_dirs.iter().any(|d| d.join("SDL.h").exists());
                }
                if !has_dylib {
                    for dir in cfg.lib_dirs {
                        push_unique(&mut result.lib_dirs, dir);
                    }
                    has_dylib = result
                        .lib_dirs
                        .iter()
                        .any(|d| find_macos_sdl2_dylib(d).is_some());
                }
                if has_header && has_dylib {
                    break;
                }
            }
        }
    }

    // 3. Fall back to standard Homebrew prefixes on Apple Silicon and Intel macOS.
    if !has_header {
        for inc in ["/opt/homebrew/include/SDL2", "/usr/local/include/SDL2"] {
            let inc_path = PathBuf::from(inc);
            if inc_path.join("SDL.h").exists() {
                push_unique(&mut result.include_dirs, inc_path);
                break;
            }
        }
    }
    if !has_dylib {
        for lib in ["/opt/homebrew/lib", "/usr/local/lib"] {
            let lib_path = PathBuf::from(lib);
            if find_macos_sdl2_dylib(&lib_path).is_some() {
                push_unique(&mut result.lib_dirs, lib_path);
                break;
            }
        }
    }

    result
}

fn main() {
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let code = strip_windows_verbatim(PathBuf::from("../../code").canonicalize().unwrap());
    let os = env::var("CARGO_CFG_TARGET_OS").unwrap();
    let mut builder = bindgen::Builder::default()
        .header("csrc/interface.h")
        .clang_arg(format!("-I{}", code.display()))
        .clang_args(["-DREF_DLL=1", "-DUSE_RENDERER_DLOPEN"])
        .allowlist_type("ref(import|export)_t")
        .allowlist_var("ENTITYNUM_(WORLD|NONE)|MAX_SPRITES|RF_(SKYENTITY|SHADOW_PLANE|THIRD_PERSON|FIRST_PERSON|DEPTHHACK|LIGHTING_ORIGIN)")
        .opaque_type("dtiki_s|skel.*_s|lodControl_s|debugline_s|debugstring_s|shader_s")
        .generate_comments(false)
        .layout_tests(false)
        .derive_debug(false)
        .parse_callbacks(Box::new(bindgen::CargoCallbacks::new()));
    if os != "windows" {
        builder = builder.clang_arg("-D_LINUX=1");
    } else if env::var("CARGO_CFG_TARGET_ENV").as_deref() != Ok("msvc") {
        builder = builder.clang_arg("-Icsrc/mingw");
    }
    let bindings = builder.generate().expect("renderer ABI");
    bindings.write_to_file(out.join("interface.rs")).unwrap();
    let mut shim = cc::Build::new();
    shim.file("csrc/sdl_window.c")
        .file("csrc/tiki_bridge.c")
        .include(&code)
        .define("REF_DLL", "1")
        .define("USE_RENDERER_DLOPEN", None);
    if os != "windows" {
        shim.define("_LINUX", "1");
    } else if env::var("CARGO_CFG_TARGET_ENV").as_deref() != Ok("msvc") {
        shim.include("csrc/mingw");
    }
    for path in [
        "csrc/tiki_bridge.c",
        "csrc/tiki_bridge.h",
        "../../code/skeletor/skeletor.h",
        "../../code/tiki/tiki_mesh.h",
        "../../code/renderercommon/tr_skel_transform.h",
    ] {
        println!("cargo:rerun-if-changed={path}");
    }
    println!("cargo:rerun-if-env-changed=SDL2_INCLUDE_DIR");
    println!("cargo:rerun-if-env-changed=SDL2_LIB_DIR");
    let sdl2_include_dir = env::var_os("SDL2_INCLUDE_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    let sdl2_lib_dir = env::var_os("SDL2_LIB_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);

    let macos_probed = if os == "macos" && (sdl2_include_dir.is_none() || sdl2_lib_dir.is_none()) {
        Some(probe_macos_sdl2())
    } else {
        None
    };

    if let Some(inc_dir) = sdl2_include_dir.as_ref() {
        shim.include(inc_dir);
        let nested = inc_dir.join("SDL2");
        if !inc_dir.join("SDL.h").exists() && nested.join("SDL.h").exists() {
            shim.include(nested);
        }
    } else {
        match os.as_str() {
            "macos" => {
                let probed = macos_probed.as_ref().unwrap();
                if !probed.include_dirs.iter().any(|d| d.join("SDL.h").exists()) {
                    panic!(
                        "SDL2 headers not found on macOS. Install SDL2 (e.g. `brew install sdl2`) \
                         or set SDL2_INCLUDE_DIR and SDL2_LIB_DIR."
                    );
                }
                for dir in &probed.include_dirs {
                    shim.include(dir);
                }
            }
            "linux" => {
                let sdl = pkg_config::Config::new()
                    .cargo_metadata(false)
                    .atleast_version("2.0.6")
                    .probe("sdl2")
                    .expect("SDL2 development package");
                for include in sdl.include_paths {
                    shim.include(include);
                }
            }
            "windows" => {
                panic!(
                    "SDL2_INCLUDE_DIR must be set on Windows. \
                     Set SDL2_INCLUDE_DIR and SDL2_LIB_DIR to your SDL2 installation \
                     (or build via CMake with -DSDL2_DIR=...)."
                );
            }
            _ => panic!("unsupported renderer platform {os}"),
        }
    }
    shim.compile("sdl_window");
    // Keep SDL after the static shim for linkers using --as-needed.
    match os.as_str() {
        "macos" => {
            let candidate_dirs: Vec<PathBuf> = if let Some(dir) = sdl2_lib_dir.as_ref() {
                vec![dir.clone()]
            } else {
                macos_probed
                    .as_ref()
                    .map(|p| p.lib_dirs.clone())
                    .unwrap_or_default()
            };
            if let Some(library) = candidate_dirs
                .iter()
                .find_map(|dir| find_macos_sdl2_dylib(dir))
            {
                println!("cargo:rerun-if-changed={}", library.display());
                let dst = out.join("libSDL2-2.0.0.dylib");
                let _ = std::fs::remove_file(&dst);
                std::fs::copy(&library, &dst).unwrap();
                println!("cargo:rustc-link-arg={}", library.display());
                if let Some(parent) = library.parent() {
                    println!("cargo:rustc-link-arg-tests=-Wl,-rpath,{}", parent.display());
                }
            } else if !candidate_dirs.is_empty() {
                for dir in &candidate_dirs {
                    println!("cargo:rustc-link-search=native={}", dir.display());
                }
                println!("cargo:rustc-link-lib=SDL2");
                println!("cargo:rustc-link-arg-tests=-lSDL2");
            } else {
                panic!(
                    "SDL2 library not found on macOS. Install SDL2 (e.g. `brew install sdl2`) \
                     or set SDL2_INCLUDE_DIR and SDL2_LIB_DIR."
                );
            }
            println!("cargo:rustc-link-arg=-Wl,-rpath,@loader_path");
            println!(
                "cargo:rustc-cdylib-link-arg=-Wl,-install_name,@loader_path/renderer_wgpu.dylib"
            );
        }
        "windows" => {
            let dir = sdl2_lib_dir.as_ref().unwrap_or_else(|| {
                panic!(
                    "SDL2_LIB_DIR must be set on Windows. \
                     Set SDL2_INCLUDE_DIR and SDL2_LIB_DIR to your SDL2 installation \
                     (or build via CMake with -DSDL2_DIR=...)."
                )
            });
            println!("cargo:rustc-link-search=native={}", dir.display());
            println!("cargo:rustc-link-lib=SDL2");
        }
        "linux" => {
            if let Some(dir) = sdl2_lib_dir.as_ref() {
                println!("cargo:rustc-link-search=native={}", dir.display());
                println!("cargo:rustc-link-lib=SDL2");
            } else {
                pkg_config::probe_library("sdl2").expect("SDL2 development package");
            }
        }
        _ => panic!("unsupported renderer platform {os}"),
    }
    println!("cargo:rerun-if-changed=csrc/sdl_window.c");
}
