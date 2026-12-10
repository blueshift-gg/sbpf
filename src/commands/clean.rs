use {
    super::common::deploy_dir,
    anyhow::{Error, Result},
    std::{fs, path::Path},
};

pub fn clean() -> Result<(), Error> {
    clean_directory(&deploy_dir(Path::new("."))?, "so")?;
    Ok(())
}

fn clean_directory(path: &Path, extension: &str) -> Result<(), Error> {
    if !path.exists() {
        return Ok(());
    }
    for entry in path.read_dir()? {
        let entry = entry?;
        let path = entry.path();
        if path.is_file()
            && let Some(ext) = path.extension().and_then(|ext| ext.to_str())
            && (extension.is_empty() || ext == extension)
        {
            fs::remove_file(&path)?;
        }
    }
    Ok(())
}
