//! Estruturas de (de)serialização da Drive API v3.
//!
//! Apenas os campos pedidos em `FILE_FIELDS` — a API omite campos não
//! solicitados, então tudo aqui é `Option` exceto identidade e nome.

use clouddrive_core::{ContentHash, FileEntry, FileKind, HashKind};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DriveFile {
    pub id: String,
    pub name: Option<String>,
    pub mime_type: Option<String>,
    /// Tamanho vem como string decimal; ausente em pastas e arquivos nativos
    /// do Google (Docs/Sheets), que não têm conteúdo binário endereçável.
    pub size: Option<String>,
    pub parents: Option<Vec<String>>,
    pub created_time: Option<String>,
    pub modified_time: Option<String>,
    pub md5_checksum: Option<String>,
    pub trashed: Option<bool>,
    pub shared: Option<bool>,
    pub version: Option<String>,
    pub shortcut_details: Option<ShortcutDetails>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShortcutDetails {
    pub target_id: Option<String>,
    pub target_mime_type: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileList {
    pub files: Option<Vec<DriveFile>>,
    pub next_page_token: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct About {
    pub storage_quota: Option<StorageQuota>,
    pub user: Option<AboutUser>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StorageQuota {
    /// Ausente em contas com armazenamento ilimitado (Workspace corporativo).
    pub limit: Option<String>,
    pub usage: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AboutUser {
    pub display_name: Option<String>,
    pub email_address: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct FileMetadata<'a> {
    pub name: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parents: Option<Vec<&'a str>>,
    #[serde(skip_serializing_if = "Option::is_none", rename = "mimeType")]
    pub mime_type: Option<&'a str>,
}

#[derive(Debug, Serialize)]
pub struct RenameBody<'a> {
    pub name: &'a str,
}

#[derive(Debug, Serialize)]
pub struct TrashBody {
    pub trashed: bool,
}

pub fn parse_rfc3339(value: &Option<String>) -> Option<chrono::DateTime<chrono::Utc>> {
    value
        .as_deref()
        .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
        .map(|dt| dt.with_timezone(&chrono::Utc))
}

pub fn parse_u64(value: &Option<String>) -> Option<u64> {
    value.as_deref().and_then(|s| s.parse().ok())
}

impl DriveFile {
    pub fn into_entry(self) -> FileEntry {
        let is_folder = self.mime_type.as_deref() == Some(crate::endpoints::MIME_FOLDER);
        let is_shortcut = self.mime_type.as_deref() == Some(crate::endpoints::MIME_SHORTCUT);
        let kind = if is_folder {
            FileKind::Folder
        } else if is_shortcut {
            FileKind::Shortcut
        } else {
            FileKind::File
        };
        FileEntry {
            id: self.id,
            parent_id: self.parents.as_ref().and_then(|p| p.first().cloned()),
            name: self.name.unwrap_or_default(),
            kind,
            size: parse_u64(&self.size).unwrap_or(0),
            mime_type: self.mime_type,
            created_at: parse_rfc3339(&self.created_time),
            modified_at: parse_rfc3339(&self.modified_time),
            version: self.version,
            hash: self.md5_checksum.map(|value| ContentHash {
                kind: HashKind::Md5,
                value,
            }),
            shared: self.shared.unwrap_or(false),
            trashed: self.trashed.unwrap_or(false),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arquivo_comum_mapeia_corretamente() {
        let json = serde_json::json!({
            "id": "abc123",
            "name": "foto.jpg",
            "mimeType": "image/jpeg",
            "size": "1024",
            "parents": ["root"],
            "createdTime": "2024-01-15T10:30:00.000Z",
            "modifiedTime": "2024-06-20T15:00:00.000Z",
            "md5Checksum": "d41d8cd98f00b204e9800998ecf8427e",
            "trashed": false,
            "shared": false,
            "version": "42"
        });
        let file: DriveFile = serde_json::from_value(json).unwrap();
        let entry = file.into_entry();
        assert_eq!(entry.id, "abc123");
        assert_eq!(entry.kind, FileKind::File);
        assert_eq!(entry.size, 1024);
        assert_eq!(entry.parent_id.as_deref(), Some("root"));
        assert_eq!(entry.version.as_deref(), Some("42"));
        assert_eq!(entry.hash.unwrap().kind, HashKind::Md5);
        assert!(entry.created_at.is_some());
    }

    #[test]
    fn pasta_nao_tem_tamanho() {
        let json = serde_json::json!({
            "id": "pasta",
            "name": "Documentos",
            "mimeType": "application/vnd.google-apps.folder"
        });
        let file: DriveFile = serde_json::from_value(json).unwrap();
        let entry = file.into_entry();
        assert_eq!(entry.kind, FileKind::Folder);
        assert_eq!(entry.size, 0);
    }

    #[test]
    fn atalho_e_identificado() {
        let json = serde_json::json!({
            "id": "atalho1",
            "name": "link",
            "mimeType": "application/vnd.google-apps.shortcut",
            "shortcutDetails": { "targetId": "alvo", "targetMimeType": "image/png" }
        });
        let file: DriveFile = serde_json::from_value(json).unwrap();
        assert_eq!(file.into_entry().kind, FileKind::Shortcut);
    }
}
