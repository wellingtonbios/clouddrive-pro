//! Transporte IPC local usando apenas primitives do tokio:
//! named pipes no Windows, Unix domain sockets no Linux.
//!
//! Segurança (ADR-004): o canal é identificado por usuário e protegido por um
//! token aleatório de handshake gravado no diretório de dados (que já é
//! restrito ao usuário pelo perfil do SO). Sem isso, outro usuário da mesma
//! máquina poderia enviar comandos ao daemon.

use clouddrive_core::{Error, Result};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::protocol::MAX_FRAME_BYTES;

#[cfg(windows)]
pub const PIPE_NAME_PREFIX: &str = r"\\.\pipe\clouddrive-pro";

/// Nome do endpoint, qualificado pelo usuário para evitar colisão e
/// hijacking entre sessões de usuários diferentes na mesma máquina.
/// `CLOUDDRIVE_IPC_ENDPOINT` sobrescreve — usado por testes e cenários avançados.
pub fn endpoint_name() -> String {
    if let Ok(custom) = std::env::var("CLOUDDRIVE_IPC_ENDPOINT") {
        #[cfg(windows)]
        {
            return format!(r"\\.\pipe\{custom}");
        }
        #[cfg(not(windows))]
        {
            return custom;
        }
    }
    let user = std::env::var("USERNAME")
        .or_else(|_| std::env::var("USER"))
        .unwrap_or_else(|_| "default".into());
    let user: String = user.chars().filter(|c| c.is_alphanumeric() || *c == '-' || *c == '_').collect();
    #[cfg(windows)]
    {
        format!("{PIPE_NAME_PREFIX}-{user}")
    }
    #[cfg(not(windows))]
    {
        let base = std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| "/tmp".into());
        format!("{base}/clouddrive-pro-{user}.sock")
    }
}

// ------------------------------ framing ------------------------------

pub async fn write_frame<W: AsyncWriteExt + Unpin>(writer: &mut W, payload: &[u8]) -> Result<()> {
    if payload.len() as u64 > MAX_FRAME_BYTES as u64 {
        return Err(Error::Internal("frame IPC acima do limite".into()));
    }
    writer.write_all(&(payload.len() as u32).to_le_bytes()).await?;
    writer.write_all(payload).await?;
    writer.flush().await?;
    Ok(())
}

pub async fn read_frame<R: AsyncReadExt + Unpin>(reader: &mut R) -> Result<Option<Vec<u8>>> {
    let mut len_buf = [0u8; 4];
    match reader.read_exact(&mut len_buf).await {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e.into()),
    }
    let len = u32::from_le_bytes(len_buf);
    if len > MAX_FRAME_BYTES {
        return Err(Error::Internal(format!("frame IPC de {len} bytes rejeitado (limite {MAX_FRAME_BYTES})")));
    }
    let mut buf = vec![0u8; len as usize];
    reader.read_exact(&mut buf).await?;
    Ok(Some(buf))
}

// ------------------------------ servidor ------------------------------

#[cfg(windows)]
pub mod server {
    use super::*;
    use tokio::net::windows::named_pipe::{NamedPipeServer, ServerOptions};

    /// Servidor de named pipe com rotação de instâncias: cada cliente aceito
    /// recebe uma instância dedicada enquanto a próxima já aguarda conexão.
    pub struct IpcListener {
        pending: Option<NamedPipeServer>,
    }

    impl IpcListener {
        pub fn bind() -> Result<Self> {
            let server = create_instance()?;
            Ok(Self { pending: Some(server) })
        }

        pub async fn accept(&mut self) -> Result<NamedPipeServer> {
            let server = self.pending.take().ok_or_else(|| Error::Internal("listener IPC inconsistente".into()))?;
            server.connect().await?;
            self.pending = Some(create_instance()?);
            Ok(server)
        }
    }

    fn create_instance() -> Result<NamedPipeServer> {
        ServerOptions::new()
            .create(&super::endpoint_name())
            .map_err(|e| Error::Internal(format!("falha ao criar named pipe: {e}")))
    }
}

#[cfg(not(windows))]
pub mod server {
    use super::*;
    use tokio::net::{UnixListener, UnixStream};

    pub struct IpcListener {
        inner: UnixListener,
    }

    impl IpcListener {
        pub fn bind() -> Result<Self> {
            let path = endpoint_name();
            let _ = std::fs::remove_file(&path);
            let inner = UnixListener::bind(&path).map_err(|e| Error::Internal(format!("falha ao criar unix socket: {e}")))?;
            Ok(Self { inner })
        }

        pub async fn accept(&mut self) -> Result<UnixStream> {
            let (stream, _) = self.inner.accept().await?;
            Ok(stream)
        }
    }
}

// ------------------------------ cliente ------------------------------

#[cfg(windows)]
pub type ClientStream = tokio::net::windows::named_pipe::NamedPipeClient;
#[cfg(not(windows))]
pub type ClientStream = tokio::net::UnixStream;

/// Número de tentativas de conexão antes de desistir — o daemon pode estar
/// em inicialização quando a UI sobe (situação normal de produção).
const CONNECT_ATTEMPTS: u32 = 20;
const CONNECT_RETRY_DELAY: std::time::Duration = std::time::Duration::from_millis(100);

#[cfg(windows)]
pub async fn connect_client() -> Result<tokio::net::windows::named_pipe::NamedPipeClient> {
    use tokio::net::windows::named_pipe::ClientOptions;
    let mut last_err = None;
    for _ in 0..CONNECT_ATTEMPTS {
        match ClientOptions::new().open(endpoint_name()) {
            Ok(client) => return Ok(client),
            Err(e) => {
                last_err = Some(e);
                tokio::time::sleep(CONNECT_RETRY_DELAY).await;
            }
        }
    }
    Err(Error::Network(format!(
        "daemon não está respondendo no pipe (está em execução?): {}",
        last_err.map(|e| e.to_string()).unwrap_or_default()
    )))
}

#[cfg(not(windows))]
pub async fn connect_client() -> Result<tokio::net::UnixStream> {
    let mut last_err = None;
    for _ in 0..CONNECT_ATTEMPTS {
        match tokio::net::UnixStream::connect(endpoint_name()).await {
            Ok(stream) => return Ok(stream),
            Err(e) => {
                last_err = Some(e);
                tokio::time::sleep(CONNECT_RETRY_DELAY).await;
            }
        }
    }
    Err(Error::Network(format!(
        "daemon não está respondendo no socket (está em execução?): {}",
        last_err.map(|e| e.to_string()).unwrap_or_default()
    )))
}
