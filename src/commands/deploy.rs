use {
    super::common::{built_program_files, deploy_dir, keypair_file, program_file, program_names},
    anyhow::{Error, Result},
    clap::Args,
    std::{io, path::Path, process::Command},
};

#[derive(Args, Default)]
pub struct DeployArgs {
    pub name: Option<String>,
    pub url: Option<String>,
}

fn deploy_program(deploy: &Path, program_name: &str, url: &str) -> Result<(), Error> {
    let program_id_file = keypair_file(deploy, program_name);
    let program_file = program_file(deploy, program_name);

    if program_file.exists() {
        println!("🔄 Deploying \"{}\"", program_name);

        let status = Command::new("solana")
            .arg("program")
            .arg("deploy")
            .arg(&program_file)
            .arg("--program-id")
            .arg(&program_id_file)
            .arg("-u")
            .arg(url)
            .status()?;

        if !status.success() {
            eprintln!("Failed to deploy program for {}", program_name);
            return Err(Error::new(io::Error::other("❌ Deployment failed")));
        }

        println!("✅ \"{}\" deployed successfully!", program_name);
    } else {
        eprintln!("Program file {} not found", program_file.display());
        return Err(Error::new(io::Error::new(
            io::ErrorKind::NotFound,
            "❌ Program file not found",
        )));
    }

    Ok(())
}

pub fn deploy(args: DeployArgs, legacy: bool) -> Result<(), Error> {
    deploy_excluding(args, legacy, &[])?;
    Ok(())
}

pub(crate) fn deploy_excluding(
    args: DeployArgs,
    legacy: bool,
    skip: &[String],
) -> Result<Vec<String>, Error> {
    let url = args.url.as_deref().unwrap_or("localhost");
    let project = Path::new(".");
    let deploy = deploy_dir(project, legacy)?;
    if let Some(program_name) = args.name.as_deref() {
        if !legacy
            && !program_names(project)?
                .iter()
                .any(|name| name == program_name)
        {
            anyhow::bail!("Program '{program_name}' is not defined in this project");
        }
        if skip.iter().any(|name| name == program_name) {
            return Ok(Vec::new());
        }
        deploy_program(&deploy, program_name, url)?;
        return Ok(vec![program_name.to_owned()]);
    }
    if !deploy.is_dir() {
        anyhow::bail!("Deploy directory {} not found", deploy.display());
    }
    let mut deployed = Vec::new();
    for path in built_program_files(project, &deploy, legacy)? {
        if let Some(name) = path.file_stem().and_then(|name| name.to_str())
            && !skip.iter().any(|skipped| skipped == name)
        {
            deploy_program(&deploy, name, url)?;
            deployed.push(name.to_owned());
        }
    }
    Ok(deployed)
}

/// Returns whether `url` targets the default local validator that `sbpf test` deploys to.
/// Matches the Solana CLI's localhost monikers (`l`, `localhost`, or omitted) and explicit
/// default RPC URLs (`http://localhost:8899`, `http://127.0.0.1:8899`, with optional `/`).
pub(crate) fn is_local_url(url: Option<&str>) -> bool {
    matches!(
        url.unwrap_or("localhost"),
        "l" | "localhost"
            | "http://localhost:8899"
            | "http://localhost:8899/"
            | "http://127.0.0.1:8899"
            | "http://127.0.0.1:8899/"
    )
}

#[cfg(test)]
mod tests {
    use super::is_local_url;

    #[test]
    fn test_is_local_url() {
        for url in [
            None,
            Some("l"),
            Some("localhost"),
            Some("http://localhost:8899"),
            Some("http://localhost:8899/"),
            Some("http://127.0.0.1:8899"),
            Some("http://127.0.0.1:8899/"),
        ] {
            assert!(is_local_url(url), "{url:?}");
        }
        for url in [
            Some("d"),
            Some("devnet"),
            Some("l/"),
            Some("localhost/"),
            Some("http://127.0.0.1:8899///"),
            Some("http://127.0.0.1:9900"),
        ] {
            assert!(!is_local_url(url), "{url:?}");
        }
    }
}
