//! clouddrive-daemon — o processo de fundo do CloudDrive Pro.
//!
//! Responsabilidades (ADR-002): hospedar as montagens, o motor de
//! transferências, o cache e o servidor IPC. A UI é apenas uma cliente —
//! fechar a janela nunca desmonta unidades nem interrompe transferências.

pub mod accounts;
pub mod lanshare;
pub mod mounts;
pub mod server;
pub mod transfers;

use clouddrive_core::Result;
use clouddrive_settings::paths;
use std::path::PathBuf;

/// Nome do arquivo com o token de autorização do IPC local.
pub const IPC_TOKEN_FILE: &str = "ipc-token";

/// Carrega (ou gera na primeira execução) o token aleatório que protege o IPC.
/// Fica no diretório de dados, que já é restrito ao usuário pelo perfil do SO.
pub fn load_or_create_ipc_token() -> Result<String> {
    let path = token_path()?;
    if let Ok(existing) = std::fs::read_to_string(&path) {
        let trimmed = existing.trim();
        if !trimmed.is_empty() {
            return Ok(trimmed.to_string());
        }
    }
    let bytes: [u8; 32] = rand::random();
    let token: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    std::fs::write(&path, &token)?;
    Ok(token)
}

pub fn token_path() -> Result<PathBuf> {
    Ok(paths::data_dir()?.join(IPC_TOKEN_FILE))
}

/// Inicializa o sistema de logs (seção 23: logs para diagnóstico, sem tokens
/// nem dados sensíveis — ver ADR-006 sobre sanitização).
/// Retorna o guard que mantém o escritor assíncrono vivo.
pub fn init_logging() -> Result<Option<tracing_appender::non_blocking::WorkerGuard>> {
    use tracing_subscriber::EnvFilter;

    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info,clouddrive=debug"));

    // Em testes/desenvolvimento sem diretório de dados, loga só no stdout.
    let log_dir = paths::log_dir();
    match log_dir {
        Ok(dir) => {
            let file_appender = tracing_appender::rolling::daily(dir, "clouddrived.log");
            let (non_blocking, guard) = tracing_appender::non_blocking(file_appender);
            tracing_subscriber::fmt()
                .with_env_filter(filter)
                .with_writer(non_blocking)
                .with_ansi(false)
                .init();
            Ok(Some(guard))
        }
        Err(_) => {
            tracing_subscriber::fmt().with_env_filter(filter).init();
            Ok(None)
        }
    }
}
