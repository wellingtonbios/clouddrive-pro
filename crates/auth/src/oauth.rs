//! Fluxo OAuth 2.0 para aplicativos nativos (RFC 8252):
//! redirecionamento por loopback em `http://127.0.0.1:<porta efêmera>`,
//! PKCE obrigatório, state anti-CSRF.
//!
//! Endpoints de produção:
//! - Google: https://accounts.google.com/o/oauth2/v2/auth + oauth2.googleapis.com/token
//! - Microsoft: login.microsoftonline.com/common (contas pessoais e corporativas)
//!
//! Os endpoints ficam na configuração (não fixos no código de teste) para que
//! os testes apontem para servidores locais sem nenhum dado fictício em produção.

use crate::pkce::Pkce;
use crate::token::TokenSet;
use base64::Engine as _;
use clouddrive_core::{Error, ProviderKind, Result};
use serde::{Deserialize, Serialize};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tracing::{debug, warn};
use url::Url;

/// Escopos mínimos necessários (seção 14 item 12): acesso completo ao Drive é
/// necessário para montar unidades de leitura/escrita com arquivos preexistentes.
pub const GOOGLE_SCOPES: &[&str] = &["https://www.googleapis.com/auth/drive"];
pub const MICROSOFT_SCOPES: &[&str] = &["offline_access", "User.Read", "Files.ReadWrite.All"];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OAuthProviderConfig {
    pub provider: ProviderKind,
    pub client_id: String,
    /// Opcional: clientes públicos de desktop/mobile usam apenas PKCE.
    /// O client secret de apps desktop do Google não é um segredo real
    /// (documentação oficial), mas mesmo assim nunca é gravado em logs.
    #[serde(skip_serializing)]
    pub client_secret: Option<String>,
    pub auth_url: String,
    pub token_url: String,
    pub scopes: Vec<String>,
}

impl OAuthProviderConfig {
    /// Endpoints de produção do Google Drive. O client_id é configurado pelo
    /// usuário (seu próprio projeto Google Cloud) — ver docs/setup-google-cloud.md.
    pub fn google(client_id: impl Into<String>, client_secret: Option<String>) -> Self {
        Self {
            provider: ProviderKind::GoogleDrive,
            client_id: client_id.into(),
            client_secret,
            auth_url: "https://accounts.google.com/o/oauth2/v2/auth".into(),
            token_url: "https://oauth2.googleapis.com/token".into(),
            scopes: GOOGLE_SCOPES.iter().map(|s| s.to_string()).collect(),
        }
    }

    /// Endpoints de produção do Microsoft Identity Platform (/common cobre
    /// contas pessoais e OneDrive for Business).
    pub fn microsoft(client_id: impl Into<String>) -> Self {
        Self {
            provider: ProviderKind::OneDrive,
            client_id: client_id.into(),
            client_secret: None,
            auth_url: "https://login.microsoftonline.com/common/oauth2/v2.0/authorize".into(),
            token_url: "https://login.microsoftonline.com/common/oauth2/v2.0/token".into(),
            scopes: MICROSOFT_SCOPES.iter().map(|s| s.to_string()).collect(),
        }
    }
}

/// Estado de uma tentativa de autorização em andamento.
pub struct AuthorizationRequest {
    /// URL para abrir no navegador do usuário.
    pub url: Url,
    /// Ouvinte do loopback já vinculado — passe para `wait_for_callback`.
    listener: TcpListener,
    verifier: String,
    state: String,
    redirect_uri: String,
}

impl AuthorizationRequest {
    pub fn redirect_uri(&self) -> &str {
        &self.redirect_uri
    }

    /// Aguarda o navegador redirecionar de volta com o código de autorização.
    /// Valida o state anti-CSRF antes de aceitar.
    pub async fn wait_for_callback(self, timeout: Duration) -> Result<AuthorizationGrant> {
        let expected_state = self.state.clone();
        let accept = async {
            let (mut socket, peer) = self
                .listener
                .accept()
                .await
                .map_err(|e| Error::Network(format!("falha ao aceitar conexão de loopback: {e}")))?;
            debug!(%peer, "conexão de retorno OAuth recebida");

            let mut buf = vec![0u8; 8192];
            let n = socket
                .read(&mut buf)
                .await
                .map_err(|e| Error::Network(format!("falha ao ler callback OAuth: {e}")))?;
            let request = String::from_utf8_lossy(&buf[..n]).to_string();
            let outcome = parse_callback_query(&request, &expected_state);

            let (status, body) = match &outcome {
                Ok(_) => (
                    "200 OK",
                    "<html><head><meta charset=\"utf-8\"><title>CloudDrive Pro</title></head>\
                     <body style=\"font-family:sans-serif;text-align:center;padding:40px\">\
                     <h2>Conexão autorizada</h2>\
                     <p>Você já pode fechar esta aba e voltar ao CloudDrive Pro.</p></body></html>",
                ),
                Err(_) => (
                    "400 Bad Request",
                    "<html><head><meta charset=\"utf-8\"><title>CloudDrive Pro</title></head>\
                     <body style=\"font-family:sans-serif;text-align:center;padding:40px\">\
                     <h2>Falha na autorização</h2>\
                     <p>State inválido ou autorização negada. Tente novamente pelo aplicativo.</p></body></html>",
                ),
            };
            let response = format!(
                "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = socket.write_all(response.as_bytes()).await;
            outcome
        };

        match tokio::time::timeout(timeout, accept).await {
            Ok(result) => result.map(|code| AuthorizationGrant {
                code,
                verifier: self.verifier,
                redirect_uri: self.redirect_uri,
            }),
            Err(_) => Err(Error::Internal(
                "tempo esgotado aguardando a autorização no navegador".into(),
            )),
        }
    }
}

/// Extrai `GET /?code=...&state=...` da requisição HTTP crua e valida o state.
fn parse_callback_query(request: &str, expected_state: &str) -> Result<String> {
    let line = request.lines().next().unwrap_or_default();
    let path = line
        .split_whitespace()
        .nth(1)
        .ok_or_else(|| Error::Internal("callback OAuth malformado".into()))?;
    let url = Url::parse(&format!("http://localhost{path}"))
        .map_err(|e| Error::Internal(format!("callback OAuth com URL inválida: {e}")))?;

    let mut code = None;
    let mut state = None;
    let mut error = None;
    for (k, v) in url.query_pairs() {
        match k.as_ref() {
            "code" => code = Some(v.to_string()),
            "state" => state = Some(v.to_string()),
            "error" => error = Some(v.to_string()),
            _ => {}
        }
    }

    if error.is_some() {
        return Err(Error::NotAuthenticated);
    }
    match (code, state) {
        (Some(code), Some(state)) if state == expected_state => Ok(code),
        (Some(_), Some(_)) => {
            warn!("callback OAuth com state divergente — possível tentativa de CSRF");
            Err(Error::Internal("state do callback OAuth não confere".into()))
        }
        _ => Err(Error::Internal("callback OAuth sem código de autorização".into())),
    }
}

/// Código de autorização validado, pronto para a troca por tokens.
pub struct AuthorizationGrant {
    pub code: String,
    verifier: String,
    redirect_uri: String,
}

pub struct OAuthClient {
    http: reqwest::Client,
}

impl Default for OAuthClient {
    fn default() -> Self {
        Self::new()
    }
}

impl OAuthClient {
    pub fn new() -> Self {
        let http = reqwest::Client::builder()
            .user_agent(concat!("CloudDrivePro/", env!("CARGO_PKG_VERSION")))
            .build()
            .expect("cliente HTTP base deve construir");
        Self { http }
    }

    /// Inicia o fluxo: vincula o loopback, monta a URL de autorização com PKCE.
    /// O chamador deve abrir `request.url` no navegador e aguardar o callback.
    pub async fn begin_authorization(&self, config: &OAuthProviderConfig) -> Result<AuthorizationRequest> {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .map_err(|e| Error::Network(format!("não foi possível abrir porta de loopback: {e}")))?;
        let port = listener
            .local_addr()
            .map_err(|e| Error::Network(e.to_string()))?
            .port();
        // Host do redirect por provedor — armadilha real descoberta na
        // validação E2E: contas Microsoft pessoais rejeitam `127.0.0.1` e
        // exigem `localhost` (o host registrado no Entra); o Google aceita
        // qualquer loopback. O listener permanece em IPv4 — navegadores
        // resolvem localhost para ::1 mas recaem em 127.0.0.1 (happy eyeballs),
        // mesmo comportamento do MSAL da própria Microsoft.
        let host = match config.provider {
            ProviderKind::OneDrive => "localhost",
            _ => "127.0.0.1",
        };
        let redirect_uri = format!("http://{host}:{port}/");
        let pkce = Pkce::generate();
        let state = {
            let bytes: [u8; 16] = rand::random();
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
        };

        let mut url = Url::parse(&config.auth_url).map_err(|e| Error::Config(format!("auth_url inválida: {e}")))?;
        {
            let mut q = url.query_pairs_mut();
            q.append_pair("client_id", &config.client_id);
            q.append_pair("redirect_uri", &redirect_uri);
            q.append_pair("response_type", "code");
            q.append_pair("scope", &config.scopes.join(" "));
            q.append_pair("state", &state);
            q.append_pair("code_challenge", &pkce.challenge);
            q.append_pair("code_challenge_method", "S256");
            match config.provider {
                ProviderKind::GoogleDrive => {
                    // Necessário para receber refresh token do Google.
                    q.append_pair("access_type", "offline");
                    q.append_pair("prompt", "consent");
                }
                ProviderKind::OneDrive => {
                    // Microsoft recomenda modo de resposta query para apps nativos.
                    q.append_pair("response_mode", "query");
                }
                _ => {}
            }
        }

        Ok(AuthorizationRequest {
            url,
            listener,
            verifier: pkce.verifier,
            state,
            redirect_uri,
        })
    }

    /// Troca o código de autorização pelos tokens (com o verifier PKCE).
    pub async fn exchange_code(&self, config: &OAuthProviderConfig, grant: &AuthorizationGrant) -> Result<TokenSet> {
        let mut form = vec![
            ("grant_type".to_string(), "authorization_code".to_string()),
            ("code".to_string(), grant.code.clone()),
            ("redirect_uri".to_string(), grant.redirect_uri.clone()),
            ("client_id".to_string(), config.client_id.clone()),
            ("code_verifier".to_string(), grant.verifier.clone()),
        ];
        if let Some(secret) = &config.client_secret {
            form.push(("client_secret".to_string(), secret.clone()));
        }
        self.token_request(config, &form).await
    }

    /// Renova o access token usando o refresh token.
    pub async fn refresh(&self, config: &OAuthProviderConfig, refresh_token: &str) -> Result<TokenSet> {
        let mut form = vec![
            ("grant_type".to_string(), "refresh_token".to_string()),
            ("refresh_token".to_string(), refresh_token.to_string()),
            ("client_id".to_string(), config.client_id.clone()),
        ];
        if let Some(secret) = &config.client_secret {
            form.push(("client_secret".to_string(), secret.clone()));
        }
        self.token_request(config, &form).await
    }

    async fn token_request(&self, config: &OAuthProviderConfig, form: &[(String, String)]) -> Result<TokenSet> {
        let response = self
            .http
            .post(&config.token_url)
            .form(form)
            .send()
            .await
            .map_err(|e| Error::classify_network(e.to_string()))?;
        let status = response.status();
        let body: serde_json::Value = response
            .json()
            .await
            .map_err(|e| Error::provider("oauth", format!("resposta de token inválida: {e}"), None))?;

        if !status.is_success() {
            let description = body
                .get("error_description")
                .or_else(|| body.get("error"))
                .and_then(|v| v.as_str())
                .unwrap_or("erro desconhecido");
            // invalid_grant indica refresh token revogado/expirado: relogin necessário.
            if body.get("error").and_then(|v| v.as_str()) == Some("invalid_grant") {
                return Err(Error::TokenInvalid);
            }
            return Err(Error::provider("oauth", description, Some(status.as_u16())));
        }
        TokenSet::from_response(&body)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_de_autorizacao_contem_parametros_obrigatorios() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let client = OAuthClient::new();
            let config = OAuthProviderConfig::google("cliente-teste", None);
            let req = client.begin_authorization(&config).await.unwrap();
            let url = req.url.as_str();
            assert!(url.contains("client_id=cliente-teste"));
            assert!(url.contains("code_challenge="));
            assert!(url.contains("code_challenge_method=S256"));
            assert!(url.contains("access_type=offline"));
            assert!(url.contains("response_type=code"));
            assert!(url.contains("redirect_uri=http%3A%2F%2F127.0.0.1"));
            assert!(url.contains("state="));
        });
    }

    #[tokio::test]
    async fn fluxo_loopback_completo() {
        let client = OAuthClient::new();
        let config = OAuthProviderConfig::microsoft("cliente-teste");
        let req = client.begin_authorization(&config).await.unwrap();
        let redirect = req.redirect_uri().to_string();

        // Extrai o state da URL de autorização para simular o retorno legítimo.
        let state = Url::parse(req.url.as_str())
            .unwrap()
            .query_pairs()
            .find(|(k, _)| k == "state")
            .map(|(_, v)| v.to_string())
            .unwrap();

        let waiter = tokio::spawn(req.wait_for_callback(Duration::from_secs(5)));
        // Simula o navegador sendo redirecionado pelo provedor.
        let resp = reqwest::get(format!("{redirect}?code=codigo-123&state={state}"))
            .await
            .unwrap();
        assert_eq!(resp.status(), 200);

        let grant = waiter.await.unwrap().unwrap();
        assert_eq!(grant.code, "codigo-123");
    }

    #[tokio::test]
    async fn callback_com_state_errado_e_rejeitado() {
        let client = OAuthClient::new();
        let config = OAuthProviderConfig::google("cliente-teste", None);
        let req = client.begin_authorization(&config).await.unwrap();
        let redirect = req.redirect_uri().to_string();

        let waiter = tokio::spawn(req.wait_for_callback(Duration::from_secs(5)));
        let resp = reqwest::get(format!("{redirect}?code=x&state=state-adversario"))
            .await
            .unwrap();
        assert_eq!(resp.status(), 400);

        assert!(waiter.await.unwrap().is_err());
    }

    #[tokio::test]
    async fn troca_de_codigo_contra_endpoint_local() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "access_token": "token-real-mock",
                "refresh_token": "refresh-mock",
                "expires_in": 3600,
                "token_type": "Bearer"
            })))
            .mount(&server)
            .await;

        let client = OAuthClient::new();
        let mut config = OAuthProviderConfig::google("cliente-teste", None);
        config.token_url = format!("{}/token", server.uri());

        let grant = AuthorizationGrant {
            code: "codigo".into(),
            verifier: "verifier".into(),
            redirect_uri: "http://127.0.0.1:1/".into(),
        };
        let tokens = client.exchange_code(&config, &grant).await.unwrap();
        assert_eq!(tokens.access_token, "token-real-mock");
        assert_eq!(tokens.refresh_token.as_deref(), Some("refresh-mock"));
    }

    #[tokio::test]
    async fn invalid_grant_vira_token_invalid() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/token"))
            .respond_with(ResponseTemplate::new(400).set_body_json(serde_json::json!({
                "error": "invalid_grant",
                "error_description": "Token has been expired or revoked."
            })))
            .mount(&server)
            .await;

        let client = OAuthClient::new();
        let mut config = OAuthProviderConfig::microsoft("cliente-teste");
        config.token_url = format!("{}/token", server.uri());

        let err = client.refresh(&config, "refresh-morto").await.unwrap_err();
        assert!(matches!(err, Error::TokenInvalid));
    }
}
