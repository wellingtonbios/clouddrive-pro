//! clouddrived — ponto de entrada do processo de fundo do CloudDrive Pro.
//!
//! Uso:
//!   clouddrived           executa o daemon em primeiro plano (debug)
//!   clouddrived --version imprime a versão
//!
//! Em produção o daemon é iniciado automaticamente no login (Fase 3) e,
//! futuramente, como serviço do Windows para montagem antes do login (Fase 5).

// Em release o daemon é binário de janela: serviço de fundo puro — jamais
// aloca console. Sem isso, o Windows cria uma janela CMD visível ao iniciar
// no login e fechá-la mata o serviço inteiro (relato real do usuário).
// Os logs não se perdem: vão para arquivo diário no diretório de dados.
// Debug continua console — essencial para desenvolvimento.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use clouddrive_daemon::{init_logging, load_or_create_ipc_token, server, server::DaemonState};
use clouddrive_settings::{paths, SettingsStore};
use std::sync::Arc;
use tokio::sync::watch;
use tracing::{error, info};

#[tokio::main]
async fn main() {
    if std::env::args().any(|a| a == "--version" || a == "-V") {
        println!("clouddrived {}", env!("CARGO_PKG_VERSION"));
        return;
    }

    let _log_guard = match init_logging() {
        Ok(g) => g,
        Err(e) => {
            eprintln!("falha ao inicializar logs: {e}");
            None
        }
    };

    if let Err(e) = run_daemon().await {
        error!(error = %e, "daemon terminou com erro");
        eprintln!("erro fatal: {e}");
        std::process::exit(1);
    }
}

async fn run_daemon() -> clouddrive_core::Result<()> {
    // Credenciais OAuth de desenvolvimento (client_id/secret) — carrega o
    // `.env` da raiz do repositório se as variáveis não estiverem no ambiente.
    // Em produção, os valores cadastrados nas configurações do app prevalecem.
    clouddrive_daemon::accounts::load_dotenv();

    // Instância única: named pipes do Windows aceitam múltiplos servidores
    // no mesmo nome — dois daemons dividem clientes ALEATORIAMENTE (causa de
    // bug real observada: comandos ora caíam em código novo, ora em velho).
    // Antes de subir, sonda como cliente: se alguém responde, já há serviço.
    if let Ok(token) = load_or_create_ipc_token() {
        let probe = tokio::time::timeout(
            std::time::Duration::from_millis(800),
            clouddrive_ipc::connect(token.trim()),
        )
        .await;
        if let Ok(Ok(mut conn)) = probe {
            use clouddrive_ipc::protocol::Request;
            if conn.call(&Request::Ping).await.is_ok() {
                eprintln!("clouddrived já está em execução — encerrando instância duplicada");
                return Ok(());
            }
        }
    }

    let db_path = paths::database_path()?;
    info!(path = %db_path.display(), "abrindo banco de dados");
    let store = SettingsStore::open(&db_path).await?;

    // Migração de credenciais OAuth do ambiente para as configurações
    // persistidas: o app instalado não tem `.env` nem cwd previsível — uma
    // vez importados, os clientes OAuth vivem no banco e a resolução
    // (settings → ambiente) os encontra em qualquer contexto de execução.
    for (setting_key, env_var) in [
        (clouddrive_daemon::accounts::setting_keys::GOOGLE_CLIENT_ID, "GOOGLE_CLIENT_ID"),
        (clouddrive_daemon::accounts::setting_keys::GOOGLE_CLIENT_SECRET, "GOOGLE_CLIENT_SECRET"),
        (clouddrive_daemon::accounts::setting_keys::MICROSOFT_CLIENT_ID, "AZURE_CLIENT_ID"),
    ] {
        let existing: String = store.get_setting(setting_key, String::new()).await.unwrap_or_default();
        if existing.trim().is_empty() {
            if let Ok(value) = std::env::var(env_var) {
                if !value.trim().is_empty() {
                    let _ = store.set_setting(setting_key, &value).await;
                    info!(chave = setting_key, "credencial OAuth importada do ambiente para as configurações");
                }
            }
        }
    }

    let token = load_or_create_ipc_token()?;
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let state = Arc::new(DaemonState::new(store, token, shutdown_tx));

    // Ctrl+C → encerramento limpo: desmontar unidades, liberar locks, fechar IPC.
    let shutdown_tx2 = state.shutdown_tx.clone();
    tokio::spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            info!("Ctrl+C recebido");
            let _ = shutdown_tx2.send(true);
        }
    });

    info!("clouddrived {} iniciado", env!("CARGO_PKG_VERSION"));
    server::run(state, shutdown_rx).await
}
