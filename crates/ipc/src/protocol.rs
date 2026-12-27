//! Mensagens do protocolo daemon↔UI.
//!
//! Frames JSON delimitados por comprimento (u32 LE). O protocolo é versionado
//! pelo campo `version` do Hello inicial; evoluções futuras devem manter
//! compatibilidade de leitura.

use clouddrive_core::{Account, DriveConfig, FileEntry, FileId, PageToken, ProviderKind, Quota};
use clouddrive_transfer::{TransferHistoryEntry, TransferTask};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub const PROTOCOL_VERSION: u32 = 1;
/// Teto de segurança contra frames malformados/ataques de memória.
pub const MAX_FRAME_BYTES: u32 = 16 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Request {
    /// Handshake inicial com o token de autorização local.
    Hello { version: u32, auth_token: String },
    Ping,
    GetStatus,
    ListAccounts,
    ListDrives,
    UpsertDrive { drive: DriveConfig },
    DeleteDrive { id: Uuid },
    GetSetting { key: String },
    SetSetting { key: String, value: serde_json::Value },
    /// Solicita montagem de uma unidade já configurada (Fase 3).
    MountDrive { id: Uuid },
    UnmountDrive { id: Uuid },
    /// Quais unidades estão montadas AGORA — estado de runtime, distinto da
    /// configuração persistida (ListDrives). A UI precisa dos dois para
    /// desenhar o estado real dos botões.
    ListMounts,
    /// Inicia a conexão de uma conta de nuvem: o daemon abre o fluxo OAuth
    /// loopback e responde imediatamente com a URL que a UI deve abrir no
    /// navegador do usuário. O resultado chega pelos eventos
    /// `account_connected` / `account_connect_failed`.
    ConnectAccount { provider: ProviderKind },
    /// Desconecta: remove a conta, seus tokens do cofre e as unidades dela.
    DisconnectAccount { id: Uuid },
    /// Lista uma pasta remota de uma conta conectada (navegação, validação,
    /// seletores de pasta da UI). `parent` None = raiz da conta.
    ListRemoteFiles {
        account_id: Uuid,
        parent: Option<FileId>,
        page: Option<PageToken>,
    },
    /// Cota de armazenamento da conta, consultada ao provedor em tempo real.
    GetAccountQuota { account_id: Uuid },
    /// Enfileira cópia de um arquivo entre nuvens (seção 5). O daemon resolve
    /// nome/tamanho na origem e escolhe a estratégia: server-side quando mesma
    /// conta+provedor, streaming pelo dispositivo caso contrário.
    CopyRemoteFile {
        source_account: Uuid,
        source_file: FileId,
        dest_account: Uuid,
        dest_folder: FileId,
        /// `true` = mover (copia e remove a origem); `false` = copiar.
        #[serde(default)]
        is_move: bool,
    },
    /// Fila de transferências ativas (pendentes + em execução).
    /// Estatísticas do cache de disco (uso, orçamento, criptografia).
    GetCacheStats,
    /// Esvazia o cache de disco — próximas leituras voltam à rede.
    ClearCache,
    ListTransfers,
    /// Cancelamento cooperativo: interrompe no próximo chunk.
    CancelTransfer { id: Uuid },
    /// Histórico imutável das últimas transferências concluídas.
    ListTransferHistory { limit: u32 },
    /// Eventos recentes de acesso a arquivos nas unidades montadas (seção 9).
    ListAccessEvents { limit: u32 },
    /// Configuração atual do compartilhamento LAN (seção 11).
    GetLanShare,
    /// Liga/desliga o compartilhamento LAN — efeito imediato, sem reinício.
    SetLanShare { enabled: bool },
    /// Limites globais de banda em bytes/s (0 = sem limite) — aplicados já
    /// às transferências em andamento, não só às futuras.
    SetTransferLimits { download_bps: u64, upload_bps: u64 },
    /// Assina eventos em tempo real (progresso, acessos, erros).
    SubscribeEvents,
    Shutdown,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Response {
    HelloOk { version: u32 },
    Pong { uptime_secs: u64 },
    // NOTA: enums com tag interna não aceitam variantes newtype contendo
    // sequências — por isso coleções e structs vão em campos nomeados.
    Status { status: DaemonStatus },
    Accounts { items: Vec<Account> },
    Drives { items: Vec<DriveConfig> },
    /// Ids das unidades montadas neste momento (resposta a ListMounts).
    Mounts { ids: Vec<Uuid> },
    Setting { key: String, value: serde_json::Value },
    /// Resposta imediata de ConnectAccount: URL de autorização para a UI
    /// abrir no navegador do sistema.
    AuthUrl { provider: ProviderKind, url: String },
    RemoteFiles { entries: Vec<FileEntry>, next_page: Option<PageToken> },
    QuotaInfo { quota: Quota },
    /// Fila ativa de transferências (resposta a ListTransfers).
    CacheStats {
        used_bytes: u64,
        entries: u64,
        budget_bytes: u64,
        encrypted: bool,
    },
    Transfers { items: Vec<TransferTask> },
    /// Histórico de transferências concluídas (resposta a ListTransferHistory).
    TransferHistory { items: Vec<TransferHistoryEntry> },
    /// Eventos de acesso ordenados do mais recente ao mais antigo.
    AccessEvents { items: Vec<clouddrive_monitor::AccessEvent> },
    /// Estado do compartilhamento LAN: porta, token de acesso e endereços
    /// locais onde a UI pode ser alcançada.
    LanShare { enabled: bool, port: u16, token: String },
    /// Id da transferência enfileirada (resposta a CopyRemoteFile).
    TransferEnqueued { id: Uuid },
    Ok,
    /// Erro de execução de um pedido válido — transporte funcionou.
    Error { message: String },
    /// Evento assíncrono enviado apenas a clientes inscritos.
    Event { event: DaemonEvent },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DaemonStatus {
    pub version: String,
    pub uptime_secs: u64,
    pub accounts: usize,
    pub drives_configured: usize,
    pub drives_mounted: usize,
    pub transfers_active: usize,
    pub cache_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DaemonEvent {
    DriveMounted { id: Uuid },
    DriveUnmounted { id: Uuid },
    DriveError { id: Uuid, message: String },
    TransferProgress { id: Uuid, transferred: u64, total: u64 },
    TransferFinished { id: Uuid, success: bool, error: Option<String> },
    /// Conta de nuvem conectada com sucesso após o fluxo OAuth no navegador.
    AccountConnected { account: Account },
    /// O fluxo de conexão falhou (usuário negou, timeout, erro de rede).
    AccountConnectFailed { provider: ProviderKind, message: String },
    AccountDisconnected { id: Uuid },
    /// Compartilhamento LAN ligado/desligado (seção 11).
    LanShareChanged { enabled: bool },
    /// Monitoramento de acesso a arquivos (seção 9) — alimenta a tela em tempo real.
    FileAccess(FileAccessEvent),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileAccessEvent {
    pub drive_id: Uuid,
    pub path: String,
    pub process_name: Option<String>,
    pub pid: u32,
    pub operation: String,
    pub bytes: u64,
    pub at: chrono::DateTime<chrono::Utc>,
}

pub fn encode<T: Serialize>(value: &T) -> clouddrive_core::Result<Vec<u8>> {
    serde_json::to_vec(value).map_err(|e| clouddrive_core::Error::Internal(format!("falha ao serializar IPC: {e}")))
}

pub fn decode<'a, T: Deserialize<'a>>(bytes: &'a [u8]) -> clouddrive_core::Result<T> {
    serde_json::from_slice(bytes).map_err(|e| clouddrive_core::Error::Internal(format!("falha ao desserializar IPC: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_de_requisicao() {
        let req = Request::SetSetting { key: "ui.language".into(), value: serde_json::json!("pt-BR") };
        let bytes = encode(&req).unwrap();
        let back: Request = decode(&bytes).unwrap();
        match back {
            Request::SetSetting { key, value } => {
                assert_eq!(key, "ui.language");
                assert_eq!(value, serde_json::json!("pt-BR"));
            }
            other => panic!("variante errada: {other:?}"),
        }
    }

    #[test]
    fn roundtrip_de_evento() {
        let ev = Response::Event { event: DaemonEvent::TransferProgress { id: Uuid::nil(), transferred: 10, total: 100 } };
        let bytes = encode(&ev).unwrap();
        let back: Response = decode(&bytes).unwrap();
        assert!(matches!(
            back,
            Response::Event { event: DaemonEvent::TransferProgress { transferred: 10, .. } }
        ));
    }

    /// Regressão: coleções dentro de variantes — o formato tagged interno
    /// exige campos nomeados, e este teste trava essa exigência.
    #[test]
    fn roundtrip_de_listas() {
        let resp = Response::Drives { items: vec![] };
        let bytes = encode(&resp).unwrap();
        let back: Response = decode(&bytes).unwrap();
        assert!(matches!(back, Response::Drives { items } if items.is_empty()));
    }
}
