//! Tipos de domínio compartilhados por todos os provedores e camadas.

use bytes::Bytes;
use chrono::{DateTime, Utc};
use futures::Stream;
use serde::{Deserialize, Serialize};
use std::fmt;
use std::pin::Pin;

use crate::error::Result;

/// Stream de bytes usado em downloads e uploads.
pub type ByteStream = Pin<Box<dyn Stream<Item = Result<Bytes>> + Send>>;

/// Identificador opaco de arquivo/pasta dentro de um provedor.
/// No Google Drive é o `id` do recurso; no OneDrive, o `id` do driveItem.
/// Nunca é derivado do caminho — o mapeamento caminho↔id fica na camada de montagem.
pub type FileId = String;

/// Token opaco de paginação devolvido pelo provedor.
pub type PageToken = String;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileKind {
    File,
    Folder,
    /// Atalho do Google Drive ou equivalente — resolvido para o alvo quando possível.
    Shortcut,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HashKind {
    Md5,
    Sha1,
    Sha256,
    /// Hash proprietário do OneDrive para arquivos pessoais.
    QuickXor,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContentHash {
    pub kind: HashKind,
    pub value: String,
}

/// Metadados de um arquivo ou pasta na nuvem.
///
/// `version` é o identificador de revisão/ETag usado para invalidação de cache
/// e escritas condicionais (seção 6.3 e 18 da especificação).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileEntry {
    pub id: FileId,
    pub parent_id: Option<FileId>,
    pub name: String,
    pub kind: FileKind,
    pub size: u64,
    pub mime_type: Option<String>,
    pub created_at: Option<DateTime<Utc>>,
    pub modified_at: Option<DateTime<Utc>>,
    pub version: Option<String>,
    pub hash: Option<ContentHash>,
    /// Compartilhado com a conta (visível, mas pertence a outro usuário).
    pub shared: bool,
    pub trashed: bool,
}

impl FileEntry {
    pub fn is_dir(&self) -> bool {
        matches!(self.kind, FileKind::Folder)
    }
}

/// Intervalo de bytes para leitura parcial (HTTP Range Requests — seção 7).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ByteRange {
    pub offset: u64,
    pub len: Option<u64>,
}

impl ByteRange {
    pub fn new(offset: u64, len: u64) -> Self {
        Self { offset, len: Some(len) }
    }

    pub fn from_offset(offset: u64) -> Self {
        Self { offset, len: None }
    }

    /// Formato do cabeçalho HTTP `Range: bytes=<inicio>-<fim>`.
    pub fn to_header_value(&self) -> String {
        match self.len {
            Some(len) if len > 0 => format!("bytes={}-{}", self.offset, self.offset + len - 1),
            _ => format!("bytes={}-", self.offset),
        }
    }
}

impl fmt::Display for ByteRange {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.to_header_value())
    }
}

/// Cota de armazenamento informada pelo provedor, quando disponível.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct Quota {
    pub total_bytes: Option<u64>,
    pub used_bytes: Option<u64>,
}

impl Quota {
    pub fn available_bytes(&self) -> Option<u64> {
        match (self.total_bytes, self.used_bytes) {
            (Some(t), Some(u)) => Some(t.saturating_sub(u)),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn byte_range_com_comprimento() {
        let r = ByteRange::new(1024, 512);
        assert_eq!(r.to_header_value(), "bytes=1024-1535");
    }

    #[test]
    fn byte_range_aberto() {
        let r = ByteRange::from_offset(4096);
        assert_eq!(r.to_header_value(), "bytes=4096-");
    }

    #[test]
    fn quota_disponivel() {
        let q = Quota { total_bytes: Some(100), used_bytes: Some(30) };
        assert_eq!(q.available_bytes(), Some(70));
        let q2 = Quota { total_bytes: None, used_bytes: Some(30) };
        assert_eq!(q2.available_bytes(), None);
    }
}
