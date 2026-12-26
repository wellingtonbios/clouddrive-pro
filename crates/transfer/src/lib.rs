//! clouddrive-transfer — motor de transferências.
//!
//! Fase 1: modelo persistente de tarefas e controle de banda (token bucket).
//! Fase 4: streaming nuvem→nuvem com backpressure, execução instrumentada
//! com progresso/cancelamento e downloads com finalização atômica.

pub mod engine;
pub mod model;
pub mod throttle;

pub use engine::{execute_transfer, ExecutionContext, ProviderFactory, TransferOutcome};
pub use model::{
    choose_copy_strategy, CopyStrategy, TransferEndpoint, TransferHistoryEntry, TransferKind, TransferState, TransferTask,
};
pub use throttle::{ChainedLimiter, RateLimiter};
