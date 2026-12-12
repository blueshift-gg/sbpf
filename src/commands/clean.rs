use {
    super::common::{built_program_files, deploy_dir},
    anyhow::Result,
    std::{fs, io, path::Path},
};

pub fn clean(legacy: bool) -> Result<()> {
    let project = Path::new(".");
    let deploy = deploy_dir(project, legacy)?;
    if !deploy.exists() {
        return Ok(());
    }
    for path in built_program_files(project, &deploy, legacy)? {
        match fs::remove_file(path) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            result => result?,
        }
    }
    Ok(())
}
