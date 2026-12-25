//! A interface comum de provedores de armazenamento (seção 16 da especificação).
//!
//! Toda integração de nuvem implementa `StorageProvider`. A camada de montagem,
//! o motor de transferências e o aplicativo mobile operam exclusivamente sobre
//! esta trait — nunca contra APIs específicas de Google/Microsoft.

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use crate::config::ProviderKind;
use crate::error::{Error, Result};
use crate::types::{ByteRange, ByteStream, FileEntry, FileId, PageToken, Quota};

/// Capacidades que variam entre provedores e orientam o comportamento
/// das camadas superiores (ex.: se é possível copiar no servidor,
/// se leitura parcial é suportada, qual hash usar para integridade).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderCapabilities {
    /// Suporte a HTTP Range Requests para leitura sob demanda (seção 7).
    pub range_read: bool,
    /// Cópia server-side dentro do mesmo provedor e mesma conta.
    pub server_side_copy: bool,
    /// Upload em partes com retomada (resumable/multipart — seção 5).
    pub resumable_upload: bool,
    /// Tamanho máximo de arquivo em bytes (None = desconhecido/ilimitado).
    pub max_file_size: Option<u64>,
    /// Suporte a Shared Drives / unidades compartilhadas corporativas.
    pub shared_drives: bool,
    /// Tamanho de parte recomendado para uploads grandes.
    pub upload_chunk_size: u64,
}

/// Resultado de uma listagem paginada de diretório.
#[derive(Debug)]
pub struct ListPage {
    pub entries: Vec<FileEntry>,
    pub next_page: Option<PageToken>,
}

/// Opções de escrita: criação ou substituição de conteúdo.
#[derive(Debug, Clone)]
pub struct WriteOptions {
    /// Tamanho total conhecido, quando disponível — permite multipart eficiente.
    pub size_hint: Option<u64>,
    pub mime_type: Option<String>,
    /// ETag/versão esperada para escrita condicional (evita sobrescrever
    /// alterações feitas em outro dispositivo — seções 8 e 18).
    pub if_match_version: Option<String>,
}

impl Default for WriteOptions {
    fn default() -> Self {
        Self { size_hint: None, mime_type: None, if_match_version: None }
    }
}

#[async_trait]
pub trait StorageProvider: Send + Sync {
    fn kind(&self) -> ProviderKind;

    fn capabilities(&self) -> ProviderCapabilities;

    /// Lista o conteúdo de uma pasta, com paginação (seção 17: nunca carregar
    /// a estrutura de diretórios inteira na memória).
    async fn list_files(&self, parent: &FileId, page: Option<PageToken>) -> Result<ListPage>;

    /// Metadados de um item pelo identificador opaco.
    async fn get_metadata(&self, id: &FileId) -> Result<FileEntry>;

    /// Resolve o identificador da raiz da conta (ou de Shared Drive, quando aplicável).
    async fn root_id(&self) -> Result<FileId>;

    /// Leitura de conteúdo. `range` deve ser respeitado quando
    /// `capabilities().range_read` for verdadeiro.
    async fn read_file(&self, id: &FileId, range: Option<ByteRange>) -> Result<ByteStream>;

    /// Cria um novo arquivo ou substitui o conteúdo de um existente.
    /// Para criação, `parent` e `name` são obrigatórios; para substituição,
    /// `existing_id` identifica o arquivo.
    async fn write_file(
        &self,
        parent: Option<&FileId>,
        existing_id: Option<&FileId>,
        name: &str,
        content: ByteStream,
        options: WriteOptions,
    ) -> Result<FileEntry>;

    async fn create_folder(&self, parent: &FileId, name: &str) -> Result<FileEntry>;

    async fn rename(&self, id: &FileId, new_name: &str) -> Result<FileEntry>;

    /// Move para outra pasta e/ou outro pai dentro do mesmo provedor.
    async fn move_file(&self, id: &FileId, new_parent: &FileId) -> Result<FileEntry>;

    /// Cópia server-side quando suportada; caso contrário retorna
    /// `Error::Unsupported` e o motor de transferências faz streaming.
    async fn copy_file(&self, id: &FileId, new_parent: &FileId, new_name: &str) -> Result<FileEntry> {
        let _ = (id, new_parent, new_name);
        Err(Error::Unsupported("cópia server-side não suportada por este provedor".into()))
    }

    /// Exclusão definitiva ou para lixeira, conforme a semântica do provedor.
    /// A camada superior nunca chama isso automaticamente em caso de conflito
    /// (proteção contra exclusão acidental — seção 18).
    async fn delete(&self, id: &FileId) -> Result<()>;

    async fn get_quota(&self) -> Result<Quota>;
}
