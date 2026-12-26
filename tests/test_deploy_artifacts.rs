use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};

const PROGRAM: &str = ".globl entrypoint\nentrypoint:\n    mov64 r0, 0\n    exit\n";

fn temp_dir() -> PathBuf {
    let path = std::env::temp_dir().join(format!(
        "sbpf_deploy_artifacts_{:016x}",
        rand::random::<u64>()
    ));
    fs::create_dir(&path).unwrap();
    path
}

fn sbpf(project: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_sbpf"));
    command.current_dir(project).env_remove("CARGO_TARGET_DIR");
    command
}

fn success(command: &mut Command) {
    let Output { status, stderr, .. } = command.output().unwrap();
    assert!(status.success(), "{}", String::from_utf8_lossy(&stderr));
}

#[test]
fn workspace_members_use_their_own_artifacts() {
    let root = temp_dir();
    fs::write(
        root.join("Cargo.toml"),
        "[workspace]\nresolver = \"3\"\nmembers = [\"alpha\", \"beta\"]\n",
    )
    .unwrap();
    for name in ["alpha", "beta"] {
        let project = root.join(name);
        let source = project.join("src");
        fs::create_dir_all(source.join(name)).unwrap();
        fs::write(
            project.join("Cargo.toml"),
            format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n"),
        )
        .unwrap();
        fs::write(source.join(name).join(format!("{name}.s")), PROGRAM).unwrap();
        fs::write(
            source.join("lib.rs"),
            format!(
                r#"#[test]
fn artifacts_exist() {{
    let deploy = std::path::PathBuf::from(std::env::var_os("SBF_OUT_DIR").unwrap());
    assert!(deploy.join("{name}.so").is_file());
    assert!(deploy.join("{name}-keypair.json").is_file());
}}"#
            ),
        )
        .unwrap();
    }

    let alpha = root.join("alpha");
    let deploy = root.join("target/deploy");
    success(sbpf(&root.join("beta")).arg("build"));
    success(sbpf(&alpha).arg("test"));
    assert!(deploy.join("alpha.so").is_file());
    assert!(deploy.join("alpha-keypair.json").is_file());
    success(sbpf(&alpha).arg("clean"));
    assert!(!deploy.join("alpha.so").exists());
    assert!(deploy.join("beta.so").is_file());

    success(sbpf(&alpha).args(["build", "--legacy-deploy-dir"]));
    success(sbpf(&alpha).args(["--legacy-deploy-dir", "test"]));
    assert!(alpha.join("deploy/alpha.so").is_file());
    assert!(!deploy.join("alpha.so").exists());
    success(sbpf(&alpha).arg("build"));
    success(sbpf(&alpha).args(["clean", "--legacy-deploy-dir"]));
    assert!(!alpha.join("deploy/alpha.so").exists());
    assert!(deploy.join("alpha.so").is_file());
    assert!(deploy.join("beta.so").is_file());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn init_does_not_replace_an_existing_keypair() {
    let root = temp_dir();
    let left = root.join("left");
    let right = root.join("right");
    let target = root.join("target");
    fs::create_dir(&left).unwrap();
    fs::create_dir(&right).unwrap();

    success(
        sbpf(&left)
            .args(["init", "demo"])
            .env("CARGO_TARGET_DIR", &target),
    );
    let keypair = target.join("deploy/demo-keypair.json");
    let original = fs::read(&keypair).unwrap();
    let collision = sbpf(&right)
        .args(["init", "demo"])
        .env("CARGO_TARGET_DIR", &target)
        .output()
        .unwrap();
    assert!(!collision.status.success());
    assert!(String::from_utf8_lossy(&collision.stderr).contains("--legacy-deploy-dir"));
    assert!(original == fs::read(&keypair).unwrap(), "keypair changed");
    assert!(!right.join("demo").exists());
    success(
        sbpf(&right)
            .args(["init", "demo", "--legacy-deploy-dir"])
            .env("CARGO_TARGET_DIR", &target),
    );
    assert!(right.join("demo/deploy/demo-keypair.json").is_file());

    fs::remove_dir_all(root).unwrap();
}

#[cfg(unix)]
mod typescript {
    use {super::*, std::os::unix::fs::PermissionsExt};

    const LOCAL: &str = "http://127.0.0.1:8899";
    const CUSTOM: &str = "http://127.0.0.1:9900";
    const MOCHA: &str = "KEYPAIR=$(solana config get | grep Keypair | cut -b 15-) && cross-env \
                         SIGNER=$(cat $KEYPAIR) mocha --import=tsx tests/**/*.ts";

    // Run the real CLI with only these two executables on PATH.
    fn project() -> (PathBuf, PathBuf) {
        let root = temp_dir();
        for (name, args) in [("solana", "${3##*/} $7"), ("yarn", "$* $SBPF_RPC_URL")] {
            let path = root.join(name);
            fs::write(&path, format!("#!/bin/sh\necho \"{args}\" >> calls\n")).unwrap();
            fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
        }
        let mut init = sbpf(&root);
        success(
            init.env("PATH", &root)
                .args(["init", "alpha", "--ts-tests"]),
        );
        (root.join("alpha"), root)
    }

    fn set_script(dir: &Path, test: &str) {
        let json = serde_json::json!({"scripts": {"test": test}});
        fs::write(dir.join("package.json"), json.to_string()).unwrap();
    }

    fn run(dir: &Path, args: &str, error: Option<&str>) -> String {
        let package = dir.join("package.json");
        let before = fs::read(&package).unwrap();
        let log = dir.join("calls");
        fs::write(&log, "").unwrap();
        let mut cmd = sbpf(dir);
        cmd.env("PATH", dir.parent().unwrap());
        let out = cmd.args(args.split_whitespace()).output().unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.success(), error.is_none(), "{args}: {stderr}");
        if let Some(reason) = error {
            assert!(stderr.contains(reason), "{args}: {stderr}");
        }
        assert_eq!(fs::read(package).unwrap(), before);
        fs::read_to_string(log).unwrap()
    }

    fn reject(dir: &Path, args: &str, error: &str) {
        assert_eq!(run(dir, args, Some(error)), "", "unexpected deployment");
    }

    fn full_suite(dir: &Path) {
        let log = run(dir, "e2e", None);
        let mut calls: Vec<_> = log.lines().collect();
        assert_eq!(calls.pop().unwrap(), format!("test {LOCAL}"));
        calls.sort_unstable();
        let expected = ["alpha", "beta"].map(|name| format!("{name}.so {LOCAL}"));
        assert_eq!(calls, expected);
    }

    #[test]
    fn named_and_full_suites() {
        let (dir, root) = project();
        let named = |name: &str, command: &str| {
            let log = run(&dir, &format!("e2e {name}"), None);
            let yarn = format!("{command} tests/{name}.test.ts {LOCAL}");
            assert_eq!(log, format!("{name}.so {LOCAL}\n{yarn}\n"));
        };
        fs::create_dir(dir.join("src/beta")).unwrap();
        let beta = dir.join("src/beta/beta.s");
        fs::write(&beta, "unfinished assembly").unwrap();
        named("alpha", "run test:program");
        assert!(dir.join("target/deploy/alpha.so").is_file());
        assert!(!dir.join("target/deploy/beta.so").exists());
        assert!(!dir.join("target/deploy/beta-keypair.json").exists());

        fs::write(beta, PROGRAM).unwrap();
        fs::write(dir.join("tests/beta.test.ts"), "").unwrap();
        full_suite(&dir);
        let node = "node tests/alpha.test.ts && node tests/beta.test.ts";
        for (script, command) in [(MOCHA, "test --ignore **/* --file"), (node, "node")] {
            set_script(&dir, script);
            named("alpha", command);
            named("beta", command);
            full_suite(&dir);
        }
        set_script(&dir, "node setup.ts && node tests/alpha.test.ts");
        reject(&dir, "e2e alpha", "test:program");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn single_program_fallback_uses_the_deploy_rpc() {
        let (dir, root) = project();
        reject(&dir, "e2e unknown", "not defined");
        fs::remove_file(dir.join("tests/alpha.test.ts")).unwrap();
        reject(&dir, "e2e alpha", "tests/alpha.test.ts");
        set_script(&dir, "run-tests");
        let mainnet = "https://api.mainnet.solana.com";
        for (args, url) in [
            ("e2e alpha http://127.0.0.1:9900", CUSTOM),
            ("e2e alpha d", "https://api.devnet.solana.com"),
            ("e2e alpha t", "https://api.testnet.solana.com"),
            ("e2e alpha m", mainnet),
            ("e2e alpha mainnet", mainnet),
            ("e2e alpha mainnet-beta", mainnet),
            ("e2e", LOCAL),
            ("test", LOCAL),
        ] {
            let calls = run(&dir, args, None);
            assert_eq!(calls, format!("alpha.so {url}\ntest {url}\n"));
        }
        fs::create_dir(dir.join("deploy")).unwrap();
        fs::write(dir.join("deploy/beta.so"), []).unwrap();
        reject(&dir, "--legacy-deploy-dir e2e alpha", "test:program");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn legacy_ids_are_preserved_and_stale_programs_skipped() {
        let (dir, root) = project();
        set_script(&dir, MOCHA);
        fs::rename(dir.join("target/deploy"), dir.join("deploy")).unwrap();
        fs::write(dir.join("deploy/stale.so"), []).unwrap();
        fs::create_dir(dir.join("src/beta")).unwrap();
        fs::write(dir.join("src/beta/beta.s"), PROGRAM).unwrap();
        for name in ["alpha", "beta"] {
            let import = format!(r#"import programSeed from "../deploy/{name}-keypair.json""#);
            fs::write(dir.join(format!("tests/{name}.test.ts")), import).unwrap();
        }
        let old = dir.join("deploy/alpha-keypair.json");
        let current = dir.join("target/deploy/alpha-keypair.json");
        fs::write(&old, "[1,2]").unwrap();
        full_suite(&dir);
        assert!(dir.join("deploy/beta.so").is_file() && !current.exists());
        assert_eq!(fs::read_to_string(old).unwrap(), "[1,2]");
        fs::create_dir(dir.join("target/deploy")).unwrap();
        fs::write(&current, "[1, 2]\n").unwrap();
        run(&dir, "e2e alpha", None);
        fs::write(current, "[5,6]").unwrap();
        reject(&dir, "e2e alpha", "--legacy-deploy-dir");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn failed_legacy_test_removes_only_the_temporary_copy() {
        let (dir, root) = project();
        set_script(&dir, MOCHA);
        let file = dir.join("tests/alpha.test.ts");
        let source = r#"const signerSeed = JSON.parse(process.env.SIGNER!)
const connection = new Connection("http://127.0.0.1:8899", {
    commitment: "confirmed"
})
"#;
        fs::write(&file, source).unwrap();
        let yarn = r#"#!/bin/sh
test "$SBPF_RPC_URL" = "http://127.0.0.1:9900" || exit 2
while IFS= read -r line; do printf '%s\n' "$line"; done < "$5" > observed
exit 1
"#;
        fs::write(root.join("yarn"), yarn).unwrap();
        let log = run(&dir, &format!("e2e alpha {CUSTOM}"), Some("Test failed"));
        assert_eq!(log, format!("alpha.so {CUSTOM}\n"));
        let expected = source.replace(&format!(r#""{LOCAL}""#), "process.env.SBPF_RPC_URL!");
        assert_eq!(fs::read_to_string(dir.join("observed")).unwrap(), expected);
        assert_eq!(fs::read_to_string(file).unwrap(), source);
        assert_eq!(fs::read_dir(dir.join("tests")).unwrap().count(), 1);
        fs::remove_dir_all(root).unwrap();
    }
}
