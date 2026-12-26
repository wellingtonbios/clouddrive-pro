//! Orquestração de transferências dentro do daemon (seção 5).
//!
//! O daemon é o dono da fila: sobrevive à UI, retoma tarefas interrompidas
//! na subida e limita concorrência. Cada execução roda em tarefa tokio
//! própria; o scheduler acorda por notificação (nova tarefa enfileirada ou
//! execução terminada) — nunca por polling quente.

use clouddrive_core::{Error, Result};
use clouddrive_ipc::protocol::{self, DaemonEvent};
use clouddrive_transfer::{
    execute_transfer, ExecutionContext, ProviderFactory, RateLimiter, TransferEndpoint, TransferHistoryEntry,
    TransferKind, TransferState, TransferTask,
};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{watch, Mutex, Notify};
use tracing::{debug, info, warn};
use uuid::Uuid;

use crate::server::DaemonState;

/// Transferências simultâneas — suficiente para saturar banda típica sem
/// multiplicar consumo de memória em buffers de upload multipart.
const MAX_CONCURRENT: usize = 3;
/// Intervalo mínimo entre eventos de progresso por tarefa — chunks chegam
/// a dezenas por segundo; a UI precisa de atualizações fluidas, não de spam.
const PROGRESS_EVENT_INTERVAL: Duration = Duration::from_millis(300);

/// Chaves de configuração dos limites globais de banda (bytes/s, 0 = livre).
pub mod setting_keys {
    pub const DOWNLOAD_BPS: &str = "transfer.download_bps";
    pub const UPLOAD_BPS: &str = "transfer.upload_bps";
}

/// Implementação da fábrica de provedores sobre as contas do daemon.
struct DaemonProviderFactory {
    state: Arc<DaemonState>,
}

#[async_trait::async_trait]
impl ProviderFactory for DaemonProviderFactory {
    async fn provider_for(&self, account_id: Uuid) -> Result<Arc<dyn clouddrive_core::StorageProvider>> {
        crate::accounts::provider_for(&self.state, account_id).await
    }
}

/// Estado vivo do motor dentro do daemon.
pub struct TransferControl {
    /// Acorda o scheduler quando há trabalho novo ou execução terminada.
    pub wake: Notify,
    /// Flags de cancelamento por tarefa em execução.
    cancels: Mutex<HashMap<Uuid, Arc<AtomicBool>>>,
    /// Quantas execuções estão vivas agora — base do controle de concorrência.
    active: AtomicU64,
    /// Limitadores agregados: o limite vale para o conjunto das transferências.
    pub download_limiter: RateLimiter,
    pub upload_limiter: RateLimiter,
}

impl Default for TransferControl {
    fn default() -> Self {
        Self::new()
    }
}

impl TransferControl {
    pub fn new() -> Self {
        Self {
            wake: Notify::new(),
            cancels: Mutex::new(HashMap::new()),
            active: AtomicU64::new(0),
            download_limiter: RateLimiter::unlimited(),
            upload_limiter: RateLimiter::unlimited(),
        }
    }
}

/// Enfileira uma cópia nuvem→nuvem. Resolve o tamanho real na origem para
/// o progresso percentual ser verdadeiro desde o primeiro chunk.
pub async fn enqueue_copy(
    state: &Arc<DaemonState>,
    source_account: Uuid,
    source_file: String,
    dest_account: Uuid,
    dest_folder: String,
) -> Result<Uuid> {
    let provider = crate::accounts::provider_for(state, source_account).await?;
    let meta = provider.get_metadata(&source_file).await?;
    if meta.kind != clouddrive_core::FileKind::File {
        return Err(Error::InvalidInput(
            "somente arquivos avulsos por enquanto — cópia de pastas inteiras chega com a sincronização".into(),
        ));
    }

    let task = TransferTask::new(
        TransferKind::Copy,
        TransferEndpoint {
            account_id: Some(source_account),
            locator: source_file,
            display_path: meta.name.clone(),
        },
        TransferEndpoint {
            account_id: Some(dest_account),
            locator: dest_folder,
            display_path: meta.name,
        },
        meta.size,
    );
    let id = task.id;
    state.store.upsert_transfer(&task).await?;
    state.transfers.wake.notify_one();
    info!(tarefa = %id, arquivo = %task.source.display_path, "transferência enfileirada");
    Ok(id)
}

/// Cancelamento cooperativo: a execução para no próximo chunk.
pub async fn cancel(state: &Arc<DaemonState>, id: Uuid) -> Result<()> {
    if let Some(flag) = state.transfers.cancels.lock().await.get(&id) {
        flag.store(true, Ordering::SeqCst);
    }
    // Tarefa ainda pendente: terminal imediato, sem execução.
    if let Some(mut task) = load_task(state, id).await? {
        if task.state == TransferState::Pending {
            finish_terminal(state, &mut task, TransferState::Cancelled, None).await;
        }
    }
    Ok(())
}

async fn load_task(state: &Arc<DaemonState>, id: Uuid) -> Result<Option<TransferTask>> {
    Ok(state.store.list_transfers().await?.into_iter().find(|t| t.id == id))
}

/// Laço do motor: retoma interrompidas, agenda pendentes até o teto de
/// concorrência e dorme entre eventos. Roda até o shutdown do daemon.
pub async fn worker(state: Arc<DaemonState>, mut shutdown: watch::Receiver<bool>) {
    apply_saved_limits(&state).await;

    // Retomada (seção 5): execuções que estavam "running" quando o daemon
    // morreu voltam para pending — o streaming recomeça do zero de forma
    // honesta (retomada fina por sessão de upload fica para iteração futura).
    match state.store.list_transfers().await {
        Ok(tasks) => {
            for mut task in tasks.into_iter().filter(|t| t.state == TransferState::Running) {
                task.state = TransferState::Pending;
                task.error = Some("retomada após reinício do serviço".into());
                if let Err(e) = state.store.upsert_transfer(&task).await {
                    warn!(erro = %e, "falha ao rearmar transferência interrompida");
                }
            }
        }
        Err(e) => warn!(erro = %e, "falha ao ler fila de transferências na subida"),
    }

    loop {
        if *shutdown.borrow() {
            info!("motor de transferências encerrando");
            return;
        }

        // Agenda o que couber nos slots de concorrência.
        match schedule_pending(&state).await {
            Ok(_) => {}
            Err(e) => warn!(erro = %e, "falha no agendamento de transferências"),
        }

        // Dorme até: trabalho novo, execução terminando ou shutdown.
        tokio::select! {
            _ = shutdown.changed() => {
                info!("motor de transferências encerrando");
                return;
            }
            _ = state.transfers.wake.notified() => {}
            // Rede de segurança: se uma notificação se perder, o motor nunca
            // dorme para sempre — um tick lento reexamina a fila.
            _ = tokio::time::sleep(Duration::from_secs(5)) => {}
        }
    }
}

async fn schedule_pending(state: &Arc<DaemonState>) -> Result<()> {
    let active = state.transfers.active.load(Ordering::SeqCst) as usize;
    let mut slots = MAX_CONCURRENT.saturating_sub(active);
    if slots == 0 {
        return Ok(());
    }
    for task in state.store.list_transfers().await? {
        if slots == 0 {
            break;
        }
        if task.state != TransferState::Pending {
            continue;
        }
        slots -= 1;
        spawn_execution(state.clone(), task).await;
    }
    Ok(())
}

async fn spawn_execution(state: Arc<DaemonState>, mut task: TransferTask) {
    task.state = TransferState::Running;
    task.error = None;
    if let Err(e) = state.store.upsert_transfer(&task).await {
        warn!(erro = %e, "falha ao marcar transferência como running");
        return;
    }

    let cancel = Arc::new(AtomicBool::new(false));
    state.transfers.cancels.lock().await.insert(task.id, cancel.clone());
    state.transfers.active.fetch_add(1, Ordering::SeqCst);
    let started_at = chrono::Utc::now();

    let exec_state = state.clone();
    tokio::spawn(async move {
        let task_id = task.id;
        let total = task.total_bytes;

        // Progresso com throttle de eventos: sempre emite o primeiro e
        // respeita o intervalo mínimo para os demais.
        let last_emit = Arc::new(Mutex::new(Instant::now() - PROGRESS_EVENT_INTERVAL));
        let progress_state = exec_state.clone();
        let progress: Arc<dyn Fn(u64) + Send + Sync> = Arc::new(move |transferred| {
            let state = progress_state.clone();
            let last_emit = last_emit.clone();
            // O callback é síncrono (vem de dentro do stream) — a emissão
            // assíncrona acontece em tarefa filha descartável.
            tokio::spawn(async move {
                let mut last = last_emit.lock().await;
                if last.elapsed() < PROGRESS_EVENT_INTERVAL && transferred < total {
                    return;
                }
                *last = Instant::now();
                state.emit(DaemonEvent::TransferProgress { id: task_id, transferred, total });
                // Persistência oportunista do progresso — retomada grosseira
                // usa transferred_bytes apenas como indicador, não como offset.
                if let Ok(mut t) = load_task(&state, task_id).await {
                    if let Some(t) = t.as_mut() {
                        t.transferred_bytes = transferred;
                        let _ = state.store.upsert_transfer(t).await;
                    }
                }
            });
        });

        let ctx = ExecutionContext {
            factory: Arc::new(DaemonProviderFactory { state: exec_state.clone() }),
            download_limiter: exec_state.transfers.download_limiter.clone(),
            upload_limiter: exec_state.transfers.upload_limiter.clone(),
        };

        let outcome = execute_transfer(&task, &ctx, progress, cancel.clone()).await;

        // Teardown: devolve o slot, limpa a flag e acorda o scheduler.
        exec_state.transfers.active.fetch_sub(1, Ordering::SeqCst);
        exec_state.transfers.cancels.lock().await.remove(&task_id);

        let was_cancelled = cancel.load(Ordering::SeqCst);
        match outcome {
            Ok(_) => {
                finish_terminal(&exec_state, &mut task, TransferState::Completed, None).await;
                exec_state.emit(DaemonEvent::TransferFinished { id: task_id, success: true, error: None });
                info!(tarefa = %task_id, "transferência concluída");
            }
            Err(e) if was_cancelled || matches!(e, Error::Cancelled) => {
                finish_terminal(&exec_state, &mut task, TransferState::Cancelled, None).await;
                exec_state.emit(DaemonEvent::TransferFinished { id: task_id, success: false, error: Some("cancelada".into()) });
                info!(tarefa = %task_id, "transferência cancelada");
            }
            Err(e) => {
                let msg = e.to_string();
                finish_terminal(&exec_state, &mut task, TransferState::Failed, Some(msg.clone())).await;
                exec_state.emit(DaemonEvent::TransferFinished { id: task_id, success: false, error: Some(msg.clone()) });
                warn!(tarefa = %task_id, erro = %msg, "transferência falhou");
            }
        }
        let _ = started_at;
        exec_state.transfers.wake.notify_one();
    });
}

/// Fechamento terminal: grava no histórico imutável e tira da fila ativa.
async fn finish_terminal(state: &Arc<DaemonState>, task: &mut TransferTask, final_state: TransferState, error: Option<String>) {
    task.state = final_state;
    task.error = error.clone();
    let entry = TransferHistoryEntry {
        id: task.id,
        kind: task.kind,
        source_display: task.source.display_path.clone(),
        destination_display: task.destination.display_path.clone(),
        size_bytes: task.total_bytes,
        status: final_state,
        error,
        started_at: chrono::Utc::now(),
        finished_at: chrono::Utc::now(),
    };
    if let Err(e) = state.store.record_transfer_history(&entry).await {
        warn!(erro = %e, "falha ao gravar histórico de transferência");
    }
    if let Err(e) = state.store.delete_transfer(task.id).await {
        warn!(erro = %e, "falha ao limpar transferência da fila");
    }
}

/// Aplica os limites de banda salvos nas configurações aos limitadores vivos.
pub async fn apply_saved_limits(state: &Arc<DaemonState>) {
    let download = state.store.get_setting(setting_keys::DOWNLOAD_BPS, 0u64).await.unwrap_or(0);
    let upload = state.store.get_setting(setting_keys::UPLOAD_BPS, 0u64).await.unwrap_or(0);
    state.transfers.download_limiter.set_rate(download);
    state.transfers.upload_limiter.set_rate(upload);
    debug!(download, upload, "limites de banda aplicados");
}

/// Atualização em tempo real: transferências em andamento obedecem ao novo
/// limite já no próximo chunk (o token bucket é compartilhado).
pub async fn set_limits(state: &Arc<DaemonState>, download_bps: u64, upload_bps: u64) -> Result<()> {
    state.store.set_setting(setting_keys::DOWNLOAD_BPS, &download_bps).await?;
    state.store.set_setting(setting_keys::UPLOAD_BPS, &upload_bps).await?;
    state.transfers.download_limiter.set_rate(download_bps);
    state.transfers.upload_limiter.set_rate(upload_bps);
    Ok(())
}

// Referência de protocolo usada pelo despacho — mantida aqui para uso futuro
// da telemetria detalhada de velocidade agregada.
#[allow(dead_code)]
fn protocol_marker() {
    let _ = protocol::PROTOCOL_VERSION;
}
