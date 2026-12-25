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

    fn entry(secret_key: &str) -> Result<keyring::Entry> {
        keyring::Entry::new(KEYRING_SERVICE, secret_key)
            .map_err(|e| Error::Crypto(format!("falha ao acessar o cofre do sistema: {e}")))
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
        let entry = Self::entry(secret_key)?;
        // keyring é síncrono; a operação é curta e fora do caminho quente.
        tokio::task::spawn_blocking(move || entry.set_password(&json))
            .await
            .map_err(|e| Error::Internal(e.to_string()))?
            .map_err(|e| Error::Crypto(format!("falha ao gravar token no cofre: {e}")))
    }

    async fn load(&self, secret_key: &str) -> Result<Option<TokenSet>> {
        let entry = Self::entry(secret_key)?;
        let result = tokio::task::spawn_blocking(move || entry.get_password())
            .await
            .map_err(|e| Error::Internal(e.to_string()))?;
        match result {
            Ok(json) => serde_json::from_str(&json)
                .map(Some)
                .map_err(|e| Error::Crypto(format!("token corrompido no cofre: {e}"))),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(Error::Crypto(format!("falha ao ler token do cofre: {e}"))),
        }
    }

    async fn delete(&self, secret_key: &str) -> Result<()> {
        let entry = Self::entry(secret_key)?;
        let result = tokio::task::spawn_blocking(move || entry.delete_credential())
            .await
            .map_err(|e| Error::Internal(e.to_string()))?;
        match result {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(Error::Crypto(format!("falha ao remover token do cofre: {e}"))),
        }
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
