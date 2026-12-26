//! Tipo de erro unificado do CloudDrive Pro.
//!
//! Todas as camadas convertem seus erros específicos para este enum,
//! preservando a classificação necessária para o tratamento descrito
//! na seção 18 da especificação (token expirado, rate limit, conflito etc.).

use thiserror::Error;

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, Error)]
pub enum Error {
    #[error("autenticação necessária: a conta não está conectada ou o login foi revogado")]
    NotAuthenticated,

    #[error("token de acesso expirado ou inválido; renovação necessária")]
    TokenInvalid,

    #[error("limite de requisições da API atingido; repita após {retry_after_ms} ms")]
    RateLimited { retry_after_ms: u64 },

    #[error("não encontrado: {0}")]
    NotFound(String),

    #[error("já existe: {0}")]
    AlreadyExists(String),

    #[error("entrada inválida: {0}")]
    InvalidInput(String),

    #[error("permissão insuficiente: {0}")]
    PermissionDenied(String),

    #[error("conflito: {0}")]
    Conflict(String),

    #[error("operação não suportada: {0}")]
    Unsupported(String),

    #[error("erro do provedor {provider}: {message}")]
    Provider {
        provider: String,
        message: String,
        status: Option<u16>,
    },

    #[error("erro de rede: {0}")]
    Network(String),

    #[error("dispositivo offline: sem conectividade com a internet")]
    Offline,

    #[error("erro de cache: {0}")]
    Cache(String),

    #[error("espaço insuficiente no cache local")]
    CacheFull,

    #[error("erro de montagem: {0}")]
    Mount(String),

    #[error("erro de configuração: {0}")]
    Config(String),

    #[error("erro de banco de dados: {0}")]
    Database(String),

    #[error("erro de criptografia: {0}")]
    Crypto(String),

    #[error("operação cancelada")]
    Cancelled,

    #[error("arquivo bloqueado por outro dispositivo: {0}")]
    Locked(String),

    #[error("erro de entrada/saída: {0}")]
    Io(#[from] std::io::Error),

    #[error("erro interno: {0}")]
    Internal(String),
}

impl Error {
    pub fn provider(provider: impl Into<String>, message: impl Into<String>, status: Option<u16>) -> Self {
        Self::Provider {
            provider: provider.into(),
            message: message.into(),
            status,
        }
    }

    /// Erros transitórios que justificam nova tentativa com backoff exponencial.
    pub fn is_retryable(&self) -> bool {
        matches!(
            self,
            Error::Network(_) | Error::Offline | Error::RateLimited { .. }
        ) || matches!(self, Error::Provider { status: Some(s), .. } if *s >= 500)
    }

    /// Classifica erros de rede comuns (DNS, TLS, reset de conexão) vindos de strings,
    /// usado pelos provedores ao traduzir erros de HTTP.
    pub fn classify_network(message: impl Into<String>) -> Self {
        let msg = message.into();
        let lower = msg.to_lowercase();
        if lower.contains("dns") || lower.contains("connect") || lower.contains("unreachable") {
            Error::Offline
        } else {
            Error::Network(msg)
        }
    }
}
