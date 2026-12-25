//! Cliente IPC de alto nível usado pela UI desktop (e por testes).
//!
//! Modelo de uso: uma conexão de comandos (request/response sequencial) e,
//! opcionalmente, uma segunda conexão para assinatura de eventos — assim
//! eventos nunca se intercalam com respostas de comandos.

use crate::protocol::{decode, encode, Request, Response, PROTOCOL_VERSION};
use crate::transport::{connect_client, read_frame, write_frame};
use clouddrive_core::{Error, Result};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

pub struct IpcConnection<S> {
    stream: S,
}

impl<S> IpcConnection<S>
where
    S: AsyncReadExt + AsyncWriteExt + Unpin + Send,
{
    pub fn new(stream: S) -> Self {
        Self { stream }
    }

    async fn write_request(&mut self, request: &Request) -> Result<()> {
        let payload = encode(request)?;
        write_frame(&mut self.stream, &payload).await
    }

    async fn read_response(&mut self) -> Result<Response> {
        let frame = read_frame(&mut self.stream)
            .await?
            .ok_or_else(|| Error::Network("daemon encerrou a conexão IPC".into()))?;
        decode(&frame)
    }

    /// Handshake obrigatório com o token de autorização local.
    pub async fn hello(&mut self, auth_token: &str) -> Result<()> {
        self.write_request(&Request::Hello { version: PROTOCOL_VERSION, auth_token: auth_token.to_string() })
            .await?;
        match self.read_response().await? {
            Response::HelloOk { version } if version <= PROTOCOL_VERSION => Ok(()),
            Response::HelloOk { version } => Err(Error::Internal(format!(
                "daemon fala protocolo v{version}, mais novo que o suportado (v{PROTOCOL_VERSION}) — atualize o aplicativo"
            ))),
            Response::Error { message } => Err(Error::PermissionDenied(message)),
            other => Err(Error::Internal(format!("resposta inesperada ao handshake: {other:?}"))),
        }
    }

    /// Envia um comando e aguarda a resposta correspondente.
    /// Deve ser usado apenas na conexão de comandos (sem eventos intercalados).
    pub async fn call(&mut self, request: &Request) -> Result<Response> {
        self.write_request(request).await?;
        match self.read_response().await? {
            Response::Error { message } => Err(Error::Internal(message)),
            ok => Ok(ok),
        }
    }

    /// Lê o próximo frame esperando um evento — uso exclusivo na conexão de eventos.
    pub async fn next_event(&mut self) -> Result<Response> {
        self.read_response().await
    }
}

/// Conecta ao daemon e conclui o handshake. Retorna a conexão pronta para comandos.
pub async fn connect(auth_token: &str) -> Result<IpcConnection<crate::transport::ClientStream>> {
    let stream = connect_client().await?;
    let mut conn = IpcConnection::new(stream);
    conn.hello(auth_token).await?;
    Ok(conn)
}
