#![cfg(unix)]
use std::{path::PathBuf, process::Command};

// This executable sits beside the exact bundled SDL, just like the app.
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
    ]);
    if cfg!(target_os = "macos") {
        cc.args([
            "-I../../code/thirdparty/SDL2-2.32.8/include",
            "tests/plugin.c",
            "../../code/thirdparty/libs/macos/libSDL2-2.0.0.dylib",
        ]);
    } else {
        let flags = Command::new("pkg-config")
            .args(["--cflags", "--libs", "sdl2"])
            .output()
            .unwrap();
        assert!(flags.status.success());
        cc.arg("tests/plugin.c")
            .args(
                std::str::from_utf8(&flags.stdout)
                    .unwrap()
                    .split_whitespace(),
            )
            .arg("-ldl");
    }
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
