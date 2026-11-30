use std::{env, path::PathBuf};

fn main() {
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("macos")
        || env::var("CARGO_CFG_TARGET_ARCH").as_deref() != Ok("aarch64")
    {
        return;
    }
    println!("cargo:rerun-if-env-changed=SHERPA_ONNX_LIB_DIR");
    let dir = PathBuf::from(
        env::var_os("SHERPA_ONNX_LIB_DIR")
            .expect("Run scripts/fetch-sherpa-libs.sh and set SHERPA_ONNX_LIB_DIR"),
    )
    .canonicalize()
    .expect("Invalid SHERPA_ONNX_LIB_DIR");
    // Link args from sherpa-onnx-sys do not reach this executable or its tests.
    println!("cargo:rustc-link-arg=-Wl,-rpath,{}", dir.display());
    println!("cargo:rustc-link-arg=-Wl,-headerpad_max_install_names");
}
