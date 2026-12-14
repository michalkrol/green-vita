use std::process::Command;

/// Compiles the build identity into the binary so the settings screen can show
/// exactly which version/commit was flashed:
///   APP_VERSION     = Cargo.toml version (env!("CARGO_PKG_VERSION"))
///   GIT_COMMIT      = short commit hash
///   BUILD_TIMESTAMP = UTC build time
///
/// The hash is normally supplied by scripts/docker-build.sh, because the build
/// runs inside the vitasdk container where git may not be installed.  When the
/// environment does not provide it we fall back to `git rev-parse` and to
/// `date -u` so a plain `cargo vita build` still reports something sensible.
fn main() {
    // Re-run when HEAD moves (commit/checkout) so we never bake in a stale hash.
    if std::path::Path::new(".git/HEAD").exists() {
        println!("cargo:rerun-if-changed=.git/HEAD");
    }
    println!("cargo:rerun-if-env-changed=GIT_SHA");
    println!("cargo:rerun-if-env-changed=BUILD_TIMESTAMP");

    let git_sha = non_empty_env("GIT_SHA").unwrap_or_else(|| {
        command_output("git", &["rev-parse", "--short", "HEAD"]).unwrap_or_else(|| "unknown".to_owned())
    });
    let build_timestamp = non_empty_env("BUILD_TIMESTAMP")
        .unwrap_or_else(|| command_output("date", &["-u", "+%Y-%m-%d %H:%M"]).unwrap_or_else(|| "unknown".to_owned()));

    println!("cargo:rustc-env=GIT_SHA={}", git_sha);
    println!("cargo:rustc-env=BUILD_TIMESTAMP={}", build_timestamp);

    // 0.5.19 (from 0.4.3): sceAvcdecSetLowDelayModeNongameapp lives in
    // SceVideodecLowDelayUser (NID 0x6354EEFF), not the SceVideodecUser
    // library the SDK stub imports from -- that stub resolves to NULL on
    // device and the call crashes. Assemble a correct import stub (as/ar).
    println!("cargo:rerun-if-changed=vita-stubs/SceVideodecLowDelayUser.S");
    let target = std::env::var("TARGET").unwrap_or_default();
    if target.contains("vita") {
        let vitasdk = std::path::PathBuf::from(
            std::env::var("VITASDK").expect("VITASDK env var is not set"),
        );
        let out_dir = std::path::PathBuf::from(std::env::var("OUT_DIR").unwrap());
        let manifest_dir = std::path::PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
        let stub_src = manifest_dir.join("vita-stubs/SceVideodecLowDelayUser.S");
        let obj = out_dir.join("SceVideodecLowDelayUser.o");
        let lib = out_dir.join("libSceVideodecLowDelay_stub.a");
        let status = Command::new(vitasdk.join("bin/arm-vita-eabi-as"))
            .arg("--defsym")
            .arg("GEN_WEAK_EXPORTS=0")
            .arg(&stub_src)
            .arg("-o")
            .arg(&obj)
            .status()
            .expect("failed to run arm-vita-eabi-as");
        assert!(status.success(), "arm-vita-eabi-as failed for low-delay stub");
        let status = Command::new(vitasdk.join("bin/arm-vita-eabi-ar"))
            .arg("crus")
            .arg(&lib)
            .arg(&obj)
            .status()
            .expect("failed to run arm-vita-eabi-ar");
        assert!(status.success(), "arm-vita-eabi-ar failed for low-delay stub");
        println!("cargo:rustc-link-search=native={}", out_dir.display());
        println!("cargo:rustc-link-lib=static=SceVideodecLowDelay_stub");
    }
}

fn non_empty_env(key: &str) -> Option<String> {
    std::env::var(key)
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

fn command_output(program: &str, args: &[&str]) -> Option<String> {
    Command::new(program)
        .args(args)
        .output()
        .ok()
        .filter(|output| output.status.success())
        .and_then(|output| String::from_utf8(output.stdout).ok())
        .map(|stdout| stdout.trim().to_owned())
        .filter(|value| !value.is_empty())
}
