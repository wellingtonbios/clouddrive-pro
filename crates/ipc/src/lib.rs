//! clouddrive-ipc — comunicação local entre a interface e o daemon.
//!
//! Named pipes no Windows, Unix sockets no Linux; frames JSON delimitados
//! por comprimento. O daemon é o servidor; a UI desktop e utilitários de
//! linha de comando são clientes.

pub mod client;
pub mod protocol;
pub mod transport;

pub use client::{connect, IpcConnection};
pub use protocol::{DaemonEvent, DaemonStatus, FileAccessEvent, Request, Response, PROTOCOL_VERSION};
pub use transport::endpoint_name;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transport::{read_frame, write_frame};
    use std::time::Duration;

    /// Os testes deste módulo manipulam a variável de ambiente global
    /// CLOUDDRIVE_IPC_ENDPOINT — precisam rodar serializados — daí o Mutex async.
    static ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    async fn env_lock() -> tokio::sync::MutexGuard<'static, ()> {
        ENV_LOCK.lock().await
    }

    /// Roundtrip real de ponta a ponta: servidor aceita conexão, valida o
    /// handshake, responde Ping com Pong — mesmo caminho de código do daemon.
    #[tokio::test]
    async fn roundtrip_servidor_cliente() {
        let _guard = env_lock().await;
        std::env::set_var("CLOUDDRIVE_IPC_ENDPOINT", format!("clouddrive-test-{}", uuid::Uuid::new_v4()));
        let token = "token-de-teste";

        let server_task = tokio::spawn(async move {
            let mut listener = transport::server::IpcListener::bind().unwrap();
            let mut stream = listener.accept().await.unwrap();

            // Handshake
            let frame = read_frame(&mut stream).await.unwrap().unwrap();
            let hello: Request = protocol::decode(&frame).unwrap();
            match hello {
                Request::Hello { auth_token, .. } if auth_token == token => {
                    let payload = protocol::encode(&Response::HelloOk { version: PROTOCOL_VERSION }).unwrap();
                    write_frame(&mut stream, &payload).await.unwrap();
                }
                other => panic!("handshake inválido: {other:?}"),
            }

            // Ping → Pong
            let frame = read_frame(&mut stream).await.unwrap().unwrap();
            let req: Request = protocol::decode(&frame).unwrap();
            assert!(matches!(req, Request::Ping));
            let payload = protocol::encode(&Response::Pong { uptime_secs: 42 }).unwrap();
            write_frame(&mut stream, &payload).await.unwrap();
        });

        tokio::time::sleep(Duration::from_millis(50)).await;
        let mut client = connect(token).await.unwrap();
        let resp = client.call(&Request::Ping).await.unwrap();
        assert!(matches!(resp, Response::Pong { uptime_secs: 42 }));

        server_task.await.unwrap();
        std::env::remove_var("CLOUDDRIVE_IPC_ENDPOINT");
    }

    #[tokio::test]
    async fn handshake_com_token_errado_e_rejeitado() {
        let _guard = env_lock().await;
        std::env::set_var("CLOUDDRIVE_IPC_ENDPOINT", format!("clouddrive-test-{}", uuid::Uuid::new_v4()));

        let server_task = tokio::spawn(async move {
            let mut listener = transport::server::IpcListener::bind().unwrap();
            let mut stream = listener.accept().await.unwrap();
            let _frame = read_frame(&mut stream).await.unwrap().unwrap();
            let payload = protocol::encode(&Response::Error { message: "token inválido".into() }).unwrap();
            write_frame(&mut stream, &payload).await.unwrap();
        });

        tokio::time::sleep(Duration::from_millis(50)).await;
        let result = connect("token-errado").await;
        assert!(result.is_err());

        server_task.await.unwrap();
        std::env::remove_var("CLOUDDRIVE_IPC_ENDPOINT");
    }
}
