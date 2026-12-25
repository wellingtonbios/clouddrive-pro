//! Configurações de domínio: contas, unidades montadas, cache e banda.

use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Provedores suportados. Os dois primeiros são implementados nas Fases 2–3;
/// os demais existem no enum desde já para garantir que a arquitetura
/// permaneça extensível (seção 3.2) sem reescrita do núcleo.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderKind {
    GoogleDrive,
    OneDrive,
    Dropbox,
    Mega,
    PCloud,
    Box_,
    SharePoint,
    WebDav,
    Sftp,
    Ftp,
    AmazonS3,
    CloudflareR2,
    GoogleCloudStorage,
    AzureBlob,
    Nextcloud,
    SynologyNas,
}

impl ProviderKind {
    pub fn display_name(&self) -> &'static str {
        match self {
            ProviderKind::GoogleDrive => "Google Drive",
            ProviderKind::OneDrive => "OneDrive",
            ProviderKind::Dropbox => "Dropbox",
            ProviderKind::Mega => "MEGA",
            ProviderKind::PCloud => "pCloud",
            ProviderKind::Box_ => "Box",
            ProviderKind::SharePoint => "SharePoint",
            ProviderKind::WebDav => "WebDAV",
            ProviderKind::Sftp => "SFTP",
            ProviderKind::Ftp => "FTP",
            ProviderKind::AmazonS3 => "Amazon S3",
            ProviderKind::CloudflareR2 => "Cloudflare R2",
            ProviderKind::GoogleCloudStorage => "Google Cloud Storage",
            ProviderKind::AzureBlob => "Azure Blob Storage",
            ProviderKind::Nextcloud => "Nextcloud",
            ProviderKind::SynologyNas => "Synology NAS",
        }
    }

    /// Provedores implementados na primeira versão (seção 3.1).
    pub fn is_v1_supported(&self) -> bool {
        matches!(self, ProviderKind::GoogleDrive | ProviderKind::OneDrive)
    }
}

/// Conta de nuvem conectada. Os tokens OAuth NUNCA são armazenados aqui —
/// ficam no cofre do sistema operacional (Windows Credential Manager /
/// Secret Service) indexados por `secret_key` (seção 14, itens 5 e 14).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Account {
    pub id: Uuid,
    pub provider: ProviderKind,
    /// Nome de exibição local, ex.: "Google Drive pessoal".
    pub label: String,
    /// E-mail ou identificador devolvido pelo provedor após o login.
    pub remote_user: Option<String>,
    /// Chave usada para localizar os tokens no cofre do SO.
    pub secret_key: String,
    pub connected_at: chrono::DateTime<chrono::Utc>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccessMode {
    ReadWrite,
    ReadOnly,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MountKind {
    /// Unidade identificada como armazenamento de rede (seção 4.1).
    NetworkDrive,
    /// Comportamento semelhante a unidade física local.
    LocalDrive,
    /// Montagem dentro de uma pasta existente, ex.: C:\CloudDrive\OneDrive.
    Directory,
}

/// Política de cache por unidade (seção 6.2).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CachePolicy {
    /// Limite de armazenamento local em bytes. 0 = usar o limite global.
    pub max_bytes: u64,
    /// Validade do cache de metadados/listagens, em segundos.
    pub metadata_ttl_secs: u64,
    /// Validade do cache de dados, em segundos.
    pub data_ttl_secs: u64,
    /// Criptografia AES-256-GCM dos arquivos temporários (seção 6.3).
    pub encrypt: bool,
}

impl Default for CachePolicy {
    fn default() -> Self {
        Self {
            max_bytes: 0,
            metadata_ttl_secs: 60,
            data_ttl_secs: 3600,
            encrypt: true,
        }
    }
}

/// Limites de largura de banda (seção 10). 0 = sem limite.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
pub struct BandwidthLimit {
    pub download_bytes_per_sec: u64,
    pub upload_bytes_per_sec: u64,
}

/// Configuração persistente de uma unidade montada (seção 4).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DriveConfig {
    pub id: Uuid,
    /// Nome de exibição da unidade, ex.: "Google Drive 2".
    pub label: String,
    /// Letra de unidade no Windows ('G', 'H'...). None quando montada em diretório.
    pub letter: Option<char>,
    /// Caminho de montagem quando kind == Directory.
    pub mount_dir: Option<String>,
    pub kind: MountKind,
    pub provider: ProviderKind,
    pub account_id: Uuid,
    /// Pasta raiz da montagem dentro da nuvem (id remoto; vazio = raiz da conta).
    pub root_remote_id: String,
    pub access_mode: AccessMode,
    pub auto_mount: bool,
    pub cache_policy: CachePolicy,
    pub bandwidth: BandwidthLimit,
}

impl DriveConfig {
    pub fn mount_point_display(&self) -> String {
        match self.kind {
            MountKind::Directory => self.mount_dir.clone().unwrap_or_default(),
            _ => self
                .letter
                .map(|c| format!("{}:", c.to_ascii_uppercase()))
                .unwrap_or_else(|| "?:".into()),
        }
    }
}

/// Identidade de um dispositivo vinculado ao usuário (seção 12).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Device {
    pub id: Uuid,
    pub name: String,
    pub platform: String,
    pub first_seen_at: chrono::DateTime<chrono::Utc>,
    pub last_seen_at: chrono::DateTime<chrono::Utc>,
    pub authorized: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mount_point_display() {
        let mut d = DriveConfig {
            id: Uuid::new_v4(),
            label: "Teste".into(),
            letter: Some('g'),
            mount_dir: None,
            kind: MountKind::NetworkDrive,
            provider: ProviderKind::GoogleDrive,
            account_id: Uuid::new_v4(),
            root_remote_id: String::new(),
            access_mode: AccessMode::ReadWrite,
            auto_mount: true,
            cache_policy: CachePolicy::default(),
            bandwidth: BandwidthLimit::default(),
        };
        assert_eq!(d.mount_point_display(), "G:");
        d.kind = MountKind::Directory;
        d.mount_dir = Some("C:\\CloudDrive\\GDrive".into());
        assert_eq!(d.mount_point_display(), "C:\\CloudDrive\\GDrive");
    }

    #[test]
    fn provider_kind_roundtrip_serde() {
        let json = serde_json::to_string(&ProviderKind::GoogleDrive).unwrap();
        assert_eq!(json, "\"google_drive\"");
        let back: ProviderKind = serde_json::from_str(&json).unwrap();
        assert_eq!(back, ProviderKind::GoogleDrive);
    }
}
