//! Cofre de tokens: interface única sobre o armazenamento seguro do SO.
//!
//! Produção: Windows Credential Manager / Linux Secret Service via crate `keyring`.
//! Testes: implementação em memória. Nenhum token jamais toca o SQLite (seção 14).

use crate::token::TokenSet;
use async_trait::async_trait;
use clouddrive_core::{Error, Result};
use parking_lot::Mutex;
use std::collections::HashMap;

pub const KEYRING_SERVICE: &str = "CloudDrivePro";

/// Teto por entrada do Windows Credential Manager: o limite da plataforma é
/// 2560 bytes do segredo **codificado em UTF-16** (cada char ASCII ocupa 2
/// bytes), então o orçamento de fragmentação é medido em bytes UTF-16 com
/// margem. Tokens de conta Microsoft pessoal passam de 3 KiB — por isso o
/// JSON é fragmentado em múltiplas entradas quando necessário.
const CHUNK_UTF16_BYTE_BUDGET: usize = 2400;
const MARKER_PREFIX: &str = "__cdp_chunked:";
const MAX_PARTS: usize = 32;

fn utf16_bytes(s: &str) -> usize {
    s.chars().map(char::len_utf16).sum::<usize>() * 2
}

fn split_chunks(json: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut current = String::new();
    let mut size = 0usize;
    for ch in json.chars() {
        let w = ch.len_utf16() * 2;
        if size + w > CHUNK_UTF16_BYTE_BUDGET && !current.is_empty() {
            parts.push(std::mem::take(&mut current));
            size = 0;
        }
        current.push(ch);
        size += w;
    }
    if !current.is_empty() {
        parts.push(current);
    }
    parts
}

fn chunk_marker(n: usize) -> String {
    format!("{MARKER_PREFIX}{n}")
}

fn parse_marker(value: &str) -> Option<usize> {
    value.strip_prefix(MARKER_PREFIX)?.parse().ok()
}

fn part_key(secret_key: &str, index: usize) -> String {
    format!("{secret_key}#part{index}")
}

#[async_trait]
pub trait TokenStore: Send + Sync {
    async fn save(&self, secret_key: &str, tokens: &TokenSet) -> Result<()>;
    async fn load(&self, secret_key: &str) -> Result<Option<TokenSet>>;
    async fn delete(&self, secret_key: &str) -> Result<()>;
}

/// Implementação real sobre o cofre do sistema operacional.
pub struct KeyringTokenStore;

impl KeyringTokenStore {
    pub fn new() -> Self {
        Self
    }
}

impl Default for KeyringTokenStore {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl TokenStore for KeyringTokenStore {
    async fn save(&self, secret_key: &str, tokens: &TokenSet) -> Result<()> {
        let json = serde_json::to_string(tokens).map_err(|e| Error::Internal(e.to_string()))?;
        let key = secret_key.to_string();
        // keyring é síncrono; operações curtas e fora do caminho quente.
        tokio::task::spawn_blocking(move || save_chunked(&key, &json))
            .await
            .map_err(|e| Error::Internal(e.to_string()))?
    }

    async fn load(&self, secret_key: &str) -> Result<Option<TokenSet>> {
        let key = secret_key.to_string();
        let result = tokio::task::spawn_blocking(move || load_chunked(&key))
            .await
            .map_err(|e| Error::Internal(e.to_string()))?;
        match result {
            Ok(Some(json)) => serde_json::from_str(&json)
                .map(Some)
                .map_err(|e| Error::Crypto(format!("token corrompido no cofre: {e}"))),
            Ok(None) => Ok(None),
            Err(e) => Err(e),
        }
    }

    async fn delete(&self, secret_key: &str) -> Result<()> {
        let key = secret_key.to_string();
        tokio::task::spawn_blocking(move || delete_chunked(&key))
            .await
            .map_err(|e| Error::Internal(e.to_string()))?
    }
}

fn keyring_entry(key: &str) -> Result<keyring::Entry> {
    keyring::Entry::new(KEYRING_SERVICE, key)
        .map_err(|e| Error::Crypto(format!("falha ao acessar o cofre do sistema: {e}")))
}

fn remove_part(key: &str, index: usize) {
    if let Ok(entry) = keyring_entry(&part_key(key, index)) {
        let _ = entry.delete_credential();
    }
}

/// Remove fragmentos de uma gravação anterior, lendo o marcador atual.
fn cleanup_stale_parts(key: &str) {
    if let Ok(entry) = keyring_entry(key) {
        if let Ok(existing) = entry.get_password() {
            if let Some(n) = parse_marker(&existing) {
                for i in 0..n.min(MAX_PARTS) {
                    remove_part(key, i);
                }
            }
        }
    }
}

fn save_chunked(key: &str, json: &str) -> Result<()> {
    cleanup_stale_parts(key);
    let entry = keyring_entry(key)?;
    if utf16_bytes(json) <= CHUNK_UTF16_BYTE_BUDGET {
        return entry
            .set_password(json)
            .map_err(|e| Error::Crypto(format!("falha ao gravar token no cofre: {e}")));
    }
    let parts = split_chunks(json);
    if parts.len() > MAX_PARTS {
        return Err(Error::Crypto("token grande demais para o cofre do sistema".into()));
    }
    for (i, part) in parts.iter().enumerate() {
        keyring_entry(&part_key(key, i))?
            .set_password(part)
            .map_err(|e| Error::Crypto(format!("falha ao gravar fragmento {i} no cofre: {e}")))?;
    }
    entry
        .set_password(&chunk_marker(parts.len()))
        .map_err(|e| Error::Crypto(format!("falha ao gravar token no cofre: {e}")))
}

fn load_chunked(key: &str) -> Result<Option<String>> {
    let entry = keyring_entry(key)?;
    let value = match entry.get_password() {
        Ok(v) => v,
        Err(keyring::Error::NoEntry) => return Ok(None),
        Err(e) => return Err(Error::Crypto(format!("falha ao ler token do cofre: {e}"))),
    };
    let Some(n) = parse_marker(&value) else {
        return Ok(Some(value));
    };
    let mut json = String::new();
    for i in 0..n.min(MAX_PARTS) {
        match keyring_entry(&part_key(key, i))?.get_password() {
            Ok(part) => json.push_str(&part),
            Err(e) => {
                return Err(Error::Crypto(format!(
                    "fragmento {i} do token ausente no cofre: {e}"
                )))
            }
        }
    }
    Ok(Some(json))
}

fn delete_chunked(key: &str) -> Result<()> {
    cleanup_stale_parts(key);
    let entry = keyring_entry(key)?;
    match entry.delete_credential() {
        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
        Err(e) => Err(Error::Crypto(format!("falha ao remover token do cofre: {e}"))),
    }
}

/// Cofre em memória para testes e para o modo de desenvolvimento sem desktop.
#[derive(Default)]
pub struct MemoryTokenStore {
    inner: Mutex<HashMap<String, TokenSet>>,
}

impl MemoryTokenStore {
    pub fn new() -> Self {
        Self::default()
    }
}

#[async_trait]
impl TokenStore for MemoryTokenStore {
    async fn save(&self, secret_key: &str, tokens: &TokenSet) -> Result<()> {
        self.inner.lock().insert(secret_key.to_string(), tokens.clone());
        Ok(())
    }

    async fn load(&self, secret_key: &str) -> Result<Option<TokenSet>> {
        Ok(self.inner.lock().get(secret_key).cloned())
    }

    async fn delete(&self, secret_key: &str) -> Result<()> {
        self.inner.lock().remove(secret_key);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_tokens() -> TokenSet {
        TokenSet {
            access_token: "access".into(),
            refresh_token: Some("refresh".into()),
            expires_at: None,
            scopes: vec!["drive".into()],
            token_type: "Bearer".into(),
        }
    }

    #[tokio::test]
    async fn cofre_em_memoria_roundtrip() {
        let store = MemoryTokenStore::new();
        assert!(store.load("k1").await.unwrap().is_none());

        store.save("k1", &sample_tokens()).await.unwrap();
        let loaded = store.load("k1").await.unwrap().expect("token deve existir");
        assert_eq!(loaded.access_token, "access");

        store.delete("k1").await.unwrap();
        assert!(store.load("k1").await.unwrap().is_none());
    }

    #[test]
    fn fragmentacao_respeita_teto_e_remonta_integralmente() {
        // Simula um token de conta Microsoft pessoal, que passa de 3 KiB.
        // ASCII ocupa 2 bytes UTF-16 por char: 1200 chars por fragmento.
        let chars_per_chunk = CHUNK_UTF16_BYTE_BUDGET / 2;
        let json = "x".repeat(chars_per_chunk * 3 + 500);
        let parts = split_chunks(&json);
        assert_eq!(parts.len(), 4);
        assert!(parts.iter().all(|p| utf16_bytes(p) <= CHUNK_UTF16_BYTE_BUDGET));
        assert_eq!(parts.concat(), json);
    }

    #[test]
    fn fragmentacao_de_json_pequeno_nao_e_necessaria() {
        let json = serde_json::to_string(&sample_tokens()).unwrap();
        assert!(utf16_bytes(&json) <= CHUNK_UTF16_BYTE_BUDGET);
        assert_eq!(split_chunks(&json).len(), 1);
    }

    #[test]
    fn marcador_de_fragmentos_roundtrip() {
        assert_eq!(parse_marker(&chunk_marker(3)), Some(3));
        assert_eq!(parse_marker("{\"access_token\":\"x\"}"), None);
        assert_eq!(parse_marker("__cdp_chunked:abc"), None);
    }

    #[test]
    fn fragmentacao_preserva_caracteres_multibyte() {
        // Emoji fora do BMP ocupa 4 bytes UTF-16 (par de surrogates) — a
        // fragmentação nunca pode cortar um char ao meio nem estourar o teto.
        let json = "🦀".repeat(1200);
        let parts = split_chunks(&json);
        assert!(parts.len() >= 2);
        assert!(parts.iter().all(|p| utf16_bytes(p) <= CHUNK_UTF16_BYTE_BUDGET));
        assert_eq!(parts.concat(), json);
    }

    #[tokio::test]
    async fn serializacao_de_tokens_preserva_campos() {
        // Garante que o formato gravado no cofre do SO é estável e reversível.
        let tokens = sample_tokens();
        let json = serde_json::to_string(&tokens).unwrap();
        let back: TokenSet = serde_json::from_str(&json).unwrap();
        assert_eq!(back.refresh_token.as_deref(), Some("refresh"));
        assert_eq!(back.scopes, vec!["drive".to_string()]);
    }
}
