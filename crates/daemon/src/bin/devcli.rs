//! clouddrive-devcli — ferramenta de desenvolvimento para falar com o daemon.
//!
//! Uso:
//!   devcli ping                        verifica se o daemon responde
//!   devcli status                      status completo do daemon
//!   devcli accounts                    lista contas conectadas
//!   devcli connect google|onedrive     inicia conexão de conta (abre navegador)
//!   devcli disconnect <id>             desconecta uma conta
//!   devcli ls <conta-id> [pasta-id]    lista a pasta remota (raiz por padrão)
//!   devcli quota <conta-id>            cota de armazenamento da conta
//!   devcli drives                      lista unidades configuradas
//!   devcli drive-add <conta-id> <letra>  cria unidade para a conta na letra
//!   devcli drive-del <unidade-id>      desmonta e remove a configuração
//!   devcli mount <unidade-id>          monta a unidade (aparece no Explorer)
//!   devcli unmount <unidade-id>        desmonta a unidade
//!
//! O token IPC é lido do diretório de dados do usuário — o mesmo arquivo
//! que o daemon gera. Ferramenta de desenvolvedor: saída pensada para humanos.

use clouddrive_core::ProviderKind;
use clouddrive_ipc::client;
use clouddrive_ipc::protocol::{DaemonEvent, Request, Response};
use std::time::Duration;

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = run(args).await;
    std::process::exit(code);
}

async fn run(args: Vec<String>) -> i32 {
    let Some(command) = args.first() else {
        usage();
        return 2;
    };
    match command.as_str() {
        "ping" => with_conn(|mut conn| async move {
            match conn.call(&Request::Ping).await {
                Ok(Response::Pong { uptime_secs }) => {
                    println!("daemon respondeu — uptime de {uptime_secs}s");
                    0
                }
                other => {
                    eprintln!("resposta inesperada: {other:?}");
                    1
                }
            }
        })
        .await,
        "status" => with_conn(|mut conn| async move {
            match conn.call(&Request::GetStatus).await {
                Ok(Response::Status { status }) => {
                    println!("versão:            {}", status.version);
                    println!("uptime:            {}s", status.uptime_secs);
                    println!("contas:            {}", status.accounts);
                    println!("unidades conf.:    {}", status.drives_configured);
                    println!("unidades montadas: {}", status.drives_mounted);
                    println!("cache em disco:    {} bytes", status.cache_bytes);
                    0
                }
                other => {
                    eprintln!("resposta inesperada: {other:?}");
                    1
                }
            }
        })
        .await,
        "accounts" => with_conn(|mut conn| async move {
            match conn.call(&Request::ListAccounts).await {
                Ok(Response::Accounts { items }) => {
                    if items.is_empty() {
                        println!("nenhuma conta conectada");
                    }
                    for a in items {
                        println!("{}  {:?}  {}  ({})", a.id, a.provider, a.label, a.remote_user.unwrap_or_default());
                    }
                    0
                }
                other => {
                    eprintln!("resposta inesperada: {other:?}");
                    1
                }
            }
        })
        .await,
        "connect" => {
            let provider = match args.get(1).map(|s| s.as_str()) {
                Some("google") | Some("gdrive") => ProviderKind::GoogleDrive,
                Some("onedrive") | Some("microsoft") | Some("ms") => ProviderKind::OneDrive,
                other => {
                    eprintln!("provedor inválido: {other:?} — use 'google' ou 'onedrive'");
                    return 2;
                }
            };
            connect_flow(provider).await
        }
        "disconnect" => {
            let Some(id) = args.get(1).and_then(|s| uuid::Uuid::parse_str(s).ok()) else {
                eprintln!("uso: devcli disconnect <uuid-da-conta>");
                return 2;
            };
            with_conn(|mut conn| async move {
                match conn.call(&Request::DisconnectAccount { id }).await {
                    Ok(_) => {
                        println!("conta desconectada");
                        0
                    }
                    Err(e) => {
                        eprintln!("erro: {e}");
                        1
                    }
                }
            })
            .await
        }
        "drives" => with_conn(|mut conn| async move {
            match conn.call(&Request::ListDrives).await {
                Ok(Response::Drives { items }) => {
                    if items.is_empty() {
                        println!("nenhuma unidade configurada — use drive-add");
                    }
                    for d in items {
                        println!("{}  {}  {}  (conta {})", d.id, d.mount_point_display(), d.label, d.account_id);
                    }
                    0
                }
                other => {
                    eprintln!("resposta inesperada: {other:?}");
                    1
                }
            }
        })
        .await,
        "drive-add" => {
            let (Some(account_id), Some(letter)) = (
                args.get(1).and_then(|s| uuid::Uuid::parse_str(s).ok()),
                args.get(2).and_then(|s| s.chars().next()),
            ) else {
                eprintln!("uso: devcli drive-add <uuid-da-conta> <letra>");
                return 2;
            };
            with_conn(|mut conn| async move {
                // O provedor da unidade é o da conta — derivar em vez de
                // assumir evita configurações incoerentes silenciosas.
                let provider = match conn.call(&Request::ListAccounts).await {
                    Ok(Response::Accounts { items }) => match items.iter().find(|a| a.id == account_id) {
                        Some(a) => a.provider,
                        None => {
                            eprintln!("conta {account_id} não existe — conecte primeiro (devcli accounts)");
                            return 1;
                        }
                    },
                    other => {
                        eprintln!("falha ao consultar contas: {other:?}");
                        return 1;
                    }
                };
                let drive = clouddrive_core::DriveConfig {
                    id: uuid::Uuid::new_v4(),
                    label: format!("CloudDrive {letter}:"),
                    letter: Some(letter.to_ascii_uppercase()),
                    mount_dir: None,
                    kind: clouddrive_core::MountKind::NetworkDrive,
                    provider,
                    account_id,
                    root_remote_id: String::new(),
                    access_mode: clouddrive_core::AccessMode::ReadWrite,
                    // auto-mount por padrão: a expectativa do produto é que a
                    // unidade volte sozinha após reiniciar o daemon/máquina.
                    auto_mount: true,
                    cache_policy: clouddrive_core::CachePolicy::default(),
                    bandwidth: clouddrive_core::BandwidthLimit::default(),
                };
                let id = drive.id;
                match conn.call(&Request::UpsertDrive { drive }).await {
                    Ok(Response::Ok) => {
                        println!("unidade criada: {id}");
                        0
                    }
                    other => {
                        eprintln!("erro ao criar unidade: {other:?}");
                        1
                    }
                }
            })
            .await
        }
        "mount" => {
            let Some(id) = args.get(1).and_then(|s| uuid::Uuid::parse_str(s).ok()) else {
                eprintln!("uso: devcli mount <uuid-da-unidade>");
                return 2;
            };
            with_conn(|mut conn| async move {
                match conn.call(&Request::MountDrive { id }).await {
                    Ok(Response::Ok) => {
                        println!("unidade montada — verifique o Explorer");
                        0
                    }
                    Ok(Response::Error { message }) => {
                        eprintln!("falha ao montar: {message}");
                        1
                    }
                    other => {
                        eprintln!("resposta inesperada: {other:?}");
                        1
                    }
                }
            })
            .await
        }
        "unmount" => {
            let Some(id) = args.get(1).and_then(|s| uuid::Uuid::parse_str(s).ok()) else {
                eprintln!("uso: devcli unmount <uuid-da-unidade>");
                return 2;
            };
            with_conn(|mut conn| async move {
                match conn.call(&Request::UnmountDrive { id }).await {
                    Ok(Response::Ok) => {
                        println!("unidade desmontada");
                        0
                    }
                    other => {
                        eprintln!("erro: {other:?}");
                        1
                    }
                }
            })
            .await
        }
        "drive-del" => {
            let Some(id) = args.get(1).and_then(|s| uuid::Uuid::parse_str(s).ok()) else {
                eprintln!("uso: devcli drive-del <uuid-da-unidade>");
                return 2;
            };
            with_conn(|mut conn| async move {
                // Desmontar antes é o caminho seguro: a config some junto com
                // a letra, nunca deixando uma montagem órfã de configuração.
                let _ = conn.call(&Request::UnmountDrive { id }).await;
                match conn.call(&Request::DeleteDrive { id }).await {
                    Ok(Response::Ok) => {
                        println!("unidade removida");
                        0
                    }
                    other => {
                        eprintln!("erro: {other:?}");
                        1
                    }
                }
            })
            .await
        }
        "ls" => {
            let Some(account_id) = args.get(1).and_then(|s| uuid::Uuid::parse_str(s).ok()) else {
                eprintln!("uso: devcli ls <uuid-da-conta> [pasta-id]");
                return 2;
            };
            let parent = args.get(2).cloned();
            with_conn(|mut conn| async move {
                match conn
                    .call(&Request::ListRemoteFiles {
                        account_id,
                        parent,
                        page: None,
                    })
                    .await
                {
                    Ok(Response::RemoteFiles { entries, next_page }) => {
                        println!("{} itens:", entries.len());
                        for e in &entries {
                            let kind = match e.kind {
                                clouddrive_core::FileKind::Folder => "<pasta> ",
                                clouddrive_core::FileKind::File => "        ",
                                clouddrive_core::FileKind::Shortcut => "<atalho>",
                            };
                            println!("  {} {:>12}  {}  ({})", kind, e.size, e.name, e.id);
                        }
                        if next_page.is_some() {
                            println!("  … há mais itens (paginação disponível)");
                        }
                        0
                    }
                    other => {
                        eprintln!("resposta inesperada: {other:?}");
                        1
                    }
                }
            })
            .await
        }
        "quota" => {
            let Some(account_id) = args.get(1).and_then(|s| uuid::Uuid::parse_str(s).ok()) else {
                eprintln!("uso: devcli quota <uuid-da-conta>");
                return 2;
            };
            with_conn(|mut conn| async move {
                match conn.call(&Request::GetAccountQuota { account_id }).await {
                    Ok(Response::QuotaInfo { quota }) => {
                        let fmt = |n: Option<u64>| n.map(|v| format!("{:.1} GB", v as f64 / 1e9)).unwrap_or_else(|| "?".into());
                        println!("total: {}  usado: {}  disponível: {}", fmt(quota.total_bytes), fmt(quota.used_bytes), fmt(quota.available_bytes()));
                        0
                    }
                    other => {
                        eprintln!("resposta inesperada: {other:?}");
                        1
                    }
                }
            })
            .await
        }
        "copy" | "move" => {
            // devcli copy|move <conta-origem> <arquivo-ou-pasta-id> <conta-destino> <pasta-id>
            let is_move = command.as_str() == "move";
            let (Some(src_acc), Some(src_file), Some(dst_acc), Some(dst_folder)) = (
                args.get(1).and_then(|s| uuid::Uuid::parse_str(s).ok()),
                args.get(2).cloned(),
                args.get(3).and_then(|s| uuid::Uuid::parse_str(s).ok()),
                args.get(4).cloned(),
            ) else {
                eprintln!("uso: devcli copy|move <conta-origem> <arquivo-ou-pasta-id> <conta-destino> <pasta-destino-id>");
                return 2;
            };
            with_conn(|mut conn| async move {
                match conn
                    .call(&Request::CopyRemoteFile {
                        source_account: src_acc,
                        source_file: src_file,
                        dest_account: dst_acc,
                        dest_folder: dst_folder,
                        is_move,
                    })
                    .await
                {
                    Ok(Response::TransferEnqueued { id }) => {
                        println!("transferência enfileirada: {id} — acompanhe com 'devcli transfers'");
                        0
                    }
                    Ok(Response::Error { message }) => {
                        eprintln!("falha ao enfileirar: {message}");
                        1
                    }
                    other => {
                        eprintln!("resposta inesperada: {other:?}");
                        1
                    }
                }
            })
            .await
        }
        "transfers" => with_conn(|mut conn| async move {
            match conn.call(&Request::ListTransfers).await {
                Ok(Response::Transfers { items }) => {
                    if items.is_empty() {
                        println!("fila vazia");
                    }
                    for t in items {
                        let pct = t.transferred_bytes.checked_mul(100).and_then(|x| x.checked_div(t.total_bytes.max(1))).unwrap_or(0);
                        println!(
                            "{}  {:?}  {} → {}  {}% ({}/{})",
                            t.id, t.state, t.source.display_path, t.destination.display_path, pct, t.transferred_bytes, t.total_bytes
                        );
                    }
                    0
                }
                other => {
                    eprintln!("resposta inesperada: {other:?}");
                    1
                }
            }
        })
        .await,
        "cache" => {
            let action = args.get(1).map(String::as_str).unwrap_or("stats").to_string();
            let budget_mb: Option<u64> = args.get(2).and_then(|v| v.parse().ok());
            with_conn(|mut conn| async move {
                match action.as_str() {
                    "stats" => match conn.call(&Request::GetCacheStats).await {
                        Ok(Response::CacheStats { used_bytes, entries, budget_bytes, encrypted }) => {
                            println!("uso:         {} bytes ({} objetos)", used_bytes, entries);
                            println!("orçamento:   {} bytes", budget_bytes);
                            println!("criptografia: {}", if encrypted { "ativa" } else { "inativa/ausente" });
                            0
                        }
                        other => { eprintln!("resposta inesperada: {other:?}"); 1 }
                    },
                    "clear" => match conn.call(&Request::ClearCache).await {
                        Ok(Response::Ok) => { println!("cache esvaziado"); 0 }
                        other => { eprintln!("resposta inesperada: {other:?}"); 1 }
                    },
                    "budget" => {
                        let mb: u64 = budget_mb.unwrap_or(2048);
                        match conn.call(&Request::SetSetting { key: "cache.budget_mb".into(), value: serde_json::json!(mb) }).await {
                            Ok(Response::Ok) => { println!("orçamento ajustado para {} MB (imediato)", mb); 0 }
                            other => { eprintln!("resposta inesperada: {other:?}"); 1 }
                        }
                    }
                    _ => { eprintln!("uso: devcli cache [stats|clear|budget <MB>]"); 2 }
                }
            })
            .await
        }
        "share" => {
            let enabled = args.get(1).map(|a| a == "on").unwrap_or(false);
            with_conn(|mut conn| async move {
                if args.get(1).is_none() {
                    match conn.call(&Request::GetLanShare).await {
                        Ok(Response::LanShare { enabled, port, token }) => {
                            println!("compartilhamento: {} porta {} token {}", if enabled { "ligado" } else { "desligado" }, port, token);
                            0
                        }
                        other => { eprintln!("resposta inesperada: {other:?}"); 1 }
                    }
                } else {
                    match conn.call(&Request::SetLanShare { enabled }).await {
                        Ok(Response::Ok) => {
                            println!("compartilhamento {}", if enabled { "ligado" } else { "desligado" });
                            0
                        }
                        other => { eprintln!("resposta inesperada: {other:?}"); 1 }
                    }
                }
            })
            .await
        }
        "access" => with_conn(|mut conn| async move {
            match conn.call(&Request::ListAccessEvents { limit: 30 }).await {
                Ok(Response::AccessEvents { items }) => {
                    if items.is_empty() {
                        println!("nenhum evento de acesso registrado ainda");
                    }
                    for e in items {
                        println!(
                            "{}  {:?}  {}  {} (pid {})  {} bytes{}",
                            e.at.format("%H:%M:%S"),
                            e.operation,
                            e.process_name.as_deref().unwrap_or("?"),
                            e.path,
                            e.pid,
                            e.bytes,
                            if e.success { "" } else { "  FALHOU" }
                        );
                    }
                    0
                }
                other => {
                    eprintln!("resposta inesperada: {other:?}");
                    1
                }
            }
        })
        .await,
        "history" => with_conn(|mut conn| async move {
            match conn.call(&Request::ListTransferHistory { limit: 20 }).await {
                Ok(Response::TransferHistory { items }) => {
                    for h in items {
                        println!(
                            "{:?}  {} → {}  ({} bytes)  {:?}{}",
                            h.kind,
                            h.source_display,
                            h.destination_display,
                            h.size_bytes,
                            h.status,
                            h.error.map(|e| format!(" — {e}")).unwrap_or_default()
                        );
                    }
                    0
                }
                other => {
                    eprintln!("resposta inesperada: {other:?}");
                    1
                }
            }
        })
        .await,
        other => {
            eprintln!("comando desconhecido: {other}");
            usage();
            2
        }
    }
}

fn usage() {
    eprintln!("uso: devcli <ping|status|accounts|connect|disconnect|ls|quota> — ver cabeçalho do código-fonte");
}

/// Lê o token IPC do diretório de dados e executa a operação com conexão pronta.
async fn with_conn<F, Fut>(f: F) -> i32
where
    F: FnOnce(client::IpcConnection<clouddrive_ipc::transport::ClientStream>) -> Fut,
    Fut: std::future::Future<Output = i32>,
{
    let token = match read_token() {
        Ok(t) => t,
        Err(e) => {
            eprintln!("não foi possível ler o token IPC: {e}");
            eprintln!("o daemon está rodando? (cargo run -p clouddrive-daemon --bin clouddrived)");
            return 1;
        }
    };
    match client::connect(&token).await {
        Ok(conn) => f(conn).await,
        Err(e) => {
            eprintln!("falha ao conectar no daemon: {e}");
            1
        }
    }
}

fn read_token() -> clouddrive_core::Result<String> {
    let path = clouddrive_daemon::token_path()?;
    Ok(std::fs::read_to_string(path)?.trim().to_string())
}

/// Fluxo completo de conexão: pede a URL ao daemon, abre o navegador e
/// aguarda o evento de conclusão numa segunda conexão de eventos.
async fn connect_flow(provider: ProviderKind) -> i32 {
    let token = match read_token() {
        Ok(t) => t,
        Err(e) => {
            eprintln!("não foi possível ler o token IPC: {e}");
            return 1;
        }
    };
    let mut conn = match client::connect(&token).await {
        Ok(c) => c,
        Err(e) => {
            eprintln!("falha ao conectar no daemon: {e}");
            return 1;
        }
    };

    let url = match conn.call(&Request::ConnectAccount { provider }).await {
        Ok(Response::AuthUrl { url, .. }) => url,
        other => {
            eprintln!("falha ao iniciar conexão: {other:?}");
            return 1;
        }
    };

    println!("abra esta URL no navegador para autorizar:\n\n  {url}\n");
    if let Err(e) = open_browser(&url) {
        println!("(não consegui abrir o navegador automaticamente: {e})");
    }
    println!("aguardando conclusão (até 5 minutos)…");

    // Segunda conexão exclusiva para eventos.
    let mut events = match client::connect(&token).await {
        Ok(c) => c,
        Err(e) => {
            eprintln!("falha ao abrir conexão de eventos: {e}");
            return 1;
        }
    };
    if let Err(e) = events.call(&Request::SubscribeEvents).await {
        eprintln!("falha ao assinar eventos: {e}");
        return 1;
    }

    let wait = async {
        loop {
            match events.next_event().await {
                Ok(Response::Event {
                    event: DaemonEvent::AccountConnected { account },
                }) => {
                    println!("\n✓ conta conectada: {} ({})", account.label, account.id);
                    println!("  usuário remoto: {}", account.remote_user.unwrap_or_else(|| "?".into()));
                    return 0;
                }
                Ok(Response::Event {
                    event: DaemonEvent::AccountConnectFailed { message, .. },
                }) => {
                    eprintln!("\n✗ conexão falhou: {message}");
                    return 1;
                }
                Ok(_) => continue, // outros eventos: ignorar
                Err(e) => {
                    eprintln!("\nerro aguardando evento: {e}");
                    return 1;
                }
            }
        }
    };
    match tokio::time::timeout(Duration::from_secs(5 * 60), wait).await {
        Ok(code) => code,
        Err(_) => {
            eprintln!("\ntempo esgotado aguardando a autorização");
            1
        }
    }
}

/// Abre uma URL no navegador padrão do sistema, por plataforma.
fn open_browser(url: &str) -> std::io::Result<()> {
    #[cfg(target_os = "windows")]
    {
        // rundll32 url.dll evita interpretação de metacaracteres do cmd.
        std::process::Command::new("rundll32")
            .args(["url.dll,FileProtocolHandler", url])
            .spawn()?;
    }
    #[cfg(target_os = "linux")]
    {
        std::process::Command::new("xdg-open").arg(url).spawn()?;
    }
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open").arg(url).spawn()?;
    }
    Ok(())
}
