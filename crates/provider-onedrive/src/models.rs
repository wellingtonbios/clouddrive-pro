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
    pub remote_item: Option<RemoteItem>,
    pub shared: Option<serde_json::Value>,
    pub deleted: Option<serde_json::Value>,
}

/// Faceta `remoteItem`: atalho para item que vive em OUTRO drive — caso
/// clássico da pasta compartilhada de outra conta adicionada via "Adicionar
/// atalho a Meus arquivos". O item local é só um elo; todo o conteúdo é
/// endereçado pelo drive remoto.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteItem {
    pub id: String,
    pub size: Option<u64>,
    pub e_tag: Option<String>,
    pub file: Option<FileFacet>,
    pub folder: Option<FolderFacet>,
    pub parent_reference: Option<ParentReference>,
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
    /// Drive explícito — obrigatório quando o destino é uma pasta remota
    /// (compartilhada de outra conta); omitido nos itens do próprio drive.
    #[serde(rename = "driveId", skip_serializing_if = "Option::is_none")]
    pub drive_id: Option<&'a str>,
}

impl<'a> ParentRef<'a> {
    /// Constrói a referência a partir de um FileId — simples ou composto
    /// `drive!item` (atalhos remotos). No composto, o id exposto à API é só
    /// a parte do item e o drive vai no campo próprio.
    pub fn for_target(id: &'a str) -> Self {
        match id.split_once(REMOTE_ID_SEP) {
            Some((drive, item)) => Self { id: item, drive_id: Some(drive) },
            None => Self { id, drive_id: None },
        }
    }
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

/// Separador do identificador composto `drive|item` — pipe jamais aparece
/// nos IDs da Graph (hex ou GUID). ATENÇÃO: `!` NÃO serve de separador —
/// IDs de contas pessoais já trazem `!` nativamente (`{cid}!{sufixo}`),
/// colisão que truncaria todo endereçamento (descoberto na nuvem real).
pub const REMOTE_ID_SEP: char = '|';

impl DriveItem {
    pub fn into_entry(self) -> FileEntry {
        // Atalho remoto (pasta compartilhada de outra conta): o item local é
        // apenas um elo. Adotamos a identidade remota composta `drive!item`
        // para que listagem/leitura/escrita enderecem o conteúdo real — o
        // provedor traduz esse formato para o endpoint `/drives/{drive}`.
        let remote_drive = self
            .remote_item
            .as_ref()
            .and_then(|r| r.parent_reference.as_ref())
            .and_then(|p| p.drive_id.clone());
        let is_remote = remote_drive.is_some();
        let kind = if self.folder.is_some() || self.remote_item.as_ref().is_some_and(|r| r.folder.is_some()) {
            FileKind::Folder
        } else {
            FileKind::File
        };
        let file_facet = self.file.as_ref().or(self.remote_item.as_ref().and_then(|r| r.file.as_ref()));
        // Preferência de hash para integridade: sha256 > sha1 > quickXor
        // (contas pessoais frequentemente só trazem quickXor).
        let hash = file_facet.and_then(|f| f.hashes.as_ref()).and_then(|h| {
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
        let id = match (remote_drive, self.remote_item.as_ref()) {
            (Some(drive), Some(remote)) => format!("{drive}{REMOTE_ID_SEP}{}", remote.id),
            _ => self.id,
        };
        FileEntry {
            id,
            parent_id: self.parent_reference.as_ref().and_then(|p| p.id.clone()),
            name: self.name.unwrap_or_default(),
            kind,
            size: self.size.or(self.remote_item.as_ref().and_then(|r| r.size)).unwrap_or(0),
            mime_type: file_facet.and_then(|f| f.mime_type.clone()),
            created_at: parse_time(&self.created_date_time),
            modified_at: parse_time(&self.last_modified_date_time),
            // eTag é o identificador de versão do item — usado nas escritas
            // condicionais e na invalidação de cache. Em atalhos remotos, o
            // eTag relevante é o do item verdadeiro no drive de origem.
            version: self.e_tag.or(self.remote_item.as_ref().and_then(|r| r.e_tag.clone())),
            hash,
            shared: self.shared.is_some() || is_remote,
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

    #[test]
    fn atalho_remoto_vira_pasta_com_id_composto() {
        // Forma real observada na Graph para "Adicionar atalho a Meus
        // arquivos": o item local não tem facet folder — a pasta vive dentro
        // de remoteItem, no drive de outra conta.
        let json = serde_json::json!({
            "id": "local-link-id",
            "name": "Videos compartilhados",
            "parentReference": { "id": "root-id", "driveId": "meu-drive" },
            "remoteItem": {
                "id": "remote-folder-id",
                "size": 123456789,
                "eTag": "etag-remota",
                "folder": { "childCount": 42 },
                "parentReference": { "driveId": "drive-de-outra-conta", "id": "root-remoto" }
            }
        });
        let item: DriveItem = serde_json::from_value(json).unwrap();
        let entry = item.into_entry();
        assert_eq!(entry.kind, FileKind::Folder);
        assert_eq!(entry.id, "drive-de-outra-conta|remote-folder-id");
        // parent_id continua local — é onde o atalho aparece na árvore.
        assert_eq!(entry.parent_id.as_deref(), Some("root-id"));
        assert!(entry.shared);
        assert_eq!(entry.version.as_deref(), Some("etag-remota"));
        assert_eq!(entry.size, 123456789);
    }

    #[test]
    fn parent_ref_de_composto_leva_drive_id() {
        let r = ParentRef::for_target("drive-x|item-y");
        assert_eq!(r.id, "item-y");
        assert_eq!(r.drive_id, Some("drive-x"));
        let json = serde_json::to_value(&r).unwrap();
        assert_eq!(json["driveId"], "drive-x");

        let local = ParentRef::for_target("item-simples");
        assert_eq!(local.drive_id, None);
        let json = serde_json::to_value(&local).unwrap();
        // driveId omitido por completo — a Graph infere o drive do item.
        assert!(json.get("driveId").is_none());
    }
}
