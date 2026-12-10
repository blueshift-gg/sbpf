use {
    super::common::deploy_dir,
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
    let program_id_file = deploy.join(format!("{}-keypair.json", program_name));
    let program_file = deploy.join(format!("{}.so", program_name));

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

fn deploy_all_programs(deploy: &Path, url: &str) -> Result<(), Error> {
    for entry in deploy.read_dir()? {
        let entry = entry?;
        let path = entry.path();
        if path.is_file()
            && path.extension().and_then(|ext| ext.to_str()) == Some("so")
            && let Some(filename) = path.file_stem().and_then(|name| name.to_str())
        {
            deploy_program(deploy, filename, url)?;
        }
    }

    Ok(())
}

pub fn deploy(args: DeployArgs) -> Result<(), Error> {
    let url = args.url.as_deref().unwrap_or("localhost");

    let deploy = deploy_dir(Path::new("."))?;
    if let Some(program_name) = args.name.as_deref() {
        deploy_program(&deploy, program_name, url)
    } else {
        deploy_all_programs(&deploy, url)
    }
}
