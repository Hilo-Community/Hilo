fn main() {
    println!("cargo:rerun-if-changed=src/linux/landlock.c");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("linux") {
        return;
    }
    let output = std::path::PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR"))
        .join("hilo-landlock");
    let status = cc::Build::new()
        .get_compiler()
        .to_command()
        .args(["-std=c11", "-static", "-Wall", "-Wextra", "-Werror"])
        .arg("src/linux/landlock.c")
        .arg("-o")
        .arg(output)
        .status()
        .expect("start the target C compiler");
    assert!(status.success(), "build the static Landlock launcher");
}
