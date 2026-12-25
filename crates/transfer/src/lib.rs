//! clouddrive-transfer — motor de transferências.
//!
//! Fase 1: modelo persistente de tarefas e controle de banda (token bucket).
//! Fase 4: scheduler com concorrência configurável, streaming nuvem→nuvem,
//! uploads multipart resumíveis, verificação de integridade e retomada.

pub mod model;
pub mod throttle;

pub use model::{choose_copy_strategy, CopyStrategy, TransferEndpoint, TransferKind, TransferState, TransferTask};
pub use throttle::{ChainedLimiter, RateLimiter};
