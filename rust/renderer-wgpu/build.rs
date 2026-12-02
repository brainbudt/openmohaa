use std::{env, path::PathBuf};
fn main() {
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let code = PathBuf::from("../../code").canonicalize().unwrap();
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
    if os == "linux" {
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
            let library = libs.join("macos/libSDL2-2.0.0.dylib");
            println!("cargo:rerun-if-changed={}", library.display());
            std::fs::copy(&library, out.join("libSDL2-2.0.0.dylib")).unwrap();
            println!("cargo:rustc-link-arg={}", library.display());
            println!("cargo:rustc-link-arg=-Wl,-rpath,@loader_path");
            println!(
                "cargo:rustc-cdylib-link-arg=-Wl,-install_name,@loader_path/renderer_wgpu.dylib"
            );
        }
        "windows" => {
            let bits = env::var("CARGO_CFG_TARGET_POINTER_WIDTH").unwrap();
            println!(
                "cargo:rustc-link-search=native={}",
                libs.join(format!("win{bits}")).display()
            );
            println!("cargo:rustc-link-lib=SDL2");
        }
        "linux" => {
            pkg_config::probe_library("sdl2").expect("SDL2 development package");
        }
        _ => panic!("unsupported renderer platform {os}"),
    }
    println!("cargo:rerun-if-changed=csrc/sdl_window.c");
}
