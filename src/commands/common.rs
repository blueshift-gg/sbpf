use {
    anyhow::{Result, bail},
    ed25519_dalek::SigningKey,
    serde::Deserialize,
    std::{
        collections::HashMap,
        env,
        fs::{self, File},
        io::{self, Write},
        path::{Path, PathBuf},
        process::Command,
    },
};

#[derive(Deserialize, Debug)]
pub struct SolanaConfig {
    pub releases_dir: String,
    pub active_release_dir: String,
}

#[derive(Deserialize)]
pub struct CargoMetadata {
    target_directory: PathBuf,
    pub packages: Vec<CargoPackage>,
}

#[derive(Deserialize)]
pub struct CargoPackage {
    pub manifest_path: PathBuf,
    pub features: HashMap<String, Vec<String>>,
}

pub fn cargo() -> Command {
    Command::new(env::var_os("CARGO").unwrap_or_else(|| "cargo".into()))
}

pub fn cargo_metadata(project: &Path) -> Result<CargoMetadata> {
    let output = cargo()
        .args(["metadata", "--format-version", "1", "--no-deps"])
        .current_dir(project)
        .output()?;
    if !output.status.success() {
        bail!(
            "cargo metadata failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    Ok(serde_json::from_slice(&output.stdout)?)
}

/// Assembly artifacts use Cargo's deploy directory by default.
pub fn deploy_dir(project: &Path, legacy: bool) -> Result<PathBuf> {
    if legacy {
        return Ok(project.join("deploy"));
    }

    let target = if project.join("Cargo.toml").exists() {
        cargo_metadata(project)?.target_directory
    } else {
        let target = env::var_os("CARGO_TARGET_DIR").map_or_else(|| "target".into(), PathBuf::from);
        project.join(target)
    };
    Ok(target.join("deploy"))
}

pub fn program_names(project: &Path) -> io::Result<Vec<String>> {
    let entries = match project.join("src").read_dir() {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut names = Vec::new();
    for entry in entries {
        let path = entry?.path();
        if let Some(name) = path.file_name().and_then(|name| name.to_str())
            && path.join(format!("{name}.s")).is_file()
        {
            names.push(name.to_owned());
        }
    }
    Ok(names)
}

pub fn program_file(deploy: &Path, name: &str) -> PathBuf {
    deploy.join(format!("{name}.so"))
}

pub fn keypair_file(deploy: &Path, name: &str) -> PathBuf {
    deploy.join(format!("{name}-keypair.json"))
}

pub fn built_program_files(
    project: &Path,
    deploy: &Path,
    legacy: bool,
) -> io::Result<Vec<PathBuf>> {
    if legacy {
        // A legacy directory is private to the project and may contain prebuilt programs.
        let mut files = Vec::new();
        for entry in deploy.read_dir()? {
            let path = entry?.path();
            if path.extension().is_some_and(|ext| ext == "so") && path.is_file() {
                files.push(path);
            }
        }
        Ok(files)
    } else {
        Ok(program_names(project)?
            .into_iter()
            .map(|name| program_file(deploy, &name))
            .filter(|path| path.is_file())
            .collect())
    }
}

pub fn create_keypair(path: &Path) -> io::Result<()> {
    let keypair = SigningKey::generate(&mut rand::rng()).to_keypair_bytes();
    let json = serde_json::json!(keypair[..]).to_string();
    let mut file = File::create_new(path)?;
    if let Err(error) = file.write_all(json.as_bytes()) {
        drop(file);
        let _ = fs::remove_file(path);
        return Err(error);
    }
    Ok(())
}

pub const PROGRAM: &str = r#".globl entrypoint
entrypoint:
  lddw r1, message
  mov64 r2, 14
  call sol_log_
  exit
.rodata
  message: .ascii "Hello, Solana!"
"#;

pub const DEFAULT_LINKER: &str = r#"PHDRS
{
  text    PT_LOAD    ;
  data    PT_LOAD    ;
  dynamic PT_DYNAMIC ;
}

SECTIONS
{
  . = SIZEOF_HEADERS;
  .text    : { *(.text*)   } : text    
  .rodata  : { *(.rodata*) } : text    
  .dynamic : { *(.dynamic) } : dynamic 
  .dynsym  : { *(.dynsym)  } : data    
  /DISCARD/ : {
    *(.eh_frame*)
    *(.gnu.hash*)
    *(.hash*)    
    *(.comment)  
    *(.symtab)   
    *(.strtab)   
  }
}

ENTRY (entrypoint)"#;

pub const README: &str = r#"# default_project_name

Created with [sbpf](https://github.com/blueshift-gg/sbpf)"#;

pub const GITIGNORE: &str = r#"build/**/*
deploy/**/*
node_modules
.sbpf
.DS_Store
.vscode
keypair.json
package-lock.json
test-ledger
yarn.lock
target"#;

pub const PACKAGE_JSON: &str = r#"{
  "name": "default_project_name",
  "description": "Created with sBPF",
  "version": "1.0.0",
  "main": "index.js",
  "license": "MIT",
  "scripts": {
    "test": "yarn run test:program \"tests/**/*.ts\"",
    "test:program": "KEYPAIR=$(solana config get | grep Keypair | cut -b 15-) && cross-env SIGNER=$(cat $KEYPAIR) mocha --import=tsx"
  },
  "dependencies": {
    "@solana/web3.js": "^1.91.8"
  },
  "devDependencies": {
    "cross-env": "^7.0.3",
    "@types/chai": "^4.3.16",
    "@types/mocha": "^10.0.6",
    "chai": "^5.1.1",
    "mocha": "^10.4.0",
    "tsx": "^4.11.0"
  }
}
"#;

pub const TS_TESTS: &str = r#"
import { Connection, Keypair, Transaction, TransactionInstruction } from "@solana/web3.js"
import { existsSync, readFileSync } from "node:fs"
import { join } from "node:path"

const deployDir = process.env.SBF_OUT_DIR ??
    (existsSync("deploy") ? "deploy" : join(process.env.CARGO_TARGET_DIR ?? "target", "deploy"))
const programSeed = JSON.parse(readFileSync(join(deployDir, "default_project_name-keypair.json"), "utf8"))

const programKeypair = Keypair.fromSecretKey(new Uint8Array(programSeed))
const program = programKeypair.publicKey
const signerSeed = JSON.parse(process.env.SIGNER!)
const signer = Keypair.fromSecretKey(new Uint8Array(signerSeed))

const rpcUrl = process.env.SBPF_RPC_URL ?? "http://127.0.0.1:8899"
const connection = new Connection(rpcUrl, {
    commitment: "confirmed"
})

const confirm = async (signature: string): Promise<string> => {
    const block = await connection.getLatestBlockhash()
    await connection.confirmTransaction({
        signature,
        ...block,
    })
    return signature
}

const log = async (signature: string): Promise<string> => {
    const transaction = ["http://localhost:8899", "http://127.0.0.1:8899"].includes(rpcUrl)
        ? `https://explorer.solana.com/tx/${signature}?cluster=custom&customUrl=http%3A%2F%2Flocalhost%3A8899`
        : signature
    console.log(`Transaction successful! ${transaction}`)
    return signature
}

const signAndSend = async(tx: Transaction): Promise<string> => {
    const block = await connection.getLatestBlockhash()
    tx.recentBlockhash = block.blockhash
    tx.lastValidBlockHeight = block.lastValidBlockHeight
    const signature = await connection.sendTransaction(tx, [signer])
    return signature
}

describe('hello solana tests', () => {
    it('Logs out "Hello, Solana!"', async () => {
        const tx = new Transaction()
        tx.instructions.push(
            new TransactionInstruction({
            keys: [{
                pubkey: signer.publicKey,
                isSigner: true,
                isWritable: true
            }],
            programId: program
        }))
        await signAndSend(tx).then(confirm).then(log);
    });
});
"#;

pub const TSCONFIG: &str = r#"
{
    "compilerOptions": {
        "target": "es6",
        "module": "commonjs",
        "strict": true,
        "esModuleInterop": true,
        "resolveJsonModule": true,
        "skipLibCheck": true,
        "forceConsistentCasingInFileNames": true
    }
}
"#;

pub const CARGO_TOML: &str = r#"[package]
name = "default_project_name"
version = "0.1.0"
edition = "2021"

[dependencies]

[dev-dependencies]
mollusk-svm = "{{MOLLUSK_SVM_VERSION}}"
serde_json = "{{SERDE_JSON_VERSION}}"
solana-account = "{{SOLANA_ACCOUNT_VERSION}}"
solana-address = "{{SOLANA_ADDRESS_VERSION}}"
solana-instruction = "{{SOLANA_INSTRUCTION_VERSION}}"
# mollusk-svm 0.18 does not build with solana-svm 4.5.
solana-svm = "~4.4"

[features]
test-sbf = []"#;

pub const RUST_TESTS: &str = r#"#[cfg(test)]
mod tests {
    use mollusk_svm::{program::loader_keys::LOADER_V3, result::Check, Mollusk};
    use solana_address::Address;
    use solana_instruction::Instruction;
    use std::{
        env,
        path::{Path, PathBuf},
    };

    #[test]
    fn test_hello_world() {
        let deploy_dir = env::var_os("SBF_OUT_DIR").map(PathBuf::from).unwrap_or_else(|| {
            if Path::new("deploy").is_dir() {
                PathBuf::from("deploy")
            } else {
                PathBuf::from(env::var_os("CARGO_TARGET_DIR").unwrap_or_else(|| "target".into()))
                    .join("deploy")
            }
        });
        let keypair_json = std::fs::read(deploy_dir.join("default_project_name-keypair.json"))
            .expect("failed to read the program keypair file");
        let keypair_bytes: Vec<u8> = serde_json::from_slice(&keypair_json)
            .unwrap_or_else(|_| panic!("program keypair file must contain a JSON array of bytes"));
        let public_key = keypair_bytes
            .get(32..)
            .and_then(|bytes| bytes.try_into().ok())
            .expect("program keypair must contain 64 bytes");
        let program_id = Address::new_from_array(public_key);

        let instruction = Instruction::new_with_bytes(
            program_id,
            &[],
            vec![]
        );

        let elf = std::fs::read(deploy_dir.join("default_project_name.so"))
            .expect("failed to read the program ELF");
        let mut mollusk = Mollusk::default();
        mollusk.add_program_with_loader_and_elf(&program_id, &LOADER_V3, &elf);

        let result = mollusk.process_and_validate_instruction(
            &instruction,
            &[],
            &[Check::success()]
        );
        assert!(!result.program_result.is_err());
    }
}"#;
