//! Repositório SQLite do CloudDrive Pro.
//!
//! Convenções de persistência:
//! - UUIDs e timestamps (RFC 3339) como TEXT;
//! - enums como strings snake_case idênticas às da serialização serde;
//! - booleanos como INTEGER 0/1;
//! - structs complexas (política de cache etc.) em colunas separadas para
//!   permitir consultas, não blobs opacos.

use clouddrive_core::{Account, BandwidthLimit, CachePolicy, Device, DriveConfig, Error, Result};
use chrono::{DateTime, Utc};
use serde::{de::DeserializeOwned, Serialize};
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use sqlx::{Row, SqlitePool};
use std::path::Path;
use std::str::FromStr;
use uuid::Uuid;

pub struct SettingsStore {
    pool: SqlitePool,
}

fn enum_to_str<T: Serialize>(value: &T) -> String {
    serde_json::to_value(value)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default()
}

fn enum_from_str<T: DeserializeOwned>(s: &str) -> Result<T> {
    serde_json::from_value(serde_json::Value::String(s.to_string()))
        .map_err(|e| Error::Database(format!("valor de enum inválido '{s}': {e}")))
}

fn parse_time(s: &str) -> Result<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(s)
        .map(|dt| dt.with_timezone(&Utc))
        .map_err(|e| Error::Database(format!("timestamp inválido '{s}': {e}")))
}

fn now_rfc3339() -> String {
    Utc::now().to_rfc3339()
}

impl SettingsStore {
    /// Abre (ou cria) o banco no caminho informado e aplica as migrations.
    pub async fn open(path: &Path) -> Result<Self> {
        let options = SqliteConnectOptions::from_str(&format!("sqlite://{}", path.display()))
            .map_err(|e| Error::Database(e.to_string()))?
            .create_if_missing(true)
            .foreign_keys(true)
            .journal_mode(sqlx::sqlite::SqliteJournalMode::Wal);
        Self::connect_with(options).await
    }

    /// Banco em memória compartilhado — usado em testes.
    pub async fn open_in_memory() -> Result<Self> {
        let options = SqliteConnectOptions::from_str("sqlite::memory:")
            .map_err(|e| Error::Database(e.to_string()))?
            .foreign_keys(true);
        Self::connect_with(options).await
    }

    async fn connect_with(options: SqliteConnectOptions) -> Result<Self> {
        let pool = SqlitePoolOptions::new()
            // Uma única conexão: obrigatório para sqlite::memory: e suficiente
            // para o volume local; WAL é usado no modo arquivo.
            .max_connections(1)
            .connect_with(options)
            .await
            .map_err(|e| Error::Database(e.to_string()))?;
        sqlx::migrate!("./migrations")
            .run(&pool)
            .await
            .map_err(|e| Error::Database(format!("falha nas migrations: {e}")))?;
        Ok(Self { pool })
    }

    pub fn pool(&self) -> &SqlitePool {
        &self.pool
    }

    // ------------------------------ contas ------------------------------

    pub async fn upsert_account(&self, account: &Account) -> Result<()> {
        sqlx::query(
            "INSERT INTO accounts (id, provider, label, remote_user, secret_key, connected_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(id) DO UPDATE SET
               provider = excluded.provider,
               label = excluded.label,
               remote_user = excluded.remote_user,
               secret_key = excluded.secret_key",
        )
        .bind(account.id.to_string())
        .bind(enum_to_str(&account.provider))
        .bind(&account.label)
        .bind(&account.remote_user)
        .bind(&account.secret_key)
        .bind(account.connected_at.to_rfc3339())
        .execute(&self.pool)
        .await
        .map_err(|e| Error::Database(e.to_string()))?;
        Ok(())
    }

    pub async fn list_accounts(&self) -> Result<Vec<Account>> {
        let rows = sqlx::query("SELECT * FROM accounts ORDER BY connected_at")
            .fetch_all(&self.pool)
            .await
            .map_err(|e| Error::Database(e.to_string()))?;
        rows.iter().map(row_to_account).collect()
    }

    pub async fn get_account(&self, id: Uuid) -> Result<Option<Account>> {
        let row = sqlx::query("SELECT * FROM accounts WHERE id = ?1")
            .bind(id.to_string())
            .fetch_optional(&self.pool)
            .await
            .map_err(|e| Error::Database(e.to_string()))?;
        row.as_ref().map(row_to_account).transpose()
    }

    pub async fn delete_account(&self, id: Uuid) -> Result<()> {
        sqlx::query("DELETE FROM accounts WHERE id = ?1")
            .bind(id.to_string())
            .execute(&self.pool)
            .await
            .map_err(|e| Error::Database(e.to_string()))?;
        Ok(())
    }

    // ------------------------------ unidades ------------------------------

    pub async fn upsert_drive(&self, drive: &DriveConfig) -> Result<()> {
        sqlx::query(
            "INSERT INTO drives (id, label, letter, mount_dir, kind, provider, account_id,
               root_remote_id, access_mode, auto_mount, cache_max_bytes, cache_metadata_ttl,
               cache_data_ttl, cache_encrypt, bw_download_bps, bw_upload_bps)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16)
             ON CONFLICT(id) DO UPDATE SET
               label = excluded.label, letter = excluded.letter, mount_dir = excluded.mount_dir,
               kind = excluded.kind, provider = excluded.provider, account_id = excluded.account_id,
               root_remote_id = excluded.root_remote_id, access_mode = excluded.access_mode,
               auto_mount = excluded.auto_mount, cache_max_bytes = excluded.cache_max_bytes,
               cache_metadata_ttl = excluded.cache_metadata_ttl, cache_data_ttl = excluded.cache_data_ttl,
               cache_encrypt = excluded.cache_encrypt, bw_download_bps = excluded.bw_download_bps,
               bw_upload_bps = excluded.bw_upload_bps",
        )
        .bind(drive.id.to_string())
        .bind(&drive.label)
        .bind(drive.letter.map(|c| c.to_ascii_uppercase().to_string()))
        .bind(&drive.mount_dir)
        .bind(enum_to_str(&drive.kind))
        .bind(enum_to_str(&drive.provider))
        .bind(drive.account_id.to_string())
        .bind(&drive.root_remote_id)
        .bind(enum_to_str(&drive.access_mode))
        .bind(drive.auto_mount as i64)
        .bind(drive.cache_policy.max_bytes as i64)
        .bind(drive.cache_policy.metadata_ttl_secs as i64)
        .bind(drive.cache_policy.data_ttl_secs as i64)
        .bind(drive.cache_policy.encrypt as i64)
        .bind(drive.bandwidth.download_bytes_per_sec as i64)
        .bind(drive.bandwidth.upload_bytes_per_sec as i64)
        .execute(&self.pool)
        .await
        .map_err(|e| Error::Database(e.to_string()))?;
        Ok(())
    }

    pub async fn list_drives(&self) -> Result<Vec<DriveConfig>> {
        let rows = sqlx::query("SELECT * FROM drives ORDER BY label")
            .fetch_all(&self.pool)
            .await
            .map_err(|e| Error::Database(e.to_string()))?;
        rows.iter().map(row_to_drive).collect()
    }

    pub async fn get_drive(&self, id: Uuid) -> Result<Option<DriveConfig>> {
        let row = sqlx::query("SELECT * FROM drives WHERE id = ?1")
            .bind(id.to_string())
            .fetch_optional(&self.pool)
            .await
            .map_err(|e| Error::Database(e.to_string()))?;
        row.as_ref().map(row_to_drive).transpose()
    }

    pub async fn delete_drive(&self, id: Uuid) -> Result<()> {
        sqlx::query("DELETE FROM drives WHERE id = ?1")
            .bind(id.to_string())
            .execute(&self.pool)
            .await
            .map_err(|e| Error::Database(e.to_string()))?;
        Ok(())
    }

    // --------------------------- configurações ---------------------------

    /// Lê uma configuração tipada (JSON). Retorna `default` se ausente.
    pub async fn get_setting<T: DeserializeOwned>(&self, key: &str, default: T) -> Result<T> {
        let row = sqlx::query("SELECT value FROM settings WHERE key = ?1")
            .bind(key)
            .fetch_optional(&self.pool)
            .await
            .map_err(|e| Error::Database(e.to_string()))?;
        match row {
            None => Ok(default),
            Some(row) => {
                let raw: String = row.get("value");
                serde_json::from_str(&raw).map_err(|e| Error::Database(format!("setting '{key}' corrompida: {e}")))
            }
        }
    }

    pub async fn set_setting<T: Serialize>(&self, key: &str, value: &T) -> Result<()> {
        let raw = serde_json::to_string(value).map_err(|e| Error::Database(e.to_string()))?;
        sqlx::query(
            "INSERT INTO settings (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        )
        .bind(key)
        .bind(raw)
        .execute(&self.pool)
        .await
        .map_err(|e| Error::Database(e.to_string()))?;
        Ok(())
    }

    // ----------------------------- dispositivos -----------------------------

    pub async fn upsert_device(&self, device: &Device) -> Result<()> {
        sqlx::query(
            "INSERT INTO devices (id, name, platform, first_seen_at, last_seen_at, authorized)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(id) DO UPDATE SET
               name = excluded.name, platform = excluded.platform,
               last_seen_at = excluded.last_seen_at, authorized = excluded.authorized",
        )
        .bind(device.id.to_string())
        .bind(&device.name)
        .bind(&device.platform)
        .bind(device.first_seen_at.to_rfc3339())
        .bind(device.last_seen_at.to_rfc3339())
        .bind(device.authorized as i64)
        .execute(&self.pool)
        .await
        .map_err(|e| Error::Database(e.to_string()))?;
        Ok(())
    }

    pub async fn list_devices(&self) -> Result<Vec<Device>> {
        let rows = sqlx::query("SELECT * FROM devices ORDER BY name")
            .fetch_all(&self.pool)
            .await
            .map_err(|e| Error::Database(e.to_string()))?;
        rows.iter()
            .map(|row| {
                Ok(Device {
                    id: Uuid::parse_str(row.get::<String, _>("id").as_str())
                        .map_err(|e| Error::Database(e.to_string()))?,
                    name: row.get("name"),
                    platform: row.get("platform"),
                    first_seen_at: parse_time(row.get::<String, _>("first_seen_at").as_str())?,
                    last_seen_at: parse_time(row.get::<String, _>("last_seen_at").as_str())?,
                    authorized: row.get::<i64, _>("authorized") != 0,
                })
            })
            .collect()
    }

    // ---------- Fila persistente de transferências (seção 5) ----------
    //
    // O `payload` JSON é a fonte da verdade do TransferTask; as colunas
    // espelham estado/progresso apenas para consultas e ordenação.

    /// Insere ou atualiza uma tarefa na fila — upsert completo porque o
    /// progresso e o estado mudam em passos pequenos durante a execução.
    pub async fn upsert_transfer(&self, task: &clouddrive_transfer::TransferTask) -> Result<()> {
        let payload = serde_json::to_string(task).map_err(|e| Error::Database(e.to_string()))?;
        sqlx::query(
            "INSERT INTO transfer_queue (id, kind, payload, state, progress, total_bytes, resume_state, created_at, updated_at)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)
             ON CONFLICT(id) DO UPDATE SET
               payload = excluded.payload, state = excluded.state, progress = excluded.progress,
               resume_state = excluded.resume_state, updated_at = excluded.updated_at",
        )
        .bind(task.id.to_string())
        .bind(enum_to_str(&task.kind))
        .bind(payload)
        .bind(enum_to_str(&task.state))
        .bind(task.transferred_bytes as i64)
        .bind(task.total_bytes as i64)
        .bind(task.resume_state.as_ref().map(|v| v.to_string()))
        .bind(now_rfc3339())
        .bind(now_rfc3339())
        .execute(&self.pool)
        .await
        .map_err(|e| Error::Database(e.to_string()))?;
        Ok(())
    }

    /// Tarefas da fila em ordem de criação — inclui concluídas até a limpeza.
    pub async fn list_transfers(&self) -> Result<Vec<clouddrive_transfer::TransferTask>> {
        let rows = sqlx::query("SELECT payload FROM transfer_queue ORDER BY created_at")
            .fetch_all(&self.pool)
            .await
            .map_err(|e| Error::Database(e.to_string()))?;
        rows.iter()
            .map(|row| {
                let payload: String = row.get("payload");
                serde_json::from_str(&payload).map_err(|e| Error::Database(format!("payload de transferência inválido: {e}")))
            })
            .collect()
    }

    /// Persistência oportunista de progresso — UPDATE puro, jamais reinsere:
    /// a finalização pode remover a linha enquanto o callback de progresso
    /// está em voo, e um INSERT...ON CONFLICT a ressuscitaria como zumbi
    /// Running para sempre (corrida real observada em transferências
    /// server-side instantâneas).
    pub async fn update_transfer_progress(&self, id: Uuid, transferred: u64) -> Result<()> {
        sqlx::query(
            "UPDATE transfer_queue SET payload = json_set(payload, '$.transferred_bytes', ?), progress = ?, updated_at = ? WHERE id = ?",
        )
        .bind(transferred as i64)
        .bind(transferred as i64)
        .bind(chrono::Utc::now().to_rfc3339())
        .bind(id.to_string())
        .execute(&self.pool)
        .await
        .map_err(|e| Error::Database(e.to_string()))?;
        Ok(())
    }

    pub async fn delete_transfer(&self, id: Uuid) -> Result<()> {
        sqlx::query("DELETE FROM transfer_queue WHERE id = ?")
            .bind(id.to_string())
            .execute(&self.pool)
            .await
            .map_err(|e| Error::Database(e.to_string()))?;
        Ok(())
    }

    /// Registra o desfecho de uma transferência no histórico imutável.
    pub async fn record_transfer_history(&self, entry: &clouddrive_transfer::TransferHistoryEntry) -> Result<()> {
        sqlx::query(
            "INSERT INTO transfer_history (id, drive_id, direction, source, destination, size_bytes, status, error, started_at, finished_at)
             VALUES (?, NULL, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(entry.id.to_string())
        .bind(enum_to_str(&entry.kind))
        .bind(&entry.source_display)
        .bind(&entry.destination_display)
        .bind(entry.size_bytes as i64)
        .bind(enum_to_str(&entry.status))
        .bind(&entry.error)
        .bind(entry.started_at.to_rfc3339())
        .bind(entry.finished_at.to_rfc3339())
        .execute(&self.pool)
        .await
        .map_err(|e| Error::Database(e.to_string()))?;
        Ok(())
    }

    /// Histórico mais recente primeiro — a UI mostra as últimas operações.
    pub async fn list_transfer_history(&self, limit: u32) -> Result<Vec<clouddrive_transfer::TransferHistoryEntry>> {
        let rows = sqlx::query("SELECT * FROM transfer_history ORDER BY started_at DESC LIMIT ?")
            .bind(limit as i64)
            .fetch_all(&self.pool)
            .await
            .map_err(|e| Error::Database(e.to_string()))?;
        rows.iter()
            .map(|row| {
                Ok(clouddrive_transfer::TransferHistoryEntry {
                    id: Uuid::parse_str(row.get::<String, _>("id").as_str()).map_err(|e| Error::Database(e.to_string()))?,
                    kind: enum_from_str(row.get::<String, _>("direction").as_str())?,
                    source_display: row.get("source"),
                    destination_display: row.get("destination"),
                    size_bytes: row.get::<i64, _>("size_bytes") as u64,
                    status: enum_from_str(row.get::<String, _>("status").as_str())?,
                    error: row.get("error"),
                    started_at: parse_time(row.get::<String, _>("started_at").as_str())?,
                    finished_at: row
                        .get::<Option<String>, _>("finished_at")
                        .map(|s| parse_time(&s))
                        .transpose()?
                        .unwrap_or_else(Utc::now),
                })
            })
            .collect()
    }
}

fn row_to_account(row: &sqlx::sqlite::SqliteRow) -> Result<Account> {
    Ok(Account {
        id: Uuid::parse_str(row.get::<String, _>("id").as_str()).map_err(|e| Error::Database(e.to_string()))?,
        provider: enum_from_str(row.get::<String, _>("provider").as_str())?,
        label: row.get("label"),
        remote_user: row.get("remote_user"),
        secret_key: row.get("secret_key"),
        connected_at: parse_time(row.get::<String, _>("connected_at").as_str())?,
    })
}

fn row_to_drive(row: &sqlx::sqlite::SqliteRow) -> Result<DriveConfig> {
    let letter: Option<String> = row.get("letter");
    Ok(DriveConfig {
        id: Uuid::parse_str(row.get::<String, _>("id").as_str()).map_err(|e| Error::Database(e.to_string()))?,
        label: row.get("label"),
        letter: letter.and_then(|l| l.chars().next()),
        mount_dir: row.get("mount_dir"),
        kind: enum_from_str(row.get::<String, _>("kind").as_str())?,
        provider: enum_from_str(row.get::<String, _>("provider").as_str())?,
        account_id: Uuid::parse_str(row.get::<String, _>("account_id").as_str())
            .map_err(|e| Error::Database(e.to_string()))?,
        root_remote_id: row.get("root_remote_id"),
        access_mode: enum_from_str(row.get::<String, _>("access_mode").as_str())?,
        auto_mount: row.get::<i64, _>("auto_mount") != 0,
        cache_policy: CachePolicy {
            max_bytes: row.get::<i64, _>("cache_max_bytes") as u64,
            metadata_ttl_secs: row.get::<i64, _>("cache_metadata_ttl") as u64,
            data_ttl_secs: row.get::<i64, _>("cache_data_ttl") as u64,
            encrypt: row.get::<i64, _>("cache_encrypt") != 0,
        },
        bandwidth: BandwidthLimit {
            download_bytes_per_sec: row.get::<i64, _>("bw_download_bps") as u64,
            upload_bytes_per_sec: row.get::<i64, _>("bw_upload_bps") as u64,
        },
    })
}

/// Marcador de "agora" reutilizável pelas camadas superiores.
pub fn timestamp_now() -> String {
    now_rfc3339()
}
