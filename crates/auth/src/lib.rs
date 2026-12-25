//! clouddrive-auth — autenticação OAuth 2.0 + PKCE e cofre de tokens.
//!
//! Implementa o fluxo nativo da RFC 8252 (loopback redirect), renovação
//! automática de tokens e armazenamento seguro no cofre do sistema operacional.

pub mod oauth;
pub mod pkce;
pub mod session;
pub mod store;
pub mod token;

pub use oauth::{AuthorizationGrant, AuthorizationRequest, OAuthClient, OAuthProviderConfig};
pub use session::Session;
pub use store::{KeyringTokenStore, MemoryTokenStore, TokenStore, KEYRING_SERVICE};
pub use token::TokenSet;

use clouddrive_core::{Error, Result};

/// Resolve um access token válido para a conta: usa o token em cache se ainda
/// válido, renova com o refresh token caso contrário, e persiste o resultado.
///
/// Este é o único ponto de renovação do sistema — todas as camadas que precisam
/// de token passam por aqui (seção 18: tratamento de token expirado).
pub async fn ensure_valid_token(
    config: &OAuthProviderConfig,
    store: &dyn TokenStore,
    secret_key: &str,
) -> Result<TokenSet> {
    let current = store.load(secret_key).await?.ok_or(Error::NotAuthenticated)?;
    if !current.is_expired() {
        return Ok(current);
    }
    let refresh_token = current.refresh_token.clone().ok_or(Error::NotAuthenticated)?;
    let client = OAuthClient::new();
    let renewed = client.refresh(config, &refresh_token).await?;
    // Google nem sempre devolve um novo refresh token — preserva o anterior.
    let merged = TokenSet {
        refresh_token: renewed.refresh_token.clone().or(current.refresh_token),
        ..renewed
    };
    store.save(secret_key, &merged).await?;
    Ok(merged)
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[tokio::test]
    async fn token_valido_nao_dispara_renovacao() {
        let store = MemoryTokenStore::new();
        let valid = TokenSet {
            access_token: "ainda-vale".into(),
            refresh_token: Some("r".into()),
            expires_at: Some(chrono::Utc::now() + chrono::Duration::hours(1)),
            scopes: vec![],
            token_type: "Bearer".into(),
        };
        store.save("acct", &valid).await.unwrap();

        // Sem servidor algum configurado: se tentar renovar, falha — logo,
        // retornar com sucesso prova que não houve renovação.
        let config = OAuthProviderConfig::google("x", None);
        let tokens = ensure_valid_token(&config, &store, "acct").await.unwrap();
        assert_eq!(tokens.access_token, "ainda-vale");
    }

    #[tokio::test]
    async fn token_expirado_e_renovado_e_persistido() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "access_token": "renovado",
                "expires_in": 3600
            })))
            .mount(&server)
            .await;

        let store = MemoryTokenStore::new();
        let expired = TokenSet {
            access_token: "velho".into(),
            refresh_token: Some("refresh-original".into()),
            expires_at: Some(chrono::Utc::now() - chrono::Duration::hours(1)),
            scopes: vec![],
            token_type: "Bearer".into(),
        };
        store.save("acct", &expired).await.unwrap();

        let mut config = OAuthProviderConfig::microsoft("x");
        config.token_url = format!("{}/token", server.uri());
        let tokens = ensure_valid_token(&config, &store, "acct").await.unwrap();
        assert_eq!(tokens.access_token, "renovado");
        // Refresh token original preservado quando a resposta não traz outro.
        assert_eq!(tokens.refresh_token.as_deref(), Some("refresh-original"));

        // Persistido: nova carga do cofre já traz o token renovado.
        let loaded = store.load("acct").await.unwrap().unwrap();
        assert_eq!(loaded.access_token, "renovado");
    }
}
