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

#[derive(Debug, Serialize)]
pub struct CacheStatsView {
    pub used_bytes: u64,
    pub entries: u64,
    pub budget_bytes: u64,
    pub encrypted: bool,
    pub available: bool,
}

#[tauri::command]
pub async fn get_cache_stats() -> Result<CacheStatsView, String> {
    match call_daemon(&Request::GetCacheStats).await {
        Ok(Response::CacheStats { used_bytes, entries, budget_bytes, encrypted }) => {
            Ok(CacheStatsView { used_bytes, entries, budget_bytes, encrypted, available: true })
        }
        Ok(other) => Err(format!("resposta inesperada: {other:?}")),
        Err(e) => Err(e),
    }
}

#[tauri::command]
pub async fn clear_cache() -> Result<(), String> {
    match call_daemon(&Request::ClearCache).await {
        Ok(Response::Ok) => Ok(()),
        Ok(other) => Err(format!("resposta inesperada: {other:?}")),
        Err(e) => Err(e),
    }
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

    let mut cmd = std::process::Command::new(binary);
    // CREATE_NO_WINDOW: mesmo que o binário seja console (build de dev), o
    // Windows não aloca janela visível — o usuário nunca deve ver um CMD do
    // serviço. Em release o daemon já é subsistema Windows (sem console),
    // este flag é a camada extra que impede regressão visual.
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000);
    }
    cmd.spawn().map_err(|e| format!("falha ao iniciar daemon: {e}"))?;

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

/// Ids das unidades montadas neste momento — estado de runtime do daemon.
#[tauri::command]
pub async fn list_mounts() -> Result<Vec<String>, String> {
    match call_daemon(&Request::ListMounts).await? {
        Response::Mounts { ids } => Ok(ids.iter().map(|id| id.to_string()).collect()),
        other => Err(format!("resposta inesperada: {other:?}")),
    }
}

/// Monta uma unidade configurada — a letra aparece no Explorer do Windows.
/// Pode levar alguns segundos (construção do provedor + host WinFsp); por
/// isso o timeout desta operação é maior que o das demais.
#[tauri::command]
pub async fn mount_drive(id: String) -> Result<(), String> {
    let uuid = uuid::Uuid::parse_str(&id).map_err(|_| "identificador de unidade inválido".to_string())?;
    let mut conn = connect().await?;
    let response = tokio::time::timeout(Duration::from_secs(60), conn.call(&Request::MountDrive { id: uuid }))
        .await
        .map_err(|_| "tempo esgotado aguardando montagem — verifique o daemon".to_string())?
        .map_err(|e| e.to_string())?;
    match response {
        Response::Ok => Ok(()),
        Response::Error { message } => Err(message),
        other => Err(format!("resposta inesperada: {other:?}")),
    }
}

#[tauri::command]
pub async fn unmount_drive(id: String) -> Result<(), String> {
    let uuid = uuid::Uuid::parse_str(&id).map_err(|_| "identificador de unidade inválido".to_string())?;
    match call_daemon(&Request::UnmountDrive { id: uuid }).await? {
        Response::Ok => Ok(()),
        Response::Error { message } => Err(message),
        other => Err(format!("resposta inesperada: {other:?}")),
    }
}

/// Remove a configuração de uma unidade — desmonta antes para nunca deixar
/// montagem órfã de configuração.
#[tauri::command]
pub async fn delete_drive(id: String) -> Result<(), String> {
    let uuid = uuid::Uuid::parse_str(&id).map_err(|_| "identificador de unidade inválido".to_string())?;
    let _ = call_daemon(&Request::UnmountDrive { id: uuid }).await;
    match call_daemon(&Request::DeleteDrive { id: uuid }).await? {
        Response::Ok => Ok(()),
        Response::Error { message } => Err(message),
        other => Err(format!("resposta inesperada: {other:?}")),
    }
}

/// Cria a configuração de uma unidade para uma conta: letra escolhida pelo
/// usuário, auto-mount ligado (a unidade volta sozinha ao iniciar) e o
/// provedor derivado da conta — nunca assumido.
#[tauri::command]
pub async fn create_drive(account_id: String, letter: String) -> Result<String, String> {
    let account_uuid = uuid::Uuid::parse_str(&account_id).map_err(|_| "identificador de conta inválido".to_string())?;
    let letter_char = letter.chars().next().filter(|c| c.is_ascii_alphabetic())
        .ok_or_else(|| "letra de unidade inválida".to_string())?;

    let provider = match call_daemon(&Request::ListAccounts).await? {
        Response::Accounts { items } => items
            .iter()
            .find(|a| a.id == account_uuid)
            .map(|a| a.provider)
            .ok_or_else(|| "conta não encontrada — conecte-a primeiro".to_string())?,
        other => return Err(format!("resposta inesperada: {other:?}")),
    };

    let upper = letter_char.to_ascii_uppercase();
    let drive = clouddrive_core::DriveConfig {
        id: uuid::Uuid::new_v4(),
        label: format!("CloudDrive {upper}:"),
        letter: Some(upper),
        mount_dir: None,
        kind: clouddrive_core::MountKind::NetworkDrive,
        provider,
        account_id: account_uuid,
        root_remote_id: String::new(),
        access_mode: clouddrive_core::AccessMode::ReadWrite,
        auto_mount: true,
        cache_policy: clouddrive_core::CachePolicy::default(),
        bandwidth: clouddrive_core::BandwidthLimit::default(),
    };
    let id = drive.id.to_string();
    match call_daemon(&Request::UpsertDrive { drive }).await? {
        Response::Ok => Ok(id),
        Response::Error { message } => Err(message),
        other => Err(format!("resposta inesperada: {other:?}")),
    }
}

/// Atualiza o auto-mount de uma unidade existente (configuração completa é
/// regravada — o protocolo trabalha com o DriveConfig inteiro).
#[tauri::command]
pub async fn set_drive_automount(id: String, enabled: bool) -> Result<(), String> {
    let uuid = uuid::Uuid::parse_str(&id).map_err(|_| "identificador de unidade inválido".to_string())?;
    let mut drive = match call_daemon(&Request::ListDrives).await? {
        Response::Drives { items } => items
            .into_iter()
            .find(|d| d.id == uuid)
            .ok_or_else(|| "unidade não encontrada".to_string())?,
        other => return Err(format!("resposta inesperada: {other:?}")),
    };
    drive.auto_mount = enabled;
    match call_daemon(&Request::UpsertDrive { drive }).await? {
        Response::Ok => Ok(()),
        Response::Error { message } => Err(message),
        other => Err(format!("resposta inesperada: {other:?}")),
    }
}

/// Enfileira cópia de um arquivo entre duas contas de nuvem.
#[tauri::command]
pub async fn copy_remote_file(
    source_account: String,
    source_file: String,
    dest_account: String,
    dest_folder: String,
    is_move: bool,
) -> Result<String, String> {
    let src = uuid::Uuid::parse_str(&source_account).map_err(|_| "conta de origem inválida".to_string())?;
    let dst = uuid::Uuid::parse_str(&dest_account).map_err(|_| "conta de destino inválida".to_string())?;
    match call_daemon(&Request::CopyRemoteFile {
        source_account: src,
        source_file,
        dest_account: dst,
        dest_folder,
        is_move,
    })
    .await?
    {
        Response::TransferEnqueued { id } => Ok(id.to_string()),
        Response::Error { message } => Err(message),
        other => Err(format!("resposta inesperada: {other:?}")),
    }
}

#[tauri::command]
pub async fn list_transfers() -> Result<serde_json::Value, String> {
    match call_daemon(&Request::ListTransfers).await? {
        Response::Transfers { items } => serde_json::to_value(items).map_err(|e| e.to_string()),
        other => Err(format!("resposta inesperada: {other:?}")),
    }
}

#[tauri::command]
pub async fn cancel_transfer(id: String) -> Result<(), String> {
    let uuid = uuid::Uuid::parse_str(&id).map_err(|_| "identificador inválido".to_string())?;
    match call_daemon(&Request::CancelTransfer { id: uuid }).await? {
        Response::Ok => Ok(()),
        Response::Error { message } => Err(message),
        other => Err(format!("resposta inesperada: {other:?}")),
    }
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct LanShareState {
    pub enabled: bool,
    pub port: u16,
    pub token: String,
}

#[tauri::command]
pub async fn get_lan_share() -> Result<LanShareState, String> {
    match call_daemon(&Request::GetLanShare).await? {
        Response::LanShare { enabled, port, token } => Ok(LanShareState { enabled, port, token }),
        other => Err(format!("resposta inesperada: {other:?}")),
    }
}

#[tauri::command]
pub async fn set_lan_share(enabled: bool) -> Result<(), String> {
    match call_daemon(&Request::SetLanShare { enabled }).await? {
        Response::Ok => Ok(()),
        other => Err(format!("resposta inesperada: {other:?}")),
    }
}

#[tauri::command]
pub async fn list_access_events() -> Result<serde_json::Value, String> {
    match call_daemon(&Request::ListAccessEvents { limit: 100 }).await? {
        Response::AccessEvents { items } => serde_json::to_value(items).map_err(|e| e.to_string()),
        other => Err(format!("resposta inesperada: {other:?}")),
    }
}

#[tauri::command]
pub async fn list_transfer_history() -> Result<serde_json::Value, String> {
    match call_daemon(&Request::ListTransferHistory { limit: 30 }).await? {
        Response::TransferHistory { items } => serde_json::to_value(items).map_err(|e| e.to_string()),
        other => Err(format!("resposta inesperada: {other:?}")),
    }
}

#[tauri::command]
pub async fn set_transfer_limits(download_bps: u64, upload_bps: u64) -> Result<(), String> {
    match call_daemon(&Request::SetTransferLimits { download_bps, upload_bps }).await? {
        Response::Ok => Ok(()),
        Response::Error { message } => Err(message),
        other => Err(format!("resposta inesperada: {other:?}")),
    }
}


/// Autostart no login do Windows: chave Run em HKCU — sem serviço, sem
/// administração. O `--minimized` faz a UI nascer escondida na bandeja.
#[cfg(windows)]
fn autostart_entry() -> Result<winreg::RegKey, String> {
    winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER)
        .open_subkey_with_flags(
            r"Software\Microsoft\Windows\CurrentVersion\Run",
            winreg::enums::KEY_READ | winreg::enums::KEY_WRITE,
        )
        .map_err(|e| format!("falha ao abrir registro de autostart: {e}"))
}

#[tauri::command]
pub async fn get_autostart() -> Result<bool, String> {
    #[cfg(windows)]
    {
        let key = autostart_entry()?;
        let value: std::result::Result<String, _> = key.get_value("CloudDrivePro");
        Ok(value.is_ok())
    }
    #[cfg(not(windows))]
    {
        Ok(false)
    }
}

#[tauri::command]
pub async fn set_autostart(enabled: bool) -> Result<(), String> {
    #[cfg(windows)]
    {
        let key = autostart_entry()?;
        if enabled {
            let exe = std::env::current_exe().map_err(|e| e.to_string())?;
            let cmd = format!("\"{}\" --minimized", exe.display());
            key.set_value("CloudDrivePro", &cmd).map_err(|e| format!("falha ao gravar autostart: {e}"))?;
        } else {
            // Ausência é o estado desligado — erro de "não existe" é irrelevante.
            let _ = key.delete_value("CloudDrivePro");
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = enabled;
        Err("autostart ainda não implementado nesta plataforma".into())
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

