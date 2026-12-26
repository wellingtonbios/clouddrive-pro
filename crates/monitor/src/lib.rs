//! clouddrive-monitor — monitoramento de acesso a arquivos (seção 9).
//!
//! No Windows, o WinFsp informa o PID do processo originário de cada operação
//! do sistema de arquivos; este crate mantém o buffer circular de eventos que
//! alimenta a tela de monitoramento em tempo real e o histórico, além de
//! calcular as taxas de transferência agregadas para o dashboard.

pub mod process;

pub use process::resolve_process_name;

use chrono::{DateTime, Utc};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccessOperation {
    Read,
    Write,
    Create,
    Delete,
    Rename,
    Open,
    Close,
    ListDirectory,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AccessEvent {
    pub at: DateTime<Utc>,
    pub drive_id: Uuid,
    pub path: String,
    pub pid: u32,
    /// Nome do processo resolvido a partir do PID (ex.: WINWORD.EXE).
    /// None quando o processo já terminou ou a resolução falhou.
    pub process_name: Option<String>,
    pub operation: AccessOperation,
    pub bytes: u64,
    pub success: bool,
}

/// Buffer circular de eventos recentes — alimenta a UI em tempo real sem
/// crescer indefinidamente. O histórico de longo prazo vai para o SQLite.
pub struct AccessLog {
    capacity: usize,
    events: Mutex<VecDeque<AccessEvent>>,
}

impl AccessLog {
    pub fn new(capacity: usize) -> Self {
        Self { capacity, events: Mutex::new(VecDeque::with_capacity(capacity)) }
    }

    pub fn record(&self, event: AccessEvent) {
        let mut events = self.events.lock();
        if events.len() == self.capacity {
            events.pop_front();
        }
        events.push_back(event);
    }

    /// Eventos mais recentes primeiro.
    pub fn recent(&self, limit: usize) -> Vec<AccessEvent> {
        self.events.lock().iter().rev().take(limit).cloned().collect()
    }

    /// Filtra por processo — ex.: todos os acessos do WINWORD.EXE.
    pub fn by_process(&self, process_name: &str, limit: usize) -> Vec<AccessEvent> {
        let needle = process_name.to_lowercase();
        self.events
            .lock()
            .iter()
            .rev()
            .filter(|e| e.process_name.as_deref().unwrap_or("").to_lowercase() == needle)
            .take(limit)
            .cloned()
            .collect()
    }

    pub fn len(&self) -> usize {
        self.events.lock().len()
    }

    pub fn is_empty(&self) -> bool {
        self.events.lock().is_empty()
    }

    /// Bytes lidos+escritos nos últimos `window_secs` segundos — base do
    /// indicador de consumo de banda em tempo real (seção 10).
    pub fn throughput(&self, window_secs: i64) -> (u64, u64) {
        let cutoff = Utc::now() - chrono::Duration::seconds(window_secs);
        let events = self.events.lock();
        let mut read = 0u64;
        let mut written = 0u64;
        for e in events.iter().filter(|e| e.at >= cutoff) {
            match e.operation {
                AccessOperation::Read => read += e.bytes,
                AccessOperation::Write => written += e.bytes,
                _ => {}
            }
        }
        (read, written)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(path: &str, op: AccessOperation, bytes: u64, process: &str) -> AccessEvent {
        AccessEvent {
            at: Utc::now(),
            drive_id: Uuid::new_v4(),
            path: path.into(),
            pid: 1234,
            process_name: Some(process.into()),
            operation: op,
            bytes,
            success: true,
        }
    }

    #[test]
    fn buffer_circular_descarta_antigos() {
        let log = AccessLog::new(3);
        for i in 0..5 {
            log.record(event(&format!("f{i}"), AccessOperation::Read, 10, "explorer.exe"));
        }
        assert_eq!(log.len(), 3);
        let recent = log.recent(10);
        assert_eq!(recent[0].path, "f4");
        assert_eq!(recent[2].path, "f2");
    }

    #[test]
    fn filtro_por_processo() {
        let log = AccessLog::new(10);
        log.record(event("a.docx", AccessOperation::Read, 1, "WINWORD.EXE"));
        log.record(event("b.xlsx", AccessOperation::Read, 1, "EXCEL.EXE"));
        log.record(event("c.docx", AccessOperation::Write, 1, "WINWORD.EXE"));
        assert_eq!(log.by_process("winword.exe", 10).len(), 2);
        assert_eq!(log.by_process("vlc.exe", 10).len(), 0);
    }

    #[test]
    fn throughput_agrega_por_operacao() {
        let log = AccessLog::new(10);
        log.record(event("v.mp4", AccessOperation::Read, 1_000_000, "vlc.exe"));
        log.record(event("d.docx", AccessOperation::Write, 50_000, "WINWORD.EXE"));
        log.record(event("pasta", AccessOperation::ListDirectory, 0, "explorer.exe"));
        let (down, up) = log.throughput(60);
        assert_eq!(down, 1_000_000);
        assert_eq!(up, 50_000);
    }
}
