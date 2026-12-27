//! Servidor IPC do daemon: autenticação por token, despacho de requisições,
//! broadcast de eventos para clientes inscritos.

use clouddrive_auth::{KeyringTokenStore, Session, TokenStore};
use clouddrive_core::Result;
use clouddrive_ipc::protocol::{self, DaemonStatus, Request, Response, PROTOCOL_VERSION};
use clouddrive_ipc::transport::{read_frame, server::IpcListener, write_frame};
use clouddrive_settings::SettingsStore;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Instant;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::{broadcast, watch, Mutex};
use tracing::{debug, info, instrument, warn};
use uuid::Uuid;

/// Capacidade do canal de eventos — clientes lentos perdem eventos antigos
/// em vez de bloquear o daemon (a UI tolera perda; o histórico fica no SQLite).
const EVENT_CHANNEL_CAPACITY: usize = 256;

pub struct DaemonState {
    pub store: SettingsStore,
    pub started: Instant,
    pub auth_token: String,
    pub events: broadcast::Sender<protocol::Response>,
    pub shutdown_tx: watch::Sender<bool>,
    /// Contador de conexões para diagnóstico.
    pub connections: AtomicU64,
    /// Cofre de tokens do sistema operacional (Windows Credential Manager).
    pub token_store: Arc<dyn TokenStore>,
    /// Sessões de token por conta — construídas sob demanda, o cofre
    /// continua sendo a fonte da verdade.
    pub sessions: Mutex<HashMap<Uuid, Arc<Session>>>,
    /// Montagens ativas por id de unidade (DriveConfig). O daemon é o dono:
    /// desmonta tudo no encerramento.
    pub mounts: Mutex<HashMap<Uuid, Box<dyn clouddrive_mount::MountHandle>>>,
    /// Serializa mount/unmount por unidade — corridas duplicariam handles.
    pub mount_lock: Mutex<()>,
    /// Motor de transferências: fila persistente, concorrência e banda.
    pub transfers: crate::transfers::TransferControl,
    /// Cache de disco criptografado compartilhado entre montagens —
    /// inicializado na primeira montagem (a chave vive no cofre do SO).
    pub disk_cache: Mutex<Option<Arc<clouddrive_cache::DiskCache>>>,
    /// Log circular de acessos por processo (seção 9) — alimenta a tela
    /// de monitoramento. Compartilhado por todas as montagens; o drive_id
    /// dentro de cada evento distingue a unidade.
    pub access_log: Arc<clouddrive_monitor::AccessLog>,
    /// Gerenciador de bloqueios compartilhado — inicializado na primeira
    /// montagem com a identidade estável do dispositivo (persistida em
    /// settings) porque o construtor é síncrono.
    pub locks: Mutex<Option<Arc<clouddrive_locking::LockManager>>>,
    /// Canal de parada do compartilhamento LAN quando em execução —
    /// presença do sender indica servidor ativo.
    pub share_stop: Mutex<Option<watch::Sender<bool>>>,
}

impl DaemonState {
    pub fn new(store: SettingsStore, auth_token: String, shutdown_tx: watch::Sender<bool>) -> Self {
        Self::with_token_store(store, auth_token, shutdown_tx, Arc::new(KeyringTokenStore::new()))
    }

    /// Construtor com cofre injetado — os testes usam o cofre em memória.
    pub fn with_token_store(
        store: SettingsStore,
        auth_token: String,
        shutdown_tx: watch::Sender<bool>,
        token_store: Arc<dyn TokenStore>,
    ) -> Self {
        let (events, _) = broadcast::channel(EVENT_CHANNEL_CAPACITY);
        Self {
            store,
            started: Instant::now(),
            auth_token,
            events,
            shutdown_tx,
            connections: AtomicU64::new(0),
            token_store,
            sessions: Mutex::new(HashMap::new()),
            mounts: Mutex::new(HashMap::new()),
            mount_lock: Mutex::new(()),
            transfers: crate::transfers::TransferControl::new(),
            disk_cache: Mutex::new(None),
            access_log: Arc::new(clouddrive_monitor::AccessLog::new(2048)),
            locks: Mutex::new(None),
            share_stop: Mutex::new(None),
        }
    }

    /// Emite um evento para todos os clientes inscritos. Ausência de
    /// assinantes não é erro — eventos são efêmeros por natureza.
    pub fn emit(&self, event: protocol::DaemonEvent) {
        let _ = self.events.send(protocol::Response::Event { event });
    }

    pub async fn status(&self) -> DaemonStatus {
        let accounts = self.store.list_accounts().await.map(|a| a.len()).unwrap_or(0);
        let drives = self.store.list_drives().await.map(|d| d.len()).unwrap_or(0);
        DaemonStatus {
            version: env!("CARGO_PKG_VERSION").into(),
            uptime_secs: self.started.elapsed().as_secs(),
            accounts,
            drives_configured: drives,
            drives_mounted: self.mounts.lock().await.len(),
            transfers_active: 0, // motor de transferências: Fase 4
            cache_bytes: {
                let guard = self.disk_cache.lock().await;
                guard.as_ref().map(|c| c.total_bytes()).unwrap_or(0)
            },
        }
    }
}

/// Executa o laço principal do daemon até receber shutdown.
pub async fn run(state: Arc<DaemonState>, mut shutdown: watch::Receiver<bool>) -> Result<()> {
    let mut listener = IpcListener::bind()?;
    info!(endpoint = %clouddrive_ipc::endpoint_name(), "servidor IPC escutando");

    // Auto-mount em tarefa de fundo: unidades marcadas sobem sem intervenção
    // do usuário — é o que torna a montagem persistente entre reinícios.
    {
        let state = Arc::clone(&state);
        let shutdown_rx = shutdown.clone();
        tokio::spawn(async move { crate::mounts::automount(state, shutdown_rx).await });
    }

    // Motor de transferências: retoma a fila persistida e agenda execuções.
    {
        let state = Arc::clone(&state);
        let shutdown_rx = shutdown.clone();
        tokio::spawn(async move { crate::transfers::worker(state, shutdown_rx).await });
    }

    // Compartilhamento LAN: somente sobe se habilitado nas configurações.
    {
        let state = Arc::clone(&state);
        let shutdown_rx = shutdown.clone();
        tokio::spawn(async move { crate::lanshare::spawn_if_enabled(state, shutdown_rx).await });
    }

    loop {
        tokio::select! {
            _ = shutdown.changed() => {
                info!("encerramento solicitado");
                break;
            }
            accept = listener.accept() => {
                match accept {
                    Ok(stream) => {
                        let state = Arc::clone(&state);
                        tokio::spawn(async move {
                            if let Err(e) = handle_connection(stream, state).await {
                                debug!(error = %e, "conexão IPC encerrada");
                            }
                        });
                    }
                    Err(e) => warn!(error = %e, "falha ao aceitar conexão IPC"),
                }
            }
        }
    }
    // Desmonta tudo antes de morrer — letras mortas no Explorer são o bug
    // operacional mais visível que um daemon de montagem pode ter.
    crate::mounts::unmount_all(&state).await;
    Ok(())
}

#[instrument(skip_all)]
async fn handle_connection<S>(mut stream: S, state: Arc<DaemonState>) -> Result<()>
where
    S: AsyncReadExt + AsyncWriteExt + Unpin + Send + 'static,
{
    state.connections.fetch_add(1, Ordering::Relaxed);

    // 1. Handshake obrigatório — primeiro frame deve ser Hello com o token correto.
    let frame = match read_frame(&mut stream).await? {
        Some(f) => f,
        None => return Ok(()),
    };
    let hello: Request = protocol::decode(&frame)?;
    match hello {
        Request::Hello { auth_token, .. } if auth_token == state.auth_token => {
            let payload = protocol::encode(&Response::HelloOk { version: PROTOCOL_VERSION })?;
            write_frame(&mut stream, &payload).await?;
        }
        Request::Hello { .. } => {
            warn!("tentativa de conexão IPC com token inválido");
            let payload = protocol::encode(&Response::Error { message: "token de autorização inválido".into() })?;
            write_frame(&mut stream, &payload).await?;
            return Ok(());
        }
        _ => {
            let payload = protocol::encode(&Response::Error { message: "primeiro frame deve ser Hello".into() })?;
            write_frame(&mut stream, &payload).await?;
            return Ok(());
        }
    }

    // 2. Laço de requisições; SubscribeEvents passa a intercalar eventos nesta conexão.
    let mut events_rx: Option<broadcast::Receiver<protocol::Response>> = None;
    loop {
        tokio::select! {
            frame = read_frame(&mut stream) => {
                let frame = match frame? {
                    Some(f) => f,
                    None => return Ok(()), // cliente desconectou
                };
                let request: Request = match protocol::decode(&frame) {
                    Ok(r) => r,
                    Err(e) => {
                        let payload = protocol::encode(&Response::Error { message: e.to_string() })?;
                        write_frame(&mut stream, &payload).await?;
                        continue;
                    }
                };

                if matches!(request, Request::SubscribeEvents) {
                    events_rx = Some(state.events.subscribe());
                    let payload = protocol::encode(&Response::Ok)?;
                    write_frame(&mut stream, &payload).await?;
                    continue;
                }

                let is_shutdown = matches!(request, Request::Shutdown);
                let response = dispatch(request, &state).await;
                let payload = protocol::encode(&response)?;
                write_frame(&mut stream, &payload).await?;
                if is_shutdown {
                    return Ok(());
                }
            }
            event = async { events_rx.as_mut().expect("guard garante Some").recv().await }, if events_rx.is_some() => {
                match event {
                    Ok(ev) => {
                        let payload = protocol::encode(&ev)?;
                        write_frame(&mut stream, &payload).await?;
                    }
                    Err(broadcast::error::RecvError::Lagged(n)) => {
                        debug!(perdidos = n, "cliente de eventos lento — eventos antigos descartados");
                    }
                    Err(broadcast::error::RecvError::Closed) => {
                        events_rx = None;
                    }
                }
            }
        }
    }
}

async fn dispatch(request: Request, state: &Arc<DaemonState>) -> Response {
    use clouddrive_core::Error;
    let result: Result<Response> = async {
        match request {
            Request::Hello { .. } => Ok(Response::Error { message: "handshake já concluído".into() }),
            Request::Ping => Ok(Response::Pong { uptime_secs: state.started.elapsed().as_secs() }),
            Request::GetStatus => Ok(Response::Status { status: state.status().await }),
            Request::ListAccounts => Ok(Response::Accounts { items: state.store.list_accounts().await? }),
            Request::ListDrives => Ok(Response::Drives { items: state.store.list_drives().await? }),
            Request::UpsertDrive { drive } => {
                state.store.upsert_drive(&drive).await?;
                Ok(Response::Ok)
            }
            Request::DeleteDrive { id } => {
                state.store.delete_drive(id).await?;
                Ok(Response::Ok)
            }
            Request::GetSetting { key } => {
                let value: serde_json::Value = state.store.get_setting(&key, serde_json::Value::Null).await?;
                Ok(Response::Setting { key, value })
            }
            Request::SetSetting { key, value } => {
                state.store.set_setting(&key, &value).await?;
                // Orçamento do cache vale imediatamente: o cache é
                // compartilhado por todas as montagens e o limite é atômico.
                if key == "cache.budget_mb" {
                    if let Some(mb) = value.as_u64() {
                        if let Some(cache) = state.disk_cache.lock().await.as_ref() {
                            cache.set_max_bytes(mb * 1024 * 1024);
                        }
                    }
                }
                Ok(Response::Ok)
            }
            Request::GetCacheStats => {
                let guard = state.disk_cache.lock().await;
                let (used, entries, budget, encrypted) = match guard.as_ref() {
                    Some(c) => (c.total_bytes(), c.len() as u64, c.max_bytes(), c.is_encrypted()),
                    None => (0, 0, 0, false),
                };
                Ok(Response::CacheStats { used_bytes: used, entries, budget_bytes: budget, encrypted })
            }
            Request::ClearCache => {
                if let Some(cache) = state.disk_cache.lock().await.as_ref() {
                    cache.clear()?;
                }
                Ok(Response::Ok)
            }
            Request::ListMounts => {
                let ids = state.mounts.lock().await.keys().copied().collect();
                Ok(Response::Mounts { ids })
            }
            Request::MountDrive { id } => {
                crate::mounts::mount_drive(state, id).await?;
                state.emit(protocol::DaemonEvent::DriveMounted { id });
                Ok(Response::Ok)
            }
            Request::UnmountDrive { id } => {
                crate::mounts::unmount_drive(state, id).await?;
                state.emit(protocol::DaemonEvent::DriveUnmounted { id });
                Ok(Response::Ok)
            }
            Request::ConnectAccount { provider } => {
                let url = crate::accounts::begin_connect(state, provider).await?;
                Ok(Response::AuthUrl { provider, url })
            }
            Request::DisconnectAccount { id } => {
                crate::accounts::disconnect(state, id).await?;
                state.emit(protocol::DaemonEvent::AccountDisconnected { id });
                Ok(Response::Ok)
            }
            Request::ListRemoteFiles { account_id, parent, page } => {
                let provider = crate::accounts::provider_for(state, account_id).await?;
                // Sem pasta informada, listamos a raiz da conta.
                let parent_id = match parent {
                    Some(p) => p,
                    None => provider.root_id().await?,
                };
                let listing = provider.list_files(&parent_id, page).await?;
                Ok(Response::RemoteFiles {
                    entries: listing.entries,
                    next_page: listing.next_page,
                })
            }
            Request::GetAccountQuota { account_id } => {
                let provider = crate::accounts::provider_for(state, account_id).await?;
                Ok(Response::QuotaInfo { quota: provider.get_quota().await? })
            }
            Request::CopyRemoteFile { source_account, source_file, dest_account, dest_folder, is_move } => {
                let id = crate::transfers::enqueue_copy(state, source_account, source_file, dest_account, dest_folder, is_move).await?;
                Ok(Response::TransferEnqueued { id })
            }
            Request::ListTransfers => {
                let items = state.store.list_transfers().await?;
                Ok(Response::Transfers { items })
            }
            Request::CancelTransfer { id } => {
                crate::transfers::cancel(state, id).await?;
                Ok(Response::Ok)
            }
            Request::ListTransferHistory { limit } => {
                let items = state.store.list_transfer_history(limit).await?;
                Ok(Response::TransferHistory { items })
            }
            Request::ListAccessEvents { limit } => {
                let items = state.access_log.recent(limit as usize);
                Ok(Response::AccessEvents { items })
            }
            Request::GetLanShare => {
                let config = crate::lanshare::load_config(state).await;
                Ok(Response::LanShare { enabled: config.enabled, port: config.port, token: config.token })
            }
            Request::SetLanShare { enabled } => {
                state.store.set_setting("share.enabled", &enabled).await?;
                if enabled {
                    let st = state.clone();
                    let rx = state.shutdown_tx.subscribe();
                    tokio::spawn(async move { crate::lanshare::start(st, rx).await });
                } else {
                    crate::lanshare::stop(state).await;
                }
                state.emit(protocol::DaemonEvent::LanShareChanged { enabled });
                Ok(Response::Ok)
            }
            Request::SetTransferLimits { download_bps, upload_bps } => {
                crate::transfers::set_limits(state, download_bps, upload_bps).await?;
                Ok(Response::Ok)
            }
            Request::SubscribeEvents => Ok(Response::Ok), // tratado no laço da conexão
            Request::Shutdown => {
                let _ = state.shutdown_tx.send(true);
                Ok(Response::Ok)
            }
        }
    }
    .await;

    result.unwrap_or_else(|e: Error| Response::Error { message: e.to_string() })
}
