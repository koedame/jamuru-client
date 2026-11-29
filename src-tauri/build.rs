#[path = "release_server_url.rs"]
mod release_server_url;

fn main() {
    check_release_server_url();
    embed_test_manifest();
    tauri_build::build()
}

/// On Windows the app's executable carries a manifest that asks for Common
/// Controls v6 (tauri_build embeds it for the binary only). The unit test
/// executables link the same libraries but get no manifest, so they load the
/// old comctl32 and die at startup with STATUS_ENTRYPOINT_NOT_FOUND
/// (`TaskDialogIndirect` is missing there). Give the test executables the same
/// dependency.
fn embed_test_manifest() {
    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let target_env = std::env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    if target_os != "windows" || target_env != "msvc" {
        return;
    }
    let out_dir = std::path::PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR"));
    let manifest = out_dir.join("test.manifest");
    std::fs::write(
        &manifest,
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <dependency>
    <dependentAssembly>
      <assemblyIdentity type="win32" name="Microsoft.Windows.Common-Controls" version="6.0.0.0" processorArchitecture="*" publicKeyToken="6595b64144ccf1df" language="*"/>
    </dependentAssembly>
  </dependency>
</assembly>
"#,
    )
    .expect("write the test manifest");
    println!("cargo:rustc-link-arg-tests=/MANIFEST:EMBED");
    println!("cargo:rustc-link-arg-tests=/MANIFESTINPUT:{}", manifest.display());
}

/// A release build asks the jamuru server given in `JAMJAM_SERVER_URL`
/// (`jamjam::config::RELEASE_SERVER_URL`) where its signaling server is.
/// Without it, or with one users could not reach, the build fails here rather
/// than shipping an app that cannot connect. The URL itself is not printed:
/// release logs are public.
fn check_release_server_url() {
    println!("cargo:rerun-if-env-changed=JAMJAM_SERVER_URL");
    println!("cargo:rerun-if-changed=release_server_url.rs");
    if std::env::var("PROFILE").as_deref() != Ok("release") {
        return;
    }
    let url = std::env::var("JAMJAM_SERVER_URL").unwrap_or_default();
    if let Some(problem) = release_server_url::release_server_url_problem(&url) {
        panic!("{}", problem);
    }
}
