//! Utilitários sobre `ByteStream` para uploads em partes.
//!
//! As APIs de upload resumível (Google) e upload session (Microsoft) exigem
//! partes de tamanho alinhado com `Content-Range` e tamanho total conhecido.
//! Este módulo materializa o stream em partes sequenciais sem nunca carregar
//! o arquivo inteiro em memória — cada parte é entregue ao callback e
//! descartada antes da próxima leitura.

use crate::error::{Error, Result};
use crate::types::ByteStream;
use bytes::{Bytes, BytesMut};
use futures::StreamExt;
use std::future::Future;

/// Teto de segurança para materializar conteúdo de tamanho desconhecido.
/// Arquivos maiores que isso DEVEM informar `size_hint` — caso contrário o
/// upload é recusado em vez de arriscar memória sem limite (seção 17).
pub const UNKNOWN_SIZE_BUFFER_CAP: u64 = 256 * 1024 * 1024;

/// Materializa um stream inteiro em memória, recusando ultrapassar o teto.
/// Usado apenas quando o tamanho total é desconhecido e a API exige
/// Content-Range com total (Google resumable e Graph upload session).
pub async fn collect_capped(mut stream: ByteStream, cap: u64) -> Result<Bytes> {
    let mut buf = BytesMut::new();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk?;
        if (buf.len() as u64) + (chunk.len() as u64) > cap {
            return Err(Error::Unsupported(format!(
                "upload sem tamanho declarado limitado a {cap} bytes; informe size_hint para arquivos maiores"
            )));
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(buf.freeze())
}

/// Percorre o stream entregando partes de exatamente `chunk_size` bytes
/// (exceto a última) ao callback, na ordem. `total` é o tamanho declarado —
/// se o stream entregar quantidade diferente, o upload é abortado com erro
/// de integridade em vez de enviar um Content-Range mentiroso à nuvem.
///
/// O callback recebe `(offset, bytes, is_final)` e pode retentar internamente;
/// um `Err` interrompe o consumo imediatamente. A parte final só é emitida
/// depois que o stream termina — nunca há "final" prematuro.
pub async fn for_each_chunk<F, Fut>(mut stream: ByteStream, total: u64, chunk_size: u64, mut on_chunk: F) -> Result<()>
where
    F: FnMut(u64, Bytes, bool) -> Fut,
    Fut: Future<Output = Result<()>>,
{
    assert!(chunk_size > 0, "chunk_size deve ser positivo");
    if total == 0 {
        on_chunk(0, Bytes::new(), true).await?;
        return Ok(());
    }

    let mut pending = BytesMut::new();
    let mut offset = 0u64;
    let mut consumed = 0u64;

    while let Some(chunk) = stream.next().await {
        let chunk = chunk?;
        consumed = consumed
            .checked_add(chunk.len() as u64)
            .ok_or_else(|| Error::Internal("overflow de tamanho de stream".into()))?;
        if consumed > total {
            return Err(Error::Internal(format!(
                "stream entregou mais bytes ({consumed}) que o tamanho declarado ({total})"
            )));
        }
        pending.extend_from_slice(&chunk);

        // Drena apenas o excedente além de uma parte inteira: manter chunk_size
        // bytes em buffer é o lookahead que garante identificar a parte final
        // somente quando o stream encerra.
        while pending.len() as u64 > chunk_size {
            let part = pending.split_to(chunk_size as usize).freeze();
            on_chunk(offset, part, false).await?;
            offset += chunk_size;
        }
    }

    if consumed < total {
        return Err(Error::Internal(format!(
            "stream terminou com {consumed} bytes, mas o tamanho declarado era {total}"
        )));
    }

    // Invariante: com consumed == total > 0, sempre resta entre 1 e chunk_size
    // bytes no buffer — a parte final, que pode ter exatamente chunk_size.
    debug_assert!(!pending.is_empty(), "total > 0 implica resto final pendente");
    let len = pending.len() as u64;
    debug_assert_eq!(offset + len, total);
    on_chunk(offset, pending.freeze(), true).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::stream;
    use std::sync::Arc;
    use tokio::sync::Mutex;

    fn stream_of(chunks: Vec<Vec<u8>>) -> ByteStream {
        Box::pin(stream::iter(chunks.into_iter().map(|c| Ok(Bytes::from(c)))))
    }

    type Parts = Arc<Mutex<Vec<(u64, Vec<u8>, bool)>>>;

    #[tokio::test]
    async fn partes_multiplas_alinhadas() {
        // 25 bytes em um item só, parte de 8 → partes: 8, 8, 8, 1(final)
        let collected: Parts = Arc::new(Mutex::new(Vec::new()));
        let c = collected.clone();
        for_each_chunk(stream_of(vec![(0..25u8).collect()]), 25, 8, move |offset, bytes, is_final| {
            let c = c.clone();
            async move {
                c.lock().await.push((offset, bytes.to_vec(), is_final));
                Ok(())
            }
        })
        .await
        .unwrap();

        let parts = collected.lock().await;
        assert_eq!(parts.len(), 4);
        assert_eq!(parts[0].0, 0);
        assert_eq!(parts[0].1.len(), 8);
        assert!(!parts[0].2);
        assert_eq!(parts[1].0, 8);
        assert!(!parts[1].2);
        assert_eq!(parts[2].0, 16);
        assert!(!parts[2].2);
        assert_eq!(parts[3].0, 24);
        assert_eq!(parts[3].1.len(), 1);
        assert!(parts[3].2, "última parte marcada como final");
        let all: Vec<u8> = parts.iter().flat_map(|p| p.1.clone()).collect();
        assert_eq!(all, (0..25u8).collect::<Vec<u8>>());
    }

    #[tokio::test]
    async fn total_exato_multiplo_de_parte_fecha_com_final() {
        // 16 bytes, parte de 8: duas partes de 8, a segunda É final.
        let collected: Parts = Arc::new(Mutex::new(Vec::new()));
        let c = collected.clone();
        for_each_chunk(stream_of(vec![vec![1u8; 16]]), 16, 8, move |offset, bytes, is_final| {
            let c = c.clone();
            async move {
                c.lock().await.push((offset, bytes.to_vec(), is_final));
                Ok(())
            }
        })
        .await
        .unwrap();

        let parts = collected.lock().await;
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0].1.len(), 8);
        assert!(!parts[0].2);
        assert_eq!(parts[1].0, 8);
        assert_eq!(parts[1].1.len(), 8);
        assert!(parts[1].2, "parte que fecha exata no total deve ser final");
    }

    #[tokio::test]
    async fn fluxo_em_pedaços_pequenos() {
        // 16 bytes chegando 5+5+6, parte de 8 — mesma saída: 8 não-final + 8 final.
        let collected: Parts = Arc::new(Mutex::new(Vec::new()));
        let c = collected.clone();
        for_each_chunk(
            stream_of(vec![vec![1u8; 5], vec![2u8; 5], vec![3u8; 6]]),
            16,
            8,
            move |offset, bytes, is_final| {
                let c = c.clone();
                async move {
                    c.lock().await.push((offset, bytes.to_vec(), is_final));
                    Ok(())
                }
            },
        )
        .await
        .unwrap();

        let parts = collected.lock().await;
        assert_eq!(parts.len(), 2);
        assert!(parts[1].2);
        let all: Vec<u8> = parts.iter().flat_map(|p| p.1.clone()).collect();
        assert_eq!(all.len(), 16);
    }

    #[tokio::test]
    async fn stream_curto_demais_e_erro() {
        let r = for_each_chunk(stream_of(vec![vec![1u8; 3]]), 10, 8, |_, _, _| async { Ok(()) }).await;
        assert!(r.is_err());
    }

    #[tokio::test]
    async fn stream_longo_demais_e_erro() {
        let r = for_each_chunk(stream_of(vec![vec![1u8; 20]]), 10, 8, |_, _, _| async { Ok(()) }).await;
        assert!(r.is_err());
    }

    #[tokio::test]
    async fn arquivo_vazio_emite_parte_final_vazia() {
        let collected: Parts = Arc::new(Mutex::new(Vec::new()));
        let c = collected.clone();
        for_each_chunk(stream_of(vec![]), 0, 8, move |offset, bytes, is_final| {
            let c = c.clone();
            async move {
                c.lock().await.push((offset, bytes.to_vec(), is_final));
                Ok(())
            }
        })
        .await
        .unwrap();
        let parts = collected.lock().await;
        assert_eq!(parts.len(), 1);
        assert_eq!(parts[0].1.len(), 0);
        assert!(parts[0].2);
    }

    #[tokio::test]
    async fn erro_no_callback_interrompe() {
        let r = for_each_chunk(stream_of(vec![vec![1u8; 16]]), 16, 8, |_, _, _| async {
            Err(Error::Network("falha injetada".into()))
        })
        .await;
        assert!(matches!(r.unwrap_err(), Error::Network(_)));
    }

    #[tokio::test]
    async fn collect_respeita_teto() {
        let big = stream_of(vec![vec![0u8; 1024]]);
        assert!(collect_capped(big, 512).await.is_err());
        let small = stream_of(vec![vec![0u8; 100]]);
        assert_eq!(collect_capped(small, 512).await.unwrap().len(), 100);
    }
}
