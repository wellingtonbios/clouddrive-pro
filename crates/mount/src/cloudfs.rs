//! `CloudFs` — implementação de `FileSystemOps` sobre um `StorageProvider`.
//!
//! Esta é a camada que transforma uma API de nuvem (listar/ler/escrever por
//! objeto) em semântica de sistema de arquivos (caminhos hierárquicos, leitura
//! por deslocamento, escrita posicional). Independe de backend de montagem —
//! a mesma implementação serve WinFsp, Dokan e FUSE — e é testável em
//! processo contra um provedor em memória.
//!
//! ## Decisões centrais
//!
//! **Resolução de caminho**: nuvens não têm caminhos — têm ids opacos e
//! parentesco. Resolver `\a\b\c` custa uma listagem por componente; por isso
//! listagens de diretório ficam em cache com TTL curto e toda mutação invalida
//! seletivamente. Windows Explorer sonda caminhos inexistentes o tempo todo
//! (desktop.ini etc.) — cache negativo evita tempestade de requisições.
//!
//! **Escrita write-back**: as APIs de nuvem não suportam escrita posicional —
//! upload é sempre do conteúdo completo. Escritas acumulam num buffer
//! consolidado no `flush` — em memória para arquivos pequenos, migrando
//! para disco criptografado em segmentos (`writeback`) ao cruzar o limiar:
//! não há teto de tamanho para escrita e a memória fica limitada a um
//! segmento. Ao abrir para escrever um arquivo existente, seu conteúdo é
//! materializado em fatias. Arquivos ainda não gravados na nuvem aparecem
//! nas listagens do diretório (visibilidade dentro da sessão, como em NTFS).

use async_trait::async_trait;
use clouddrive_core::{Error, FileEntry, FileKind, Result, StorageProvider, WriteOptions};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::Mutex;
use tracing::{debug, instrument, warn};

use crate::ops::{CallerContext, DirEntry, FileSystemOps, FsStat};

/// TTL das listagens de diretório e metadados positivos.
const META_TTL: Duration = Duration::from_secs(30);
/// TTL do cache negativo — sondas de arquivos inexistentes.
const NEGATIVE_TTL: Duration = Duration::from_secs(5);
/// TTL da quota de volume.
const QUOTA_TTL: Duration = Duration::from_secs(120);
/// Máximo de páginas de listagem seguidas num diretório (200 itens/página).
const MAX_LIST_PAGES: u32 = 50;

/// Normaliza um caminho lógico da unidade: sempre absoluto com `\`, sem
/// barra final (exceto a raiz `\`). Aceita `/` vindo de clientes Unix.
pub fn normalize_path(path: &str) -> String {
    let replaced = path.replace('/', "\\");
    let mut out = String::with_capacity(replaced.len() + 1);
    if !replaced.starts_with('\\') {
        out.push('\\');
    }
    out.push_str(replaced.trim_end_matches('\\'));
    if out.is_empty() {
        out.push('\\');
    }
    out
}

/// Chave canônica para comparação case-insensitive (semântica Windows).
fn canon(path: &str) -> String {
    normalize_path(path).to_lowercase()
}

/// Componentes de um caminho normalizado (sem a raiz).
fn components(path: &str) -> Vec<String> {
    normalize_path(path)
        .trim_start_matches('\\')
        .split('\\')
        .filter(|c| !c.is_empty())
        .map(str::to_string)
        .collect()
}

/// Caminho do pai de um caminho normalizado.
pub fn parent_of(path: &str) -> String {
    let norm = normalize_path(path);
    match norm.rfind('\\') {
        Some(0) => "\\".to_string(),
        Some(i) => norm[..i].to_string(),
        None => "\\".to_string(),
    }
}

/// Nome final (basename) preservando a caixa original.
fn basename(path: &str) -> String {
    let norm = normalize_path(path);
    norm.rsplit('\\').next().unwrap_or("").to_string()
}

/// Caracteres proibidos em nomes no Windows (além de separador).
fn name_is_valid(name: &str) -> bool {
    !name.is_empty()
        && !name.contains(['<', '>', ':', '"', '|', '?', '*', '\\', '/'])
        && !name.chars().any(|c| (c as u32) < 0x20)
        && !name.ends_with([' ', '.'])
        && name.len() <= 255
}

struct DirCacheEntry {
    entries: Vec<FileEntry>,
    fetched_at: Instant,
}

/// Buffer de escrita write-back de um arquivo aberto para gravação.
struct WriteBuffer {
    data: crate::writeback::WritebackBuffer,
    dirty: bool,
    /// `Some` quando o arquivo já existia na nuvem (overwrite); `None` para
    /// arquivo novo ainda não enviado.
    existing_id: Option<String>,
    /// Versão remota no momento da materialização — base da escrita
    /// condicional (seção 8): se a nuvem mudou desde então, o flush falha
    /// explicitamente em vez de sobrescrever silenciosamente.
    base_version: Option<String>,
    /// Recurso de lock adquirido para este buffer — liberado no flush/close.
    lock_resource: Option<String>,
    parent_canon: String,
    display_name: String,
}

impl WriteBuffer {
    fn write_at(&mut self, offset: u64, bytes: &[u8]) -> Result<usize> {
        let n = self.data.write_at(offset, bytes)?;
        self.dirty = true;
        Ok(n)
    }
}

/// Segmento de leitura antecipada: o Windows lê arquivos em fatias de
/// poucos KiB — sem read-ahead cada fatia vira uma requisição HTTP e a
/// leitura de 1 MiB custa minutos. Ao primeiro toque num segmento, baixamos
/// o segmento INTEIRO de uma vez (uma requisição range) e servimos as
/// leituras seguintes da memória. É o embrião do cache segmentado da Fase 4
/// (que o moverá para disco com índice persistente).
const SEGMENT_SIZE: u64 = 4 * 1024 * 1024;
const SEGMENT_TTL: Duration = Duration::from_secs(120);

struct SegmentCacheEntry {
    /// Índice do segmento (offset / SEGMENT_SIZE).
    index: u64,
    data: Vec<u8>,
    fetched_at: Instant,
}

struct CloudFsState {
    root_id: Option<String>,
    /// Listagens por caminho canônico do diretório.
    dir_cache: HashMap<String, DirCacheEntry>,
    /// Sondas negativas por caminho canônico completo.
    negative: HashMap<String, Instant>,
    /// Buffers write-back por caminho canônico do arquivo.
    buffers: HashMap<String, WriteBuffer>,
    /// Segmentos de leitura por caminho canônico do arquivo.
    segments: HashMap<String, SegmentCacheEntry>,
    quota: Option<(u64, u64, Instant)>,
    /// Id cacheado da pasta oculta de marcadores de lock.
    locks_dir_id: Option<String>,
}

/// Implementação de `FileSystemOps` sobre qualquer provedor de nuvem.
pub struct CloudFs {
    writeback_dir: std::path::PathBuf,
    provider: Arc<dyn StorageProvider>,
    state: Mutex<CloudFsState>,
    /// Cache persistente de segmentos em disco (Fase 4) — compartilhado entre
    /// montagens. As chaves carregam id+versão do arquivo, então conteúdo
    /// obsoleto deixa de ser endereçado e expira por LRU/TTL.
    disk_cache: Option<Arc<clouddrive_cache::DiskCache>>,
    /// Registro de acessos por processo (seção 9) — alimenta a tela de
    /// monitoramento em tempo real e o histórico de auditoria.
    access_log: Option<(uuid::Uuid, Arc<clouddrive_monitor::AccessLog>)>,
    /// Gerenciador de bloqueios (seção 8) — local serializa processos do
    /// dispositivo; os marcadores na nuvem coordenam entre dispositivos.
    locks: Option<Arc<clouddrive_locking::LockManager>>,
}

impl CloudFs {
    pub fn new(provider: Arc<dyn StorageProvider>) -> Self {
        Self {
            provider,
            state: Mutex::new(CloudFsState {
                root_id: None,
                dir_cache: HashMap::new(),
                negative: HashMap::new(),
                buffers: HashMap::new(),
                segments: HashMap::new(),
                quota: None,
                locks_dir_id: None,
            }),
            disk_cache: None,
            access_log: None,
            locks: None,
            writeback_dir: std::env::temp_dir().join("clouddrive-writeback"),
        }
    }

    /// Diretório dos temporários de write-back — em produção fica no
    /// data_dir do app (junto do cache), nunca em pasta compartilhada.
    pub fn with_writeback_dir(mut self, dir: std::path::PathBuf) -> Self {
        self.writeback_dir = dir;
        self
    }

    /// Acopla o cache de disco criptografado — leituras passam a ter três
    /// camadas: memória (quente) → disco (persistente) → rede.
    pub fn with_disk_cache(mut self, cache: Arc<clouddrive_cache::DiskCache>) -> Self {
        self.disk_cache = Some(cache);
        self
    }

    /// Acopla o log de acessos — cada operação relevante passa a ser
    /// registrada com PID e nome do processo originário.
    pub fn with_access_log(mut self, drive_id: uuid::Uuid, log: Arc<clouddrive_monitor::AccessLog>) -> Self {
        self.access_log = Some((drive_id, log));
        self
    }

    /// Acopla o gerenciador de bloqueios — escritas passam a exigir lock
    /// local e a escrever/verificar marcadores de lock na nuvem.
    pub fn with_locks(mut self, locks: Arc<clouddrive_locking::LockManager>) -> Self {
        self.locks = Some(locks);
        self
    }

    /// Registra um evento de acesso — resolução de nome de processo é
    /// feita aqui porque o processo pode terminar antes da consulta da UI.
    fn record_access(
        &self,
        operation: clouddrive_monitor::AccessOperation,
        path: &str,
        pid: u32,
        bytes: u64,
        success: bool,
    ) {
        let Some((drive_id, log)) = &self.access_log else { return };
        log.record(clouddrive_monitor::AccessEvent {
            at: chrono::Utc::now(),
            drive_id: *drive_id,
            path: path.to_string(),
            pid,
            process_name: clouddrive_monitor::resolve_process_name(pid),
            operation,
            bytes,
            success,
        });
    }

    async fn root_id(&self) -> Result<String> {
        {
            let state = self.state.lock().await;
            if let Some(id) = &state.root_id {
                return Ok(id.clone());
            }
        }
        let id = self.provider.root_id().await?;
        self.state.lock().await.root_id = Some(id.clone());
        Ok(id)
    }

    /// Invalidação seletiva após mutações: diretório pai e caches relacionados.
    async fn invalidate(&self, paths: &[String]) {
        let mut state = self.state.lock().await;
        for p in paths {
            let c = canon(p);
            state.dir_cache.remove(&c);
            state.negative.remove(&c);
            state.segments.remove(&c);
        }
    }

    /// Lista um diretório remoto com cache, seguindo paginação.
    /// Retorna as entradas remotas (sem os arquivos pendentes de upload).
    async fn list_remote(&self, dir_canon: &str, dir_id: &str) -> Result<Vec<FileEntry>> {
        {
            let state = self.state.lock().await;
            if let Some(cached) = state.dir_cache.get(dir_canon) {
                if cached.fetched_at.elapsed() < META_TTL {
                    return Ok(cached.entries.clone());
                }
            }
        }
        let mut entries = Vec::new();
        let mut page = None;
        let mut pages = 0;
        loop {
            let result = self.provider.list_files(&dir_id.to_string(), page).await?;
            entries.extend(result.entries);
            pages += 1;
            match result.next_page {
                Some(token) if pages < MAX_LIST_PAGES => page = Some(token),
                _ => break,
            }
        }
        let mut state = self.state.lock().await;
        state.dir_cache.insert(
            dir_canon.to_string(),
            DirCacheEntry { entries: entries.clone(), fetched_at: Instant::now() },
        );
        // Uma listagem fresca refuta negativas dos filhos presentes.
        for entry in &entries {
            let child = format!("{}\\{}", dir_canon.trim_end_matches('\\'), entry.name).to_lowercase();
            state.negative.remove(&child);
        }
        Ok(entries)
    }

    /// Resolve um caminho completo até a entrada de nuvem correspondente.
    /// Erro `NotFound` para qualquer componente ausente.
    async fn resolve(&self, path: &str) -> Result<FileEntry> {
        let norm = normalize_path(path);
        if norm == "\\" {
            return Err(Error::Internal("raiz não tem FileEntry de nuvem".into()));
        }
        let c = canon(&norm);

        // Cache negativo: sondas repetidas do Explorer não vão à rede.
        {
            let state = self.state.lock().await;
            if let Some(at) = state.negative.get(&c) {
                if at.elapsed() < NEGATIVE_TTL {
                    return Err(Error::NotFound(norm.clone()));
                }
            }
        }

        let comps = components(&norm);
        let mut current_canon = String::from("\\");
        // O id inicial é a raiz do provedor.
        let mut parent_id = self.root_id().await?;
        let mut found: Option<FileEntry> = None;

        for (i, comp) in comps.iter().enumerate() {
            let entries = self.list_remote(&current_canon, &parent_id).await?;
            let comp_lower = comp.to_lowercase();
            let Some(entry) = entries.into_iter().find(|e| e.name.to_lowercase() == comp_lower) else {
                // Caminho não existe — não importa em qual componente a
                // falha ocorreu: sem o registro negativo aqui, sondas a
                // caminhos profundos de pastas REMOVIDAS viram tempestade
                // de rede (o Windows ressonda centenas de vezes por segundo
                // quando uma enumeração em andamento perde o alvo — loop
                // quente real observado após move de pasta).
                self.state.lock().await.negative.insert(c.clone(), Instant::now());
                return Err(Error::NotFound(norm.clone()));
            };
            let is_last = i == comps.len() - 1;
            current_canon = format!(
                "{}\\{}",
                current_canon.trim_end_matches('\\'),
                entry.name
            )
            .to_lowercase();
            if is_last {
                found = Some(entry);
                break;
            }
            if entry.kind != FileKind::Folder {
                self.state.lock().await.negative.insert(c.clone(), Instant::now());
                return Err(Error::NotFound(norm.clone()));
            }
            parent_id = entry.id;
        }
        found.ok_or(Error::NotFound(norm))
    }

    /// Verifica se há buffer write-back para o caminho.
    async fn has_buffer(&self, path: &str) -> bool {
        self.state.lock().await.buffers.contains_key(&canon(path))
    }

    /// Coleta um stream de bytes do provedor com teto de segurança.
    async fn read_remote_range(&self, id: &str, offset: u64, len: usize) -> Result<Vec<u8>> {
        use futures::StreamExt;
        let range = clouddrive_core::ByteRange::new(offset, len as u64);
        let mut stream = self.provider.read_file(&id.to_string(), Some(range)).await?;
        let mut out = Vec::with_capacity(len);
        while let Some(chunk) = stream.next().await {
            let chunk = chunk?;
            out.extend_from_slice(&chunk);
            if out.len() >= len {
                break;
            }
        }
        out.truncate(len);
        Ok(out)
    }

    /// Leitura com cache de segmentos: uma requisição range baixa o segmento
    /// inteiro (4 MiB) e as leituras subsequentes dentro dele saem da memória.
    /// Sem isso, cada fatia de poucos KiB lida pelo Windows custaria uma
    /// viagem de rede — medido na PoC: 2,4 MiB levavam ~9 minutos.
    /// Pasta oculta de marcadores de lock na raiz da nuvem (seção 8) —
    /// coordenação entre dispositivos sem servidor central. Criada sob demanda.
    async fn locks_dir_id(&self) -> Result<String> {
        const LOCKS_DIR: &str = ".clouddrive-locks";
        {
            let state = self.state.lock().await;
            if let Some(id) = &state.locks_dir_id {
                return Ok(id.clone());
            }
        }
        let root = self.root_id().await?;
        // Procura pasta existente; cria se ausente.
        let mut page: Option<clouddrive_core::PageToken> = None;
        loop {
            let list = self.provider.list_files(&root, page).await?;
            for e in &list.entries {
                if e.kind == FileKind::Folder && e.name == LOCKS_DIR && !e.trashed {
                    let mut state = self.state.lock().await;
                    state.locks_dir_id = Some(e.id.clone());
                    return Ok(e.id.clone());
                }
            }
            match list.next_page {
                Some(t) => page = Some(t),
                None => break,
            }
        }
        let created = self.provider.create_folder(&root, LOCKS_DIR).await?;
        let mut state = self.state.lock().await;
        state.locks_dir_id = Some(created.id.clone());
        Ok(created.id)
    }

    /// Verifica o marcador de lock remoto e grava/renova o próprio.
    /// Retorna Error::Locked quando outro dispositivo detém lock válido.
    async fn enforce_cloud_lock(&self, file_id: &str) -> Result<()> {
        let Some(locks) = &self.locks else { return Ok(()) };
        let dir = self.locks_dir_id().await?;
        let marker_name = format!("{file_id}.lock");

        // Localiza marcador existente para este arquivo.
        let mut marker_id: Option<String> = None;
        let mut page: Option<clouddrive_core::PageToken> = None;
        loop {
            let list = self.provider.list_files(&dir, page).await?;
            for e in &list.entries {
                if e.name == marker_name && !e.trashed {
                    marker_id = Some(e.id.clone());
                }
            }
            match list.next_page {
                Some(t) => page = Some(t),
                None => break,
            }
        }

        if let Some(mid) = &marker_id {
            if let Ok(bytes) = self.read_remote_range(mid, 0, 4096).await {
                if let Ok(lock) = serde_json::from_slice::<clouddrive_locking::FileLock>(&bytes) {
                    if lock.device_id != locks.device_id() && !lock.is_expired() {
                        return Err(Error::Locked(format!(
                            "em edição no dispositivo '{}' até {}",
                            lock.device_name,
                            lock.expires_at.format("%H:%M")
                        )));
                    }
                }
            }
        }

        // Grava o próprio marcador (overwrite quando já existir).
        let Some(mine) = locks.inspect(file_id) else { return Ok(()) };
        let json = serde_json::to_vec(&mine).map_err(|e| Error::Internal(e.to_string()))?;
        let stream: clouddrive_core::ByteStream =
            Box::pin(futures::stream::once(async move { Ok(bytes::Bytes::from(json)) }));
        self.provider
            .write_file(
                if marker_id.is_some() { None } else { Some(&dir) },
                marker_id.as_ref(),
                &marker_name,
                stream,
                WriteOptions { size_hint: None, ..Default::default() },
            )
            .await?;
        Ok(())
    }

    /// Remove o marcador remoto — melhor esforço, chamado no flush/close.
    async fn remove_cloud_lock(&self, file_id: &str) {
        let Ok(dir) = self.locks_dir_id().await else { return };
        let marker_name = format!("{file_id}.lock");
        let mut page: Option<clouddrive_core::PageToken> = None;
        while let Ok(list) = self.provider.list_files(&dir, page.clone()).await {
            for e in &list.entries {
                if e.name == marker_name {
                    let _ = self.provider.delete(&e.id).await;
                }
            }
            match list.next_page {
                Some(t) => page = Some(t),
                None => break,
            }
        }
    }

    async fn read_segmented(
        &self,
        canon_path: &str,
        entry: &clouddrive_core::FileEntry,
        offset: u64,
        len: usize,
    ) -> Result<Vec<u8>> {
        let id = entry.id.as_str();
        let version = entry.version.as_deref();
        let modified_at = entry.modified_at;
        let file_size = entry.size;
        let index = offset / SEGMENT_SIZE;
        let seg_start = index * SEGMENT_SIZE;
        let seg_len = (SEGMENT_SIZE).min(file_size - seg_start) as usize;

        // Camada 1 — memória (quente, TTL curto).
        let data: Option<Vec<u8>> = {
            let state = self.state.lock().await;
            state.segments.get(canon_path).and_then(|seg| {
                if seg.index == index && seg.fetched_at.elapsed() < SEGMENT_TTL {
                    Some(seg.data.clone())
                } else {
                    None
                }
            })
        };

        // A chave do cache de disco incorpora a versão remota (ETag/md5) —
        // quando o arquivo muda na nuvem, a chave muda e o conteúdo velho
        // torna-se inalcançável, expirando por LRU/TTL. Sem versão, o par
        // tamanho+modificação é o melhor proxy disponível.
        let version_tag = version
            .map(str::to_string)
            .or_else(|| modified_at.map(|m| format!("{}:{}", file_size, m.timestamp())))
            .unwrap_or_else(|| file_size.to_string());
        let disk_key = format!("seg:{}:{}:{}", id, version_tag, index);

        let data = match data {
            Some(d) => Some(d),
            None => {
                // Camada 2 — disco persistente criptografado.
                let from_disk = self
                    .disk_cache
                    .as_ref()
                    .and_then(|cache| cache.get(&disk_key).ok().flatten());
                match from_disk {
                    Some(d) => {
                        let mut state = self.state.lock().await;
                        state.segments.insert(
                            canon_path.to_string(),
                            SegmentCacheEntry { index, data: d.clone(), fetched_at: Instant::now() },
                        );
                        Some(d)
                    }
                    None => None,
                }
            }
        };

        let data = match data {
            Some(d) => d,
            None => {
                // Camada 3 — rede: baixa o segmento inteiro e popula as duas camadas.
                let fetched = self.read_remote_range(id, seg_start, seg_len).await?;
                let mut state = self.state.lock().await;
                state.segments.insert(
                    canon_path.to_string(),
                    SegmentCacheEntry { index, data: fetched.clone(), fetched_at: Instant::now() },
                );
                drop(state);
                if let Some(cache) = &self.disk_cache {
                    if let Err(e) = cache.put(&disk_key, &fetched) {
                        warn!(error = %e, "falha ao gravar segmento no cache de disco");
                    }
                }
                fetched
            }
        };

        let within = (offset - seg_start) as usize;
        if within >= data.len() {
            return Ok(Vec::new());
        }
        let end = (within + len).min(data.len());
        Ok(data[within..end].to_vec())
    }

}

#[async_trait]
impl FileSystemOps for CloudFs {
    #[instrument(skip(self), fields(path = %path))]
    async fn read_dir(&self, path: &str, caller: CallerContext) -> Result<Vec<DirEntry>> {
        let norm = normalize_path(path);
        let c = canon(&norm);
        let dir_id = if norm == "\\" {
            self.root_id().await?
        } else {
            let entry = self.resolve(&norm).await?;
            if entry.kind != FileKind::Folder {
                return Err(Error::NotFound(format!("{norm} não é uma pasta")));
            }
            entry.id
        };

        let remote = self.list_remote(&c, &dir_id).await?;
        let mut out: Vec<DirEntry> = remote
            .iter()
            .filter(|e| !e.trashed)
            .map(|e| DirEntry {
                name: e.name.clone(),
                is_dir: e.kind == FileKind::Folder,
                size: e.size,
                modified_unix: e.modified_at.map(|t| t.timestamp()).unwrap_or(0),
                readonly: false,
            })
            .collect();

        // Arquivos pendentes de upload neste diretório entram na listagem —
        // visibilidade de sessão, como um FS local.
        let state = self.state.lock().await;
        let pending_names: Vec<String> = out.iter().map(|e| e.name.to_lowercase()).collect();
        for buf in state.buffers.values() {
            if buf.parent_canon == c && !pending_names.contains(&buf.display_name.to_lowercase()) {
                out.push(DirEntry {
                    name: buf.display_name.clone(),
                    is_dir: false,
                    size: buf.data.len(),
                    modified_unix: chrono::Utc::now().timestamp(),
                    readonly: false,
                });
            }
        }
        // Oculta da listagem arquivos remotos substituídos por versão pendente
        // com nome diferente não é necessário — o nome é a chave natural.
        self.record_access(clouddrive_monitor::AccessOperation::ListDirectory, &norm, caller.pid, 0, true);
        Ok(out)
    }

    async fn stat(&self, path: &str, _caller: CallerContext) -> Result<FsStat> {
        let norm = normalize_path(path);
        if norm == "\\" {
            return Ok(FsStat { is_dir: true, size: 0, modified_unix: 0, created_unix: 0 });
        }
        // Buffer pendente tem precedência: é a verdade da sessão.
        {
            let state = self.state.lock().await;
            if let Some(buf) = state.buffers.get(&canon(&norm)) {
                return Ok(FsStat {
                    is_dir: false,
                    size: buf.data.len(),
                    modified_unix: chrono::Utc::now().timestamp(),
                    created_unix: chrono::Utc::now().timestamp(),
                });
            }
        }
        let entry = self.resolve(&norm).await?;
        Ok(FsStat {
            is_dir: entry.kind == FileKind::Folder,
            size: entry.size,
            modified_unix: entry.modified_at.map(|t| t.timestamp()).unwrap_or(0),
            created_unix: entry.created_at.map(|t| t.timestamp()).unwrap_or(0),
        })
    }

    async fn read(&self, path: &str, offset: u64, len: usize, caller: CallerContext) -> Result<Vec<u8>> {
        let norm = normalize_path(path);
        let c = canon(&norm);

        // Buffer write-back é a verdade da sessão para arquivos em escrita.
        {
            let mut state = self.state.lock().await;
            if let Some(buf) = state.buffers.get_mut(&c) {
                // Leitura do próprio buffer write-back: passa pelo mesmo
                // formato segmentado — disco devolve zeros nas lacunas.
                let slice = buf.data.read_range(offset, len as u64)?;
                self.record_access(clouddrive_monitor::AccessOperation::Read, &norm, caller.pid, slice.len() as u64, true);
                return Ok(slice);
            }
        }

        let entry = self.resolve(&norm).await?;
        if entry.kind == FileKind::Folder {
            return Err(Error::NotFound(format!("{norm} é uma pasta")));
        }
        if offset >= entry.size {
            return Ok(Vec::new());
        }
        let result = self.read_segmented(&c, &entry, offset, len).await;
        self.record_access(
            clouddrive_monitor::AccessOperation::Read,
            &norm,
            caller.pid,
            result.as_ref().map(|d| d.len() as u64).unwrap_or(0),
            result.is_ok(),
        );
        result
    }

    async fn write(&self, path: &str, offset: u64, data: &[u8], caller: CallerContext) -> Result<usize> {
        let norm = normalize_path(path);
        let c = canon(&norm);

        let needs_materialization = {
            let state = self.state.lock().await;
            !state.buffers.contains_key(&c)
        };

        if needs_materialization {
            // Primeira escrita em arquivo existente: materializa o conteúdo
            // original no buffer (escrita posicional exige a imagem completa).
            let entry = self.resolve(&norm).await?;

            // Bloqueio (seção 8): local é garantia dura — dois processos do
            // dispositivo não editam o mesmo arquivo. Marcador na nuvem é
            // melhor esforço; a escrita condicional no flush é a barreira final.
            let mut lock_resource = None;
            if let Some(locks) = &self.locks {
                locks.acquire_or_err(&entry.id)?;
                match self.enforce_cloud_lock(&entry.id).await {
                    Ok(()) => lock_resource = Some(entry.id.clone()),
                    Err(e) => {
                        warn!(path = %norm, erro = %e, "marcador de lock na nuvem indisponível — escrita condicional continua protegendo");
                        lock_resource = Some(entry.id.clone());
                    }
                }
            }

            // Materialização em fatias de 16 MiB direto no write-back —
            // o spillover para disco criptografado acontece naturalmente
            // conforme o limiar é cruzado, sem pico de memória.
            let mut content = crate::writeback::WritebackBuffer::new(self.writeback_dir.clone());
            let mut fetched = 0u64;
            while fetched < entry.size {
                let take = (16 * 1024 * 1024u64).min(entry.size - fetched) as usize;
                let fatia = self.read_remote_range(&entry.id, fetched, take).await?;
                if fatia.is_empty() {
                    break;
                }
                let n = fatia.len() as u64;
                content.write_at(fetched, &fatia)?;
                fetched += n;
            }
            let mut state = self.state.lock().await;
            state.segments.remove(&c);
            state.buffers.insert(
                c.clone(),
                WriteBuffer {
                    data: content,
                    dirty: false,
                    existing_id: Some(entry.id),
                    base_version: entry.version.clone(),
                    lock_resource,
                    parent_canon: canon(&parent_of(&norm)),
                    display_name: basename(&norm),
                },
            );
        }

        let mut state = self.state.lock().await;
        let Some(buf) = state.buffers.get_mut(&c) else {
            return Err(Error::Internal("buffer de escrita sumiu".into()));
        };
        let written = buf.write_at(offset, data)?;
        debug!(path = %norm, offset, len = data.len(), "escrita em buffer write-back");
        self.record_access(clouddrive_monitor::AccessOperation::Write, &norm, caller.pid, written as u64, true);
        Ok(written)
    }

    async fn truncate(&self, path: &str, size: u64, caller: CallerContext) -> Result<()> {
        let norm = normalize_path(path);
        let c = canon(&norm);
        // Garante materialização do buffer (mesmo caminho da primeira escrita).
        if !self.has_buffer(&norm).await {
            // write de zero bytes na posição zero força a materialização.
            self.write(&norm, 0, &[], caller).await?;
        }
        let mut state = self.state.lock().await;
        let Some(buf) = state.buffers.get_mut(&c) else {
            return Err(Error::Internal("buffer de escrita sumiu".into()));
        };
        buf.data.truncate(size)?;
        buf.dirty = true;
        Ok(())
    }

    async fn create_file(&self, path: &str, caller: CallerContext) -> Result<()> {
        let norm = normalize_path(path);
        let name = basename(&norm);
        if !name_is_valid(&name) {
            return Err(Error::InvalidInput(format!("nome inválido no Windows: '{name}'")));
        }
        let parent = parent_of(&norm);
        // Valida que o pai existe e é pasta.
        if parent == "\\" {
            self.root_id().await?;
        } else {
            let pentry = self.resolve(&parent).await?;
            if pentry.kind != FileKind::Folder {
                return Err(Error::NotFound(format!("{parent} não é uma pasta")));
            }
        }
        let c = canon(&norm);
        // Colisão com remoto ou pendente.
        if self.resolve(&norm).await.is_ok() || self.has_buffer(&norm).await {
            return Err(Error::AlreadyExists(norm));
        }
        let mut state = self.state.lock().await;
        state.negative.remove(&c); // a sonda de colisão acima negativou o caminho
        state.buffers.insert(
            c,
            WriteBuffer {
                data: crate::writeback::WritebackBuffer::new(self.writeback_dir.clone()),
                dirty: true,
                existing_id: None,
                base_version: None,
                lock_resource: None,
                parent_canon: canon(&parent),
                display_name: name,
            },
        );
        self.record_access(clouddrive_monitor::AccessOperation::Create, &norm, caller.pid, 0, true);
        Ok(())
    }

    async fn create_dir(&self, path: &str, _caller: CallerContext) -> Result<()> {
        let norm = normalize_path(path);
        let name = basename(&norm);
        if !name_is_valid(&name) {
            return Err(Error::InvalidInput(format!("nome inválido no Windows: '{name}'")));
        }
        if self.resolve(&norm).await.is_ok() {
            return Err(Error::AlreadyExists(norm));
        }
        let parent = parent_of(&norm);
        let parent_id = if parent == "\\" {
            self.root_id().await?
        } else {
            self.resolve(&parent).await?.id
        };
        self.provider.create_folder(&parent_id, &name).await?;
        // O próprio caminho também: a sonda de colisão acima o negativou.
        self.invalidate(&[parent, norm]).await;
        Ok(())
    }

    async fn delete_file(&self, path: &str, caller: CallerContext) -> Result<()> {
        let norm = normalize_path(path);
        // Arquivo pendente nunca enviado: some apenas da sessão.
        {
            let mut state = self.state.lock().await;
            if let Some(buf) = state.buffers.get(&canon(&norm)) {
                if buf.existing_id.is_none() {
                    state.buffers.remove(&canon(&norm));
                    return Ok(());
                }
            }
        }
        let entry = self.resolve(&norm).await?;
        self.provider.delete(&entry.id).await?;
        {
            let mut state = self.state.lock().await;
            state.buffers.remove(&canon(&norm));
            state.segments.remove(&canon(&norm));
        }
        self.invalidate(&[parent_of(&norm)]).await;
        self.record_access(clouddrive_monitor::AccessOperation::Delete, &norm, caller.pid, 0, true);
        Ok(())
    }

    async fn delete_dir(&self, path: &str, caller: CallerContext) -> Result<()> {
        let norm = normalize_path(path);
        let entry = self.resolve(&norm).await?;
        self.provider.delete(&entry.id).await?;
        // Invalida o próprio diretório e o pai.
        let mut state = self.state.lock().await;
        state.dir_cache.remove(&canon(&norm));
        drop(state);
        self.invalidate(&[parent_of(&norm)]).await;
        self.record_access(clouddrive_monitor::AccessOperation::Delete, &norm, caller.pid, 0, true);
        Ok(())
    }

    async fn rename(&self, from: &str, to: &str, caller: CallerContext) -> Result<()> {
        let from_norm = normalize_path(from);
        let to_norm = normalize_path(to);

        // Conteúdo pendente sobe antes da operação remota.
        if self.has_buffer(&from_norm).await {
            self.flush(&from_norm, CallerContext::default()).await?;
        }

        let entry = self.resolve(&from_norm).await?;
        let target_name = basename(&to_norm);
        if !name_is_valid(&target_name) {
            return Err(Error::InvalidInput(format!("nome inválido no Windows: '{target_name}'")));
        }
        let same_name = entry.name.to_lowercase() == target_name.to_lowercase();
        let same_parent = canon(&parent_of(&from_norm)) == canon(&parent_of(&to_norm));

        if same_parent && same_name {
            return Ok(()); // renomear para si mesmo: no-op
        }

        if !same_parent {
            let new_parent = parent_of(&to_norm);
            let parent_id = if new_parent == "\\" {
                self.root_id().await?
            } else {
                self.resolve(&new_parent).await?.id
            };
            self.provider.move_file(&entry.id, &parent_id).await?;
        }
        if !same_name {
            self.provider.rename(&entry.id, &target_name).await?;
        }
        // Invalida os pais E os dois caminhos completos: o Windows sonda o
        // destino antes de renomear (negativando-o) e a origem não vale mais.
        self.invalidate(&[parent_of(&from_norm), parent_of(&to_norm), from_norm.clone(), to_norm.clone()]).await;
        self.record_access(clouddrive_monitor::AccessOperation::Rename, &from_norm, caller.pid, 0, true);
        Ok(())
    }

    /// Consolida o write-back: envia o buffer ao provedor e o descarta.
    /// Chamada idempotente — buffer limpo é no-op.
    async fn flush(&self, path: &str, _caller: CallerContext) -> Result<()> {
        let norm = normalize_path(path);
        let c = canon(&norm);

        let (snapshot, existing_id, base_version, lock_resource, parent_canon, name) = {
            let mut state = self.state.lock().await;
            match state.buffers.get_mut(&c) {
                Some(buf) if buf.dirty => (
                    buf.data.flush_snapshot()?,
                    buf.existing_id.clone(),
                    buf.base_version.clone(),
                    buf.lock_resource.clone(),
                    buf.parent_canon.clone(),
                    buf.display_name.clone(),
                ),
                // Limpo ou inexistente: nada a fazer; descarta o buffer limpo
                // para não reter memória após o close.
                _ => {
                    drop(state);
                    let mut state = self.state.lock().await;
                    state.buffers.remove(&c);
                    return Ok(());
                }
            }
        };

        let size = snapshot.len();
        debug!(path = %norm, size, "flush: enviando buffer write-back ao provedor");
        // Stream sequencial de segmentos — a memória fica limitada a um
        // segmento mesmo para arquivos de centenas de GiB.
        let stream: clouddrive_core::ByteStream = snapshot.into_stream();

        let parent_id = if existing_id.is_none() {
            if parent_canon == "\\" {
                Some(self.root_id().await?)
            } else {
                Some(self.resolve(&parent_canon).await?.id)
            }
        } else {
            None
        };

        let result = self
            .provider
            .write_file(
                parent_id.as_ref(),
                existing_id.as_ref(),
                &name,
                stream,
                WriteOptions {
                    size_hint: Some(size),
                    // Barreira final contra sobrescrita silenciosa (seção 8):
                    // se o arquivo mudou na nuvem desde a materialização, a
                    // API rejeita e o usuário é avisado em vez de perder dados.
                    if_match_version: if existing_id.is_some() { base_version.clone() } else { None },
                    ..Default::default()
                },
            )
            .await;

        match result {
            Ok(_) => {
                let mut state = self.state.lock().await;
                state.buffers.remove(&c);
                drop(state);
                // Invalida o pai, o avô e o próprio caminho do arquivo —
                // este último pode ter entrada no cache negativo de sondas.
                self.invalidate(&[parent_canon, parent_of(&norm), norm.clone()]).await;
                if let (Some(locks), Some(resource)) = (&self.locks, &lock_resource) {
                    let _ = locks.release(resource);
                    self.remove_cloud_lock(resource).await;
                }
                Ok(())
            }
            Err(e) => {
                // Mantém o buffer: o usuário não pode perder dados por falha
                // transitória — nova tentativa ocorrerá no próximo flush.
                warn!(path = %norm, erro = %e, "flush falhou; buffer write-back preservado");
                Err(e)
            }
        }
    }

    async fn volume_stats(&self) -> Result<(u64, u64)> {
        {
            let state = self.state.lock().await;
            if let Some((total, free, at)) = state.quota {
                if at.elapsed() < QUOTA_TTL {
                    return Ok((total, free));
                }
            }
        }
        let quota = self.provider.get_quota().await?;
        let total = quota.total_bytes.unwrap_or(0);
        let free = quota.available_bytes().unwrap_or(0);
        self.state.lock().await.quota = Some((total, free, Instant::now()));
        Ok((total, free))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clouddrive_core::{ByteStream, FileId, ListPage, PageToken, ProviderCapabilities, ProviderKind, Quota};
    use std::collections::HashMap as StdMap;

    /// Provedor em memória: simula a semântica objeto/parentesco das nuvens.
    #[derive(Default)]
    struct MemoryCloud {
        // parent_id -> entries; parking_lot: guardas curtos, sem await no meio.
        tree: parking_lot::Mutex<StdMap<String, Vec<FileEntry>>>,
        contents: parking_lot::Mutex<StdMap<String, Vec<u8>>>,
        next_id: parking_lot::Mutex<u64>,
    }

    impl MemoryCloud {
        fn with_file(path_parts: &[&str], content: &[u8]) -> Self {
            let cloud = Self::default();
            let mut parent = "root".to_string();
            for (i, part) in path_parts.iter().enumerate() {
                let is_last = i == path_parts.len() - 1;
                if is_last {
                    cloud.add_file(&parent, part, content);
                } else {
                    let id = cloud.add_dir(&parent, part);
                    parent = id;
                }
            }
            cloud
        }

        fn add_dir(&self, parent: &str, name: &str) -> String {
            let id = format!("dir-{}", name);
            let entry = FileEntry {
                id: id.clone(),
                parent_id: Some(parent.to_string()),
                name: name.to_string(),
                kind: FileKind::Folder,
                size: 0,
                mime_type: None,
                created_at: Some(chrono::Utc::now()),
                modified_at: Some(chrono::Utc::now()),
                version: None,
                hash: None,
                shared: false,
                trashed: false,
            };
            self.tree.lock().entry(parent.to_string()).or_default().push(entry);
            id
        }

        fn add_file(&self, parent: &str, name: &str, content: &[u8]) -> String {
            let id = {
                let mut n = self.next_id.lock();
                *n += 1;
                format!("file-{}", *n)
            };
            let entry = FileEntry {
                id: id.clone(),
                parent_id: Some(parent.to_string()),
                name: name.to_string(),
                kind: FileKind::File,
                size: content.len() as u64,
                mime_type: None,
                created_at: Some(chrono::Utc::now()),
                modified_at: Some(chrono::Utc::now()),
                version: None,
                hash: None,
                shared: false,
                trashed: false,
            };
            self.tree.lock().entry(parent.to_string()).or_default().push(entry);
            self.contents.lock().insert(id.clone(), content.to_vec());
            id
        }
    }

    #[async_trait]
    impl StorageProvider for MemoryCloud {
        fn kind(&self) -> ProviderKind {
            ProviderKind::GoogleDrive
        }
        fn capabilities(&self) -> ProviderCapabilities {
            ProviderCapabilities {
                range_read: true,
                server_side_copy: true,
                resumable_upload: true,
                max_file_size: None,
                shared_drives: false,
                upload_chunk_size: 1024,
            }
        }
        async fn list_files(&self, parent: &FileId, _page: Option<PageToken>) -> Result<ListPage> {
            let entries = self.tree.lock().get(parent).cloned().unwrap_or_default();
            Ok(ListPage { entries, next_page: None })
        }
        async fn get_metadata(&self, id: &FileId) -> Result<FileEntry> {
            self.tree
                .lock()
                .values()
                .flatten()
                .find(|e| &e.id == id)
                .cloned()
                .ok_or_else(|| Error::NotFound(id.clone()))
        }
        async fn root_id(&self) -> Result<FileId> {
            Ok("root".to_string())
        }
        async fn read_file(&self, id: &FileId, range: Option<clouddrive_core::ByteRange>) -> Result<ByteStream> {
            let contents = self.contents.lock();
            let data = contents.get(id).cloned().unwrap_or_default();
            let slice = match range {
                Some(r) => {
                    let start = r.offset as usize;
                    let end = match r.len {
                        Some(l) => (start + l as usize).min(data.len()),
                        None => data.len(),
                    };
                    if start >= data.len() { Vec::new() } else { data[start..end].to_vec() }
                }
                None => data,
            };
            Ok(Box::pin(futures::stream::once(async move { Ok(bytes::Bytes::from(slice)) })))
        }
        async fn write_file(
            &self,
            parent: Option<&FileId>,
            existing_id: Option<&FileId>,
            name: &str,
            content: ByteStream,
            _options: WriteOptions,
        ) -> Result<FileEntry> {
            use futures::StreamExt;
            let mut data = Vec::new();
            let mut stream = content;
            while let Some(chunk) = stream.next().await {
                data.extend_from_slice(&chunk?);
            }
            let id = match existing_id {
                Some(id) => id.clone(),
                None => format!("file-new-{name}"),
            };
            self.contents.lock().insert(id.clone(), data.clone());
            // overwrite: pai original preservado
            let parent_id = parent.cloned();
            let entry = FileEntry {
                id: id.clone(),
                parent_id,
                name: name.to_string(),
                kind: FileKind::File,
                size: data.len() as u64,
                mime_type: None,
                created_at: Some(chrono::Utc::now()),
                modified_at: Some(chrono::Utc::now()),
                version: None,
                hash: None,
                shared: false,
                trashed: false,
            };
            if existing_id.is_none() {
                if let Some(p) = parent {
                    self.tree.lock().entry(p.clone()).or_default().push(entry.clone());
                }
            } else {
                // atualiza tamanho na árvore
                let mut tree = self.tree.lock();
                for entries in tree.values_mut() {
                    for e in entries.iter_mut() {
                        if e.id == id {
                            e.size = data.len() as u64;
                        }
                    }
                }
            }
            Ok(entry)
        }
        async fn create_folder(&self, parent: &FileId, name: &str) -> Result<FileEntry> {
            Ok(self.entry_for(self.add_dir(parent, name), parent, name, FileKind::Folder))
        }
        async fn rename(&self, id: &FileId, new_name: &str) -> Result<FileEntry> {
            let mut tree = self.tree.lock();
            for entries in tree.values_mut() {
                for e in entries.iter_mut() {
                    if &e.id == id {
                        e.name = new_name.to_string();
                        return Ok(e.clone());
                    }
                }
            }
            Err(Error::NotFound(id.clone()))
        }
        async fn move_file(&self, id: &FileId, new_parent: &FileId) -> Result<FileEntry> {
            let mut tree = self.tree.lock();
            let mut moved = None;
            for entries in tree.values_mut() {
                if let Some(pos) = entries.iter().position(|e| &e.id == id) {
                    moved = Some(entries.remove(pos));
                    break;
                }
            }
            let Some(mut entry) = moved else {
                return Err(Error::NotFound(id.clone()));
            };
            entry.parent_id = Some(new_parent.clone());
            tree.entry(new_parent.clone()).or_default().push(entry.clone());
            Ok(entry)
        }
        async fn delete(&self, id: &FileId) -> Result<()> {
            let mut tree = self.tree.lock();
            for entries in tree.values_mut() {
                entries.retain(|e| &e.id != id);
            }
            self.contents.lock().remove(id);
            Ok(())
        }
        async fn get_quota(&self) -> Result<Quota> {
            Ok(Quota { total_bytes: Some(1000), used_bytes: Some(100) })
        }
    }

    impl MemoryCloud {
        fn entry_for(&self, id: String, parent: &str, name: &str, kind: FileKind) -> FileEntry {
            FileEntry {
                id,
                parent_id: Some(parent.to_string()),
                name: name.to_string(),
                kind,
                size: 0,
                mime_type: None,
                created_at: Some(chrono::Utc::now()),
                modified_at: Some(chrono::Utc::now()),
                version: None,
                hash: None,
                shared: false,
                trashed: false,
            }
        }
    }

    fn fs_with_file(parts: &[&str], content: &[u8]) -> CloudFs {
        CloudFs::new(Arc::new(MemoryCloud::with_file(parts, content)))
    }

    #[test]
    fn normalizacao_de_caminhos() {
        assert_eq!(normalize_path("\\a\\b\\"), "\\a\\b");
        assert_eq!(normalize_path("a/b/c"), "\\a\\b\\c");
        assert_eq!(normalize_path("\\"), "\\");
        assert_eq!(parent_of("\\a\\b.txt"), "\\a");
        assert_eq!(parent_of("\\a"), "\\");
        assert_eq!(basename("\\a\\b.txt"), "b.txt");
        assert_eq!(components("\\a\\b\\c"), vec!["a", "b", "c"]);
    }

    #[test]
    fn validacao_de_nomes_windows() {
        assert!(name_is_valid("documento final.docx"));
        assert!(!name_is_valid("a<b"));
        assert!(!name_is_valid("terminado."));
        assert!(!name_is_valid("espaco "));
        assert!(!name_is_valid(""));
    }

    #[tokio::test]
    async fn resolucao_de_caminho_profundo() {
        let fs = fs_with_file(&["docs", "pasta", "arquivo.txt"], b"conteudo");
        let stat = fs.stat("\\docs\\pasta\\arquivo.txt", CallerContext::default()).await.unwrap();
        assert!(!stat.is_dir);
        assert_eq!(stat.size, 8);
    }

    #[tokio::test]
    async fn resolucao_case_insensitive() {
        let fs = fs_with_file(&["Docs", "Arquivo.TXT"], b"x");
        let stat = fs.stat("\\docs\\arquivo.txt", CallerContext::default()).await.unwrap();
        assert_eq!(stat.size, 1);
    }

    #[tokio::test]
    async fn inexistente_retorna_not_found_e_negativa() {
        let fs = fs_with_file(&["docs", "real.txt"], b"x");
        let r = fs.stat("\\docs\\falso.txt", CallerContext::default()).await;
        assert!(matches!(r, Err(Error::NotFound(_))));
    }

    #[tokio::test]
    async fn leitura_por_faixa() {
        let fs = fs_with_file(&["big.bin"], &pattern_bytes(10_000));
        let data = fs.read("\\big.bin", 100, 50, CallerContext::default()).await.unwrap();
        assert_eq!(data, pattern_bytes(10_000)[100..150]);
    }

    #[tokio::test]
    async fn listagem_de_diretorio() {
        let fs = fs_with_file(&["docs", "a.txt"], b"a");
        let entries = fs.read_dir("\\docs", CallerContext::default()).await.unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].name, "a.txt");
    }

    #[tokio::test]
    async fn ciclo_write_back_cria_arquivo_na_nuvem_no_flush() {
        let fs = CloudFs::new(Arc::new(MemoryCloud::with_file(&["docs", "existente.txt"], b"x")));
        fs.create_file("\\docs\\novo.txt", CallerContext::default()).await.unwrap();
        // visível na listagem antes do flush
        let entries = fs.read_dir("\\docs", CallerContext::default()).await.unwrap();
        assert!(entries.iter().any(|e| e.name == "novo.txt"));
        // escreve e consolida
        fs.write("\\docs\\novo.txt", 0, b"hello", CallerContext::default()).await.unwrap();
        fs.flush("\\docs\\novo.txt", CallerContext::default()).await.unwrap();
        // após flush, leitura vem da nuvem com o conteúdo certo
        let data = fs.read("\\docs\\novo.txt", 0, 100, CallerContext::default()).await.unwrap();
        assert_eq!(data, b"hello");
    }

    #[tokio::test]
    async fn escrita_posicional_em_arquivo_existente() {
        let fs = fs_with_file(&["doc.bin"], b"aaaaaaaaaa");
        fs.write("\\doc.bin", 4, b"BB", CallerContext::default()).await.unwrap();
        // leitura durante a sessão reflete o buffer
        let data = fs.read("\\doc.bin", 0, 10, CallerContext::default()).await.unwrap();
        assert_eq!(data, b"aaaaBBaaaa");
        fs.flush("\\doc.bin", CallerContext::default()).await.unwrap();
        let data = fs.read("\\doc.bin", 0, 10, CallerContext::default()).await.unwrap();
        assert_eq!(data, b"aaaaBBaaaa");
    }

    #[tokio::test]
    async fn estatisticas_de_volume() {
        let fs = fs_with_file(&["x"], b"");
        let (total, free) = fs.volume_stats().await.unwrap();
        assert_eq!(total, 1000);
        assert_eq!(free, 900);
    }

    fn pattern_bytes(len: usize) -> Vec<u8> {
        (0..len).map(|i| (i % 251) as u8).collect()
    }
}
