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
//! upload é sempre do conteúdo completo. Escritas acumulam num buffer em
//! memória consolidado no `flush` (que o backend dispara no close/flush do
//! handle). Ao abrir para escrever um arquivo existente, seu conteúdo é
//! materializado no buffer — limitação honesta da PoC: arquivos acima de
//! `WRITE_BACK_CAP` são recusados para escrita até o cache segmentado da
//! Fase 4 (seção 7 da spec). Arquivos ainda não gravados na nuvem aparecem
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
/// Tamanho máximo de arquivo aceito para escrita na PoC write-back
/// (materialização integral em memória). Fase 4 remove este teto.
const WRITE_BACK_CAP: u64 = 256 * 1024 * 1024;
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
    data: Vec<u8>,
    dirty: bool,
    /// `Some` quando o arquivo já existia na nuvem (overwrite); `None` para
    /// arquivo novo ainda não enviado.
    existing_id: Option<String>,
    parent_canon: String,
    display_name: String,
}

impl WriteBuffer {
    fn write_at(&mut self, offset: u64, bytes: &[u8]) -> usize {
        let start = offset as usize;
        let end = start.saturating_add(bytes.len());
        if end > self.data.len() {
            self.data.resize(end, 0);
        }
        self.data[start..end].copy_from_slice(bytes);
        self.dirty = true;
        bytes.len()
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
}

/// Implementação de `FileSystemOps` sobre qualquer provedor de nuvem.
pub struct CloudFs {
    provider: Arc<dyn StorageProvider>,
    state: Mutex<CloudFsState>,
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
            }),
        }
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
                // Caminho não existe: registra negativo no caminho completo
                // somente se a falha foi no último componente.
                if i == comps.len() - 1 {
                    self.state.lock().await.negative.insert(c.clone(), Instant::now());
                }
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
    async fn read_segmented(
        &self,
        canon_path: &str,
        id: &str,
        offset: u64,
        len: usize,
        file_size: u64,
    ) -> Result<Vec<u8>> {
        let index = offset / SEGMENT_SIZE;
        let seg_start = index * SEGMENT_SIZE;
        let seg_len = (SEGMENT_SIZE).min(file_size - seg_start) as usize;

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

        let data = match data {
            Some(d) => d,
            None => {
                let fetched = self.read_remote_range(id, seg_start, seg_len).await?;
                let mut state = self.state.lock().await;
                state.segments.insert(
                    canon_path.to_string(),
                    SegmentCacheEntry { index, data: fetched.clone(), fetched_at: Instant::now() },
                );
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
    async fn read_dir(&self, path: &str, _caller: CallerContext) -> Result<Vec<DirEntry>> {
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
                    size: buf.data.len() as u64,
                    modified_unix: chrono::Utc::now().timestamp(),
                    readonly: false,
                });
            }
        }
        // Oculta da listagem arquivos remotos substituídos por versão pendente
        // com nome diferente não é necessário — o nome é a chave natural.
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
                    size: buf.data.len() as u64,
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

    async fn read(&self, path: &str, offset: u64, len: usize, _caller: CallerContext) -> Result<Vec<u8>> {
        let norm = normalize_path(path);
        let c = canon(&norm);

        // Buffer write-back é a verdade da sessão para arquivos em escrita.
        {
            let state = self.state.lock().await;
            if let Some(buf) = state.buffers.get(&c) {
                let start = offset as usize;
                if start >= buf.data.len() {
                    return Ok(Vec::new());
                }
                let end = (start + len).min(buf.data.len());
                return Ok(buf.data[start..end].to_vec());
            }
        }

        let entry = self.resolve(&norm).await?;
        if entry.kind == FileKind::Folder {
            return Err(Error::NotFound(format!("{norm} é uma pasta")));
        }
        if offset >= entry.size {
            return Ok(Vec::new());
        }
        self.read_segmented(&c, &entry.id, offset, len, entry.size).await
    }

    async fn write(&self, path: &str, offset: u64, data: &[u8], _caller: CallerContext) -> Result<usize> {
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
            if entry.size > WRITE_BACK_CAP {
                return Err(Error::Unsupported(format!(
                    "arquivos acima de {} MiB ainda não são graváveis nesta versão (cache segmentado chega na Fase 4)",
                    WRITE_BACK_CAP / 1024 / 1024
                )));
            }
            let content = if entry.size > 0 {
                self.read_remote_range(&entry.id, 0, entry.size as usize).await?
            } else {
                Vec::new()
            };
            let mut state = self.state.lock().await;
            state.segments.remove(&c);
            state.buffers.insert(
                c.clone(),
                WriteBuffer {
                    data: content,
                    dirty: false,
                    existing_id: Some(entry.id),
                    parent_canon: canon(&parent_of(&norm)),
                    display_name: basename(&norm),
                },
            );
        }

        let mut state = self.state.lock().await;
        let Some(buf) = state.buffers.get_mut(&c) else {
            return Err(Error::Internal("buffer de escrita sumiu".into()));
        };
        let written = buf.write_at(offset, data);
        debug!(path = %norm, offset, len = data.len(), "escrita em buffer write-back");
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
        if size > WRITE_BACK_CAP {
            return Err(Error::Unsupported(format!(
                "arquivos acima de {} MiB ainda não são graváveis nesta versão",
                WRITE_BACK_CAP / 1024 / 1024
            )));
        }
        let mut state = self.state.lock().await;
        let Some(buf) = state.buffers.get_mut(&c) else {
            return Err(Error::Internal("buffer de escrita sumiu".into()));
        };
        buf.data.resize(size as usize, 0);
        buf.dirty = true;
        Ok(())
    }

    async fn create_file(&self, path: &str, _caller: CallerContext) -> Result<()> {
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
                data: Vec::new(),
                dirty: true,
                existing_id: None,
                parent_canon: canon(&parent),
                display_name: name,
            },
        );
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

    async fn delete_file(&self, path: &str, _caller: CallerContext) -> Result<()> {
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
        Ok(())
    }

    async fn delete_dir(&self, path: &str, _caller: CallerContext) -> Result<()> {
        let norm = normalize_path(path);
        let entry = self.resolve(&norm).await?;
        self.provider.delete(&entry.id).await?;
        // Invalida o próprio diretório e o pai.
        let mut state = self.state.lock().await;
        state.dir_cache.remove(&canon(&norm));
        drop(state);
        self.invalidate(&[parent_of(&norm)]).await;
        Ok(())
    }

    async fn rename(&self, from: &str, to: &str, _caller: CallerContext) -> Result<()> {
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
        self.invalidate(&[parent_of(&from_norm), parent_of(&to_norm), from_norm, to_norm]).await;
        Ok(())
    }

    /// Consolida o write-back: envia o buffer ao provedor e o descarta.
    /// Chamada idempotente — buffer limpo é no-op.
    async fn flush(&self, path: &str, _caller: CallerContext) -> Result<()> {
        let norm = normalize_path(path);
        let c = canon(&norm);

        let (data, existing_id, parent_canon, name) = {
            let state = self.state.lock().await;
            match state.buffers.get(&c) {
                Some(buf) if buf.dirty => (
                    buf.data.clone(),
                    buf.existing_id.clone(),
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

        let size = data.len() as u64;
        debug!(path = %norm, size, "flush: enviando buffer write-back ao provedor");
        let stream: clouddrive_core::ByteStream =
            Box::pin(futures::stream::once(async move { Ok(bytes::Bytes::from(data)) }));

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
                WriteOptions { size_hint: Some(size), ..Default::default() },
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
