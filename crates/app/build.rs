use std::{env, fs, path::PathBuf};

fn main() {
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    println!("cargo:rerun-if-changed=../../assets/astra.rc");
    println!("cargo:rerun-if-changed=../../assets/astra.ico");
    println!("cargo:rerun-if-changed=astra.manifest");
    println!("cargo:rerun-if-changed=Cargo.toml");

    let app_dir = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("Cargo package path"));
    let assets_dir = app_dir.join("../../assets");
    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("Cargo build output path"));
    let [major, minor, patch] = [
        env!("CARGO_PKG_VERSION_MAJOR"),
        env!("CARGO_PKG_VERSION_MINOR"),
        env!("CARGO_PKG_VERSION_PATCH"),
    ]
    .map(|part| {
        part.parse::<u16>()
            .expect("Astra version components must fit Windows version fields")
    });
    let version = env!("CARGO_PKG_VERSION");
    let version_header = format!(
        "#define ASTRA_VERSION_NUMBERS {major},{minor},{patch},0\n\
         #define ASTRA_VERSION_STRING \"{version}\\0\"\n"
    );
    fs::write(out_dir.join("astra-version.h"), version_header)
        .expect("could not write the Astra Windows version resource header");

    let resources = assets_dir.join("astra.rc");
    embed_resource::compile_for(
        resources,
        ["astra"],
        embed_resource::ParamsIncludeDirs([app_dir, assets_dir, out_dir]),
    )
    .manifest_required()
    .expect("could not embed the Astra Windows resources");

    if env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        println!("cargo:rustc-link-arg-bin=astra=/MANIFEST:NO");
    }
}
