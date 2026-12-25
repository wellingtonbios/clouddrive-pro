//! clouddrive-provider-onedrive — integração com a Microsoft Graph API.
//!
//! ## Estado da implementação
//!
//! Fase 1 (atual): endpoints de produção, estrutura do cliente e classificação
//! de erros HTTP → `clouddrive_core::Error` com testes. Fase 2: implementação
//! completa da trait `StorageProvider` (listagem, download com Range, upload
//! sessions para arquivos grandes, CRUD — spec seção 3.1), cobrindo contas
//! pessoais e OneDrive for Business via endpoint /me/drive.

use clouddrive_core::Error;

pub mod endpoints {
    pub const GRAPH_BASE: &str = "https://graph.microsoft.com/v1.0";
    /// Campos do driveItem solicitados nas listagens.
    pub const ITEM_FIELDS: &str = "id,name,size,parentReference,createdDateTime,lastModifiedDateTime,eTag,file,folder,shared,deleted";
}

/// Traduz erros HTTP da Graph API para o erro unificado.
/// Formato Graph: {"error": {"code": "...", "message": "..."}}.
pub fn classify_http_error(status: u16, body: &str) -> Error {
    let parsed = serde_json::from_str::<serde_json::Value>(body).ok();
    let code = parsed
        .as_ref()
        .and_then(|v| v.pointer("/error/code"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let message = parsed
        .as_ref()
        .and_then(|v| v.pointer("/error/message"))
        .and_then(|v| v.as_str())
        .unwrap_or(body)
        .to_string();

    match (status, code.as_str()) {
        (401, _) => Error::TokenInvalid,
        (429, _) => {
            // Graph devolve Retry-After no header — tratado pelo cliente HTTP;
            // aqui usamos um padrão conservador.
            Error::RateLimited { retry_after_ms: 10_000 }
        }
        (403, "accessDenied") | (403, _) => Error::PermissionDenied(message),
        (404, "itemNotFound") | (404, _) => Error::NotFound(message),
        (409, _) | (412, _) => Error::Conflict(format!("conflito de versão ou nome ({code}): {message}")),
        (507, _) => Error::provider("onedrive", "cota de armazenamento esgotada", Some(status)),
        (s, _) if s >= 500 => Error::provider("onedrive", message, Some(status)),
        (_, "nameAlreadyExists") => Error::Conflict(message),
        _ => Error::provider("onedrive", format!("{code}: {message}"), Some(status)),
    }
}

/// O provedor propriamente dito — implementação das operações na Fase 2.
// dead_code temporário: os campos serão usados pelas operações da Fase 2.
#[allow(dead_code)]
pub struct OneDriveProvider {
    pub(crate) account_secret_key: String,
    pub(crate) http: reqwest::Client,
}

impl OneDriveProvider {
    pub fn new(account_secret_key: impl Into<String>) -> Self {
        Self {
            account_secret_key: account_secret_key.into(),
            http: reqwest::Client::builder()
                .user_agent(concat!("CloudDrivePro/", env!("CARGO_PKG_VERSION")))
                .build()
                .expect("cliente HTTP deve construir"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn body(code: &str, message: &str) -> String {
        serde_json::json!({ "error": { "code": code, "message": message } }).to_string()
    }

    #[test]
    fn rate_limit_graph() {
        let err = classify_http_error(429, &body("tooManyRequests", "Too many requests"));
        assert!(matches!(err, Error::RateLimited { .. }));
        assert!(err.is_retryable());
    }

    #[test]
    fn item_nao_encontrado() {
        let err = classify_http_error(404, &body("itemNotFound", "Item does not exist"));
        assert!(matches!(err, Error::NotFound(_)));
    }

    #[test]
    fn conflito_de_nome() {
        let err = classify_http_error(409, &body("nameAlreadyExists", "Name already exists"));
        assert!(matches!(err, Error::Conflict(_)));
    }

    #[test]
    fn token_invalido() {
        let err = classify_http_error(401, &body("InvalidAuthenticationToken", "Access token has expired"));
        assert!(matches!(err, Error::TokenInvalid));
    }

    #[test]
    fn erro_servidor_retentavel() {
        let err = classify_http_error(503, &body("serviceNotAvailable", "Service unavailable"));
        assert!(err.is_retryable());
    }
}
