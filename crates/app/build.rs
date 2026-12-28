use std::{env, path::PathBuf};

fn main() {
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    println!("cargo:rerun-if-changed=../../assets/astra.rc");
    println!("cargo:rerun-if-changed=../../assets/astra.ico");
    println!("cargo:rerun-if-changed=astra.manifest");

    let app_dir = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("Cargo package path"));
    let assets_dir = app_dir.join("../../assets");
    let resources = assets_dir.join("astra.rc");
    embed_resource::compile_for(
        resources,
        ["astra"],
        embed_resource::ParamsIncludeDirs([app_dir, assets_dir]),
    )
    .manifest_required()
    .expect("could not embed the Astra Windows resources");

    if env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        println!("cargo:rustc-link-arg-bin=astra=/MANIFEST:NO");
    }
}
