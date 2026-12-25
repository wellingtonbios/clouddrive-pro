//! Representação dos tokens OAuth e regras de expiração.

use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};

/// Margem de segurança: considera o token expirado antes da hora real
/// para evitar corridas entre a verificação e o uso na requisição.
const EXPIRY_SKEW_SECS: i64 = 60;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TokenSet {
    pub access_token: String,
    pub refresh_token: Option<String>,
    pub expires_at: Option<DateTime<Utc>>,
    pub scopes: Vec<String>,
    pub token_type: String,
}

impl TokenSet {
    /// Corpo de resposta padrão OAuth2 dos endpoints de token.
    pub fn from_response(body: &serde_json::Value) -> clouddrive_core::Result<Self> {
        use clouddrive_core::Error;
        let access_token = body
            .get("access_token")
            .and_then(|v| v.as_str())
            .ok_or_else(|| Error::provider("oauth", "resposta sem access_token", None))?
            .to_string();
        let refresh_token = body.get("refresh_token").and_then(|v| v.as_str()).map(str::to_string);
        let expires_at = body
            .get("expires_in")
            .and_then(|v| v.as_i64())
            .map(|secs| Utc::now() + Duration::seconds(secs));
        let scopes = body
            .get("scope")
            .and_then(|v| v.as_str())
            .map(|s| s.split_whitespace().map(str::to_string).collect())
            .unwrap_or_default();
        let token_type = body
            .get("token_type")
            .and_then(|v| v.as_str())
            .unwrap_or("Bearer")
            .to_string();
        Ok(Self { access_token, refresh_token, expires_at, scopes, token_type })
    }

    pub fn is_expired(&self) -> bool {
        match self.expires_at {
            Some(exp) => Utc::now() + Duration::seconds(EXPIRY_SKEW_SECS) >= exp,
            // Sem expiração declarada (raro em fluxos OAuth2): assume válido.
            None => false,
        }
    }

    pub fn can_refresh(&self) -> bool {
        self.refresh_token.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_resposta_completa() {
        let body = serde_json::json!({
            "access_token": "ya29.xyz",
            "refresh_token": "1//abc",
            "expires_in": 3599,
            "scope": "https://www.googleapis.com/auth/drive",
            "token_type": "Bearer"
        });
        let t = TokenSet::from_response(&body).unwrap();
        assert_eq!(t.access_token, "ya29.xyz");
        assert_eq!(t.refresh_token.as_deref(), Some("1//abc"));
        assert!(t.expires_at.is_some());
        assert!(!t.is_expired());
        assert!(t.can_refresh());
        assert_eq!(t.scopes.len(), 1);
    }

    #[test]
    fn token_expirado_e_detectado() {
        let body = serde_json::json!({ "access_token": "x", "expires_in": -10 });
        let t = TokenSet::from_response(&body).unwrap();
        assert!(t.is_expired());
    }

    #[test]
    fn resposta_sem_access_token_falha() {
        let body = serde_json::json!({ "error": "invalid_grant" });
        assert!(TokenSet::from_response(&body).is_err());
    }
}
