//! Cache de dados em disco com limite de tamanho, expiração por idade e
//! remoção LRU — fundamentos do cache inteligente (seção 6).
//!
//! O conteúdo é indexado por chave opaca (fileId+versão+segmento) e pode ser
//! criptografado com AES-256-GCM. A invalidação por mudança remota é feita
//! pelas camadas superiores usando a versão/ETag como parte da chave —
//! quando o arquivo remoto muda, a versão muda e a chave anterior expira
//! naturalmente por LRU/TTL.

use crate::crypto::CacheCipher;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use clouddrive_core::{Error, Result};
use parking_lot::Mutex;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

struct EntryMeta {
    size: u64,
    last_access: SystemTime,
    created: SystemTime,
}

/// Cache de objetos em disco com controle de orçamento de espaço.
pub struct DiskCache {
    dir: PathBuf,
    /// Orçamento atômico: ajustável em tempo de execução — todas as
    /// montagens compartilham o mesmo cache, então a mudança vale na hora.
    max_bytes: AtomicU64,
    ttl: Duration,
    cipher: Option<CacheCipher>,
    index: Mutex<HashMap<String, EntryMeta>>,
}

impl DiskCache {
    /// Abre o cache varrendo o diretório existente. `max_bytes = 0` significa
    /// sem limite; `ttl` controla a validade temporal dos objetos.
    pub fn open(dir: PathBuf, max_bytes: u64, ttl: Duration, cipher: Option<CacheCipher>) -> Result<Self> {
        std::fs::create_dir_all(&dir)?;
        let mut index = HashMap::new();
        let suffix = suffix_of(cipher.is_some());
        for entry in std::fs::read_dir(&dir)? {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().to_string();
            if !name.ends_with(&suffix) {
                continue;
            }
            // Arquivos indecifráveis (ex.: escritos com cifra diferente ou
            // corrompidos) são ignorados — o LRU os limpará com o tempo.
            let Some(key) = Self::key_from_file_name(&name) else {
                continue;
            };
            let meta = entry.metadata()?;
            let modified = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
            index.insert(
                key,
                EntryMeta { size: meta.len(), last_access: modified, created: modified },
            );
        }
        Ok(Self { dir, max_bytes: AtomicU64::new(max_bytes), ttl, cipher, index: Mutex::new(index) })
    }

    fn file_name(key: &str, encrypted: bool) -> String {
        // A chave é codificada em base64url (segura para nome de arquivo em
        // qualquer SO) — REVERSÍVEL, para que a reabertura do cache reconstrua
        // o índice a partir dos arquivos em disco sem índice auxiliar.
        format!("{}{}", URL_SAFE_NO_PAD.encode(key.as_bytes()), suffix_of(encrypted))
    }

    /// Recupera a chave original a partir do nome do arquivo — inverso de
    /// `file_name`. Retorna None para arquivos estranhos ao cache.
    fn key_from_file_name(name: &str) -> Option<String> {
        let trimmed = name.trim_end_matches(".enc").trim_end_matches(".bin");
        let bytes = URL_SAFE_NO_PAD.decode(trimmed).ok()?;
        String::from_utf8(bytes).ok()
    }

    fn path_for(&self, key: &str) -> PathBuf {
        self.dir.join(Self::file_name(key, self.cipher.is_some()))
    }

    /// Grava um objeto no cache, aplicando criptografia quando configurada
    /// e removendo entradas antigas quando o orçamento é excedido.
    pub fn put(&self, key: &str, data: &[u8]) -> Result<()> {
        let blob = match &self.cipher {
            Some(c) => c.encrypt(data)?,
            None => data.to_vec(),
        };
        let path = self.path_for(key);
        std::fs::write(&path, &blob)?;
        let now = SystemTime::now();
        self.index.lock().insert(
            key.to_string(),
            EntryMeta { size: blob.len() as u64, last_access: now, created: now },
        );
        self.enforce_budget();
        Ok(())
    }

    /// Lê um objeto. Expiração por TTL é aplicada na leitura.
    pub fn get(&self, key: &str) -> Result<Option<Vec<u8>>> {
        {
            let mut index = self.index.lock();
            let meta = match index.get_mut(key) {
                Some(m) => m,
                None => return Ok(None),
            };
            if meta.created.elapsed().unwrap_or(Duration::ZERO) > self.ttl {
                drop(index);
                self.remove(key)?;
                return Ok(None);
            }
            meta.last_access = SystemTime::now();
        }
        let path = self.path_for(key);
        let blob = match std::fs::read(&path) {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                self.index.lock().remove(key);
                return Ok(None);
            }
            Err(e) => return Err(e.into()),
        };
        match &self.cipher {
            Some(c) => c.decrypt(&blob).map(Some),
            None => Ok(Some(blob)),
        }
    }

    pub fn remove(&self, key: &str) -> Result<()> {
        self.index.lock().remove(key);
        let path = self.path_for(key);
        match std::fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e.into()),
        }
    }

    pub fn total_bytes(&self) -> u64 {
        self.index.lock().values().map(|m| m.size).sum()
    }

    pub fn len(&self) -> usize {
        self.index.lock().len()
    }

    pub fn is_empty(&self) -> bool {
        self.index.lock().is_empty()
    }

    /// Orçamento atual em bytes (0 = sem limite).
    pub fn max_bytes(&self) -> u64 {
        self.max_bytes.load(Ordering::Relaxed)
    }

    /// Ajusta o orçamento em tempo de execução — aplica já no próximo put.
    pub fn set_max_bytes(&self, bytes: u64) {
        self.max_bytes.store(bytes, Ordering::Relaxed);
        self.enforce_budget();
    }

    pub fn is_encrypted(&self) -> bool {
        self.cipher.is_some()
    }

    pub fn clear(&self) -> Result<()> {
        let keys: Vec<String> = self.index.lock().keys().cloned().collect();
        for key in keys {
            self.remove(&key)?;
        }
        Ok(())
    }

    /// Remove as entradas menos recentemente usadas até ficar dentro do orçamento.
    fn enforce_budget(&self) {
        let max_bytes = self.max_bytes.load(Ordering::Relaxed);
        if max_bytes == 0 {
            return;
        }
        loop {
            let victim = {
                let index = self.index.lock();
                let total: u64 = index.values().map(|m| m.size).sum();
                if total <= max_bytes {
                    return;
                }
                index
                    .iter()
                    .min_by_key(|(_, m)| m.last_access)
                    .map(|(k, _)| k.clone())
            };
            match victim {
                Some(key) => {
                    if let Err(e) = self.remove(&key) {
                        tracing::warn!(error = %e, "falha ao remover entrada do cache durante eviction");
                        break;
                    }
                }
                None => break,
            }
        }
    }
}

fn suffix_of(encrypted: bool) -> String {
    if encrypted { ".enc".into() } else { ".bin".into() }
}

impl std::fmt::Debug for DiskCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DiskCache")
            .field("dir", &self.dir)
            .field("max_bytes", &self.max_bytes)
            .field("entries", &self.len())
            .finish()
    }
}

/// Erro explícito quando o cache está cheio — mapeado para a camada de
/// montagem responder ENOSPC em vez de corromper dados (seção 18).
pub fn cache_full_error() -> Error {
    Error::CacheFull
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cache(max_bytes: u64, ttl_secs: u64, encrypted: bool) -> (tempfile::TempDir, DiskCache) {
        let tmp = tempfile::tempdir().unwrap();
        let cipher = encrypted.then(|| CacheCipher::new(CacheCipher::generate_key()));
        let c = DiskCache::open(tmp.path().to_path_buf(), max_bytes, Duration::from_secs(ttl_secs), cipher).unwrap();
        (tmp, c)
    }

    #[test]
    fn put_get_roundtrip_sem_criptografia() {
        let (_t, c) = cache(0, 3600, false);
        c.put("arquivo:v1:seg0", b"abcdef").unwrap();
        assert_eq!(c.get("arquivo:v1:seg0").unwrap().as_deref(), Some(&b"abcdef"[..]));
    }

    #[test]
    fn put_get_roundtrip_criptografado() {
        let (_t, c) = cache(0, 3600, true);
        c.put("k", b"segredo em disco").unwrap();
        assert_eq!(c.get("k").unwrap().as_deref(), Some(&b"segredo em disco"[..]));
        // Em disco, o conteúdo NÃO pode estar em claro.
        let path = c.path_for("k");
        let raw = std::fs::read(path).unwrap();
        assert!(!raw.windows(8).any(|w| w == b"segredo"));
    }

    #[test]
    fn orcamento_dispara_eviction_lru() {
        // Orçamento de 100 bytes; cada objeto tem ~50 bytes (com tag/nonce da criptografia, mais).
        let (_t, c) = cache(110, 3600, false);
        c.put("a", &[0u8; 50]).unwrap();
        std::thread::sleep(Duration::from_millis(10));
        c.put("b", &[0u8; 50]).unwrap();
        // 'a' foi acessado há mais tempo — deve ser a vítima ao inserir 'c'.
        c.get("b").unwrap();
        c.put("c", &[0u8; 50]).unwrap();
        assert!(c.total_bytes() <= 110);
        assert!(c.get("a").unwrap().is_none(), "LRU deveria ter removido 'a'");
        assert!(c.get("b").unwrap().is_some() || c.get("c").unwrap().is_some());
    }

    #[test]
    fn ttl_expira_entradas() {
        let (_t, c) = cache(0, 0, false);
        c.put("efemero", b"x").unwrap();
        assert!(c.get("efemero").unwrap().is_none());
    }

    #[test]
    fn reabertura_reconstroi_indice() {
        let tmp = tempfile::tempdir().unwrap();
        {
            let c = DiskCache::open(tmp.path().to_path_buf(), 0, Duration::from_secs(3600), None).unwrap();
            c.put("persistente", b"dados").unwrap();
        }
        let c2 = DiskCache::open(tmp.path().to_path_buf(), 0, Duration::from_secs(3600), None).unwrap();
        assert_eq!(c2.len(), 1);
        assert_eq!(c2.get("persistente").unwrap().as_deref(), Some(&b"dados"[..]));
    }

    #[test]
    fn clear_esvazia() {
        let (_t, c) = cache(0, 3600, false);
        c.put("x", b"1").unwrap();
        c.put("y", b"2").unwrap();
        c.clear().unwrap();
        assert_eq!(c.len(), 0);
        assert_eq!(c.total_bytes(), 0);
    }
}
