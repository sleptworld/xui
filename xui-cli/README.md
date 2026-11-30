# cargo-xui

`cargo-xui` reads `xui.toml` next to an application's `Cargo.toml`, builds its arbitrary binary
assets, and then invokes Cargo.

```toml
[assets]
source = "assets"
bundle = "embedded" # or "external"
dev_directory = true
output = "assets.xpak"

[[assets.rules]]
glob = "**/*.{png,jpg,ogg,mp4,zip}"
compression = "none"
alignment = 16

[[assets.rules]]
glob = "**/*"
compression = "zstd"
alignment = 1
```

Invoke `xui_core::include_assets!();` once at the application crate root, then use
`xui_assets::refs` and `xui_assets::manager()`.

```sh
cargo install --path xui-cli
cargo xui run
cargo xui build --release
cargo xui check
cargo xui test
cargo xui assets verify
```

## macOS application bundles

`cargo xui bundle` uses the cargo-packager Rust library (no separate installation)
to build a release executable and package it as a relocatable `.app`. Currently
only macOS hosts and macOS targets are supported; Windows/Linux packaging and DMG
creation are not exposed by this command.

Manage application packaging in `xui.toml`, alongside `[assets]`:

`[bundle]` describes the application package; `[assets].bundle` independently
chooses whether its `.xpak` archive is embedded or external.

```toml
[bundle]
product-name = "My App"
identifier = "com.example.my-app"
# icons = ["icons/app.icns"]
# resources = [{ src = "data/manual.pdf", target = "manual.pdf" }]

# [bundle.macos]
# minimum-system-version = "12.0"
# signing-identity = "Developer ID Application: ..."
```

```sh
cargo install --path xui-cli --locked # reinstall after changing this checkout
cargo xui bundle -p xui-example-app
cargo xui bundle -p xui-example-app --debug
cargo xui bundle --bin my-app --profile distribution --features skia
```

The output is `<Cargo profile directory>/bundle/<package>/<product-name>.app`.
`--manifest-path`, `-p`, `--bin`, `--target`, `--target-dir`, feature flags,
`--offline`, and `--locked` are supported. The binary is selected from `--bin`,
`package.default-run`, or the package's only binary. Its actual path comes from
Cargo's build messages, including when Cargo configuration changes the target
or output directory. `--debug` selects the dev profile; release is the default.

Embedded assets stay in the executable. External `.xpak` files are automatically
included in `Contents/Resources` and found there by the runtime. Both build
profiles disable source-directory and build-directory asset fallbacks, so moving
the `.app` works without the original checkout. Explicit runtime overrides
`XUI_ASSETS_DIR` / `XUI_ASSETS_PAK` remain available.

Configuration uses cargo-packager's
[Config fields](https://docs.rs/cargo-packager/0.11.8/cargo_packager/config/struct.Config.html)
in `[bundle]`; relative resource, icon and plist paths resolve
from the directory containing `xui.toml`. Name/version and descriptive fields
inherit Cargo metadata when omitted; `identifier` is required. XUI owns the
binary, binary directory, output directory, target and format fields. Packaging
hooks are rejected because XUI owns the build. Standalone `Packager.toml` and
`packager.json` files and `Cargo.toml` packaging metadata are not read. Signing options are passed to cargo-packager;
without a signing identity this command produces a local test bundle, not a
notarized distribution.
