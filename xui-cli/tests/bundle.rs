//! Real macOS packaging, including relocation and absence of development fallbacks.
#![cfg(target_os = "macos")]

use std::{fs, path::Path, process::Command};

#[test]
fn bundles_embedded_and_external_assets_without_source_tree_fallbacks() {
    let temp = tempfile::tempdir().unwrap();
    let project = temp.path().join("project");
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    fs::create_dir_all(project.join("src/bin")).unwrap();
    fs::create_dir_all(project.join("assets")).unwrap();
    fs::write(
        project.join("Cargo.toml"),
        format!(
            r#"
[package]
name = "xui-bundle-smoke"
version = "0.2.3"
edition = "2024"
default-run = "xui-bundle-smoke"
[dependencies]
xui-core = {{ path = {:?} }}
[build-dependencies]
xui-build = {{ path = {:?} }}
"#,
            workspace.join("crates/xui-core"),
            workspace.join("crates/xui-build")
        ),
    )
    .unwrap();
    fs::write(
        project.join("build.rs"),
        "fn main() { xui_build::assets(); }",
    )
    .unwrap();
    fs::write(
        project.join("src/main.rs"),
        r#"
xui_core::include_assets!();
fn main() {
    let manager = xui_assets::manager().unwrap();
    let data = manager.load(xui_assets::refs::MESSAGE_TXT).unwrap().unwrap();
    assert_eq!(&*data.bytes, b"bundled asset");
}
"#,
    )
    .unwrap();
    fs::write(
        project.join("src/bin/other.rs"),
        "fn main() { panic!(\"wrong binary\"); }",
    )
    .unwrap();
    fs::write(project.join("extra.txt"), "extra resource").unwrap();
    fs::copy(workspace.join("Cargo.lock"), project.join("Cargo.lock")).unwrap();
    let target = workspace.join("target/bundle-tests");
    for (mode, build_script) in [("embedded", true), ("external", true), ("external", false)] {
        if !build_script {
            fs::remove_file(project.join("build.rs")).unwrap();
            let manifest = fs::read_to_string(project.join("Cargo.toml")).unwrap();
            fs::write(
                project.join("Cargo.toml"),
                manifest.split("[build-dependencies]").next().unwrap(),
            )
            .unwrap();
        }
        fs::write(project.join("assets/message.txt"), "bundled asset").unwrap();
        fs::write(
            project.join("xui.toml"),
            format!(
                r#"[assets]
bundle = "{mode}"

[bundle]
product-name = "Bundle Smoke"
identifier = "dev.xui.bundle-smoke"
resources = [{{ src = "extra.txt", target = "extra.txt" }}]
"#
            ),
        )
        .unwrap();
        let status = Command::new(env!("CARGO_BIN_EXE_cargo-xui"))
            .current_dir(&project)
            .args(["bundle", "--debug", "--offline", "--target-dir"])
            .arg(&target)
            .status()
            .unwrap();
        assert!(status.success(), "{mode} bundle failed");
        let app = temp
            .path()
            .join(format!("Relocated {mode}-{build_script}.app"));
        fs::rename(
            target.join("debug/bundle/xui-bundle-smoke/Bundle Smoke.app"),
            &app,
        )
        .unwrap();
        let contents = app.join("Contents");
        let plist = fs::read_to_string(contents.join("Info.plist")).unwrap();
        assert!(
            plist.contains("dev.xui.bundle-smoke") && plist.contains("0.2.3"),
            "{plist}"
        );
        assert_eq!(
            fs::read_to_string(contents.join("Resources/extra.txt")).unwrap(),
            "extra resource"
        );
        // A debug overlay would read this changed source instead of the packaged asset.
        fs::write(
            project.join("assets/message.txt"),
            "must not mount development assets",
        )
        .unwrap();
        let executable = contents.join("MacOS/xui-bundle-smoke");
        let run = || {
            Command::new(&executable)
                .current_dir(temp.path())
                .env_remove("XUI_ASSETS_DIR")
                .env_remove("XUI_ASSETS_PAK")
                .output()
                .unwrap()
        };
        let output = run();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        if mode == "external" {
            // A missing shipped pak must not silently load the build machine's copy.
            fs::remove_file(contents.join("Resources/assets.xpak")).unwrap();
            assert!(
                !run().status.success(),
                "external pak fell back to the source tree"
            );
        }
    }
}
