pub mod commands;
use {
    anyhow::Error,
    clap::{Parser, Subcommand},
    commands::{
        build::{BuildArgs, build},
        clean::clean,
        debug::{DebugArgs, debug},
        deploy::{DeployArgs, deploy, deploy_excluding, is_local_url},
        disassemble::{DisassembleArgs, disassemble},
        init::{InitArgs, init},
        test::{test, test_with_deployed},
    },
};

#[derive(Parser)]
#[command(version, about, long_about = None)]
#[command(propagate_version = true)]
struct Cli {
    #[arg(long, global = true, hide = true)]
    legacy_deploy_dir: bool,
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    #[command(about = "Create a new project scaffold")]
    Init(InitArgs),
    #[command(about = "Compile into a Solana program executable")]
    Build(BuildArgs),
    #[command(about = "Build and deploy the program")]
    Deploy(DeployArgs),
    #[command(about = "Test deployed program")]
    Test,
    #[command(about = "Build, deploy and test a program")]
    E2E(DeployArgs),
    #[command(about = "Clean up build and deploy artifacts")]
    Clean,
    #[command(about = "Disassemble a Solana program executable")]
    Disassemble(DisassembleArgs),
    #[command(about = "Debug a program")]
    Debug(DebugArgs),
}

fn main() -> Result<(), Error> {
    let cli = Cli::parse();

    let legacy = cli.legacy_deploy_dir;
    match cli.command {
        Commands::Init(args) => init(args, legacy),
        Commands::Build(args) => build(args, legacy),
        Commands::Deploy(args) => deploy(args, legacy),
        Commands::Test => test(legacy),
        Commands::E2E(args) => {
            let local = is_local_url(args.url.as_deref());
            build(BuildArgs::default(), legacy)?;
            let deployed = deploy_excluding(args, legacy, &[])?;
            test_with_deployed(legacy, if local { &deployed } else { &[] })
        }
        Commands::Clean => clean(legacy),
        Commands::Debug(args) => debug(args),
        Commands::Disassemble(args) => disassemble(args),
    }
}
