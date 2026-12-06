#![cfg(unix)]
use std::{
    env,
    ffi::OsString,
    path::{Path, PathBuf},
    process::Command,
};

fn command_flags(program: &str, args: &[&str]) -> Option<Vec<String>> {
    let out = Command::new(program).args(args).output().ok()?;
    if !out.status.success() {
        return None;
    }
    let text = std::str::from_utf8(&out.stdout).ok()?;
    let flags: Vec<String> = text.split_whitespace().map(str::to_owned).collect();
    if flags.is_empty() { None } else { Some(flags) }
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

fn push_rpath(args: &mut Vec<OsString>, dir: &Path) {
    let mut rpath = OsString::from("-Wl,-rpath,");
    rpath.push(dir);
    args.push(rpath);
}

fn push_rpaths_from_flags(args: &mut Vec<OsString>, flags: &[String]) {
    let mut iter = flags.iter();
    while let Some(flag) = iter.next() {
        if flag == "-L" {
            if let Some(dir) = iter.next() {
                push_rpath(args, Path::new(dir));
            }
        } else if let Some(dir) = flag.strip_prefix("-L").filter(|s| !s.is_empty()) {
            push_rpath(args, Path::new(dir));
        }
    }
}

fn sdl2_compile_flags() -> Vec<OsString> {
    if let Some(inc_dir) = env::var_os("SDL2_INCLUDE_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
    {
        let mut args = vec![OsString::from("-I"), inc_dir.as_os_str().to_owned()];
        let nested = inc_dir.join("SDL2");
        if !inc_dir.join("SDL.h").exists() && nested.join("SDL.h").exists() {
            args.push(OsString::from("-I"));
            args.push(nested.into_os_string());
        }
        return args;
    }

    let pkg_bins: &[&str] = if cfg!(target_os = "macos") {
        &[
            "pkg-config",
            "/opt/homebrew/bin/pkg-config",
            "/usr/local/bin/pkg-config",
        ]
    } else {
        &["pkg-config"]
    };
    for bin in pkg_bins {
        if let Some(flags) = command_flags(bin, &["--cflags", "sdl2"]) {
            return flags.into_iter().map(OsString::from).collect();
        }
    }

    let cfg_bins: &[&str] = if cfg!(target_os = "macos") {
        &[
            "sdl2-config",
            "/opt/homebrew/bin/sdl2-config",
            "/usr/local/bin/sdl2-config",
        ]
    } else {
        &["sdl2-config"]
    };
    for bin in cfg_bins {
        if let Some(flags) = command_flags(bin, &["--cflags"]) {
            return flags.into_iter().map(OsString::from).collect();
        }
    }

    if cfg!(target_os = "macos") {
        for inc in ["/opt/homebrew/include/SDL2", "/usr/local/include/SDL2"] {
            let dir = PathBuf::from(inc);
            if dir.join("SDL.h").exists() {
                return vec![OsString::from("-I"), dir.into_os_string()];
            }
        }
    }

    panic!("SDL2 headers not found. Install SDL2 or set SDL2_INCLUDE_DIR and SDL2_LIB_DIR.");
}

fn sdl2_link_flags() -> Vec<OsString> {
    if let Some(lib_dir) = env::var_os("SDL2_LIB_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
    {
        let mut args = Vec::new();
        if cfg!(target_os = "macos") {
            if let Some(dylib) = find_macos_sdl2_dylib(&lib_dir) {
                args.push(dylib.into_os_string());
            } else {
                args.push(OsString::from("-L"));
                args.push(lib_dir.as_os_str().to_owned());
                args.push(OsString::from("-lSDL2"));
            }
            args.push(OsString::from("-Wl,-rpath,@loader_path"));
            push_rpath(&mut args, &lib_dir);
        } else {
            args.push(OsString::from("-L"));
            args.push(lib_dir.as_os_str().to_owned());
            push_rpath(&mut args, &lib_dir);
            args.push(OsString::from("-lSDL2"));
            args.push(OsString::from("-ldl"));
        }
        return args;
    }

    let pkg_bins: &[&str] = if cfg!(target_os = "macos") {
        &[
            "pkg-config",
            "/opt/homebrew/bin/pkg-config",
            "/usr/local/bin/pkg-config",
        ]
    } else {
        &["pkg-config"]
    };
    for bin in pkg_bins {
        if let Some(flags) = command_flags(bin, &["--libs", "sdl2"]) {
            let mut args: Vec<OsString> = flags.iter().map(OsString::from).collect();
            push_rpaths_from_flags(&mut args, &flags);
            if cfg!(target_os = "macos") {
                args.push(OsString::from("-Wl,-rpath,@loader_path"));
            } else {
                args.push(OsString::from("-ldl"));
            }
            return args;
        }
    }

    let cfg_bins: &[&str] = if cfg!(target_os = "macos") {
        &[
            "sdl2-config",
            "/opt/homebrew/bin/sdl2-config",
            "/usr/local/bin/sdl2-config",
        ]
    } else {
        &["sdl2-config"]
    };
    for bin in cfg_bins {
        if let Some(flags) = command_flags(bin, &["--libs"]) {
            let mut args: Vec<OsString> = flags.iter().map(OsString::from).collect();
            push_rpaths_from_flags(&mut args, &flags);
            if cfg!(target_os = "macos") {
                args.push(OsString::from("-Wl,-rpath,@loader_path"));
            } else {
                args.push(OsString::from("-ldl"));
            }
            return args;
        }
    }

    if cfg!(target_os = "macos") {
        for lib in ["/opt/homebrew/lib", "/usr/local/lib"] {
            let dir = PathBuf::from(lib);
            if let Some(dylib) = find_macos_sdl2_dylib(&dir) {
                let mut args = vec![
                    dylib.into_os_string(),
                    OsString::from("-Wl,-rpath,@loader_path"),
                ];
                push_rpath(&mut args, &dir);
                return args;
            }
        }
    }

    panic!("SDL2 library not found. Install SDL2 or set SDL2_INCLUDE_DIR and SDL2_LIB_DIR.");
}

// Compiles a C client harness against system/configured SDL2 and dlopens renderer_wgpu.
// Opt in to visible window creation with MOHAA_TEST_METAL=1.
#[test]
fn c_client_loads_renderer() {
    let out = PathBuf::from(env!("OUT_DIR"));
    let client = out.join("test-renderer-client");
    let mut cc = Command::new("cc");
    cc.args([
        "-std=gnu17",
        "-D_LINUX=1",
        "-DUSE_RENDERER_DLOPEN",
        "-I../../code",
    ])
    .args(sdl2_compile_flags())
    .arg("tests/plugin.c")
    .args(sdl2_link_flags());
    let compile = cc.arg("-o").arg(&client).output().unwrap();
    assert!(
        compile.status.success(),
        "{}",
        String::from_utf8_lossy(&compile.stderr)
    );
    // Cargo test can build only the libtest harness for a cdylib-only crate.
    // Build the actual library as well, including when an older dylib exists.
    let (profile, profile_dir) = if cfg!(debug_assertions) {
        ("dev", "debug")
    } else {
        ("release", "release")
    };
    let build = Command::new(env!("CARGO"))
        .args(["build", "--locked", "--lib", "--profile", profile])
        .status()
        .unwrap();
    assert!(build.success());
    let filename = format!(
        "{}renderer_wgpu{}",
        std::env::consts::DLL_PREFIX,
        std::env::consts::DLL_SUFFIX
    );
    let plugin = out
        .ancestors()
        .find(|dir| dir.file_name().is_some_and(|name| name == profile_dir))
        .map(|dir| dir.join(&filename))
        .filter(|path| path.is_file())
        .unwrap_or_else(|| std::env::current_exe().unwrap().with_file_name(&filename));
    let mut run = Command::new(client);
    run.arg(plugin);
    if std::env::var("MOHAA_TEST_METAL").as_deref() == Ok("1") {
        run.arg("--metal");
    }
    assert!(run.status().unwrap().success());
}
