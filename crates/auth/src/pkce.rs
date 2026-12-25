//! Proof Key for Code Exchange (RFC 7636) — obrigatório para clientes públicos
//! de desktop/mobile, conforme seção 14 item 2 da especificação.

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use sha2::{Digest, Sha256};

/// Par verifier/challenge de uma única tentativa de autorização.
/// O verifier nunca sai do dispositivo; apenas o challenge vai na URL.
pub struct Pkce {
    pub verifier: String,
    pub challenge: String,
}

impl Pkce {
    pub fn generate() -> Self {
        // 32 bytes aleatórios → 43 caracteres base64url, dentro do intervalo
        // 43–128 exigido pela RFC 7636.
        let bytes: [u8; 32] = rand::random();
        let verifier = URL_SAFE_NO_PAD.encode(bytes);
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        Self { verifier, challenge }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verifier_tem_formato_valido() {
        let pkce = Pkce::generate();
        assert_eq!(pkce.verifier.len(), 43);
        assert!(pkce.verifier.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'));
    }

    #[test]
    fn challenge_e_sha256_do_verifier() {
        let pkce = Pkce::generate();
        let esperado = URL_SAFE_NO_PAD.encode(Sha256::digest(pkce.verifier.as_bytes()));
        assert_eq!(pkce.challenge, esperado);
    }

    #[test]
    fn pares_sao_unicos() {
        assert_ne!(Pkce::generate().verifier, Pkce::generate().verifier);
    }
}
