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
