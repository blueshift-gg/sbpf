use {
    super::common::{
        CARGO_TOML, GITIGNORE, PACKAGE_JSON, PROGRAM, README, RUST_TESTS, TS_TESTS, TSCONFIG,
        create_keypair, deploy_dir, keypair_file,
    },
    anyhow::{Context, Error, Result, bail},
    clap::Args,
    std::{
        fs,
        io::{self, Write},
        process::Command,
    },
};

const MOLLUSK_SVM_VERSION: &str = env!("MOLLUSK_SVM_VERSION");
const SERDE_JSON_VERSION: &str = env!("SERDE_JSON_VERSION");
const SOLANA_ACCOUNT_VERSION: &str = env!("SOLANA_ACCOUNT_VERSION");
const SOLANA_ADDRESS_VERSION: &str = env!("SOLANA_ADDRESS_VERSION");
const SOLANA_INSTRUCTION_VERSION: &str = env!("SOLANA_INSTRUCTION_VERSION");

#[derive(Args)]
pub struct InitArgs {
    pub name: Option<String>,
    #[arg(
        short,
        long = "ts-tests",
        help = "Initialize with TypeScript tests instead of Mollusk Rust tests"
    )]
    pub ts_tests: bool,
}

pub fn init(args: InitArgs, legacy: bool) -> Result<(), Error> {
    let project_name = match &args.name {
        Some(name) => name.to_string(),
        None => loop {
            print!("What is the name of your project? ");
            io::stdout().flush()?;
            let mut input = String::new();
            io::stdin().read_line(&mut input)?;
            let input = input.trim().to_string();

            if !input.is_empty() {
                break input.replace(' ', "-");
            } else {
                println!("Project name cannot be empty. Please enter a valid name.");
            }
        },
    };

    if std::path::Path::new(&project_name)
        .components()
        .any(|c| c == std::path::Component::ParentDir)
    {
        anyhow::bail!(
            "Invalid project path '{}': paths must not traverse parent directories (..)",
            project_name
        );
    }

    let current_dir = std::env::current_dir()?;
    let project_path = current_dir.join(&project_name);

    if !project_path.exists() {
        if let Some(parent) = project_path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::create_dir(&project_path)?;
        let src = project_path.join("src");
        if !args.ts_tests {
            // Cargo needs the manifest and a target before it can resolve the output directory.
            fs::create_dir(&src)?;
            fs::write(
                src.join("lib.rs"),
                RUST_TESTS.replace("default_project_name", &project_name),
            )?;
            fs::write(
                project_path.join("Cargo.toml"),
                CARGO_TOML
                    .replace("default_project_name", &project_name)
                    .replace("{{MOLLUSK_SVM_VERSION}}", MOLLUSK_SVM_VERSION)
                    .replace("{{SERDE_JSON_VERSION}}", SERDE_JSON_VERSION)
                    .replace("{{SOLANA_ACCOUNT_VERSION}}", SOLANA_ACCOUNT_VERSION)
                    .replace("{{SOLANA_ADDRESS_VERSION}}", SOLANA_ADDRESS_VERSION)
                    .replace("{{SOLANA_INSTRUCTION_VERSION}}", SOLANA_INSTRUCTION_VERSION),
            )?;
        }

        let create_program_keypair = || -> Result<()> {
            let deploy = deploy_dir(&project_path, legacy)?;
            fs::create_dir_all(&deploy)?;
            let keypair = keypair_file(&deploy, &project_name);
            match create_keypair(&keypair) {
                Err(error) if !legacy && error.kind() == io::ErrorKind::AlreadyExists => bail!(
                    "Program keypair {} already exists in the deploy directory. Retry with \
                     --legacy-deploy-dir to keep this project's artifacts separate.",
                    keypair.display()
                ),
                result => result.with_context(|| {
                    format!("Failed to create program keypair at {}", keypair.display())
                }),
            }
        };
        if let Err(error) = create_program_keypair() {
            if !args.ts_tests {
                let _ = fs::remove_file(project_path.join("Cargo.toml"));
                let _ = fs::remove_file(src.join("lib.rs"));
                let _ = fs::remove_dir(&src);
            }
            let _ = fs::remove_dir(&project_path);
            return Err(error);
        }

        fs::create_dir_all(src.join(&project_name))?;
        fs::write(
            project_path.join("README.md"),
            README.replace("default_project_name", &project_name),
        )?;
        fs::write(project_path.join(".gitignore"), GITIGNORE)?;

        fs::write(
            src.join(&project_name).join(format!("{project_name}.s")),
            PROGRAM,
        )?;

        if args.ts_tests {
            fs::write(
                project_path.join("package.json"),
                PACKAGE_JSON.replace("default_project_name", &project_name),
            )?;
            fs::write(project_path.join("tsconfig.json"), TSCONFIG)?;
            fs::create_dir_all(project_path.join("tests"))?;
            fs::write(
                project_path
                    .join("tests")
                    .join(format!("{}.test.ts", project_name)),
                TS_TESTS.replace("default_project_name", &project_name),
            )?;

            Command::new("yarn")
                .current_dir(&project_path)
                .arg("install")
                .status()?;
        }

        println!(
            "✅ Project '{}' initialized successfully with {} tests",
            project_name,
            if args.ts_tests { "TypeScript" } else { "Rust" }
        );
        Ok(())
    } else {
        println!("⚠️ Project '{}' already exists!", project_name);
        Ok(())
    }
}
