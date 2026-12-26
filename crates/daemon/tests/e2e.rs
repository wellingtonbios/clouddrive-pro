//! Teste de ponta a ponta do daemon: sobe o binário real como processo filho
//! e exercita o protocolo IPC completo — handshake, ping, status, settings
//! e encerramento limpo. É a prova de fumaça da espinha dorsal do produto.

use clouddrive_ipc::protocol::{Request, Response};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

struct DaemonChild {
    child: Child,
    data_dir: tempfile::TempDir,
}

impl DaemonChild {
    fn spawn(pipe_suffix: &str) -> Self {
        let data_dir = tempfile::tempdir().unwrap();
        let endpoint = format!("clouddrive-e2e-{pipe_suffix}-{}", uuid::Uuid::new_v4());
        let stderr_path = data_dir.path().join("daemon-stderr.txt");
        let stderr_file = std::fs::File::create(&stderr_path).unwrap();
        let child = Command::new(env!("CARGO_BIN_EXE_clouddrived"))
            .env("CLOUDDRIVE_DATA_DIR", data_dir.path())
            .env("CLOUDDRIVE_IPC_ENDPOINT", &endpoint)
            .stdout(Stdio::null())
            .stderr(Stdio::from(stderr_file))
            .spawn()
            .expect("daemon deve iniciar");
        // O cliente (este processo de teste) usa a mesma variável.
        std::env::set_var("CLOUDDRIVE_IPC_ENDPOINT", &endpoint);
        Self { child, data_dir }
    }

    fn token(&self) -> String {
        let path: PathBuf = self.data_dir.path().join("ipc-token");
        std::fs::read_to_string(path).unwrap().trim().to_string()
    }
}

impl Drop for DaemonChild {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Aguarda o daemon ficar pronto tentando conectar com backoff simples.
async fn wait_and_connect(token: &str) -> clouddrive_ipc::IpcConnection<clouddrive_ipc::transport::ClientStream> {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        match clouddrive_ipc::connect(token).await {
            Ok(conn) => return conn,
            Err(_) if Instant::now() < deadline => tokio::time::sleep(Duration::from_millis(100)).await,
            Err(e) => panic!("daemon nunca ficou pronto: {e}"),
        }
    }
}

#[tokio::test]
async fn daemon_completo_roundtrip() {
    let mut daemon = DaemonChild::spawn("full");

    // O token é criado na inicialização — aguardar o arquivo.
    let deadline = Instant::now() + Duration::from_secs(10);
    while !daemon.data_dir.path().join("ipc-token").exists() {
        assert!(Instant::now() < deadline, "token IPC nunca foi criado");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let token = daemon.token();

    let mut conn = wait_and_connect(&token).await;

    // 1. Ping → Pong com uptime.
    let resp = conn.call(&Request::Ping).await.unwrap();
    assert!(matches!(resp, Response::Pong { .. }), "esperava Pong, veio {resp:?}");

    // 2. Status inicial: zero contas, zero unidades.
    let resp = conn.call(&Request::GetStatus).await.unwrap();
    match resp {
        Response::Status { status } => {
            assert_eq!(status.accounts, 0);
            assert_eq!(status.drives_configured, 0);
        }
        other => panic!("esperava Status, veio {other:?}"),
    }

    // 3. Configurações: escrita seguida de leitura.
    conn.call(&Request::SetSetting { key: "ui.language".into(), value: serde_json::json!("pt-BR") })
        .await
        .unwrap();
    let resp = conn.call(&Request::GetSetting { key: "ui.language".into() }).await.unwrap();
    match resp {
        Response::Setting { value, .. } => assert_eq!(value, serde_json::json!("pt-BR")),
        other => panic!("esperava Setting, veio {other:?}"),
    }

    // 4. UpsertDrive SEM conta deve falhar (restrição de chave estrangeira) —
    // prova que o daemon está mesmo persistindo no SQLite, não em memória.
    let drive_sem_conta = clouddrive_core::DriveConfig {
        id: uuid::Uuid::new_v4(),
        label: "Unidade órfã".into(),
        letter: Some('Z'),
        mount_dir: None,
        kind: clouddrive_core::MountKind::NetworkDrive,
        provider: clouddrive_core::ProviderKind::GoogleDrive,
        account_id: uuid::Uuid::new_v4(),
        root_remote_id: String::new(),
        access_mode: clouddrive_core::AccessMode::ReadWrite,
        auto_mount: true,
        cache_policy: clouddrive_core::CachePolicy::default(),
        bandwidth: clouddrive_core::BandwidthLimit::default(),
    };
    let result = conn.call(&Request::UpsertDrive { drive: drive_sem_conta }).await;
    assert!(result.is_err(), "unidade sem conta deveria ser rejeitada");

    // 5. Insere a conta diretamente no SQLite (WAL permite acesso concorrente)
    // e repete — agora deve passar.
    let store = clouddrive_settings::SettingsStore::open(&daemon.data_dir.path().join("clouddrive.db"))
        .await
        .unwrap();
    let account = clouddrive_core::Account {
        id: uuid::Uuid::new_v4(),
        provider: clouddrive_core::ProviderKind::GoogleDrive,
        label: "Conta de teste".into(),
        remote_user: None,
        secret_key: "test-key".into(),
        connected_at: chrono::Utc::now(),
    };
    store.upsert_account(&account).await.unwrap();

    let drive = clouddrive_core::DriveConfig {
        account_id: account.id,
        letter: Some('G'),
        label: "Google Drive de teste".into(),
        ..drive_template()
    };
    conn.call(&Request::UpsertDrive { drive: drive.clone() }).await.unwrap();

    let resp = match conn.call(&Request::ListDrives).await {
        Ok(r) => r,
        Err(e) => panic!("ListDrives falhou: {e}\n{}", daemon_logs(&daemon)),
    };
    match resp {
        Response::Drives { items } => {
            assert_eq!(items.len(), 1);
            assert_eq!(items[0].letter, Some('G'));
        }
        other => panic!("esperava Drives, veio {other:?}"),
    }

    // 6. MountDrive sem conta válida por trás falha honestamente — a unidade
    // de teste aponta para uma conta inexistente, então a montagem real
    // (implementada na Fase 3) deve recusar com erro, nunca fingir sucesso.
    let result = conn.call(&Request::MountDrive { id: drive.id }).await;
    let ok = matches!(result, Err(_) | Ok(Response::Error { .. }));
    assert!(ok, "montagem sem conta válida deve falhar honestamente: {result:?}");

    // 7. Shutdown gracioso via protocolo.
    conn.call(&Request::Shutdown).await.unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match daemon.child.try_wait().unwrap() {
            Some(_) => break,
            None if Instant::now() < deadline => tokio::time::sleep(Duration::from_millis(50)).await,
            None => panic!("daemon não encerrou após Shutdown"),
        }
    }

    std::env::remove_var("CLOUDDRIVE_IPC_ENDPOINT");
}

/// Concatena os logs rolling do daemon para diagnóstico de falhas.
fn daemon_logs(daemon: &DaemonChild) -> String {
    let logs_dir = daemon.data_dir.path().join("logs");
    let mut out = String::from("--- logs do daemon ---\n");
    if let Ok(entries) = std::fs::read_dir(&logs_dir) {
        for entry in entries.flatten() {
            if let Ok(content) = std::fs::read_to_string(entry.path()) {
                out.push_str(&content);
            }
        }
    }
    out
}

fn drive_template() -> clouddrive_core::DriveConfig {
    clouddrive_core::DriveConfig {
        id: uuid::Uuid::new_v4(),
        label: "template".into(),
        letter: None,
        mount_dir: None,
        kind: clouddrive_core::MountKind::NetworkDrive,
        provider: clouddrive_core::ProviderKind::GoogleDrive,
        account_id: uuid::Uuid::nil(),
        root_remote_id: String::new(),
        access_mode: clouddrive_core::AccessMode::ReadWrite,
        auto_mount: true,
        cache_policy: clouddrive_core::CachePolicy::default(),
        bandwidth: clouddrive_core::BandwidthLimit::default(),
    }
}
