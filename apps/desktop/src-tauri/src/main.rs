//! CloudDrive Pro — shell desktop (Tauri).
//!
//! IMPORTANTE (ADR-002): este processo é apenas a interface. Toda a lógica de
//! montagem, transferência e cache vive no `clouddrived`; aqui só há o cliente
//! IPC e comandos finos de apresentação.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod commands;

fn main() {
    tracing_subscriber_init();
    tauri::Builder::default()
        .invoke_handler(tauri::generate_handler![
            commands::get_daemon_status,
            commands::start_daemon,
            commands::list_accounts,
            commands::list_drives,
            commands::get_setting,
            commands::set_setting,
            commands::detect_fs_backends,
        ])
        .run(tauri::generate_context!())
        .expect("falha fatal ao executar o aplicativo desktop");
}

fn tracing_subscriber_init() {
    use tracing_subscriber::EnvFilter;
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    tracing_subscriber::fmt().with_env_filter(filter).init();
}
