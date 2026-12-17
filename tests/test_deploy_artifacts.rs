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
#[test]
fn typescript_e2e_deploys_once_and_tests_the_same_rpc() {
    use std::os::unix::fs::PermissionsExt;

    let project = temp_dir();
    fs::create_dir_all(project.join("src/demo")).unwrap();
    fs::write(project.join("src/demo/demo.s"), PROGRAM).unwrap();
    fs::write(project.join("package.json"), "{}").unwrap();

    let bin = project.join("bin");
    fs::create_dir(&bin).unwrap();
    for (name, body) in [
        ("solana", "printf 'deploy %s\\n' \"$7\""),
        ("yarn", "printf 'yarn %s %s\\n' \"$*\" \"$SBPF_RPC_URL\""),
    ] {
        let path = bin.join(name);
        fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    for (args, target, url) in [
        (
            &["e2e", "demo", "http://127.0.0.1:9900"][..],
            "http://127.0.0.1:9900",
            "http://127.0.0.1:9900",
        ),
        (
            &["e2e", "demo", "d"][..],
            "d",
            "https://api.devnet.solana.com",
        ),
        (&["e2e"][..], "localhost", "http://localhost:8899"),
        (&["test"][..], "localhost", "http://localhost:8899"),
    ] {
        let output = sbpf(&project)
            .env("PATH", &bin)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8(output.stdout).unwrap();
        let commands: Vec<_> = stdout
            .lines()
            .filter(|line| line.starts_with("deploy ") || line.starts_with("yarn "))
            .collect();
        assert_eq!(
            commands,
            [format!("deploy {target}"), format!("yarn test {url}")],
            "{args:?}"
        );
    }

    fs::remove_dir_all(project).unwrap();
}
