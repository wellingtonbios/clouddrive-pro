//! Modelo de transferências: tipos persistidos na fila e no histórico (seção 5).
//!
//! A fila vive na tabela `transfer_queue` do SQLite para sobreviver a
//! reinicializações; `resume_state` guarda o necessário para continuar
//! uploads/downloads interrompidos (ids de sessão de upload, offsets).

use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransferKind {
    /// Dispositivo → nuvem.
    Upload,
    /// Nuvem → dispositivo (cache/arquivo local).
    Download,
    /// Nuvem → nuvem. Entre provedores distintos os dados passam pelo
    /// dispositivo em streaming — a UI deve informar isso ao usuário
    /// (seção 5, aviso obrigatório).
    Copy,
    /// Movimentação dentro do mesmo provedor (server-side quando possível).
    Move,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransferState {
    Pending,
    Running,
    Paused,
    Completed,
    Failed,
    Cancelled,
}

impl TransferState {
    pub fn is_terminal(&self) -> bool {
        matches!(self, TransferState::Completed | TransferState::Failed | TransferState::Cancelled)
    }
}

/// Endpoints de uma transferência entre nuvens ou com o disco local.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TransferEndpoint {
    /// `None` = sistema de arquivos local; `Some` = provedor+conta.
    pub account_id: Option<Uuid>,
    /// Identificador remoto do item (quando já existe) ou caminho local.
    pub locator: String,
    pub display_path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TransferTask {
    pub id: Uuid,
    pub kind: TransferKind,
    pub source: TransferEndpoint,
    pub destination: TransferEndpoint,
    pub total_bytes: u64,
    pub transferred_bytes: u64,
    pub state: TransferState,
    /// Estado opaco de retomada: session URI de upload resumível do Google,
    /// uploadUrl do OneDrive, offset de download etc. (JSON por estratégia).
    pub resume_state: Option<serde_json::Value>,
    pub error: Option<String>,
}

impl TransferTask {
    pub fn new(kind: TransferKind, source: TransferEndpoint, destination: TransferEndpoint, total_bytes: u64) -> Self {
        Self {
            id: Uuid::new_v4(),
            kind,
            source,
            destination,
            total_bytes,
            transferred_bytes: 0,
            state: TransferState::Pending,
            resume_state: None,
            error: None,
        }
    }

    pub fn progress_ratio(&self) -> f64 {
        if self.total_bytes == 0 {
            return if self.state == TransferState::Completed { 1.0 } else { 0.0 };
        }
        (self.transferred_bytes as f64 / self.total_bytes as f64).min(1.0)
    }
}

/// Estratégia escolhida automaticamente para uma cópia nuvem→nuvem (seção 5).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CopyStrategy {
    /// Mesmo provedor e mesma conta: cópia server-side, sem tráfego local.
    ServerSide,
    /// Contas/provedores diferentes: streaming pelo dispositivo com
    /// backpressure — nunca o arquivo inteiro em disco nem promessa falsa
    /// de transferência direta.
    StreamThroughDevice,
}

pub fn choose_copy_strategy(same_provider: bool, same_account: bool) -> CopyStrategy {
    if same_provider && same_account {
        CopyStrategy::ServerSide
    } else {
        CopyStrategy::StreamThroughDevice
    }
}

/// Registro imutável de uma transferência concluída (tabela `transfer_history`)
/// — a fila é efêmera, o histórico é a memória do produto (seção 5).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TransferHistoryEntry {
    pub id: Uuid,
    pub kind: TransferKind,
    pub source_display: String,
    pub destination_display: String,
    pub size_bytes: u64,
    pub status: TransferState,
    pub error: Option<String>,
    pub started_at: chrono::DateTime<chrono::Utc>,
    pub finished_at: chrono::DateTime<chrono::Utc>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn estrategia_correta_para_cada_cenario() {
        // Mesma conta Google: server-side.
        assert_eq!(choose_copy_strategy(true, true), CopyStrategy::ServerSide);
        // Duas contas Google distintas: as APIs não copiam entre contas — streaming.
        assert_eq!(choose_copy_strategy(true, false), CopyStrategy::StreamThroughDevice);
        // Google → OneDrive: sempre streaming (seção 0.3 da arquitetura).
        assert_eq!(choose_copy_strategy(false, false), CopyStrategy::StreamThroughDevice);
    }

    #[test]
    fn progresso() {
        let mut t = TransferTask::new(
            TransferKind::Download,
            TransferEndpoint { account_id: Some(Uuid::new_v4()), locator: "id1".into(), display_path: "G:/video.mp4".into() },
            TransferEndpoint { account_id: None, locator: "C:/tmp/video.mp4".into(), display_path: "C:/tmp/video.mp4".into() },
            1000,
        );
        assert_eq!(t.progress_ratio(), 0.0);
        t.transferred_bytes = 250;
        assert_eq!(t.progress_ratio(), 0.25);
        t.transferred_bytes = 2000; // nunca passa de 100%
        assert_eq!(t.progress_ratio(), 1.0);
    }

    #[test]
    fn estados_terminais() {
        assert!(TransferState::Completed.is_terminal());
        assert!(TransferState::Failed.is_terminal());
        assert!(TransferState::Cancelled.is_terminal());
        assert!(!TransferState::Running.is_terminal());
        assert!(!TransferState::Paused.is_terminal());
    }
}
