//! clouddrive-locking — bloqueio de arquivos entre dispositivos (seção 8).
//!
//! Arquitetura híbrida, conforme a decisão de design ADR-005:
//! 1. `LockManager` local (este módulo): serializa edições dentro do dispositivo
//!    e impede que dois processos do mesmo computador editem o mesmo arquivo.
//! 2. Marcadores de lock replicados na nuvem (Fase 5): arquivo de lock numa
//!    pasta oculta `.clouddrive/locks` — coordenação entre dispositivos sem
//!    servidor central, mas NÃO como única linha de defesa.
//! 3. Escritas condicionais por ETag/versão nas APIs dos provedores: a última
//!    barreira contra sobrescrita silenciosa.
//!
//! Os bloqueios expiram automaticamente (TTL renovado enquanto o arquivo está
//! aberto) para não deixar arquivos reféns de um dispositivo desligado.

use chrono::{DateTime, Duration, Utc};
use clouddrive_core::{Error, Result};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use uuid::Uuid;

/// TTL padrão de um bloqueio: renovado a cada minuto enquanto o editor
/// mantém o arquivo aberto; expira sozinho se o dispositivo morrer.
pub const DEFAULT_LOCK_TTL_SECS: i64 = 180;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileLock {
    /// Recurso bloqueado: `"{provider}:{file_id}"` — identidade estável
    /// independente do caminho (que pode mudar com renomeações).
    pub resource: String,
    pub device_id: Uuid,
    pub device_name: String,
    pub acquired_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
}

impl FileLock {
    pub fn is_expired(&self) -> bool {
        Utc::now() >= self.expires_at
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LockOutcome {
    /// Bloqueio concedido ao requisitante.
    Acquired,
    /// Já bloqueado pelo mesmo dispositivo — bloqueio renovado.
    Renewed,
    /// Conflito: outro dispositivo detém o bloqueio ainda válido.
    Held(FileLock),
}

pub struct LockManager {
    device_id: Uuid,
    device_name: String,
    ttl: Duration,
    locks: Mutex<HashMap<String, FileLock>>,
}

impl LockManager {
    pub fn new(device_id: Uuid, device_name: impl Into<String>) -> Self {
        Self::with_ttl(device_id, device_name, Duration::seconds(DEFAULT_LOCK_TTL_SECS))
    }

    pub fn with_ttl(device_id: Uuid, device_name: impl Into<String>, ttl: Duration) -> Self {
        Self { device_id, device_name: device_name.into(), ttl, locks: Mutex::new(HashMap::new()) }
    }

    pub fn device_id(&self) -> Uuid {
        self.device_id
    }

    /// Tenta adquirir o bloqueio de um recurso.
    pub fn acquire(&self, resource: &str) -> LockOutcome {
        let now = Utc::now();
        let mut locks = self.locks.lock();
        if let Some(existing) = locks.get(resource) {
            if existing.device_id == self.device_id {
                let renewed = FileLock { expires_at: now + self.ttl, ..existing.clone() };
                locks.insert(resource.to_string(), renewed);
                return LockOutcome::Renewed;
            }
            if !existing.is_expired() {
                return LockOutcome::Held(existing.clone());
            }
            // Expirado: dispositivo provavelmente morreu — pode assumir.
        }
        locks.insert(
            resource.to_string(),
            FileLock {
                resource: resource.to_string(),
                device_id: self.device_id,
                device_name: self.device_name.clone(),
                acquired_at: now,
                expires_at: now + self.ttl,
            },
        );
        LockOutcome::Acquired
    }

    /// Versão falível de `acquire` para o caminho de escrita da montagem:
    /// converte conflito em `Error::Locked` com identificação do responsável.
    pub fn acquire_or_err(&self, resource: &str) -> Result<LockOutcome> {
        match self.acquire(resource) {
            LockOutcome::Held(lock) => Err(Error::Locked(format!(
                "em edição no dispositivo '{}' até {}",
                lock.device_name,
                lock.expires_at.format("%H:%M:%S")
            ))),
            ok => Ok(ok),
        }
    }

    /// Libera o bloqueio — somente o dispositivo detentor pode liberar
    /// normalmente (seção 8: liberação automática ao encerrar o aplicativo).
    pub fn release(&self, resource: &str) -> Result<()> {
        let mut locks = self.locks.lock();
        match locks.get(resource) {
            None => Ok(()),
            Some(lock) if lock.device_id == self.device_id => {
                locks.remove(resource);
                Ok(())
            }
            Some(lock) => Err(Error::Locked(format!("bloqueio pertence ao dispositivo '{}'", lock.device_name))),
        }
    }

    /// Desbloqueio manual mediante confirmação do usuário (seção 8).
    /// Registrado em log para auditoria.
    pub fn force_release(&self, resource: &str) -> Result<()> {
        let mut locks = self.locks.lock();
        if let Some(lock) = locks.remove(resource) {
            tracing::warn!(
                resource,
                detentor = %lock.device_name,
                "bloqueio liberado manualmente pelo usuário"
            );
        }
        Ok(())
    }

    /// Remove todos os bloqueios deste dispositivo — chamado no encerramento
    /// normal do aplicativo (seção 8).
    pub fn release_all_mine(&self) {
        let mut locks = self.locks.lock();
        let mine = self.device_id;
        locks.retain(|_, lock| lock.device_id != mine);
    }

    /// Bloqueios ativos (expirados são varridos na leitura).
    pub fn active_locks(&self) -> Vec<FileLock> {
        let mut locks = self.locks.lock();
        let expired: Vec<String> = locks
            .iter()
            .filter(|(_, l)| l.is_expired())
            .map(|(r, _)| r.clone())
            .collect();
        for r in expired {
            locks.remove(&r);
        }
        locks.values().cloned().collect()
    }

    pub fn inspect(&self, resource: &str) -> Option<FileLock> {
        let lock = self.locks.lock().get(resource).cloned();
        lock.filter(|l| !l.is_expired())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manager(name: &str) -> LockManager {
        LockManager::with_ttl(Uuid::new_v4(), name, Duration::seconds(60))
    }

    #[test]
    fn aquisicao_e_liberacao() {
        let m = manager("desktop");
        assert_eq!(m.acquire("gdrive:file1"), LockOutcome::Acquired);
        assert!(m.inspect("gdrive:file1").is_some());
        m.release("gdrive:file1").unwrap();
        assert!(m.inspect("gdrive:file1").is_none());
    }

    #[test]
    fn mesmo_dispositivo_renova_em_vez_de_conflitar() {
        let m = manager("desktop");
        assert_eq!(m.acquire("gdrive:file1"), LockOutcome::Acquired);
        assert_eq!(m.acquire("gdrive:file1"), LockOutcome::Renewed);
    }

    #[test]
    fn outro_dispositivo_recebe_conflito_com_identificacao() {
        let m1 = manager("desktop principal");
        let m2 = manager("notebook");
        // Simula a replicação do marcador de lock entre dispositivos:
        // m2 "enxerga" o lock de m1 ao importá-lo no próprio gestor.
        m1.acquire("gdrive:file1");
        let lock = m1.inspect("gdrive:file1").unwrap();
        m2.locks.lock().insert(lock.resource.clone(), lock);

        match m2.acquire("gdrive:file1") {
            LockOutcome::Held(held) => assert_eq!(held.device_name, "desktop principal"),
            other => panic!("esperava conflito, veio {other:?}"),
        }

        // E a escrita é bloqueada com mensagem clara para o usuário.
        let err = m2.acquire_or_err("gdrive:file1").unwrap_err();
        assert!(err.to_string().contains("desktop principal"));
    }

    #[test]
    fn bloqueio_expirado_pode_ser_assumido() {
        let m1 = manager("desktop");
        let m2 = manager("notebook");
        m1.acquire("gdrive:file1");
        let mut lock = m1.inspect("gdrive:file1").unwrap();
        // Simula expiração (dispositivo desligado há muito tempo).
        lock.expires_at = Utc::now() - Duration::seconds(1);
        m2.locks.lock().insert(lock.resource.clone(), lock);

        assert_eq!(m2.acquire("gdrive:file1"), LockOutcome::Acquired);
        assert_eq!(m2.inspect("gdrive:file1").unwrap().device_name, "notebook");
    }

    #[test]
    fn release_de_outro_dispositivo_falha_mas_force_funciona() {
        let m1 = manager("desktop");
        let m2 = manager("notebook");
        m1.acquire("gdrive:file1");
        let lock = m1.inspect("gdrive:file1").unwrap();
        m2.locks.lock().insert(lock.resource.clone(), lock);

        assert!(m2.release("gdrive:file1").is_err());
        m2.force_release("gdrive:file1").unwrap();
        assert!(m2.inspect("gdrive:file1").is_none());
    }

    #[test]
    fn release_all_mine_no_encerramento() {
        let m = manager("desktop");
        m.acquire("gdrive:a");
        m.acquire("gdrive:b");
        m.acquire("onedrive:c");
        m.release_all_mine();
        assert!(m.active_locks().is_empty());
    }
}
