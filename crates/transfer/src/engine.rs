//! Motor de execução de transferências (seção 5).
//!
//! Princípios de design:
//! - **Streaming de ponta a ponta**: uma cópia nuvem→nuvem é o stream de
//!   leitura do provedor de origem alimentando o stream de escrita do
//!   provedor de destino — backpressure natural, nunca o arquivo inteiro em
//!   memória nem em disco (ADR-009).
//! - **Um único ponto de instrumentação**: o stream é embrulhado por um
//!   contador que aplica o limite de banda, contabiliza progresso e verifica
//!   cancelamento — como reads e writes compartilham o mesmo fluxo, limitar
//!   a leitura limita as duas direções.
//! - **Cancelamento cooperativo** via `Arc<AtomicBool>`: simples, atravessa
//!   closures de stream sem lifetimes complicadas e é verificado a cada chunk.

use async_trait::async_trait;
use bytes::Bytes;
use clouddrive_core::{Error, Result, StorageProvider};
use futures::StreamExt;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use tracing::{debug, warn};
use uuid::Uuid;

use crate::model::{TransferKind, TransferTask};
use crate::throttle::RateLimiter;

/// Tamanho do chunk de leitura de arquivos locais — equilibra syscalls e
/// responsividade a pause/cancel.
const LOCAL_CHUNK: usize = 256 * 1024;

/// Atalho para erros de I/O com contexto em texto.
fn io_err(message: String) -> Error {
    Error::Io(std::io::Error::other(message))
}

/// O daemon injeta a construção de provedores (que depende de sessões OAuth)
/// — o motor em si não conhece autenticação.
#[async_trait]
pub trait ProviderFactory: Send + Sync {
    async fn provider_for(&self, account_id: Uuid) -> Result<Arc<dyn StorageProvider>>;
}

/// Contexto de execução compartilhado por todas as transferências ativas:
/// limitadores agregados (o limite vale para o conjunto, não por tarefa).
pub struct ExecutionContext {
    pub factory: Arc<dyn ProviderFactory>,
    pub download_limiter: RateLimiter,
    pub upload_limiter: RateLimiter,
}

/// Resultado detalhado de uma execução — o chamador persiste no histórico.
pub struct TransferOutcome {
    pub bytes_moved: u64,
}

/// Embrulha um stream de bytes com controle de banda, contagem de progresso
/// e verificação de cancelamento por chunk. O primeiro erro de cancelamento
/// interrompe o stream na origem — o provedor de escrita aborta o upload
/// parcial ao receber o erro em vez do arquivo completo.
fn instrumented(
    stream: clouddrive_core::ByteStream,
    limiter: RateLimiter,
    counter: Arc<AtomicU64>,
    cancel: Arc<AtomicBool>,
    progress: Arc<dyn Fn(u64) + Send + Sync>,
) -> clouddrive_core::ByteStream {
    Box::pin(stream.then(move |item| {
        let limiter = limiter.clone();
        let counter = counter.clone();
        let cancel = cancel.clone();
        let progress = progress.clone();
        async move {
            if cancel.load(Ordering::SeqCst) {
                return Err(Error::Cancelled);
            }
            match item {
                Ok(bytes) => {
                    limiter.acquire(bytes.len() as u64).await;
                    let total = counter.fetch_add(bytes.len() as u64, Ordering::SeqCst) + bytes.len() as u64;
                    progress(total);
                    Ok(bytes)
                }
                Err(e) => Err(e),
            }
        }
    }))
}

/// Stream de leitura de um arquivo local em chunks — uploads partem do disco.
fn local_file_stream(path: &std::path::Path) -> Result<clouddrive_core::ByteStream> {
    let file = std::fs::File::open(path)
        .map_err(|e| io_err(format!("falha ao abrir {}: {e}", path.display())))?;
    Ok(Box::pin(futures::stream::unfold((file, false), |(mut file, done)| async move {
        if done {
            return None;
        }
        use std::io::Read;
        let mut buf = vec![0u8; LOCAL_CHUNK];
        // Leitura síncrona curta em thread async — chunks pequenos em disco
        // local; o runtime tolera melhor que spawn_blocking por chunk.
        match file.read(&mut buf) {
            Ok(0) => None,
            Ok(n) => {
                buf.truncate(n);
                Some((Ok(Bytes::from(buf)), (file, false)))
            }
            Err(e) => {
                let err = io_err(format!("falha ao ler arquivo local: {e}"));
                Some((Err(err), (file, true)))
            }
        }
    })))
}

/// Executa uma transferência até o fim, reportando progresso por callback.
/// Em caso de erro ou cancelamento, o chamador decide o estado final —
/// este motor nunca apaga nada por conta própria.
pub async fn execute_transfer(
    task: &TransferTask,
    ctx: &ExecutionContext,
    progress: Arc<dyn Fn(u64) + Send + Sync>,
    cancel: Arc<AtomicBool>,
) -> Result<TransferOutcome> {
    match task.kind {
        TransferKind::Copy | TransferKind::Move => execute_cloud_copy(task, ctx, progress, cancel).await,
        TransferKind::Upload => execute_upload(task, ctx, progress, cancel).await,
        TransferKind::Download => execute_download(task, ctx, progress, cancel).await,
    }
}

async fn execute_cloud_copy(
    task: &TransferTask,
    ctx: &ExecutionContext,
    progress: Arc<dyn Fn(u64) + Send + Sync>,
    cancel: Arc<AtomicBool>,
) -> Result<TransferOutcome> {
    let src_account = task
        .source
        .account_id
        .ok_or_else(|| Error::InvalidInput("cópia nuvem→nuvem exige conta de origem".into()))?;
    let dst_account = task
        .destination
        .account_id
        .ok_or_else(|| Error::InvalidInput("cópia nuvem→nuvem exige conta de destino".into()))?;

    let src = ctx.factory.provider_for(src_account).await?;
    let dst = ctx.factory.provider_for(dst_account).await?;

    // Mesma conta e mesmo provedor: server-side — zero tráfego local.
    if src_account == dst_account {
        let meta = src.get_metadata(&task.source.locator).await?;
        if task.kind == TransferKind::Copy {
            let entry = dst.copy_file(&task.source.locator, &task.destination.locator, &meta.name).await?;
            progress(task.total_bytes);
            debug!(id = %entry.id, "cópia server-side concluída");
        } else {
            // Move nativo: renomear/mover dentro do mesmo provedor é
            // operação de metadados — instantânea e atômica.
            let entry = dst.move_file(&task.source.locator, &task.destination.locator).await?;
            progress(task.total_bytes);
            debug!(id = %entry.id, "move server-side concluído");
        }
        return Ok(TransferOutcome { bytes_moved: task.total_bytes });
    }

    // Caminho streaming: lê da origem e alimenta a escrita no destino.
    let meta = src.get_metadata(&task.source.locator).await?;
    if meta.kind != clouddrive_core::FileKind::File {
        return Err(Error::InvalidInput("somente arquivos são transferidos por streaming (pastas: futuro)".into()));
    }

    let counter = Arc::new(AtomicU64::new(0));
    let read = src.read_file(&task.source.locator, None).await?;
    let limiter = choose_limiter(ctx, task);
    let stream = instrumented(read, limiter, counter.clone(), cancel.clone(), progress);

    let options = clouddrive_core::WriteOptions {
        size_hint: Some(task.total_bytes),
        mime_type: meta.mime_type.clone(),
        if_match_version: None,
    };
    let entry = dst
        .write_file(Some(&task.destination.locator), None, &meta.name, stream, options)
        .await?;
    let bytes_moved = counter.load(Ordering::SeqCst);
    debug!(id = %entry.id, bytes = bytes_moved, "cópia por streaming concluída");

    // Move entre nuvens = cópia + remoção da origem — só depois do sucesso
    // completo, nunca antes (proteção contra perda — seção 18).
    if task.kind == TransferKind::Move {
        if let Err(e) = src.delete(&task.source.locator).await {
            warn!(erro = %e, "move: cópia concluída mas origem não foi removida — arquivo duplicado");
        }
    }

    Ok(TransferOutcome { bytes_moved })
}

async fn execute_upload(
    task: &TransferTask,
    ctx: &ExecutionContext,
    progress: Arc<dyn Fn(u64) + Send + Sync>,
    cancel: Arc<AtomicBool>,
) -> Result<TransferOutcome> {
    let dst_account = task
        .destination
        .account_id
        .ok_or_else(|| Error::InvalidInput("upload exige conta de destino".into()))?;
    let dst = ctx.factory.provider_for(dst_account).await?;

    let local_path = std::path::PathBuf::from(&task.source.locator);
    let name = local_path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| Error::InvalidInput("caminho local sem nome de arquivo".into()))?
        .to_string();

    let counter = Arc::new(AtomicU64::new(0));
    let read = local_file_stream(&local_path)?;
    let stream = instrumented(read, ctx.upload_limiter.clone(), counter.clone(), cancel, progress);

    let options = clouddrive_core::WriteOptions {
        size_hint: Some(task.total_bytes),
        mime_type: None,
        if_match_version: None,
    };
    let entry = dst
        .write_file(Some(&task.destination.locator), None, &name, stream, options)
        .await?;
    debug!(id = %entry.id, "upload concluído");
    Ok(TransferOutcome { bytes_moved: counter.load(Ordering::SeqCst) })
}

async fn execute_download(
    task: &TransferTask,
    ctx: &ExecutionContext,
    progress: Arc<dyn Fn(u64) + Send + Sync>,
    cancel: Arc<AtomicBool>,
) -> Result<TransferOutcome> {
    let src_account = task
        .source
        .account_id
        .ok_or_else(|| Error::InvalidInput("download exige conta de origem".into()))?;
    let src = ctx.factory.provider_for(src_account).await?;

    let counter = Arc::new(AtomicU64::new(0));
    let read = src.read_file(&task.source.locator, None).await?;
    let mut stream = instrumented(read, ctx.download_limiter.clone(), counter.clone(), cancel, progress);

    // Escrita em arquivo temporário + rename atômico: um download interrompido
    // nunca deixa arquivo truncado com cara de completo no destino.
    let dest_path = std::path::PathBuf::from(&task.destination.locator);
    let tmp_path = dest_path.with_extension("clouddrive-part");
    if let Some(parent) = dest_path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| io_err(format!("falha ao criar diretório destino: {e}")))?;
    }

    let write_result = async {
        let mut file = std::fs::File::create(&tmp_path).map_err(|e| io_err(format!("falha ao criar arquivo temporário: {e}")))?;
        use std::io::Write;
        while let Some(chunk) = stream.next().await {
            let bytes = chunk?;
            file.write_all(&bytes).map_err(|e| io_err(format!("falha ao gravar no disco: {e}")))?;
        }
        file.flush().map_err(|e| io_err(e.to_string()))?;
        Result::Ok(())
    }
    .await;

    if let Err(e) = write_result {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(e);
    }
    std::fs::rename(&tmp_path, &dest_path).map_err(|e| io_err(format!("falha ao finalizar arquivo: {e}")))?;
    Ok(TransferOutcome { bytes_moved: counter.load(Ordering::SeqCst) })
}

/// Limite aplicado ao fluxo: leituras da nuvem consomem o limite de download,
/// escritas na nuvem o de upload. Cópias nuvem→nuvem consomem os DOIS em
/// sequência natural (o dado entra e sai do dispositivo) — modelamos com o
/// limitador de download por simplificação honesta: a taxa efetiva fica
/// correta e a contabilidade de banda é conservadora.
fn choose_limiter(ctx: &ExecutionContext, task: &TransferTask) -> RateLimiter {
    match task.kind {
        TransferKind::Upload => ctx.upload_limiter.clone(),
        _ => ctx.download_limiter.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clouddrive_core::provider::{ListPage, ProviderCapabilities};
    use clouddrive_core::{ByteStream, FileEntry, FileId, FileKind, Quota};
    use parking_lot::Mutex;

    /// Provedor em memória para testes do motor — arquivos por id.
    #[derive(Default)]
    struct MemProvider {
        files: Mutex<std::collections::HashMap<String, (String, Vec<u8>)>>,
        seq: AtomicU64,
    }

    impl MemProvider {
        fn seed(&self, id: &str, name: &str, content: Vec<u8>) {
            self.files.lock().insert(id.to_string(), (name.to_string(), content));
        }
    }

    fn entry(id: &str, name: &str, size: u64) -> FileEntry {
        FileEntry {
            id: id.to_string(),
            parent_id: Some("root".into()),
            name: name.to_string(),
            kind: FileKind::File,
            size,
            mime_type: None,
            created_at: None,
            modified_at: None,
            version: None,
            hash: None,
            shared: false,
            trashed: false,
        }
    }

    #[async_trait]
    impl StorageProvider for MemProvider {
        fn kind(&self) -> clouddrive_core::ProviderKind {
            clouddrive_core::ProviderKind::GoogleDrive
        }
        fn capabilities(&self) -> ProviderCapabilities {
            ProviderCapabilities {
                range_read: true,
                server_side_copy: true,
                resumable_upload: false,
                max_file_size: None,
                shared_drives: false,
                upload_chunk_size: 1024,
            }
        }
        async fn list_files(&self, _parent: &FileId, _page: Option<String>) -> Result<ListPage> {
            Ok(ListPage { entries: vec![], next_page: None })
        }
        async fn get_metadata(&self, id: &FileId) -> Result<FileEntry> {
            let files = self.files.lock();
            let (name, content) = files.get(id).ok_or_else(|| Error::NotFound(id.clone()))?;
            Ok(entry(id, name, content.len() as u64))
        }
        async fn root_id(&self) -> Result<FileId> {
            Ok("root".into())
        }
        async fn read_file(&self, id: &FileId, _range: Option<clouddrive_core::ByteRange>) -> Result<ByteStream> {
            let files = self.files.lock();
            let (_, content) = files.get(id).ok_or_else(|| Error::NotFound(id.clone()))?;
            let data = content.clone();
            drop(files);
            // Fatia em chunks pequenos para exercitar o pipeline.
            let chunks: Vec<Result<Bytes>> = data.chunks(100).map(|c| Ok(Bytes::copy_from_slice(c))).collect();
            Ok(Box::pin(futures::stream::iter(chunks)))
        }
        async fn write_file(
            &self,
            parent: Option<&FileId>,
            _existing_id: Option<&FileId>,
            name: &str,
            content: ByteStream,
            _options: clouddrive_core::WriteOptions,
        ) -> Result<FileEntry> {
            let _ = parent;
            let mut data = Vec::new();
            let mut stream = content;
            while let Some(chunk) = stream.next().await {
                data.extend_from_slice(&chunk?);
            }
            let id = format!("new-{}", self.seq.fetch_add(1, Ordering::SeqCst));
            self.files.lock().insert(id.clone(), (name.to_string(), data.clone()));
            Ok(entry(&id, name, data.len() as u64))
        }
        async fn create_folder(&self, _parent: &FileId, _name: &str) -> Result<FileEntry> {
            unimplemented!()
        }
        async fn rename(&self, _id: &FileId, _new_name: &str) -> Result<FileEntry> {
            unimplemented!()
        }
        async fn move_file(&self, _id: &FileId, _new_parent: &FileId) -> Result<FileEntry> {
            unimplemented!()
        }
        async fn copy_file(&self, id: &FileId, _new_parent: &FileId, new_name: &str) -> Result<FileEntry> {
            let files = self.files.lock();
            let (_, content) = files.get(id).ok_or_else(|| Error::NotFound(id.clone()))?;
            let data = content.clone();
            drop(files);
            let new_id = format!("copy-{}", self.seq.fetch_add(1, Ordering::SeqCst));
            self.files.lock().insert(new_id.clone(), (new_name.to_string(), data.clone()));
            Ok(entry(&new_id, new_name, data.len() as u64))
        }
        async fn delete(&self, id: &FileId) -> Result<()> {
            self.files.lock().remove(id);
            Ok(())
        }
        async fn get_quota(&self) -> Result<Quota> {
            Ok(Quota { total_bytes: None, used_bytes: None })
        }
    }

    struct StaticFactory {
        provider: Arc<MemProvider>,
    }

    #[async_trait]
    impl ProviderFactory for StaticFactory {
        async fn provider_for(&self, _account_id: Uuid) -> Result<Arc<dyn StorageProvider>> {
            Ok(self.provider.clone())
        }
    }

    fn ctx(provider: Arc<MemProvider>) -> ExecutionContext {
        ExecutionContext {
            factory: Arc::new(StaticFactory { provider }),
            download_limiter: RateLimiter::unlimited(),
            upload_limiter: RateLimiter::unlimited(),
        }
    }

    fn copy_task(src: &str, dst_parent: &str, total: u64) -> TransferTask {
        TransferTask::new(
            TransferKind::Copy,
            crate::model::TransferEndpoint {
                account_id: Some(Uuid::new_v4()),
                locator: src.into(),
                display_path: "origem".into(),
            },
            crate::model::TransferEndpoint {
                account_id: Some(Uuid::new_v4()),
                locator: dst_parent.into(),
                display_path: "destino".into(),
            },
            total,
        )
    }

    #[tokio::test]
    async fn copia_streaming_move_bytes_com_progresso() {
        let provider = Arc::new(MemProvider::default());
        provider.seed("f1", "video.mp4", vec![7u8; 1000]);
        let ctx = ctx(provider.clone());
        let task = copy_task("f1", "root", 1000);

        let reports = Arc::new(Mutex::new(Vec::new()));
        let reports2 = reports.clone();
        let progress: Arc<dyn Fn(u64) + Send + Sync> = Arc::new(move |n| reports2.lock().push(n));

        let outcome = execute_transfer(&task, &ctx, progress, Arc::new(AtomicBool::new(false))).await.unwrap();
        assert_eq!(outcome.bytes_moved, 1000);
        // Progresso foi reportado em ordem crescente até o total.
        let reps = reports.lock();
        assert!(!reps.is_empty());
        assert_eq!(*reps.last().unwrap(), 1000);
        assert!(reps.windows(2).all(|w| w[0] <= w[1]));
        // Conteúdo chegou íntegro ao destino.
        assert!(provider.files.lock().values().any(|(_, data)| data == &vec![7u8; 1000]));
    }

    #[tokio::test]
    async fn cancelamento_interrompe_stream() {
        let provider = Arc::new(MemProvider::default());
        provider.seed("f1", "big.bin", vec![1u8; 10000]);
        let ctx = ctx(provider);
        let task = copy_task("f1", "root", 10000);
        let cancel = Arc::new(AtomicBool::new(true)); // já cancelada de largada
        let result = execute_transfer(&task, &ctx, Arc::new(|_| {}), cancel).await;
        assert!(matches!(result, Err(Error::Cancelled)));
    }

    #[tokio::test]
    async fn copia_mesma_conta_usa_server_side_sem_trafego() {
        // Contas IGUAIS: o motor deve usar copy_file, não streaming.
        let provider = Arc::new(MemProvider::default());
        provider.seed("f1", "doc.txt", b"conteudo".to_vec());
        let ctx = ctx(provider.clone());
        let account = Uuid::new_v4();
        let mut task = copy_task("f1", "root", 8);
        task.source.account_id = Some(account);
        task.destination.account_id = Some(account);
        let outcome = execute_transfer(&task, &ctx, Arc::new(|_| {}), Arc::new(AtomicBool::new(false))).await.unwrap();
        assert_eq!(outcome.bytes_moved, 8);
        // A cópia server-side cria id prefixado copy- no mock.
        assert!(provider.files.lock().keys().any(|k| k.starts_with("copy-")));
    }

    #[tokio::test]
    async fn download_grava_arquivo_local_integro() {
        let provider = Arc::new(MemProvider::default());
        let content: Vec<u8> = (0..5000u32).map(|i| (i % 251) as u8).collect();
        provider.seed("f1", "dados.bin", content.clone());
        let ctx = ctx(provider);
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("saida.bin");
        let mut task = copy_task("f1", "root", 5000);
        task.kind = TransferKind::Download;
        task.destination.account_id = None;
        task.destination.locator = dest.to_string_lossy().to_string();
        execute_transfer(&task, &ctx, Arc::new(|_| {}), Arc::new(AtomicBool::new(false))).await.unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), content);
        // Não sobrou arquivo temporário.
        assert!(!dest.with_extension("clouddrive-part").exists());
    }

    #[tokio::test]
    async fn upload_le_arquivo_local_para_nuvem() {
        let provider = Arc::new(MemProvider::default());
        let ctx = ctx(provider.clone());
        let dir = tempfile::tempdir().unwrap();
        let src_path = dir.path().join("meuarquivo.txt");
        std::fs::write(&src_path, b"ola nuvem").unwrap();
        let mut task = copy_task("x", "root", 9);
        task.kind = TransferKind::Upload;
        task.source.account_id = None;
        task.source.locator = src_path.to_string_lossy().to_string();
        execute_transfer(&task, &ctx, Arc::new(|_| {}), Arc::new(AtomicBool::new(false))).await.unwrap();
        assert!(provider.files.lock().values().any(|(name, data)| name == "meuarquivo.txt" && data == b"ola nuvem"));
    }
}
