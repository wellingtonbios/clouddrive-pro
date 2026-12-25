//! Resolução dos diretórios de dados do aplicativo.
//!
//! Produção: `%APPDATA%\CloudDrivePro` no Windows, XDG no Linux.
//! Desenvolvimento/testes: variável de ambiente `CLOUDDRIVE_DATA_DIR` tem precedência.

use clouddrive_core::{Error, Result};
use std::path::PathBuf;

pub const APP_DIR_NAME: &str = "CloudDrivePro";

fn base_dir() -> Result<PathBuf> {
    if let Ok(dir) = std::env::var("CLOUDDRIVE_DATA_DIR") {
        return Ok(PathBuf::from(dir));
    }
    let proj = directories::ProjectDirs::from("", "", APP_DIR_NAME)
        .ok_or_else(|| Error::Config("não foi possível determinar o diretório de dados do usuário".into()))?;
    Ok(proj.data_dir().to_path_buf())
}

/// Diretório raiz de dados (banco, configurações). Criado se não existir.
pub fn data_dir() -> Result<PathBuf> {
    let dir = base_dir()?;
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

pub fn database_path() -> Result<PathBuf> {
    Ok(data_dir()?.join("clouddrive.db"))
}

pub fn cache_dir() -> Result<PathBuf> {
    let dir = data_dir()?.join("cache");
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

pub fn log_dir() -> Result<PathBuf> {
    let dir = data_dir()?.join("logs");
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Os testes manipulam a variável de ambiente global CLOUDDRIVE_DATA_DIR —
    /// precisam rodar serializados.
    static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn env_lock() -> std::sync::MutexGuard<'static, ()> {
        ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner())
    }

    #[test]
    fn data_dir_respeita_env_override() {
        let _guard = env_lock();
        let tmp = tempfile::tempdir().unwrap();
        std::env::set_var("CLOUDDRIVE_DATA_DIR", tmp.path());
        let dir = data_dir().unwrap();
        assert_eq!(dir, tmp.path());
        std::env::remove_var("CLOUDDRIVE_DATA_DIR");
    }

    #[test]
    fn subdirs_sao_criados() {
        let _guard = env_lock();
        let tmp = tempfile::tempdir().unwrap();
        std::env::set_var("CLOUDDRIVE_DATA_DIR", tmp.path());
        assert!(cache_dir().unwrap().exists());
        assert!(log_dir().unwrap().exists());
        assert!(database_path().unwrap().ends_with("clouddrive.db"));
        std::env::remove_var("CLOUDDRIVE_DATA_DIR");
    }
}
