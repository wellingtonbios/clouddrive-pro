//! Controle de largura de banda (seção 10) via token bucket assíncrono.
//!
//! Limitadores podem ser encadeados: uma transferência sujeita ao limite da
//! unidade E ao limite global consome tokens dos dois. Compartilhar o mesmo
//! `RateLimiter` entre várias transferências faz o limite valer para o
//! agregado, como esperado pelo usuário.

use parking_lot::Mutex;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Intervalo de reabastecimento do bucket — granularidade fina evita
/// tráfego em rajadas mesmo com limites altos.
const REFILL_INTERVAL: Duration = Duration::from_millis(50);
/// Tamanho máximo de aquisição por vez: mantém a responsividade ao
/// pause/cancel e distribui o limite entre streams concorrentes.
const MAX_CHUNK: u64 = 256 * 1024;

struct Bucket {
    tokens: f64,
    rate_per_sec: f64,
    last_refill: Instant,
    paused: bool,
}

#[derive(Clone)]
pub struct RateLimiter {
    inner: Arc<Mutex<Bucket>>,
}

impl RateLimiter {
    /// `bytes_per_sec = 0` significa sem limite (aquisições retornam imediatamente).
    pub fn new(bytes_per_sec: u64) -> Self {
        Self {
            inner: Arc::new(Mutex::new(Bucket {
                tokens: bytes_per_sec as f64,
                rate_per_sec: bytes_per_sec as f64,
                last_refill: Instant::now(),
                paused: false,
            })),
        }
    }

    pub fn unlimited() -> Self {
        Self::new(0)
    }

    pub fn is_unlimited(&self) -> bool {
        self.inner.lock().rate_per_sec == 0.0
    }

    /// Altera o limite em tempo de execução (tela de configurações).
    pub fn set_rate(&self, bytes_per_sec: u64) {
        let mut b = self.inner.lock();
        b.rate_per_sec = bytes_per_sec as f64;
        b.tokens = b.tokens.min(bytes_per_sec as f64);
    }

    pub fn rate(&self) -> u64 {
        self.inner.lock().rate_per_sec as u64
    }

    /// Pausa/retoma as transferências que usam este limitador (seção 10).
    pub fn set_paused(&self, paused: bool) {
        self.inner.lock().paused = paused;
    }

    pub fn is_paused(&self) -> bool {
        self.inner.lock().paused
    }

    fn refill(b: &mut Bucket) {
        let now = Instant::now();
        let elapsed = now.duration_since(b.last_refill).as_secs_f64();
        if elapsed > 0.0 {
            // Capacidade máxima: 1 segundo de tráfego — evita crédito
            // acumulado gigante após períodos ociosos.
            b.tokens = (b.tokens + b.rate_per_sec * elapsed).min(b.rate_per_sec);
            b.last_refill = now;
        }
    }

    /// Aguarda permissão para transferir até `wanted` bytes.
    /// Retorna quanto foi concedido (sempre ≤ wanted).
    pub async fn acquire(&self, wanted: u64) -> u64 {
        let wanted = wanted.clamp(1, MAX_CHUNK);
        loop {
            let wait = {
                let mut b = self.inner.lock();
                if b.rate_per_sec == 0.0 && !b.paused {
                    return wanted;
                }
                if b.paused {
                    REFILL_INTERVAL
                } else {
                    Self::refill(&mut b);
                    if b.tokens >= 1.0 {
                        let grant = (wanted as f64).min(b.tokens);
                        b.tokens -= grant;
                        return grant as u64;
                    }
                    // Tempo até acumular ao menos 1 byte.
                    let deficit = 1.0 - b.tokens;
                    Duration::from_secs_f64(deficit / b.rate_per_sec).max(Duration::from_millis(1))
                }
            };
            tokio::time::sleep(wait.min(REFILL_INTERVAL)).await;
        }
    }
}

/// Combina vários limitadores — a transferência respeita todos simultaneamente.
pub struct ChainedLimiter {
    limiters: Vec<RateLimiter>,
}

impl ChainedLimiter {
    pub fn new(limiters: Vec<RateLimiter>) -> Self {
        Self { limiters }
    }

    pub async fn acquire(&self, wanted: u64) -> u64 {
        if self.limiters.is_empty() {
            return wanted;
        }
        // Concede o mínimo entre os limites, consumindo de todos.
        let mut grant = wanted;
        let mut grants = Vec::with_capacity(self.limiters.len());
        for l in &self.limiters {
            let g = l.acquire(grant).await;
            grant = grant.min(g.max(1));
            grants.push(g);
        }
        grant
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn ilimitado_retorna_imediato() {
        let l = RateLimiter::unlimited();
        let start = Instant::now();
        let got = l.acquire(1_000_000).await;
        assert_eq!(got, MAX_CHUNK);
        assert!(start.elapsed() < Duration::from_millis(50));
    }

    #[tokio::test]
    async fn taxa_e_respeitada_em_janela_de_tempo() {
        // 1 MB/s com bucket cheio: o primeiro MB sai instantaneamente
        // (rajada inicial legítima do token bucket). Os próximos 2 MB
        // precisam ser reabastecidos à taxa — tempo total ≈ 2 segundos.
        let l = RateLimiter::new(1_000_000);
        let start = Instant::now();
        let mut total = 0u64;
        while total < 3_000_000 {
            total += l.acquire(3_000_000 - total).await;
        }
        let elapsed = start.elapsed();
        assert!(elapsed >= Duration::from_millis(1700), "rápido demais: {elapsed:?}");
        assert!(elapsed <= Duration::from_millis(4000), "lento demais: {elapsed:?}");
        assert_eq!(total, 3_000_000);
    }

    #[tokio::test]
    async fn pausa_bloqueia_e_retomada_libera() {
        let l = RateLimiter::new(1_000_000);
        // Consome o crédito inicial.
        let mut consumed = 0u64;
        while consumed < 900_000 {
            consumed += l.acquire(100_000).await;
        }
        l.set_paused(true);

        let l2 = l.clone();
        let handle = tokio::spawn(async move { l2.acquire(50_000).await });
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert!(!handle.is_finished(), "aquisição deveria estar bloqueada na pausa");

        l.set_paused(false);
        let got = tokio::time::timeout(Duration::from_secs(3), handle).await.unwrap().unwrap();
        assert!(got > 0);
    }

    #[tokio::test]
    async fn limite_compartilhado_vale_para_o_agregado() {
        // Duas "transferências" concorrentes no mesmo limitador de 1 MB/s
        // não podem, juntas, ultrapassar ~1 MB/s. Agregado de 3 MB:
        // 1 MB coberto pela rajada inicial do bucket, os outros 2 MB
        // precisam de ~2s de reabastecimento.
        let l = RateLimiter::new(1_000_000);
        let start = Instant::now();
        let mut handles = Vec::new();
        for _ in 0..2 {
            let l2 = l.clone();
            handles.push(tokio::spawn(async move {
                let mut total = 0u64;
                while total < 1_500_000 {
                    // Pede apenas o que falta — acquire nunca concede mais
                    // que o pedido, então o total fecha exatamente em 1,5 MB.
                    total += l2.acquire(1_500_000 - total).await;
                }
                total
            }));
        }
        for h in handles {
            assert_eq!(h.await.unwrap(), 1_500_000);
        }
        let elapsed = start.elapsed();
        assert!(elapsed >= Duration::from_millis(1500), "agregado furou o limite: {elapsed:?}");
    }
}
