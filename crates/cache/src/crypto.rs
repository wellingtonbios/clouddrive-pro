//! Criptografia do cache local: AES-256-GCM (seção 6.3).
//!
//! Formato do arquivo criptografado:
//! `[12 bytes nonce][ciphertext][16 bytes tag GCM]` — um nonce aleatório
//! por objeto, o que torna segura a reutilização da mesma chave mestra.
//! A chave mestra fica no cofre do SO, nunca em disco nem no SQLite.

use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Nonce};
use clouddrive_core::{Error, Result};

pub const KEY_LEN: usize = 32;
pub const NONCE_LEN: usize = 12;

#[derive(Clone)]
pub struct CacheCipher {
    key: [u8; KEY_LEN],
}

impl CacheCipher {
    pub fn new(key: [u8; KEY_LEN]) -> Self {
        Self { key }
    }

    /// Gera uma chave aleatória — chamado uma única vez por instalação;
    /// o resultado deve ser guardado no cofre do sistema operacional.
    pub fn generate_key() -> [u8; KEY_LEN] {
        rand::random()
    }

    fn cipher(&self) -> Aes256Gcm {
        Aes256Gcm::new((&self.key).into())
    }

    /// Criptografa um bloco completo. Para arquivos grandes, use
    /// `encrypt_chunked` — cache é gravado em segmentos independentes.
    pub fn encrypt(&self, plaintext: &[u8]) -> Result<Vec<u8>> {
        let nonce_bytes: [u8; NONCE_LEN] = rand::random();
        let nonce = Nonce::from_slice(&nonce_bytes);
        let ciphertext = self
            .cipher()
            .encrypt(nonce, plaintext)
            .map_err(|e| Error::Crypto(format!("falha ao criptografar: {e}")))?;
        let mut out = Vec::with_capacity(NONCE_LEN + ciphertext.len());
        out.extend_from_slice(&nonce_bytes);
        out.extend_from_slice(&ciphertext);
        Ok(out)
    }

    pub fn decrypt(&self, blob: &[u8]) -> Result<Vec<u8>> {
        if blob.len() < NONCE_LEN + 16 {
            return Err(Error::Crypto("objeto criptografado truncado".into()));
        }
        let (nonce_bytes, ciphertext) = blob.split_at(NONCE_LEN);
        let nonce = Nonce::from_slice(nonce_bytes);
        self.cipher()
            .decrypt(nonce, ciphertext)
            .map_err(|e| Error::Crypto(format!("falha ao descriptografar (integridade violada ou chave errada): {e}")))
    }

    /// Criptografa segmentos de forma independente — cada um com seu nonce —
    /// permitindo leitura parcial de arquivos grandes sem descriptografar tudo.
    /// Retorna os segmentos concatenados; os limites são derivados de `chunk_size`.
    pub fn encrypt_chunked(&self, plaintext: &[u8], chunk_size: usize) -> Result<Vec<u8>> {
        let mut out = Vec::new();
        for chunk in plaintext.chunks(chunk_size) {
            out.extend_from_slice(&self.encrypt(chunk)?);
        }
        Ok(out)
    }

    /// Descriptografa um único segmento pelo seu índice, dado o tamanho de
    /// segmento original em texto claro. Cada segmento criptografado ocupa
    /// `chunk_size + NONCE_LEN + 16` bytes no blob.
    pub fn decrypt_chunk(&self, blob: &[u8], chunk_index: usize, chunk_size: usize, plaintext_len: u64) -> Result<Vec<u8>> {
        let enc_chunk_len = chunk_size + NONCE_LEN + 16;
        let start = chunk_index * enc_chunk_len;
        if start >= blob.len() {
            return Err(Error::Crypto("índice de segmento fora do blob".into()));
        }
        let is_last = (chunk_index + 1) * enc_chunk_len >= blob.len();
        let end = if is_last {
            // Último segmento pode ser mais curto: derive do tamanho em claro.
            let remaining_plain = plaintext_len as usize - chunk_index * chunk_size;
            start + remaining_plain.min(chunk_size) + NONCE_LEN + 16
        } else {
            start + enc_chunk_len
        };
        if end > blob.len() {
            return Err(Error::Crypto("blob truncado no segmento".into()));
        }
        self.decrypt(&blob[start..end])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_simples() {
        let cipher = CacheCipher::new(CacheCipher::generate_key());
        let dados = b"conteudo sensivel do cache";
        let blob = cipher.encrypt(dados).unwrap();
        assert_ne!(&blob[NONCE_LEN..NONCE_LEN + dados.len()], dados);
        assert_eq!(cipher.decrypt(&blob).unwrap(), dados);
    }

    #[test]
    fn nonces_sao_distintos_para_mesmo_conteudo() {
        let cipher = CacheCipher::new(CacheCipher::generate_key());
        let a = cipher.encrypt(b"mesmo").unwrap();
        let b = cipher.encrypt(b"mesmo").unwrap();
        assert_ne!(a, b);
    }

    #[test]
    fn adulteracao_e_detectada() {
        let cipher = CacheCipher::new(CacheCipher::generate_key());
        let mut blob = cipher.encrypt(b"integridade importa").unwrap();
        let last = blob.len() - 1;
        blob[last] ^= 0xFF;
        assert!(cipher.decrypt(&blob).is_err());
    }

    #[test]
    fn chave_errada_nao_descriptografa() {
        let c1 = CacheCipher::new(CacheCipher::generate_key());
        let c2 = CacheCipher::new(CacheCipher::generate_key());
        let blob = c1.encrypt(b"segredo").unwrap();
        assert!(c2.decrypt(&blob).is_err());
    }

    #[test]
    fn segmentos_independentes_permitem_leitura_parcial() {
        let cipher = CacheCipher::new(CacheCipher::generate_key());
        let chunk_size = 1024;
        // Arquivo de 2500 bytes → 3 segmentos (1024 + 1024 + 452).
        let dados: Vec<u8> = (0..2500u32).map(|i| (i % 251) as u8).collect();
        let blob = cipher.encrypt_chunked(&dados, chunk_size).unwrap();

        // Lê só o segmento do meio sem tocar nos demais.
        let seg1 = cipher.decrypt_chunk(&blob, 1, chunk_size, dados.len() as u64).unwrap();
        assert_eq!(seg1, dados[1024..2048]);

        // Último segmento, mais curto.
        let seg2 = cipher.decrypt_chunk(&blob, 2, chunk_size, dados.len() as u64).unwrap();
        assert_eq!(seg2, dados[2048..]);
        assert_eq!(seg2.len(), 452);
    }
}
