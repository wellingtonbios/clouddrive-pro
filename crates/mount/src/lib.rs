//! clouddrive-mount — camada de montagem de sistemas de arquivos virtuais.
//!
//! ## Decisão de arquitetura (ADR-003)
//!
//! O usuário decidiu avaliar **WinFsp e Dokan em prova de conceito na Fase 3**
//! antes da escolha definitiva. Por isso o crate define desde já:
//!
//! 1. `FileSystemOps` — as operações de FS que o núcleo implementa UMA vez
//!    (listar, ler, escrever, renomear...), independente de backend;
//! 2. `MountBackend` — a interface que cada driver implementa (winfsp/dokan/fuse);
//! 3. detecção de backends instalados no sistema, usada tanto pela PoC
//!    quanto pelo instalador e pela tela de diagnóstico.
//!
//! Assim a PoC da Fase 3 mede os dois backends contra o MESMO filesystem
//! virtual e a decisão é tomada com dados, sem reescrever código.

use clouddrive_core::{Error, Result};
use serde::{Deserialize, Serialize};

pub mod ops;
pub mod detect;
pub mod cloudfs;
pub mod writeback;
#[cfg(windows)]
pub mod winfsp_backend;

pub use cloudfs::CloudFs;
pub use ops::{CallerContext, DirEntry, FileSystemOps, FsStat};
#[cfg(windows)]
pub use winfsp_backend::WinfspBackend;

/// Backends de filesystem virtual suportados por plataforma.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BackendKind {
    WinFsp,
    Dokan,
    Fuse3,
}

impl BackendKind {
    /// Backend candidato padrão da plataforma atual.
    #[cfg(windows)]
    pub fn platform_default() -> BackendKind {
        BackendKind::WinFsp
    }
    #[cfg(not(windows))]
    pub fn platform_default() -> BackendKind {
        BackendKind::Fuse3
    }
}

/// Estado de disponibilidade de um backend na máquina atual.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BackendAvailability {
    pub kind: BackendKind,
    pub installed: bool,
    pub version: Option<String>,
    /// Ex.: driver do kernel ausente, serviço parado, FUSE sem permissão.
    pub blocker: Option<String>,
}

/// Opções de uma montagem (derivadas de `DriveConfig` + preferências globais).
#[derive(Debug, Clone)]
pub struct MountOptions {
    /// Letra de unidade ('G') ou caminho de diretório — um dos dois.
    pub drive_letter: Option<char>,
    pub mount_dir: Option<String>,
    /// Rótulo exibido no Explorador de Arquivos.
    pub volume_label: String,
    /// Unidade de rede vs disco local vs diretório (seção 4.1).
    pub network_drive: bool,
    pub read_only: bool,
}

impl MountOptions {
    pub fn validate(&self) -> Result<()> {
        match (self.drive_letter, &self.mount_dir) {
            (Some(c), None) if c.is_ascii_alphabetic() => Ok(()),
            (None, Some(dir)) if !dir.is_empty() => Ok(()),
            _ => Err(Error::Mount(
                "configuração de montagem inválida: informe uma letra de unidade OU um diretório".into(),
            )),
        }
    }
}

/// Handle de uma montagem ativa. `unmount` é idempotente e nunca falha
/// silenciosamente sem log — montagens presas são um problema operacional.
#[async_trait::async_trait]
pub trait MountHandle: Send {
    fn mount_point_display(&self) -> String;
    async fn unmount(self: Box<Self>) -> Result<()>;
}

/// Interface que cada backend (winfsp/dokan/fuse3) implementa.
/// A PoC da Fase 3 implementará WinFsp e Dokan lado a lado.
#[async_trait::async_trait]
pub trait MountBackend: Send + Sync {
    fn kind(&self) -> BackendKind;
    fn availability(&self) -> BackendAvailability;
    async fn mount(&self, fs: Box<dyn FileSystemOps>, options: MountOptions) -> Result<Box<dyn MountHandle>>;
}
