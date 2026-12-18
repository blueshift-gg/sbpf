use {
    super::{
        build::{BuildArgs, build_programs},
        common::{
            built_program_files, cargo, cargo_metadata, deploy_dir, keypair_file, program_file,
            program_names,
        },
        deploy::{DeployArgs, deploy, deploy_program},
    },
    anyhow::{Context, Result, bail, ensure},
    std::{fs, io::Write, path::Path, process::Command},
};

const LOCAL_RPC: &str = "http://127.0.0.1:8899";

pub fn test(legacy: bool, e2e: Option<DeployArgs>) -> Result<()> {
    let project = Path::new(".");
    let has_cargo = project.join("Cargo.toml").exists();
    if !has_cargo && !project.join("package.json").exists() {
        bail!("❌ No test configuration found. Expected either Cargo.toml or package.json");
    }

    // Only TypeScript has a per-program test runner. Rust tests use the whole crate.
    let mut names = program_names(project)?;
    let is_e2e = e2e.is_some();
    let mut args = e2e.unwrap_or_default();
    let requested = args.name.as_deref().filter(|_| !has_cargo);
    let single_source = names.len() == 1;
    if let Some(name) = requested {
        names.retain(|candidate| candidate == name);
        ensure!(
            !names.is_empty(),
            "Program '{name}' is not defined in this project"
        );
    }

    let mut dir = deploy_dir(project, legacy)?;
    if !has_cargo && !legacy && imports_legacy_keypairs(&names, &dir)? {
        dir = project.join("deploy");
    }
    if is_e2e || needs_build(&dir, &names, legacy)? {
        if !is_e2e {
            println!(
                "🔄 Project artifacts missing from '{}'. Running build...",
                dir.display()
            );
        }
        build_programs(&dir, &names, &BuildArgs::default())?;
    }

    if has_cargo {
        if is_e2e {
            deploy(args, legacy)?;
        }
        println!("🧪 Running tests");
        run_rust_tests(project, &dir)?;
    } else {
        let rpc = rpc_url(args.url.as_deref().unwrap_or("localhost"));
        // Only a fallback to the full suite needs to check for other programs.
        let can_run_all = || {
            Ok(single_source && (!legacy || built_program_files(project, &dir, true)?.len() <= 1))
        };
        let (mut yarn, _copy) = yarn_test(requested, rpc, can_run_all)?;
        yarn.env("SBF_OUT_DIR", dir.canonicalize()?)
            .env("SBPF_RPC_URL", rpc);

        // Only explicit legacy mode deploys prebuilt files without matching source.
        if legacy && requested.is_none() {
            args.url = Some(rpc.into());
            deploy(args, legacy)?;
        } else {
            for name in names {
                deploy_program(&dir, &name, rpc)?;
            }
        }
        println!("🧪 Running tests");
        ensure!(yarn.status()?.success(), "❌ Test failed");
    }
    println!("✅ Tests completed successfully!");
    Ok(())
}

fn needs_build(dir: &Path, names: &[String], legacy: bool) -> Result<bool> {
    if names.is_empty() {
        return Ok(!dir.is_dir() || built_program_files(Path::new("."), dir, legacy)?.is_empty());
    }
    Ok(names
        .iter()
        .any(|name| !program_file(dir, name).is_file() || !keypair_file(dir, name).is_file()))
}

// Older tests import keypairs directly from deploy/. Never guess between different IDs.
fn imports_legacy_keypairs(names: &[String], target: &Path) -> Result<bool> {
    let legacy = names.iter().any(|name| {
        let import = format!(r#"import programSeed from "../deploy/{name}-keypair.json""#);
        fs::read_to_string(format!("tests/{name}.test.ts"))
            .is_ok_and(|source| source.lines().any(|line| line == import))
    });
    if legacy {
        for name in names {
            let current = keypair_file(target, name);
            let old = keypair_file(Path::new("deploy"), name);
            if current.is_file()
                && (!old.is_file() || read_keypair(&old)? != read_keypair(&current)?)
            {
                bail!(
                    "Conflicting keypair at {}. Check the program ID and use --legacy-deploy-dir \
                     to select deploy/",
                    current.display()
                );
            }
        }
    }
    Ok(legacy)
}

fn read_keypair(path: &Path) -> Result<Vec<u8>> {
    serde_json::from_slice(&fs::read(path)?)
        .with_context(|| format!("Invalid keypair file {}", path.display()))
}

fn yarn_test(
    name: Option<&str>,
    rpc: &str,
    can_run_all: impl FnOnce() -> Result<bool>,
) -> Result<(Command, Option<TemporaryTest>)> {
    let mut yarn = Command::new("yarn");
    let Some(name) = name else {
        yarn.arg("test");
        return Ok((yarn, None));
    };
    let package: serde_json::Value =
        serde_json::from_slice(&fs::read("package.json")?).context("Invalid package.json")?;
    let scripts = &package["scripts"];
    let script = scripts["test"].as_str().unwrap_or_default().trim();
    let file = format!("tests/{name}.test.ts");
    if scripts["test:program"]
        .as_str()
        .is_some_and(|s| !s.trim().is_empty())
    {
        yarn.args(["run", "test:program"]);
    } else if legacy_mocha_script(script) && Path::new(&file).is_file() {
        // Keep the signer's setup and exclude the suite glob. --file bypasses --ignore.
        yarn.args(["test", "--ignore", "**/*", "--file"]);
    } else if scripts["pretest"].is_null()
        && scripts["posttest"].is_null()
        && node_test_suite(script, &file)
    {
        yarn.arg("node");
    } else {
        ensure!(
            can_run_all()?,
            "Cannot select {file}. Use a 'test:program' script or run `sbpf e2e` for all programs"
        );
        yarn.arg("test");
        return Ok((yarn, None));
    }

    ensure!(
        Path::new(&file).is_file(),
        "Expected a TypeScript test for '{name}' at {file}"
    );
    let copy = legacy_rpc_test(&file, rpc)?;
    yarn.arg(copy.as_ref().map_or(&file, |test| &test.0));
    Ok((yarn, copy))
}

// Only append Mocha options to the known SBPF scripts. A custom script could
// run other tests first or forward these arguments to a different tool.
fn legacy_mocha_script(script: &str) -> bool {
    matches!(
        script.strip_suffix("mocha --import=tsx tests/**/*.ts"),
        Some(
            "" | "KEYPAIR=$(solana config get | grep Keypair | cut -b 15-) && cross-env \
                  SIGNER=$(cat $KEYPAIR) "
                | "cross-env SIGNER=$(cat ~/.config/solana/id.json) "
                | "export SIGNER=$(cat ~/.config/solana/id.json) && "
        )
    )
}

// Only split a list of independent Node tests. Never drop setup commands or flags.
fn node_test_suite(script: &str, file: &str) -> bool {
    let mut commands = script.split("&&").map(str::trim);
    commands.clone().all(|cmd| {
        cmd.strip_prefix("node tests/")
            .and_then(|path| path.strip_suffix(".test.ts"))
            .is_some_and(|name| {
                !name.is_empty()
                    && name
                        .chars()
                        .all(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | '.'))
            })
    }) && commands.any(|cmd| cmd.strip_prefix("node ") == Some(file))
}

struct TemporaryTest(String);

impl Drop for TemporaryTest {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

// Older generated tests hardcode localhost. Keep relative imports working by
// running a temporary sibling, never editing the user's test or embedding the URL.
fn legacy_rpc_test(file: &str, rpc: &str) -> Result<Option<TemporaryTest>> {
    if rpc == LOCAL_RPC {
        return Ok(None);
    }
    const LOCAL_CONNECTION: &str =
        r#"const connection = new Connection("http://127.0.0.1:8899", {"#;
    const LOCAL_LINK: &str = concat!(
        "https://explorer.solana.com/tx/${signature}?cluster=custom",
        "&customUrl=http%3A%2F%2Flocalhost%3A8899"
    );
    const SIGNER: &str = "const signerSeed = JSON.parse(process.env.SIGNER!)";
    let source = fs::read_to_string(file)?;
    let has_line = |text| source.lines().any(|line| line == text);
    if !has_line(LOCAL_CONNECTION) || !has_line(SIGNER) {
        return Ok(None);
    }
    let source = source
        .replacen(
            LOCAL_CONNECTION,
            "const connection = new Connection(process.env.SBPF_RPC_URL!, {",
            1,
        )
        .replace(LOCAL_LINK, "${signature}");

    let path = format!("tests/.sbpf-{:032x}.test.ts", rand::random::<u128>());
    let mut options = fs::OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.write(true).create_new(true).open(&path)?;
    let copy = TemporaryTest(path);
    file.write_all(source.as_bytes())?;
    Ok(Some(copy))
}

// Resolve aliases once so the Solana CLI and web3.js use the same endpoint.
fn rpc_url(target: &str) -> &str {
    match target {
        "m" | "mainnet" | "mainnet-beta" => "https://api.mainnet.solana.com",
        "t" | "testnet" => "https://api.testnet.solana.com",
        "d" | "devnet" => "https://api.devnet.solana.com",
        "l" | "localhost" => LOCAL_RPC,
        url => url,
    }
}

fn run_rust_tests(project: &Path, deploy_dir: &Path) -> Result<()> {
    let metadata = cargo_metadata(project)?;
    let manifest = project.join("Cargo.toml").canonicalize()?;
    let mut command = cargo();
    command.arg("test").arg("--manifest-path").arg(&manifest);
    if let Some(package) = metadata.packages.iter().find(|package| {
        package
            .manifest_path
            .canonicalize()
            .is_ok_and(|path| path == manifest)
    }) {
        // Match cargo test-sbf for projects that opt in to SBF-gated tests.
        for feature in ["test-sbf", "test-bpf"] {
            if package.features.contains_key(feature) {
                command.args(["--features", feature]);
            }
        }
    }

    let status = command
        .args(["--", "--nocapture"])
        .env("SBF_OUT_DIR", fs::canonicalize(deploy_dir)?)
        .env("RUST_BACKTRACE", "1")
        .status()?;
    if !status.success() {
        bail!("❌ Rust tests failed");
    }
    Ok(())
}
