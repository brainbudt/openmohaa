use std::{env, path::PathBuf};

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

    if let Some(inc_dir) = sdl2_include_dir.as_ref() {
        shim.include(inc_dir);
        let nested = inc_dir.join("SDL2");
        if !inc_dir.join("SDL.h").exists() && nested.join("SDL.h").exists() {
            shim.include(nested);
        }
    } else if os == "linux" {
        let sdl = pkg_config::Config::new()
            .cargo_metadata(false)
            .atleast_version("2.0.6")
            .probe("sdl2")
            .expect("SDL2 development package");
        for include in sdl.include_paths {
            shim.include(include);
        }
    } else {
        shim.include(code.join("thirdparty/SDL2-2.32.8/include"));
    }
    shim.compile("sdl_window");
    // Keep SDL after the static shim for linkers using --as-needed.
    let libs = code.join("thirdparty/libs");
    match os.as_str() {
        "macos" => {
            let library = if let Some(dir) = sdl2_lib_dir.as_ref() {
                let versioned = dir.join("libSDL2-2.0.0.dylib");
                if versioned.exists() {
                    versioned
                } else {
                    dir.join("libSDL2.dylib")
                }
            } else {
                libs.join("macos/libSDL2-2.0.0.dylib")
            };
            if library.exists() {
                println!("cargo:rerun-if-changed={}", library.display());
                let dst = out.join("libSDL2-2.0.0.dylib");
                let _ = std::fs::remove_file(&dst);
                std::fs::copy(&library, &dst).unwrap();
                println!("cargo:rustc-link-arg={}", library.display());
            } else if let Some(dir) = sdl2_lib_dir.as_ref() {
                println!("cargo:rustc-link-search=native={}", dir.display());
                println!("cargo:rustc-link-lib=SDL2");
            } else {
                panic!("SDL2 library not found at {}", library.display());
            }
            println!("cargo:rustc-link-arg=-Wl,-rpath,@loader_path");
            println!(
                "cargo:rustc-cdylib-link-arg=-Wl,-install_name,@loader_path/renderer_wgpu.dylib"
            );
        }
        "windows" => {
            let dir = if let Some(dir) = sdl2_lib_dir.as_ref() {
                dir.clone()
            } else {
                let arch = env::var("CARGO_CFG_TARGET_ARCH").unwrap();
                match arch.as_str() {
                    "x86_64" => libs.join("win64"),
                    "x86" => libs.join("win32"),
                    "aarch64" => {
                        let arm64 = libs.join("winarm64");
                        if arm64.exists() {
                            arm64
                        } else {
                            panic!(
                                "No vendored Windows ARM64 SDL2 library found under {} (win64 contains x86_64 binaries). \
                                 Set SDL2_LIB_DIR (and SDL2_INCLUDE_DIR) to an ARM64 SDL2 installation.",
                                libs.display()
                            );
                        }
                    }
                    other => panic!(
                        "No vendored Windows SDL2 library for target architecture '{other}'. \
                         Set SDL2_LIB_DIR (and SDL2_INCLUDE_DIR) to your SDL2 installation."
                    ),
                }
            };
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
