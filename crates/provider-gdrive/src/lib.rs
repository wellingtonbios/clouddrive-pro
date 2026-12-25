//! clouddrive-provider-gdrive — integração com a Google Drive API v3.
//!
//! ## Estado da implementação
//!
//! Fase 1 (atual): endpoints de produção, estrutura do cliente e classificação
//! de erros HTTP → `clouddrive_core::Error` (com testes contra servidor mock).
//! Fase 2: implementação completa de todas as operações da trait
//! `StorageProvider`, validada contra a API real (listagem, download com
//! Range, upload resumível, CRUD completo — ver spec seção 3.1).

use clouddrive_core::Error;

/// Endpoints de produção da Drive API v3.
pub mod endpoints {
    pub const API_BASE: &str = "https://www.googleapis.com/drive/v3";
    pub const UPLOAD_BASE: &str = "https://www.googleapis.com/upload/drive/v3";
    /// Campos solicitados em todas as listagens — pedir só o necessário
    /// reduz latência e tráfego (seção 17).
    pub const FILE_FIELDS: &str = "id,name,mimeType,size,parents,createdTime,modifiedTime,md5Checksum,trashed,shared,version,shortcutDetails";
    pub const MIME_FOLDER: &str = "application/vnd.google-apps.folder";
}

/// Traduz uma resposta de erro HTTP da API do Google para o erro unificado.
/// Centralizado aqui para que TODAS as operações classifiquem igual
/// (seção 18: rate limit, permissão, não encontrado...).
pub fn classify_http_error(status: u16, body: &str) -> Error {
    // A API do Google devolve JSON {"error": {"message": "...", "errors": [{"reason": "..."}]}}.
    let parsed = serde_json::from_str::<serde_json::Value>(body).ok();
    let message = parsed
        .as_ref()
        .and_then(|v| v.pointer("/error/message"))
        .and_then(|v| v.as_str())
        .unwrap_or(body)
        .to_string();
    let reason = parsed
        .as_ref()
        .and_then(|v| v.pointer("/error/errors/0/reason"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();

    match (status, reason.as_str()) {
        (401, _) => Error::TokenInvalid,
        (403, "rateLimitExceeded") | (403, "userRateLimitExceeded") | (429, _) => {
            Error::RateLimited { retry_after_ms: 5_000 }
        }
        (403, "insufficientFilePermissions") | (403, "insufficientPermissions") => {
            Error::PermissionDenied(message)
        }
        (403, _) => Error::PermissionDenied(message),
        (404, _) => Error::NotFound(message),
        (409, _) => Error::Conflict(message),
        (412, _) => Error::Conflict(format!("escrita condicional falhou (arquivo alterado em outro dispositivo): {message}")),
        (507, _) => Error::provider("google_drive", "cota de armazenamento esgotada", Some(status)),
        (s, _) if s >= 500 => Error::provider("google_drive", message, Some(status)),
        _ => Error::provider("google_drive", message, Some(status)),
    }
}

/// O provedor propriamente dito — implementação das operações na Fase 2.
/// Construído por conta conectada, carregando o `secret_key` usado para
/// obter tokens no cofre do SO sob demanda (nunca cacheado além do necessário).
// dead_code temporário: os campos serão usados pelas operações da Fase 2.
#[allow(dead_code)]
pub struct GoogleDriveProvider {
    pub(crate) account_secret_key: String,
    pub(crate) http: reqwest::Client,
}

impl GoogleDriveProvider {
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

    fn body(reason: &str, message: &str) -> String {
        serde_json::json!({
            "error": {
                "message": message,
                "errors": [{ "reason": reason }]
            }
        })
        .to_string()
    }

    #[test]
    fn rate_limit_vira_erro_retentavel() {
        let err = classify_http_error(403, &body("userRateLimitExceeded", "User rate limit exceeded."));
        match err {
            Error::RateLimited { .. } => {}
            other => panic!("esperava RateLimited, veio {other:?}"),
        }
        assert!(err.is_retryable());
    }

    #[test]
    fn nao_encontrado() {
        let err = classify_http_error(404, &body("notFound", "File not found: xyz."));
        assert!(matches!(err, Error::NotFound(_)));
    }

    #[test]
    fn token_expirado() {
        let err = classify_http_error(401, &body("authError", "Invalid Credentials"));
        assert!(matches!(err, Error::TokenInvalid));
    }

    #[test]
    fn permissao_insuficiente() {
        let err = classify_http_error(403, &body("insufficientFilePermissions", "The user does not have sufficient permissions."));
        assert!(matches!(err, Error::PermissionDenied(_)));
    }

    #[test]
    fn erro_500_e_retentavel() {
        let err = classify_http_error(503, &body("backendError", "Backend Error"));
        assert!(err.is_retryable());
    }

    #[test]
    fn conflito_de_escrita_condicional() {
        let err = classify_http_error(412, &body("conditionNotMet", "Precondition failed"));
        assert!(matches!(err, Error::Conflict(_)));
    }
}
