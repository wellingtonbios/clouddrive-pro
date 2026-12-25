//! Comandos Tauri expostos à UI — todos delegam ao daemon via IPC.

use clouddrive_ipc::protocol::{DaemonStatus, Request, Response};
use serde::Serialize;
use std::path::PathBuf;
use std::time::Duration;

/// Tempo máximo de espera por resposta do daemon em operações de UI.
const CALL_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Serialize)]
pub struct DaemonConnectionStatus {
    pub online: bool,
    pub status: Option<DaemonStatus>,
    /// Mensagem amigável quando offline — exibida no dashboard.
    pub detail: Option<String>,
}

pub(crate) fn read_ipc_token() -> Result<String, String> {
    let path = clouddrive_settings::paths::data_dir()
        .map_err(|e| e.to_string())?
        .join("ipc-token");
    std::fs::read_to_string(&path)
        .map(|s| s.trim().to_string())
        .map_err(|_| "daemon ainda não foi iniciado nesta máquina".to_string())
}

async fn connect() -> Result<clouddrive_ipc::IpcConnection<clouddrive_ipc::transport::ClientStream>, String> {
    let token = read_ipc_token()?;
    tokio::time::timeout(CALL_TIMEOUT, clouddrive_ipc::connect(&token))
        .await
        .map_err(|_| "tempo esgotado ao conectar ao daemon".to_string())?
        .map_err(|e| e.to_string())
}

async fn call_daemon(request: &Request) -> Result<Response, String> {
    let mut conn = connect().await?;
    tokio::time::timeout(CALL_TIMEOUT, conn.call(request))
        .await
        .map_err(|_| "tempo esgotado aguardando resposta do daemon".to_string())?
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn get_daemon_status() -> DaemonConnectionStatus {
    match call_daemon(&Request::GetStatus).await {
        Ok(Response::Status { status }) => DaemonConnectionStatus { online: true, status: Some(status), detail: None },
        Ok(other) => DaemonConnectionStatus {
            online: false,
            status: None,
            detail: Some(format!("resposta inesperada do daemon: {other:?}")),
        },
        Err(e) => DaemonConnectionStatus { online: false, status: None, detail: Some(e) },
    }
}

/// Inicia o daemon quando não está em execução — procura o binário em
/// ordem: variável de ambiente (dev), lado do executável (produção),
/// diretório target do cargo (dev).
#[tauri::command]
pub async fn start_daemon() -> Result<String, String> {
    // Já está no ar?
    if let Ok(Response::Pong { .. }) = call_daemon(&Request::Ping).await {
        return Ok("daemon já está em execução".into());
    }

    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Ok(custom) = std::env::var("CLOUDDRIVE_DAEMON_PATH") {
        candidates.push(PathBuf::from(custom));
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join(daemon_binary_name()));
        }
    }
    if let Ok(target) = std::env::var("CARGO_TARGET_DIR") {
        candidates.push(PathBuf::from(&target).join("debug").join(daemon_binary_name()));
        candidates.push(PathBuf::from(&target).join("release").join(daemon_binary_name()));
    }
    // Convenção de desenvolvimento deste projeto (ADR-011): target-dir em
    // %USERPROFILE%\.clouddrive-build — ver .cargo/config.toml.
    if let Ok(profile) = std::env::var("USERPROFILE") {
        candidates.push(PathBuf::from(&profile).join(r".clouddrive-build\target\debug").join(daemon_binary_name()));
    }
    #[cfg(not(windows))]
    if let Ok(home) = std::env::var("HOME") {
        candidates.push(PathBuf::from(&home).join(".clouddrive-build/target/debug").join(daemon_binary_name()));
    }

    let binary = candidates
        .iter()
        .find(|p| p.exists())
        .ok_or_else(|| format!("clouddrived não encontrado; procurado em: {}", candidates.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join(", ")))?;

    std::process::Command::new(binary)
        .spawn()
        .map_err(|e| format!("falha ao iniciar daemon: {e}"))?;

    // Aguarda o handshake ficar disponível.
    for _ in 0..50 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        if let Ok(Response::Pong { .. }) = call_daemon(&Request::Ping).await {
            return Ok("daemon iniciado".into());
        }
    }
    Err("daemon foi iniciado mas não respondeu a tempo".into())
}

fn daemon_binary_name() -> &'static str {
    if cfg!(windows) { "clouddrived.exe" } else { "clouddrived" }
}

#[tauri::command]
pub async fn list_accounts() -> Result<serde_json::Value, String> {
    match call_daemon(&Request::ListAccounts).await? {
        Response::Accounts { items } => serde_json::to_value(items).map_err(|e| e.to_string()),
        other => Err(format!("resposta inesperada: {other:?}")),
    }
}

#[tauri::command]
pub async fn list_drives() -> Result<serde_json::Value, String> {
    match call_daemon(&Request::ListDrives).await? {
        Response::Drives { items } => serde_json::to_value(items).map_err(|e| e.to_string()),
        other => Err(format!("resposta inesperada: {other:?}")),
    }
}

#[tauri::command]
pub async fn get_setting(key: String) -> Result<serde_json::Value, String> {
    match call_daemon(&Request::GetSetting { key }).await? {
        Response::Setting { value, .. } => Ok(value),
        other => Err(format!("resposta inesperada: {other:?}")),
    }
}

#[tauri::command]
pub async fn set_setting(key: String, value: serde_json::Value) -> Result<(), String> {
    match call_daemon(&Request::SetSetting { key, value }).await? {
        Response::Ok => Ok(()),
        other => Err(format!("resposta inesperada: {other:?}")),
    }
}

/// Diagnóstico dos backends de filesystem virtual instalados (WinFsp/Dokan/FUSE).
/// Alimenta a tela de diagnóstico e prepara a PoC da Fase 3.
#[tauri::command]
pub async fn detect_fs_backends() -> serde_json::Value {
    serde_json::to_value(clouddrive_mount::detect::detect_backends()).unwrap_or(serde_json::Value::Null)
}

/// Inicia a conexão de uma conta de nuvem. Retorna a URL de autorização que
/// a UI deve abrir no navegador — a conclusão chega pelo evento `daemon-event`.
#[tauri::command]
pub async fn connect_account(provider: String) -> Result<String, String> {
    let kind = match provider.as_str() {
        "google_drive" | "google" => clouddrive_core::ProviderKind::GoogleDrive,
        "one_drive" | "onedrive" | "microsoft" => clouddrive_core::ProviderKind::OneDrive,
        other => return Err(format!("provedor não suportado nesta versão: {other}")),
    };
    match call_daemon(&Request::ConnectAccount { provider: kind }).await? {
        Response::AuthUrl { url, .. } => Ok(url),
        other => Err(format!("resposta inesperada: {other:?}")),
    }
}

/// Abre uma URL no navegador padrão do sistema operacional.
/// O consentimento OAuth pertence ao navegador real do usuário — a webview
/// do app não deve navegar para fora (e o loopback retorna para o daemon).
#[tauri::command]
pub async fn open_url(url: String) -> Result<(), String> {
    if !(url.starts_with("https://") || url.starts_with("http://127.0.0.1") || url.starts_with("http://localhost")) {
        return Err("apenas URLs https (ou loopback de desenvolvimento) podem ser abertas".into());
    }
    #[cfg(target_os = "windows")]
    {
        std::process::Command::new("rundll32")
            .args(["url.dll,FileProtocolHandler", &url])
            .spawn()
            .map_err(|e| format!("falha ao abrir navegador: {e}"))?;
    }
    #[cfg(target_os = "linux")]
    {
        std::process::Command::new("xdg-open")
            .arg(&url)
            .spawn()
            .map_err(|e| format!("falha ao abrir navegador: {e}"))?;
    }
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open")
            .arg(&url)
            .spawn()
            .map_err(|e| format!("falha ao abrir navegador: {e}"))?;
    }
    Ok(())
}

#[tauri::command]
pub async fn disconnect_account(id: String) -> Result<(), String> {
    let uuid = uuid::Uuid::parse_str(&id).map_err(|_| "identificador de conta inválido".to_string())?;
    match call_daemon(&Request::DisconnectAccount { id: uuid }).await? {
        Response::Ok => Ok(()),
        other => Err(format!("resposta inesperada: {other:?}")),
    }
}

/// Lista uma pasta remota de uma conta — navegação real na nuvem.
#[tauri::command]
pub async fn list_remote_files(account_id: String, parent: Option<String>) -> Result<serde_json::Value, String> {
    let uuid = uuid::Uuid::parse_str(&account_id).map_err(|_| "identificador de conta inválido".to_string())?;
    match call_daemon(&Request::ListRemoteFiles { account_id: uuid, parent, page: None }).await? {
        Response::RemoteFiles { entries, next_page } => {
            serde_json::to_value(serde_json::json!({ "entries": entries, "next_page": next_page })).map_err(|e| e.to_string())
        }
        other => Err(format!("resposta inesperada: {other:?}")),
    }
}

#[tauri::command]
pub async fn get_account_quota(account_id: String) -> Result<serde_json::Value, String> {
    let uuid = uuid::Uuid::parse_str(&account_id).map_err(|_| "identificador de conta inválido".to_string())?;
    match call_daemon(&Request::GetAccountQuota { account_id: uuid }).await? {
        Response::QuotaInfo { quota } => serde_json::to_value(quota).map_err(|e| e.to_string()),
        other => Err(format!("resposta inesperada: {other:?}")),
    }
}

