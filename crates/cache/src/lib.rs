//! clouddrive-cache — cache inteligente com criptografia AES-256-GCM.
//!
//! Componentes: cifra de segmentos independentes (leitura parcial segura) e
//! cache em disco com orçamento de espaço, TTL e remoção LRU. A integração com
//! metadados e a invalidação por ETag são ligadas na camada de montagem (Fase 4).

pub mod crypto;
pub mod disk;

pub use crypto::CacheCipher;
pub use disk::DiskCache;
