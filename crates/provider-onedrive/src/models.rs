//! Estruturas de (de)serialização da Microsoft Graph API (driveItem).

use clouddrive_core::{ContentHash, FileEntry, FileKind, HashKind};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DriveItem {
    pub id: String,
    pub name: Option<String>,
    pub size: Option<u64>,
    pub e_tag: Option<String>,
    pub created_date_time: Option<String>,
    pub last_modified_date_time: Option<String>,
    pub parent_reference: Option<ParentReference>,
    pub file: Option<FileFacet>,
    pub folder: Option<FolderFacet>,
    pub shared: Option<serde_json::Value>,
    pub deleted: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ParentReference {
    pub id: Option<String>,
    pub drive_id: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileFacet {
    pub mime_type: Option<String>,
    pub hashes: Option<Hashes>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Hashes {
    pub sha1_hash: Option<String>,
    pub sha256_hash: Option<String>,
    pub quick_xor_hash: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FolderFacet {
    pub child_count: Option<u64>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ItemList {
    pub value: Option<Vec<DriveItem>>,
    #[serde(rename = "@odata.nextLink")]
    pub next_link: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Drive {
    pub quota: Option<QuotaFacet>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuotaFacet {
    pub total: Option<u64>,
    pub used: Option<u64>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UploadSession {
    pub upload_url: String,
    pub expiration_date_time: Option<String>,
}

/// Corpo de resposta do monitor de cópia assíncrona (job de longa duração).
/// Contas pessoais sinalizam conclusão com `status: "completed"` + `resourceId`
/// (sem redirect nem resourceLocation — observado contra a nuvem real).
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CopyMonitor {
    pub status: Option<String>,
    pub resource_location: Option<String>,
    pub resource_id: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct CreateFolderBody<'a> {
    pub name: &'a str,
    pub folder: serde_json::Value,
    #[serde(rename = "@microsoft.graph.conflictBehavior")]
    pub conflict_behavior: &'a str,
}

#[derive(Debug, Serialize)]
pub struct RenameBody<'a> {
    pub name: &'a str,
}

#[derive(Debug, Serialize)]
pub struct MoveBody<'a> {
    #[serde(rename = "parentReference")]
    pub parent_reference: ParentRef<'a>,
}

#[derive(Debug, Serialize)]
pub struct CopyBody<'a> {
    #[serde(rename = "parentReference")]
    pub parent_reference: ParentRef<'a>,
    pub name: &'a str,
}

#[derive(Debug, Serialize)]
pub struct ParentRef<'a> {
    pub id: &'a str,
}

#[derive(Debug, Serialize)]
pub struct CreateUploadSessionBody<'a> {
    pub item: UploadSessionItem<'a>,
}

#[derive(Debug, Serialize)]
pub struct UploadSessionItem<'a> {
    #[serde(rename = "@microsoft.graph.conflictBehavior")]
    pub conflict_behavior: &'a str,
}

pub fn parse_time(value: &Option<String>) -> Option<chrono::DateTime<chrono::Utc>> {
    value
        .as_deref()
        .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
        .map(|dt| dt.with_timezone(&chrono::Utc))
}

impl DriveItem {
    pub fn into_entry(self) -> FileEntry {
        let kind = if self.folder.is_some() { FileKind::Folder } else { FileKind::File };
        // Preferência de hash para integridade: sha256 > sha1 > quickXor
        // (contas pessoais frequentemente só trazem quickXor).
        let hash = self.file.as_ref().and_then(|f| f.hashes.as_ref()).and_then(|h| {
            if let Some(v) = &h.sha256_hash {
                if !v.is_empty() {
                    return Some(ContentHash { kind: HashKind::Sha256, value: v.clone() });
                }
            }
            if let Some(v) = &h.sha1_hash {
                if !v.is_empty() {
                    return Some(ContentHash { kind: HashKind::Sha1, value: v.clone() });
                }
            }
            h.quick_xor_hash
                .as_ref()
                .filter(|v| !v.is_empty())
                .map(|v| ContentHash { kind: HashKind::QuickXor, value: v.clone() })
        });
        FileEntry {
            id: self.id,
            parent_id: self.parent_reference.as_ref().and_then(|p| p.id.clone()),
            name: self.name.unwrap_or_default(),
            kind,
            size: self.size.unwrap_or(0),
            mime_type: self.file.as_ref().and_then(|f| f.mime_type.clone()),
            created_at: parse_time(&self.created_date_time),
            modified_at: parse_time(&self.last_modified_date_time),
            // eTag é o identificador de versão do item — usado nas escritas
            // condicionais e na invalidação de cache.
            version: self.e_tag,
            hash,
            shared: self.shared.is_some(),
            trashed: self.deleted.is_some(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arquivo_comum_mapeia_corretamente() {
        let json = serde_json::json!({
            "id": "01ABC",
            "name": "relatorio.xlsx",
            "size": 2048,
            "eTag": "etag-123",
            "lastModifiedDateTime": "2024-06-20T15:00:00Z",
            "parentReference": { "id": "root-id", "driveId": "drive1" },
            "file": { "mimeType": "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
                      "hashes": { "quickXorHash": "xqo==", "sha1Hash": "" } }
        });
        let item: DriveItem = serde_json::from_value(json).unwrap();
        let entry = item.into_entry();
        assert_eq!(entry.id, "01ABC");
        assert_eq!(entry.size, 2048);
        assert_eq!(entry.kind, FileKind::File);
        // sha1 vazio é ignorado — cai no quickXor.
        assert_eq!(entry.hash.unwrap().kind, HashKind::QuickXor);
    }

    #[test]
    fn pasta_detectada_pelo_facet() {
        let json = serde_json::json!({
            "id": "p1", "name": "Docs", "folder": { "childCount": 3 }
        });
        let item: DriveItem = serde_json::from_value(json).unwrap();
        assert_eq!(item.into_entry().kind, FileKind::Folder);
    }
}
