use {
    super::common::{
        CARGO_TOML, GITIGNORE, PACKAGE_JSON, PROGRAM, README, RUST_TESTS, TS_TESTS, TSCONFIG,
        deploy_dir,
    },
    anyhow::{Error, Result},
    clap::Args,
    ed25519_dalek::SigningKey,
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

pub fn init(args: InitArgs) -> Result<(), Error> {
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
        fs::create_dir_all(&project_path)?;
        fs::create_dir_all(project_path.join("src").join(&project_name))?;

        fs::write(
            project_path.join("README.md"),
            README.replace("default_project_name", &project_name),
        )?;
        fs::write(project_path.join(".gitignore"), GITIGNORE)?;

        fs::write(
            project_path
                .join("src")
                .join(&project_name)
                .join(format!("{}.s", project_name)),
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
        } else {
            fs::write(
                project_path.join("src").join("lib.rs"),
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

        // After Cargo.toml, so the keypair lands in Cargo's target directory.
        let deploy = deploy_dir(&project_path)?;
        fs::create_dir_all(&deploy)?;
        let mut rng = rand::rng();
        fs::write(
            deploy.join(format!("{}-keypair.json", project_name)),
            serde_json::json!(SigningKey::generate(&mut rng).to_keypair_bytes()[..]).to_string(),
        )?;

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
