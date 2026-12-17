use {
    super::common::{built_program_files, deploy_dir, keypair_file, program_file, program_names},
    anyhow::{Error, Result},
    clap::Args,
    std::{io, path::Path, process::Command},
};

pub const DEFAULT_RPC_TARGET: &str = "localhost";

#[derive(Args, Default)]
pub struct DeployArgs {
    pub name: Option<String>,
    pub url: Option<String>,
}

impl DeployArgs {
    pub fn rpc_target(&self) -> &str {
        self.url.as_deref().unwrap_or(DEFAULT_RPC_TARGET)
    }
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

pub fn deploy(args: &DeployArgs, legacy: bool) -> Result<(), Error> {
    let url = args.rpc_target();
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
        return deploy_program(&deploy, program_name, url);
    }
    if !deploy.is_dir() {
        anyhow::bail!("Deploy directory {} not found", deploy.display());
    }
    for path in built_program_files(project, &deploy, legacy)? {
        if let Some(name) = path.file_stem().and_then(|name| name.to_str()) {
            deploy_program(&deploy, name, url)?;
        }
    }
    Ok(())
}
