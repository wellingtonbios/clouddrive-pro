//! mountpoc — prova de conceito da Fase 3: monta uma conta de nuvem real
//! como unidade do Windows via WinFsp.
//!
//! Uso:
//!   mountpoc <conta-id> [letra]     monta a conta (padrão: letra G)
//!
//! A unidade fica viva enquanto o processo rodar; ENTER ou Ctrl+C desmonta
//! limpo. É ferramenta permanente de diagnóstico: permite validar listagem,
//! leitura, escrita e renomeação através do Explorador e da linha de comando
//! contra a nuvem real, sem a UI.

use clouddrive_daemon::{accounts, server::DaemonState};
use clouddrive_mount::{CloudFs, MountBackend, MountOptions, WinfspBackend};
use clouddrive_settings::{SettingsStore, paths};
use std::io::Read;
use std::sync::Arc;

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "info,clouddrive_mount=debug".into()),
        )
        .init();

    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(id_str) = args.first() else {
        eprintln!("uso: mountpoc <conta-id> [letra-de-unidade]");
        std::process::exit(2);
    };
    let Ok(account_id) = uuid::Uuid::parse_str(id_str) else {
        eprintln!("id de conta inválido: {id_str}");
        std::process::exit(2);
    };
    let letter = args
        .get(1)
        .and_then(|s| s.chars().next())
        .unwrap_or('G')
        .to_ascii_uppercase();

    accounts::load_dotenv();
    let db_path = paths::database_path().expect("caminho do banco");
    let store = SettingsStore::open(&db_path).await.expect("abrir banco");
    let (shutdown_tx, _) = tokio::sync::watch::channel(false);
    let state = Arc::new(DaemonState::new(store, "mountpoc".into(), shutdown_tx));

    let provider = match accounts::provider_for(&state, account_id).await {
        Ok(p) => p,
        Err(e) => {
            eprintln!("falha ao construir provedor: {e}");
            std::process::exit(1);
        }
    };

    let account = state
        .store
        .get_account(account_id)
        .await
        .expect("conta")
        .expect("conta existe");
    let label = format!(
        "{} ({})",
        account.label,
        account.remote_user.as_deref().unwrap_or("nuvem")
    );

    let fs = CloudFs::new(provider);
    let backend = match WinfspBackend::new(tokio::runtime::Handle::current()) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(1);
        }
    };

    let availability = backend.availability();
    if !availability.installed {
        eprintln!(
            "WinFsp indisponível: {}",
            availability.blocker.as_deref().unwrap_or("não instalado")
        );
        std::process::exit(1);
    }
    println!("WinFsp {} detectado", availability.version.as_deref().unwrap_or("(versão?)"));

    let options = MountOptions {
        drive_letter: Some(letter),
        mount_dir: None,
        volume_label: label.clone(),
        network_drive: true,
        read_only: false,
    };

    println!("montando '{label}' em {letter}: ...");
    let handle = match backend.mount(Box::new(fs), options).await {
        Ok(h) => h,
        Err(e) => {
            eprintln!("falha ao montar: {e}");
            std::process::exit(1);
        }
    };
    // Terceiro argumento numérico: duração em segundos (modo autônomo para
    // testes); sem ele, ENTER desmonta interativamente.
    let wait_secs: Option<u64> = args.get(2).and_then(|s| s.parse().ok());

    match wait_secs {
        Some(secs) => {
            println!(
                "✓ montado em {} por {secs}s (modo autônomo)",
                handle.mount_point_display()
            );
            tokio::time::sleep(std::time::Duration::from_secs(secs)).await;
        }
        None => {
            println!("✓ montado em {} — ENTER para desmontar", handle.mount_point_display());
            let mut buf = [0u8; 1];
            let _ = std::io::stdin().read(&mut buf);
        }
    }

    println!("desmontando...");
    if let Err(e) = handle.unmount().await {
        eprintln!("falha ao desmontar: {e}");
        std::process::exit(1);
    }
    println!("✓ desmontado limpo");
}
