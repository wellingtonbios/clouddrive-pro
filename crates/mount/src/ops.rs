//! Operações de sistema de arquivos que o núcleo do CloudDrive implementa.
//!
//! Esta é a camada de adaptação nuvem→filesystem: os backends (WinFsp/Dokan/FUSE)
//! traduzem as chamadas do kernel para estas operações, e AQUI é que moram as
//! regras de negócio — cache, leitura parcial, write-back, locks, monitoramento.
//! Implementada uma única vez para todos os backends e plataformas.

use async_trait::async_trait;
use clouddrive_core::Result;

/// Entrada de diretório exposta ao sistema operacional.
#[derive(Debug, Clone)]
pub struct DirEntry {
    pub name: String,
    pub is_dir: bool,
    pub size: u64,
    /// Unix epoch em segundos; o backend converte para o formato nativo.
    pub modified_unix: i64,
    pub readonly: bool,
}

/// Estatísticas de um item (resposta a getattr/query_file_information).
#[derive(Debug, Clone)]
pub struct FsStat {
    pub is_dir: bool,
    pub size: u64,
    pub modified_unix: i64,
    pub created_unix: i64,
}

/// O processo originário de uma operação — base do monitoramento (seção 9).
/// No Windows o WinFsp informa o PID nativamente; no Linux, FUSE expõe
/// via contexto da operação.
#[derive(Debug, Clone, Copy, Default)]
pub struct CallerContext {
    pub pid: u32,
}

#[async_trait]
pub trait FileSystemOps: Send + Sync {
    /// Lista o conteúdo de um diretório lógico da unidade.
    async fn read_dir(&self, path: &str, caller: CallerContext) -> Result<Vec<DirEntry>>;

    /// Metadados de arquivo/pasta; None para a raiz usa stat da raiz.
    async fn stat(&self, path: &str, caller: CallerContext) -> Result<FsStat>;

    /// Lê até `len` bytes a partir de `offset`. Deve usar cache de segmentos
    /// e Range Requests — nunca baixar o arquivo inteiro para ler uma parte.
    async fn read(&self, path: &str, offset: u64, len: usize, caller: CallerContext) -> Result<Vec<u8>>;

    /// Escrita em posição arbitrária — implementada via write-back cache
    /// com flush no close (documentos Office dependem disso).
    async fn write(&self, path: &str, offset: u64, data: &[u8], caller: CallerContext) -> Result<usize>;

    /// Trunca o arquivo para exatamente `size` bytes (zero-fill ao estender).
    /// É a operação por trás do overwrite de handle existente no Windows.
    async fn truncate(&self, path: &str, size: u64, caller: CallerContext) -> Result<()>;

    async fn create_file(&self, path: &str, caller: CallerContext) -> Result<()>;
    async fn create_dir(&self, path: &str, caller: CallerContext) -> Result<()>;
    async fn delete_file(&self, path: &str, caller: CallerContext) -> Result<()>;
    async fn delete_dir(&self, path: &str, caller: CallerContext) -> Result<()>;
    async fn rename(&self, from: &str, to: &str, caller: CallerContext) -> Result<()>;

    /// Flush/close: momento de consolidar o write-back cache e confirmar a
    /// gravação remota antes de reportar sucesso ao sistema operacional.
    async fn flush(&self, path: &str, caller: CallerContext) -> Result<()>;

    /// Espaço total/livre reportado ao SO (de get_quota do provedor).
    async fn volume_stats(&self) -> Result<(u64, u64)> {
        Ok((0, 0))
    }
}
