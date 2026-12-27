//! Buffer de escrita write-back com spillover para disco criptografado.
//!
//! Nuvens não suportam escrita posicional — o upload é sempre do conteúdo
//! completo no flush. Arquivos pequenos acumulam em memória (caminho rápido);
//! ao cruzar o limiar, o conteúdo migra para arquivo temporário em disco
//! criptografado em segmentos independentes de 4 MiB (AES-256-GCM, mesmo
//! formato do cache) — a memória fica limitada a um segmento por arquivo
//! não importa o tamanho final, e o flush alimenta o provedor em stream
//! sequencial sem materializar o arquivo inteiro.
//!
//! A chave é efêmera por buffer: o arquivo temporário nunca precisa ser
//! lido após o flush/crash, então nenhuma persistência de chave é exigida.
//! Segmentos nunca escritos dentro do comprimento lógico leem como zeros
//! (semântica de arquivo esparso, como NTFS).

use clouddrive_cache::CacheCipher;
use clouddrive_core::{ByteStream, Error, Result};
use std::collections::HashSet;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

/// Segmento de texto claro: 4 MiB — ocupa `SEGMENT_LEN + 28` bytes em disco
/// (12 de nonce + 16 de tag GCM).
pub const SEGMENT_LEN: u64 = 4 * 1024 * 1024;
const OVERHEAD: u64 = 12 + 16;
const STRIDE: u64 = SEGMENT_LEN + OVERHEAD;
/// Limiar padrão de spillover: 32 MiB — abaixo disso tudo fica em memória.
pub const DEFAULT_SPILL_THRESHOLD: u64 = 32 * 1024 * 1024;

enum Inner {
    Mem(Vec<u8>),
    Disk(DiskState),
}

struct DiskState {
    file: std::fs::File,
    path: PathBuf,
    cipher: CacheCipher,
    /// Índices de segmento efetivamente gravados — os demais leem como zeros.
    present: HashSet<u64>,
    /// Segmento quente em texto claro: escritas sequenciais do Windows
    /// chegam em fatias de poucos KiB no mesmo segmento — sem isso cada
    /// fatia custaria decriptação+encriptação de 4 MiB.
    hot: Option<(u64, Vec<u8>)>,
}

impl Drop for DiskState {
    fn drop(&mut self) {
        // O temporário é inútil sem o buffer — remove best-effort.
        let _ = std::fs::remove_file(&self.path);
    }
}

pub struct WritebackBuffer {
    inner: Inner,
    len: u64,
    threshold: u64,
    dir: PathBuf,
}

impl WritebackBuffer {
    pub fn new(dir: PathBuf) -> Self {
        Self::with_threshold(dir, DEFAULT_SPILL_THRESHOLD)
    }

    pub fn with_threshold(dir: PathBuf, threshold: u64) -> Self {
        Self { inner: Inner::Mem(Vec::new()), len: 0, threshold, dir }
    }

    pub fn len(&self) -> u64 {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Escrita posicional — estende o arquivo com zeros quando há lacuna.
    pub fn write_at(&mut self, offset: u64, bytes: &[u8]) -> Result<usize> {
        let end = offset.saturating_add(bytes.len() as u64);
        let spills = end > self.threshold;
        match &mut self.inner {
            Inner::Mem(data) if !spills => {
                let start = offset as usize;
                let endu = end as usize;
                if endu > data.len() {
                    data.resize(endu, 0);
                }
                data[start..endu].copy_from_slice(bytes);
            }
            _ => {
                self.ensure_disk()?;
                self.write_at_disk(offset, bytes)?;
            }
        }
        if end > self.len {
            self.len = end;
        }
        Ok(bytes.len())
    }

    /// Trunca o comprimento lógico — segmentos além do fim são esquecidos.
    pub fn truncate(&mut self, size: u64) -> Result<()> {
        match &mut self.inner {
            Inner::Mem(data) => {
                data.truncate(size as usize);
                if size as usize > data.len() {
                    data.resize(size as usize, 0);
                }
            }
            Inner::Disk(_) => {
                // Nada a regravar: segmentos parcialmente cobertos leem
                // certos porque o comprimento lógico manda; os inteiramente
                // além do fim simplesmente deixam de ser lidos.
            }
        }
        self.len = size;
        Ok(())
    }

    fn ensure_disk(&mut self) -> Result<()> {
        if matches!(self.inner, Inner::Disk(_)) {
            return Ok(());
        }
        let Inner::Mem(data) = std::mem::replace(&mut self.inner, Inner::Mem(Vec::new())) else {
            unreachable!();
        };
        std::fs::create_dir_all(&self.dir)?;
        let path = self.dir.join(format!("wb-{}.tmp", uuid::Uuid::new_v4()));
        let mut file = std::fs::OpenOptions::new().read(true).write(true).create_new(true).open(&path)?;
        let cipher = CacheCipher::new(clouddrive_cache::CacheCipher::generate_key());
        let mut present = HashSet::new();
        // Migra o conteúdo em memória segmento a segmento.
        let mut index = 0u64;
        let mut written_len = 0u64;
        while written_len < data.len() as u64 {
            let start = (index * SEGMENT_LEN) as usize;
            let end = ((index + 1) * SEGMENT_LEN).min(data.len() as u64) as usize;
            if start < end {
                let blob = cipher.encrypt(&data[start..end])?;
                file.seek(SeekFrom::Start(index * STRIDE))?;
                file.write_all(&blob)?;
                present.insert(index);
            }
            written_len = end as u64;
            index += 1;
        }
        file.flush()?;
        self.inner = Inner::Disk(DiskState { file, path, cipher, present, hot: None });
        Ok(())
    }

    fn write_at_disk(&mut self, offset: u64, bytes: &[u8]) -> Result<()> {
        let Inner::Disk(state) = &mut self.inner else {
            unreachable!();
        };
        let mut pos = offset;
        let mut remaining = bytes;
        while !remaining.is_empty() {
            let seg = pos / SEGMENT_LEN;
            let in_seg = (pos % SEGMENT_LEN) as usize;
            let take = (SEGMENT_LEN as usize - in_seg).min(remaining.len());

            // Carrega o segmento (quente, disco ou zeros) e aplica a fatia.
            let mut plain = match &state.hot {
                Some((i, buf)) if *i == seg => std::mem::take(&mut state.hot).unwrap().1,
                _ => read_segment(state, seg)?,
            };
            let end = in_seg + take;
            if end > plain.len() {
                plain.resize(end, 0);
            }
            plain[in_seg..end].copy_from_slice(&remaining[..take]);

            // Persiste somente quando o segmento fecha ou a escrita acaba —
            // o quente cobre as fatias intermediárias sem custo de cifra.
            state.hot = Some((seg, plain));
            flush_hot_if_full(state)?;

            pos += take as u64;
            remaining = &remaining[take..];
        }
        Ok(())
    }

    /// Garante que qualquer segmento quente parcial está persistido —
    /// precisa rodar antes de leituras externas (flush ao provedor).
    pub fn sync(&mut self) -> Result<()> {
        if let Inner::Disk(state) = &mut self.inner {
            flush_hot(state)?;
            state.file.flush()?;
        }
        Ok(())
    }

    /// Lê uma faixa do conteúdo — usada pelo stream de flush.
    /// Zeros além do comprimento lógico nunca são retornados.
    pub fn read_range(&mut self, offset: u64, len: u64) -> Result<Vec<u8>> {
        if offset >= self.len {
            return Ok(Vec::new());
        }
        let len = len.min(self.len - offset);
        match &mut self.inner {
            Inner::Mem(data) => {
                let start = offset as usize;
                let end = (offset + len) as usize;
                Ok(data[start..end].to_vec())
            }
            Inner::Disk(state) => {
                flush_hot(state)?;
                let mut out = Vec::with_capacity(len as usize);
                let mut pos = offset;
                while pos < offset + len {
                    let seg = pos / SEGMENT_LEN;
                    let in_seg = (pos % SEGMENT_LEN) as usize;
                    let take = (SEGMENT_LEN as usize - in_seg).min((offset + len - pos) as usize);
                    let plain = read_segment(state, seg)?;
                    let avail = plain.len().saturating_sub(in_seg);
                    if avail >= take {
                        out.extend_from_slice(&plain[in_seg..in_seg + take]);
                    } else {
                        out.extend_from_slice(&plain[in_seg..]);
                        out.resize(out.len() + (take - avail), 0);
                    }
                    pos += take as u64;
                }
                Ok(out)
            }
        }
    }
}

/// Lê e decripta um segmento; ausente ou nunca escrito vira zeros no
/// comprimento cheio do segmento (o chamador corta conforme a faixa).
fn read_segment(state: &mut DiskState, seg: u64) -> Result<Vec<u8>> {
    if !state.present.contains(&seg) {
        return Ok(Vec::new());
    }
    // O comprimento em claro não é fixo no último segmento — o GCM grava
    // exatamente plaintext+28, então medimos o que há no stride.
    state.file.seek(SeekFrom::Start(seg * STRIDE))?;
    let mut blob = vec![0u8; STRIDE as usize];
    let mut read_total = 0usize;
    loop {
        match state.file.read(&mut blob[read_total..]) {
            Ok(0) => break,
            Ok(n) => read_total += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e.into()),
        }
        if read_total >= blob.len() {
            break;
        }
    }
    if read_total < OVERHEAD as usize {
        return Err(Error::Crypto(format!("segmento {seg} do write-back truncado em disco")));
    }
    blob.truncate(read_total);
    state.cipher.decrypt(&blob)
}

fn flush_hot_if_full(state: &mut DiskState) -> Result<()> {
    let full = matches!(&state.hot, Some((_, buf)) if buf.len() as u64 >= SEGMENT_LEN);
    if full {
        flush_hot(state)?;
    }
    Ok(())
}

fn flush_hot(state: &mut DiskState) -> Result<()> {
    let Some((seg, plain)) = state.hot.take() else {
        return Ok(());
    };
    let blob = state.cipher.encrypt(&plain)?;
    state.file.seek(SeekFrom::Start(seg * STRIDE))?;
    state.file.write_all(&blob)?;
    state.present.insert(seg);
    Ok(())
}

/// Snapshot consistente para o flush: o segmento quente é persistido e a
/// leitura acontece por handle independente — nada é consumido do buffer,
/// então falha de upload o preserva integralmente para a próxima tentativa.
///
/// Limitação documentada: escritas que chegarem DURANTE o upload podem se
/// misturar ao conteúdo lido (tearing) — o padrão real do Windows é escrever
/// tudo e só então fechar/flushar, e a alternativa (snapshot em memória) é
/// impossível justamente nos arquivos grandes que este modo atende.
pub struct FlushSnapshot {
    inner: SnapInner,
    len: u64,
}

enum SnapInner {
    Mem(Vec<u8>),
    Disk { file: std::fs::File, cipher: CacheCipher, present: HashSet<u64> },
}

impl FlushSnapshot {
    pub fn len(&self) -> u64 {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Stream sequencial de segmentos de ate `SEGMENT_LEN` — memória
    /// limitada a um segmento independentemente do tamanho do arquivo.
    pub fn into_stream(self) -> ByteStream {
        let state = (self, 0u64);
        Box::pin(futures::stream::try_unfold(state, |(mut snap, seg)| async move {
            let seg_len_total = snap.len.div_ceil(SEGMENT_LEN);
            if seg >= seg_len_total && snap.len > 0 {
                return Ok(None);
            }
            if snap.len == 0 {
                return Ok(None);
            }
            let offset = seg * SEGMENT_LEN;
            let take = SEGMENT_LEN.min(snap.len - offset);
            let bytes = snap.read_segment_range(offset, take)?;
            Ok(Some((bytes::Bytes::from(bytes), (snap, seg + 1))))
        }))
    }

    fn read_segment_range(&mut self, offset: u64, len: u64) -> Result<Vec<u8>> {
        match &mut self.inner {
            SnapInner::Mem(data) => Ok(data[offset as usize..(offset + len) as usize].to_vec()),
            SnapInner::Disk { file, cipher, present } => {
                let mut out = Vec::with_capacity(len as usize);
                let mut pos = offset;
                while pos < offset + len {
                    let seg = pos / SEGMENT_LEN;
                    let in_seg = (pos % SEGMENT_LEN) as usize;
                    let take = (SEGMENT_LEN as usize - in_seg).min((offset + len - pos) as usize);
                    if present.contains(&seg) {
                        file.seek(SeekFrom::Start(seg * STRIDE))?;
                        let mut blob = vec![0u8; STRIDE as usize];
                        let mut read_total = 0usize;
                        loop {
                            match file.read(&mut blob[read_total..]) {
                                Ok(0) => break,
                                Ok(n) => read_total += n,
                                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                                Err(e) => return Err(e.into()),
                            }
                            if read_total >= blob.len() {
                                break;
                            }
                        }
                        blob.truncate(read_total);
                        let plain = cipher.decrypt(&blob)?;
                        let avail = plain.len().saturating_sub(in_seg);
                        if avail >= take {
                            out.extend_from_slice(&plain[in_seg..in_seg + take]);
                        } else {
                            out.extend_from_slice(&plain[in_seg..]);
                            out.resize(out.len() + (take - avail), 0);
                        }
                    } else {
                        out.resize(out.len() + take, 0);
                    }
                    pos += take as u64;
                }
                Ok(out)
            }
        }
    }
}

impl WritebackBuffer {
    /// Prepara o snapshot de flush: persiste o quente e clona handle/cifra.
    pub fn flush_snapshot(&mut self) -> Result<FlushSnapshot> {
        self.sync()?;
        let inner = match &mut self.inner {
            Inner::Mem(data) => SnapInner::Mem(data.clone()),
            Inner::Disk(state) => SnapInner::Disk {
                file: state.file.try_clone()?,
                cipher: state.cipher.clone(),
                present: state.present.clone(),
            },
        };
        Ok(FlushSnapshot { inner, len: self.len })
    }
}

/// Limpa temporários órfãos de uma execução anterior — os buffers não
/// sobrevivem a um crash, então qualquer arquivo aqui é lixo seguro.
pub fn sweep_dir(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if entry.file_name().to_string_lossy().starts_with("wb-") {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tempdir() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("wb-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn memoria_pequeno_roundtrip() {
        let dir = tempdir();
        let mut buf = WritebackBuffer::with_threshold(dir.clone(), 1024);
        buf.write_at(0, b"hello").unwrap();
        buf.write_at(5, b" world").unwrap();
        assert_eq!(buf.len(), 11);
        assert_eq!(buf.read_range(0, 11).unwrap(), b"hello world");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn spillover_preserva_bytes() {
        let dir = tempdir();
        // Limiar de 1 KiB força disco — conteúdo de 5 KiB com lacuna.
        let mut buf = WritebackBuffer::with_threshold(dir.clone(), 1024);
        let chunk: Vec<u8> = (0..4096u32).map(|i| (i % 251) as u8).collect();
        buf.write_at(0, &chunk).unwrap();
        buf.write_at(8192, b"fim").unwrap();
        assert_eq!(buf.len(), 8195);

        assert_eq!(buf.read_range(0, 4096).unwrap(), chunk);
        // Lacuna é zeros.
        assert!(buf.read_range(4096, 100).unwrap().iter().all(|b| *b == 0));
        assert_eq!(buf.read_range(8192, 3).unwrap(), b"fim");
        // Temporário existe e NÃO contém texto claro.
        let tmp = std::fs::read_dir(&dir).unwrap().next().unwrap().unwrap();
        let raw = std::fs::read(tmp.path()).unwrap();
        assert!(raw.windows(4).position(|w| w == &chunk[..4]).is_none(), "disco não pode conter texto claro");
        drop(buf);
        assert!(!tmp.path().exists(), "drop remove o temporario");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn escrita_sequencial_cruza_segmentos() {
        let dir = tempdir();
        let mut buf = WritebackBuffer::with_threshold(dir.clone(), 1024);
        // Simula escrita em fatias de 64 KiB cruzando 2+ segmentos de 4 MiB.
        let total = 9 * 1024 * 1024usize + 7;
        let fatia = 64 * 1024usize;
        let mut pos = 0usize;
        while pos < total {
            let end = (pos + fatia).min(total);
            let data: Vec<u8> = (pos..end).map(|i| (i % 253) as u8).collect();
            buf.write_at(pos as u64, &data).unwrap();
            pos = end;
        }
        // Verifica amostras em fronteiras de segmento.
        for probe in [0usize, SEGMENT_LEN as usize - 10, SEGMENT_LEN as usize, 2 * SEGMENT_LEN as usize + 3, total - 1] {
            let got = buf.read_range(probe as u64, 1).unwrap();
            assert_eq!(got[0], (probe % 253) as u8, "byte na posicao {probe}");
        }
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn truncate_restringe_leitura() {
        let dir = tempdir();
        let mut buf = WritebackBuffer::with_threshold(dir.clone(), 100);
        buf.write_at(0, &[7u8; 500]).unwrap();
        buf.truncate(200).unwrap();
        assert_eq!(buf.len(), 200);
        assert_eq!(buf.read_range(0, 500).unwrap().len(), 200);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn stream_de_flush_reconstroi_tudo() {
        let dir = tempdir();
        let mut buf = WritebackBuffer::with_threshold(dir.clone(), 512);
        let total = 3 * 1024 * 1024usize + 17; // cruza segmentos com spill
        let data: Vec<u8> = (0..total).map(|i| (i % 241) as u8).collect();
        buf.write_at(0, &data).unwrap();
        let snap = buf.flush_snapshot().unwrap();
        assert_eq!(snap.len(), total as u64);
        let stream = snap.into_stream();
        let collected = futures::executor::block_on(async {
            use futures::StreamExt;
            let mut out = Vec::new();
            let mut s = Box::pin(stream);
            while let Some(chunk) = s.next().await {
                out.extend_from_slice(&chunk.unwrap());
            }
            out
        });
        assert_eq!(collected, data);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn sobrescrita_parcial_de_segmento() {
        let dir = tempdir();
        let mut buf = WritebackBuffer::with_threshold(dir.clone(), 100);
        buf.write_at(0, &[1u8; 300]).unwrap();
        buf.write_at(100, &[2u8; 50]).unwrap();
        let data = buf.read_range(0, 300).unwrap();
        assert_eq!(&data[..100], &[1u8; 100]);
        assert_eq!(&data[100..150], &[2u8; 50]);
        assert_eq!(&data[150..], &[1u8; 150]);
        std::fs::remove_dir_all(&dir).ok();
    }
}
