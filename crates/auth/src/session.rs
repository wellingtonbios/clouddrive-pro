//! `Session` — fonte de access tokens para uma conta conectada.
//!
//! Os provedores de nuvem não conhecem OAuth, keyring nem renovação: eles
//! recebem um `Arc<Session>` e pedem `access_token()` por requisição. A
//! sessão carrega do cofre sob demanda, renova quando expirado e serializa
//! renovações concorrentes por conta (várias operações simultâneas sobre a
//! mesma unidade jamais disparam dois refreshes — o segundo requisitante
//! encontra o token já renovado ao adquirir a trava).

use crate::oauth::{OAuthClient, OAuthProviderConfig};
use crate::store::TokenStore;
use crate::token::TokenSet;
use crate::ensure_valid_token;
use clouddrive_core::{Error, Result};
use std::sync::Arc;
use tokio::sync::Mutex;

pub struct Session {
    config: OAuthProviderConfig,
    secret_key: String,
    store: Arc<dyn TokenStore>,
    /// Serializa a renovação desta conta dentro do processo.
    refresh_lock: Mutex<()>,
}

impl Session {
    pub fn new(config: OAuthProviderConfig, secret_key: impl Into<String>, store: Arc<dyn TokenStore>) -> Self {
        Self {
            config,
            secret_key: secret_key.into(),
            store,
            refresh_lock: Mutex::new(()),
        }
    }

    pub fn secret_key(&self) -> &str {
        &self.secret_key
    }

    pub fn config(&self) -> &OAuthProviderConfig {
        &self.config
    }

    /// Access token válido, renovando (e persistindo) se estiver expirado.
    /// Erro de `NotAuthenticated`/`TokenInvalid` aqui significa relogin —
    /// a conta deve ser marcada como desconectada na UI.
    pub async fn access_token(&self) -> Result<String> {
        let tokens = self.tokens(false).await?;
        Ok(tokens.access_token)
    }

    /// Força renovação mesmo com token nominalmente válido — usado quando a
    /// API responde 401 apesar do token não expirado localmente (revogação
    /// remota, relógio distorcido, troca de escopos).
    pub async fn force_refresh(&self) -> Result<String> {
        let tokens = self.tokens(true).await?;
        Ok(tokens.access_token)
    }

    async fn tokens(&self, force: bool) -> Result<TokenSet> {
        // A trava cobre todo o ciclo carregar→renovar→persistir; quem espera
        // na fila relê o cofre já renovado e sai pelo caminho rápido.
        let _guard = self.refresh_lock.lock().await;
        if force {
            return self.renew_now().await;
        }
        ensure_valid_token(&self.config, &*self.store, &self.secret_key).await
    }

    async fn renew_now(&self) -> Result<TokenSet> {
        let current = self
            .store
            .load(&self.secret_key)
            .await?
            .ok_or(Error::NotAuthenticated)?;
        let refresh_token = current.refresh_token.clone().ok_or(Error::NotAuthenticated)?;
        let client = OAuthClient::new();
        let renewed = client.refresh(&self.config, &refresh_token).await?;
        let merged = TokenSet {
            refresh_token: renewed.refresh_token.clone().or(current.refresh_token),
            ..renewed
        };
        self.store.save(&self.secret_key, &merged).await?;
        Ok(merged)
    }

    /// Grava os tokens da conexão inicial da conta (troca do código OAuth).
    pub async fn store_initial(&self, tokens: &TokenSet) -> Result<()> {
        self.store.save(&self.secret_key, tokens).await
    }

    /// Remove os tokens do cofre — desconexão de conta.
    pub async fn clear(&self) -> Result<()> {
        self.store.delete(&self.secret_key).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::MemoryTokenStore;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn expired_token() -> TokenSet {
        TokenSet {
            access_token: "velho".into(),
            refresh_token: Some("refresh".into()),
            expires_at: Some(chrono::Utc::now() - chrono::Duration::hours(1)),
            scopes: vec![],
            token_type: "Bearer".into(),
        }
    }

    #[tokio::test]
    async fn renova_sob_demanda_quando_expirado() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "access_token": "novo", "expires_in": 3600
            })))
            .mount(&server)
            .await;

        let store: Arc<dyn TokenStore> = Arc::new(MemoryTokenStore::new());
        store.save("acct", &expired_token()).await.unwrap();

        let mut config = OAuthProviderConfig::microsoft("x");
        config.token_url = format!("{}/token", server.uri());
        let session = Session::new(config, "acct", store);

        assert_eq!(session.access_token().await.unwrap(), "novo");
    }

    #[tokio::test]
    async fn force_refresh_renova_mesmo_com_token_valido() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "access_token": "renovado-a-forca", "expires_in": 3600
            })))
            .mount(&server)
            .await;

        let store: Arc<dyn TokenStore> = Arc::new(MemoryTokenStore::new());
        let valid = TokenSet {
            access_token: "ainda-valido".into(),
            refresh_token: Some("r".into()),
            expires_at: Some(chrono::Utc::now() + chrono::Duration::hours(1)),
            scopes: vec![],
            token_type: "Bearer".into(),
        };
        store.save("acct", &valid).await.unwrap();

        let mut config = OAuthProviderConfig::google("x", None);
        config.token_url = format!("{}/token", server.uri());
        let session = Session::new(config, "acct", store);

        assert_eq!(session.access_token().await.unwrap(), "ainda-valido");
        assert_eq!(session.force_refresh().await.unwrap(), "renovado-a-forca");
    }

    #[tokio::test]
    async fn renovacoes_concorrentes_sao_serializadas() {
        use std::sync::atomic::{AtomicU32, Ordering};
        use std::sync::Arc as StdArc;

        let server = MockServer::start().await;
        // O mock conta quantas chamadas de refresh chegam ao servidor.
        let hits = StdArc::new(AtomicU32::new(0));
        let hits2 = hits.clone();
        Mock::given(method("POST"))
            .and(path("/token"))
            .respond_with(CountingResponder(hits2))
            .mount(&server)
            .await;

        let store: Arc<dyn TokenStore> = Arc::new(MemoryTokenStore::new());
        store.save("acct", &expired_token()).await.unwrap();

        let mut config = OAuthProviderConfig::microsoft("x");
        config.token_url = format!("{}/token", server.uri());
        let session = Arc::new(Session::new(config, "acct", store));

        let mut handles = vec![];
        for _ in 0..8 {
            let s = session.clone();
            handles.push(tokio::spawn(async move { s.access_token().await }));
        }
        for h in handles {
            let token = h.await.unwrap().unwrap();
            assert!(token.starts_with("renovado"));
        }
        assert_eq!(
            hits.load(Ordering::SeqCst),
            1,
            "8 requisitantes concorrentes devem disparar apenas 1 refresh"
        );
    }

    struct CountingResponder(std::sync::Arc<std::sync::atomic::AtomicU32>);
    impl wiremock::Respond for CountingResponder {
        fn respond(&self, _request: &wiremock::Request) -> wiremock::ResponseTemplate {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "access_token": "renovado-x", "expires_in": 3600
            }))
        }
    }

    #[tokio::test]
    async fn sem_tokens_no_cofre_e_not_authenticated() {
        let store: Arc<dyn TokenStore> = Arc::new(MemoryTokenStore::new());
        let session = Session::new(OAuthProviderConfig::google("x", None), "inexistente", store);
        assert!(matches!(session.access_token().await.unwrap_err(), Error::NotAuthenticated));
    }
}
