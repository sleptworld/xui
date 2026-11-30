//! Build first, then give cargo-packager the exact executable Cargo produced.
use super::*;

#[derive(Debug, Args)]
pub(super) struct BundleArgs {
    #[command(flatten)]
    project: ProjectArgs,
    /// Binary to package (otherwise Cargo's default-run or the only binary).
    #[arg(long)]
    bin: Option<String>,
    /// Build with the dev profile instead of release.
    #[arg(long, conflicts_with = "profile")]
    debug: bool,
    /// Cargo profile to build.
    #[arg(long)]
    profile: Option<String>,
    /// macOS target triple to build for.
    #[arg(long)]
    target: Option<String>,
    /// Directory for Cargo build artifacts.
    #[arg(long)]
    target_dir: Option<PathBuf>,
    #[command(flatten)]
    features: clap_cargo::Features,
    /// Build without accessing the network.
    #[arg(long)]
    offline: bool,
    /// Require an unchanged Cargo.lock.
    #[arg(long)]
    locked: bool,
    #[command(flatten)]
    pub(super) output: Output,
}

#[cfg(not(target_os = "macos"))]
pub(super) fn run(_args: BundleArgs) -> Result<(), CliError> {
    Err(anyhow::anyhow!("cargo xui bundle currently supports macOS hosts only").into())
}

#[cfg(target_os = "macos")]
pub(super) fn run(args: BundleArgs) -> Result<(), CliError> {
    use cargo_metadata::Message;
    use cargo_packager::config::{Binary, Resource};
    use std::io::BufReader;
    use std::process::Stdio;

    let project = resolve_project(
        args.project.manifest_path.as_deref(),
        &args.project.package.iter().cloned().collect::<Vec<_>>(),
        false,
    )?
    .into_package()?;
    let metadata = cargo_metadata(&project.manifest)?;
    let package = metadata
        .packages
        .iter()
        .find(|p| p.name.as_str() == project.name)
        .context("selected package missing from cargo metadata")?;
    let bin = select_binary(package, args.bin.as_deref())?;
    let mut config = package_config(package, &project.dir)?;
    let target = args
        .target
        .clone()
        .or_else(|| env::var("CARGO_BUILD_TARGET").ok());
    if let Some(target) = &target {
        validate_target(target)?;
    }
    let profile = args
        .profile
        .as_deref()
        .unwrap_or(if args.debug { "dev" } else { "release" });
    let options = CargoOptions {
        profile: Some(profile.to_owned()),
        target_dir: args.target_dir.clone(),
        quiet: args.output.quiet,
        ..Default::default()
    };
    let prepared = prepare(&project, &options)?;
    let mut cargo = ProcessCommand::new(cargo_executable());
    cargo
        .args(["build", "--manifest-path"])
        .arg(&project.manifest)
        .args([
            "--package",
            &project.name,
            "--bin",
            &bin,
            "--profile",
            profile,
            "--message-format=json-render-diagnostics",
        ])
        .env("XUI_BUNDLE", "1")
        .env_remove(DIR_ENV)
        .env_remove(PAK_ENV)
        .stdout(Stdio::piped());
    if let Some(bootstrap) = &prepared.bootstrap {
        cargo.env(BOOTSTRAP_ENV, bootstrap);
    }
    if let Some(target) = &target {
        cargo.args(["--target", target]);
    }
    if let Some(dir) = &args.target_dir {
        cargo.arg("--target-dir").arg(dir);
    }
    if args.features.all_features {
        cargo.arg("--all-features");
    }
    if args.features.no_default_features {
        cargo.arg("--no-default-features");
    }
    if !args.features.features.is_empty() {
        cargo
            .arg("--features")
            .arg(args.features.features.join(","));
    }
    if args.offline {
        cargo.arg("--offline");
    }
    if args.locked {
        cargo.arg("--locked");
    }
    if args.output.quiet {
        cargo.arg("--quiet");
    }
    if let Some(color) = args.output.color {
        cargo.args(["--color", color.as_str()]);
    }
    let mut child = cargo.spawn().context("could not run cargo build")?;
    let mut executable = None;
    let mut parse_error = None;
    for message in Message::parse_stream(BufReader::new(child.stdout.take().unwrap())) {
        match message {
            Ok(Message::CompilerArtifact(artifact))
                if artifact.package_id == package.id
                    && artifact.target.name == bin
                    && artifact.target.is_bin() =>
            {
                if let Some(path) = artifact.executable {
                    executable = Some(path.into_std_path_buf());
                }
            }
            Ok(Message::CompilerMessage(message)) => {
                if let Some(rendered) = message.message.rendered {
                    eprint!("{rendered}");
                }
            }
            Ok(Message::TextLine(line)) => eprintln!("{line}"),
            Err(error) => {
                parse_error = Some(error);
            }
            _ => {}
        }
    }
    let status = child.wait().context("waiting for cargo build")?;
    if !status.success() {
        return Err(CliError::CargoFailed(status));
    }
    if let Some(error) = parse_error {
        return Err(anyhow::Error::new(error).into());
    }
    let executable = executable.context("Cargo did not report the selected executable")?;
    let binary_dir = executable.parent().context("executable has no parent")?;
    // Also honor build.target in .cargo/config.toml, without guessing the output path.
    let target_root = target_directory(&project, &options)?
        .canonicalize()
        .context("resolving Cargo target directory")?;
    let parent = binary_dir
        .parent()
        .context("profile directory has no parent")?
        .canonicalize()
        .context("resolving profile directory")?;
    let inferred_target = (parent != target_root)
        .then(|| parent.file_name().and_then(OsStr::to_str))
        .flatten();
    if let Some(target) = inferred_target {
        validate_target(target)?;
    }
    config.target_triple = target.or_else(|| inferred_target.map(str::to_owned));
    config.binaries = vec![Binary::new(&executable).main(true)];
    config.binaries_dir = Some(binary_dir.to_owned());
    config.out_dir = binary_dir.join("bundle").join(&project.name);
    config.formats = Some(vec![cargo_packager::PackageFormat::App]);
    if prepared.external.is_some() {
        let assets = xui_build::load_config(&project.dir)
            .context("reading asset configuration")?
            .unwrap_or_default()
            .assets;
        config
            .resources
            .get_or_insert_with(Vec::new)
            .push(Resource::Mapped {
                src: prepared
                    .layout
                    .pak
                    .to_str()
                    .context("asset path is not UTF-8")?
                    .to_owned(),
                target: assets.output.into(),
            });
    }
    // cargo-packager resolves icons, resources, plist and entitlements from cwd.
    let cwd = env::current_dir().context("reading current directory")?;
    env::set_current_dir(&project.dir).context("entering package directory")?;
    let result = cargo_packager::package(&config).context("cargo-packager failed");
    let restored = env::set_current_dir(cwd);
    let outputs = result?;
    restored.context("restoring current directory")?;
    if !args.output.quiet {
        for output in outputs {
            for path in output.paths {
                term::status("Bundled", path.display());
            }
        }
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn validate_target(target: &str) -> Result<()> {
    if !matches!(target, "aarch64-apple-darwin" | "x86_64-apple-darwin") {
        bail!(
            "bundle currently supports aarch64-apple-darwin and x86_64-apple-darwin, got {target}"
        );
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn select_binary(package: &cargo_metadata::Package, requested: Option<&str>) -> Result<String> {
    let binaries: Vec<_> = package
        .targets
        .iter()
        .filter(|target| target.is_bin())
        .collect();
    let selected = requested.or(package.default_run.as_deref());
    if let Some(name) = selected {
        if binaries.iter().any(|target| target.name == name) {
            return Ok(name.to_owned());
        }
        bail!("package {} has no binary named {name}", package.name);
    }
    match binaries.as_slice() {
        [binary] => Ok(binary.name.clone()),
        [] => bail!("package {} has no binary to bundle", package.name),
        _ => bail!(
            "package {} has several binaries; select one with --bin",
            package.name
        ),
    }
}

#[cfg(target_os = "macos")]
fn package_config(
    package: &cargo_metadata::Package,
    directory: &Path,
) -> Result<cargo_packager::Config> {
    let bundle = xui_build::load_config(directory)?
        .unwrap_or_default()
        .bundle
        .context("add [bundle] with identifier = \"com.example.my-app\" to xui.toml")?;
    let mut config: cargo_packager::Config = bundle.try_into().with_context(|| {
        format!(
            "invalid [bundle] in {}",
            directory.join(CONFIG_FILE).display()
        )
    })?;
    if config.product_name.is_empty() {
        config.product_name = package.name.to_string();
    }
    if config.version.is_empty() {
        config.version = package.version.to_string();
    }
    if config.description.is_none() {
        config.description = package.description.clone();
    }
    if config.authors.is_none() {
        config.authors = Some(package.authors.clone());
    }
    if config.homepage.is_none() {
        config.homepage = package.homepage.clone();
    }
    let identifier = config
        .identifier
        .as_deref()
        .context("set identifier = \"com.example.my-app\" in [bundle] in xui.toml")?;
    if identifier.is_empty()
        || !identifier
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'.')
    {
        bail!("packager identifier must contain only ASCII letters, digits, hyphens and periods");
    }
    if config.product_name == "."
        || config.product_name == ".."
        || config.product_name.contains(['/', '\\'])
    {
        bail!("packager product-name must be a file name, without path separators");
    }
    if config.before_packaging_command.is_some() || config.before_each_package_command.is_some() {
        bail!(
            "cargo xui bundle manages the build; remove packager before-packaging-command / before-each-package-command hooks"
        );
    }
    Ok(config)
}
