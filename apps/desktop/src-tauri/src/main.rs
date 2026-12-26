//! CloudDrive Pro — shell desktop (Tauri).
//!
//! IMPORTANTE (ADR-002): este processo é apenas a interface. Toda a lógica de
//! montagem, transferência e cache vive no `clouddrived`; aqui só há o cliente
//! IPC e comandos finos de apresentação.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod commands;

use clouddrive_ipc::protocol::{Request, Response};
use std::time::Duration;
use tauri::Emitter;

fn main() {
    tracing_subscriber_init();
    tauri::Builder::default()
        .setup(|app| {
            spawn_event_forwarder(app.handle().clone());
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            commands::get_daemon_status,
            commands::start_daemon,
            commands::list_accounts,
            commands::list_drives,
            commands::get_setting,
            commands::set_setting,
            commands::detect_fs_backends,
            commands::connect_account,
            commands::open_url,
            commands::disconnect_account,
            commands::list_remote_files,
            commands::get_account_quota,
            commands::list_mounts,
            commands::mount_drive,
            commands::unmount_drive,
            commands::delete_drive,
            commands::create_drive,
            commands::set_drive_automount,
            commands::copy_remote_file,
            commands::list_transfers,
            commands::cancel_transfer,
            commands::list_transfer_history,
            commands::set_transfer_limits,
            commands::list_access_events,
        ])
        .run(tauri::generate_context!())
        .expect("falha fatal ao executar o aplicativo desktop");
}

fn tracing_subscriber_init() {
    use tracing_subscriber::EnvFilter;
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    tracing_subscriber::fmt().with_env_filter(filter).init();
}

/// Mantém uma conexão de eventos com o daemon e reemite tudo como eventos
/// Tauri (`daemon-event`) para o frontend — conta conectada, progresso de
/// transferências, erros de unidade. Se o daemon cair ou ainda não tiver
/// iniciado, reconecta em laço com espera fixa: a UI nunca precisa se
/// preocupar com a topologia da conexão.
fn spawn_event_forwarder(handle: tauri::AppHandle) {
    tauri::async_runtime::spawn(async move {
        loop {
            if let Err(e) = forward_events_once(&handle).await {
                tracing::debug!(erro = %e, "canal de eventos do daemon indisponível — nova tentativa em 5s");
            }
            tokio::time::sleep(Duration::from_secs(5)).await;
        }
    });
}

async fn forward_events_once(handle: &tauri::AppHandle) -> Result<(), String> {
    let token = commands::read_ipc_token()?;
    let mut conn = clouddrive_ipc::connect(&token).await.map_err(|e| e.to_string())?;
    conn.call(&Request::SubscribeEvents).await.map_err(|e| e.to_string())?;
    tracing::info!("assinando eventos do daemon");
    loop {
        match conn.next_event().await {
            Ok(Response::Event { event }) => {
                // O payload é o próprio evento serializado — o frontend
                // discrimina pelo campo `kind` (snake_case).
                if let Err(e) = handle.emit("daemon-event", &event) {
                    tracing::warn!(erro = %e, "falha ao reemitir evento para o frontend");
                }
            }
            Ok(_) => continue, // respostas fora de lugar na conexão de eventos
            Err(e) => return Err(e.to_string()),
        }
    }
}
