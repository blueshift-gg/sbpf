use {
    anyhow::{Result, bail},
    serde::Deserialize,
    std::{
        env,
        path::{Path, PathBuf},
        process::Command,
    },
};

#[derive(Deserialize, Debug)]
pub struct SolanaConfig {
    pub releases_dir: String,
    pub active_release_dir: String,
}

/// `deploy` in Cargo's target directory, as with `cargo build-sbf`.
pub fn deploy_dir(project: &Path) -> Result<PathBuf> {
    if !project.join("Cargo.toml").exists() {
        let target = env::var_os("CARGO_TARGET_DIR").map_or_else(|| "target".into(), PathBuf::from);
        return Ok(project.join(target).join("deploy"));
    }

    #[derive(Deserialize)]
    struct Metadata {
        target_directory: PathBuf,
    }
    let output = Command::new("cargo")
        .args(["metadata", "--format-version", "1", "--no-deps"])
        .current_dir(project)
        .output()?;
    if !output.status.success() {
        bail!(
            "cargo metadata failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let metadata: Metadata = serde_json::from_slice(&output.stdout)?;
    Ok(metadata.target_directory.join("deploy"))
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
    "test": "KEYPAIR=$(solana config get | grep Keypair | cut -b 15-) && cross-env SIGNER=$(cat $KEYPAIR) mocha --import=tsx tests/**/*.ts"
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
import programSeed from "../target/deploy/default_project_name-keypair.json"

const programKeypair = Keypair.fromSecretKey(new Uint8Array(programSeed))
const program = programKeypair.publicKey
const signerSeed = JSON.parse(process.env.SIGNER!)
const signer = Keypair.fromSecretKey(new Uint8Array(signerSeed))

const connection = new Connection("http://127.0.0.1:8899", {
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
    console.log(`Transaction successful! https://explorer.solana.com/tx/${signature}?cluster=custom&customUrl=http%3A%2F%2Flocalhost%3A8899`)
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
solana-svm = "~4.4""#;

pub const RUST_TESTS: &str = r#"#[cfg(test)]
mod tests {
    use mollusk_svm::{result::Check, Mollusk};
    use solana_address::Address;
    use solana_instruction::Instruction;

    #[test]
    fn test_hello_world() {
        let deploy_dir = std::env::var("SBF_OUT_DIR").unwrap_or_else(|_| "target/deploy".into());
        let keypair_json = std::fs::read(format!("{deploy_dir}/default_project_name-keypair.json"))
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

        let mollusk = Mollusk::new(&program_id, "default_project_name");

        let result = mollusk.process_and_validate_instruction(
            &instruction,
            &[],
            &[Check::success()]
        );
        assert!(!result.program_result.is_err());
    }
}"#;
