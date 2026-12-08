use std::env;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=vigem");
    println!("cargo:rerun-if-changed=compat");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let mut build = cc::Build::new();
    build
        .cpp(true)
        .file("vigem/src/ViGEmClient.cpp")
        // mingw's SDK headers are lower case, ViGEmClient includes <Windows.h> and <SetupAPI.h>.
        .include("compat")
        .include("vigem/include")
        .include("vigem/src")
        .warnings(false)
        .flag_if_supported("-Wno-unknown-pragmas");

    // rustc puts -static after -lstdc++ and ld reads it positionally, so libstdc++.a is linked by path.
    let static_stdcxx = static_libstdcxx(&build);
    if static_stdcxx.is_some() {
        build.cpp_link_stdlib(None);
    }
    build.compile("vigemclient");

    if let Some(dir) = static_stdcxx {
        println!("cargo:rustc-link-search=native={}", dir.display());
        println!("cargo:rustc-link-lib=static=stdc++");
    }
    println!("cargo:rustc-link-lib=setupapi");
}

fn static_libstdcxx(build: &cc::Build) -> Option<PathBuf> {
    let compiler = build.get_compiler();
    let out = Command::new(compiler.path())
        .arg("-print-file-name=libstdc++.a")
        .output()
        .ok()?;
    let lib = PathBuf::from(String::from_utf8(out.stdout).ok()?.trim());
    if lib.is_absolute() && lib.exists() {
        lib.parent().map(PathBuf::from)
    } else {
        None
    }
}
