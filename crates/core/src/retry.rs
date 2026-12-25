//! Retentativa com backoff exponencial para operações falháveis.
//!
//! O core não depende de runtime async — por isso a função de espera é
//! injetada pelo chamador (os provedores passam `tokio::time::sleep`).
//! Em testes, um sleeper instantâneo mantém a suíte rápida.

use crate::{Error, Result};
use std::future::Future;
use std::time::Duration;

#[derive(Debug, Clone, Copy)]
pub struct RetryPolicy {
    /// Número máximo de tentativas, incluindo a primeira.
    pub max_attempts: u32,
    pub base_delay: Duration,
    pub max_delay: Duration,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            max_attempts: 4,
            base_delay: Duration::from_millis(250),
            max_delay: Duration::from_secs(8),
        }
    }
}

impl RetryPolicy {
    /// Atraso antes da próxima tentativa (índice 0 = após a primeira falha).
    /// Erros de rate limit impõem o `retry_after` informado pelo provedor.
    fn delay_for(&self, failure_index: u32, error: &Error) -> Duration {
        // Rate limit impõe a espera exigida pelo provedor (sem teto artificial:
        // respeitar Retry-After é condição para não agravar o bloqueio).
        if let Error::RateLimited { retry_after_ms } = error {
            return Duration::from_millis(*retry_after_ms);
        }
        let shift = failure_index.min(10);
        let scaled = self.base_delay.saturating_mul(1u32 << shift);
        scaled.min(self.max_delay)
    }
}

/// Executa `op` retentando apenas erros classificados como transitórios
/// (`Error::is_retryable`): falhas de rede, offline, rate limit e 5xx.
/// Erros definitivos (autenticação, permissão, conflito…) retornam na hora.
pub async fn with_retry<T, F, Fut, S, SFut>(policy: RetryPolicy, sleep: S, mut op: F) -> Result<T>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<T>>,
    S: Fn(Duration) -> SFut,
    SFut: Future<Output = ()>,
{
    let mut attempt = 0u32;
    loop {
        match op().await {
            Ok(value) => return Ok(value),
            Err(err) => {
                attempt += 1;
                if attempt >= policy.max_attempts || !err.is_retryable() {
                    return Err(err);
                }
                let delay = policy.delay_for(attempt - 1, &err);
                tracing::debug!(attempt, delay_ms = delay.as_millis() as u64, error = %err, "retentando operação transitória");
                sleep(delay).await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::Arc;

    async fn no_sleep(_: Duration) {}

    fn fast() -> RetryPolicy {
        RetryPolicy { max_attempts: 3, base_delay: Duration::from_millis(1), max_delay: Duration::from_millis(4) }
    }

    #[tokio::test]
    async fn sucesso_na_primeira_nao_retenta() {
        let calls = Arc::new(AtomicU32::new(0));
        let c = calls.clone();
        let r: Result<u32> = with_retry(fast(), no_sleep, move || {
            let c = c.clone();
            async move {
                c.fetch_add(1, Ordering::SeqCst);
                Ok(7)
            }
        })
        .await;
        assert_eq!(r.unwrap(), 7);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn erro_transitorio_e_retentado_ate_o_teto() {
        let calls = Arc::new(AtomicU32::new(0));
        let c = calls.clone();
        let r: Result<u32> = with_retry(fast(), no_sleep, move || {
            let c = c.clone();
            async move {
                c.fetch_add(1, Ordering::SeqCst);
                Err(Error::Network("queda".into()))
            }
        })
        .await;
        assert!(r.is_err());
        assert_eq!(calls.load(Ordering::SeqCst), 3, "teto de tentativas respeitado");
    }

    #[tokio::test]
    async fn erro_definitivo_nao_retenta() {
        let calls = Arc::new(AtomicU32::new(0));
        let c = calls.clone();
        let r: Result<u32> = with_retry(fast(), no_sleep, move || {
            let c = c.clone();
            async move {
                c.fetch_add(1, Ordering::SeqCst);
                Err(Error::PermissionDenied("proibido".into()))
            }
        })
        .await;
        assert!(r.is_err());
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn falha_transitoria_seguida_de_sucesso() {
        let calls = Arc::new(AtomicU32::new(0));
        let c = calls.clone();
        let r: Result<u32> = with_retry(fast(), no_sleep, move || {
            let c = c.clone();
            async move {
                if c.fetch_add(1, Ordering::SeqCst) == 0 {
                    Err(Error::RateLimited { retry_after_ms: 1 })
                } else {
                    Ok(42)
                }
            }
        })
        .await;
        assert_eq!(r.unwrap(), 42);
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn rate_limit_impoe_espera_do_provedor() {
        let policy = RetryPolicy::default();
        let err = Error::RateLimited { retry_after_ms: 5_000 };
        assert_eq!(policy.delay_for(0, &err), Duration::from_millis(5_000));
    }

    #[test]
    fn backoff_cresce_e_satura() {
        let policy = RetryPolicy::default();
        let err = Error::Network("x".into());
        assert_eq!(policy.delay_for(0, &err), Duration::from_millis(250));
        assert_eq!(policy.delay_for(1, &err), Duration::from_millis(500));
        assert_eq!(policy.delay_for(2, &err), Duration::from_millis(1000));
        assert_eq!(policy.delay_for(20, &err), policy.max_delay);
    }
}
