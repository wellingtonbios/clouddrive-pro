//! clouddrive-core — núcleo de domínio do CloudDrive Pro.
//!
//! Contém os tipos compartilhados, o erro unificado e a trait `StorageProvider`
//! que todos os provedores de nuvem implementam. Não depende de HTTP, banco de
//! dados ou sistema operacional — é a camada mais interna da arquitetura.

pub mod config;
pub mod error;
pub mod provider;
pub mod retry;
pub mod stream;
pub mod types;

pub use config::{AccessMode, Account, BandwidthLimit, CachePolicy, Device, DriveConfig, MountKind, ProviderKind};
pub use error::{Error, Result};
pub use provider::{ListPage, ProviderCapabilities, StorageProvider, WriteOptions};
pub use retry::{with_retry, RetryPolicy};
pub use stream::{collect_capped, for_each_chunk, UNKNOWN_SIZE_BUFFER_CAP};
pub use types::{ByteRange, ByteStream, ContentHash, FileEntry, FileId, FileKind, HashKind, PageToken, Quota};
