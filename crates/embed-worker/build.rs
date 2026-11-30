// This worker uses the SDK's ORT on CPU. Apple Silicon shares the dylib with
// the ASR worker. Other targets use static ORT, including Windows static MT.
use std::{env, path::PathBuf};
fn main() {
    println!("cargo:rerun-if-env-changed=SHERPA_ONNX_LIB_DIR");
    let dir=PathBuf::from(env::var_os("SHERPA_ONNX_LIB_DIR").expect("Run scripts/fetch-sherpa-libs.sh and set SHERPA_ONNX_LIB_DIR (also for the embedding worker)"));
    println!("cargo:rustc-link-search=native={}", dir.display());
    if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos")
        && env::var("CARGO_CFG_TARGET_ARCH").as_deref() == Ok("aarch64")
    {
        let dir = dir.canonicalize().expect("Invalid SHERPA_ONNX_LIB_DIR");
        println!("cargo:rustc-link-lib=dylib=onnxruntime");
        println!("cargo:rustc-link-arg=-Wl,-rpath,{}", dir.display());
        println!("cargo:rustc-link-arg=-Wl,-headerpad_max_install_names");
        return;
    }
    println!("cargo:rustc-link-lib=static=onnxruntime");
    match env::var("CARGO_CFG_TARGET_OS").as_deref() {
        Ok("linux") => {
            for lib in ["stdc++", "m", "pthread", "dl"] {
                println!("cargo:rustc-link-lib=dylib={lib}");
            }
        }
        Ok("macos") => {
            println!("cargo:rustc-link-lib=dylib=c++");
            println!("cargo:rustc-link-lib=framework=Foundation");
        }
        _ => {}
    }
}
