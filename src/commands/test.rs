use {
    super::{
        common::{
            built_program_files, cargo, cargo_metadata, deploy_dir, keypair_file, program_file,
            program_names,
        },
        deploy::{DEFAULT_RPC_TARGET, DeployArgs, deploy},
    },
    anyhow::{Error, Result, bail},
    std::{fs, io, path::Path, process::Command},
};

pub fn test(legacy: bool, deployed_to: Option<&str>) -> Result<(), Error> {
    println!("🧪 Running tests");

    let project = Path::new(".");
    let deploy_dir = deploy_dir(project, legacy)?;
    let names = program_names(project)?;
    let needs_build = if names.is_empty() {
        !deploy_dir.is_dir() || built_program_files(project, &deploy_dir, legacy)?.is_empty()
    } else {
        names.iter().any(|name| {
            !program_file(&deploy_dir, name).is_file() || !keypair_file(&deploy_dir, name).is_file()
        })
    };
    if needs_build {
        println!(
            "🔄 Project artifacts missing from '{}'. Running build...",
            deploy_dir.display()
        );
        crate::commands::build::build(crate::commands::build::BuildArgs::default(), legacy)?;
    }

    let has_cargo = Path::new("Cargo.toml").exists();
    let has_package_json = Path::new("package.json").exists();

    match (has_cargo, has_package_json) {
        (true, _) => run_rust_tests(project, &deploy_dir)?,
        (false, true) => {
            let rpc_target = match deployed_to {
                Some(target) => target,
                None => {
                    deploy(&DeployArgs::default(), legacy)?;
                    DEFAULT_RPC_TARGET
                }
            };

            let status = Command::new("yarn")
                .arg("test")
                .env("SBF_OUT_DIR", fs::canonicalize(&deploy_dir)?)
                .env("SBPF_RPC_URL", rpc_url(rpc_target))
                .status()?;

            if !status.success() {
                eprintln!("Failed to run tests");
                return Err(Error::new(io::Error::other("❌ Test failed")));
            }
        }
        (false, false) => {
            return Err(Error::new(io::Error::new(
                io::ErrorKind::NotFound,
                "❌ No test configuration found. Expected either Cargo.toml or package.json",
            )));
        }
    }

    println!("✅ Tests completed successfully!");
    Ok(())
}

// Match the Solana CLI's cluster aliases so web3.js receives an HTTP(S) URL.
fn rpc_url(target: &str) -> &str {
    match target {
        "m" | "mainnet-beta" => "https://api.mainnet.solana.com",
        "t" | "testnet" => "https://api.testnet.solana.com",
        "d" | "devnet" => "https://api.devnet.solana.com",
        "l" | "localhost" => "http://localhost:8899",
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
