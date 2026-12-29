//! Search uses zvec, a shared library. Put it next to the program, and let the program
//! look for it there or, once installed, in `../lib`.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    #[cfg(feature = "search")]
    {
        if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("linux") {
            println!("cargo:rustc-link-arg=-Wl,-rpath,$ORIGIN");
            println!("cargo:rustc-link-arg=-Wl,-rpath,$ORIGIN/../lib");
        }
        let out = std::path::PathBuf::from(std::env::var("OUT_DIR").expect("set by cargo"));
        // target/<profile>/build/...
        let folder = out
            .ancestors()
            .find(|p| p.ends_with("build"))
            .and_then(|p| p.parent())
            .expect("cargo's folders");
        // The tests run from `deps`
        for folder in [folder.to_path_buf(), folder.join("deps")] {
            let copied = zvec_rust_build::copy_runtime_libs_to(&folder).expect("can't copy zvec");
            assert!(!copied.is_empty(), "the zvec library was not found");
        }
    }
}
