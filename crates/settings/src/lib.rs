//! clouddrive-settings — persistência local do CloudDrive Pro.
//!
//! SQLite via sqlx com migrations embutidas. Armazena contas (sem tokens),
//! unidades, configurações, dispositivos, histórico e fila de transferências.

pub mod paths;
pub mod store;

pub use store::SettingsStore;

#[cfg(test)]
mod tests {
    use super::*;
    use clouddrive_core::{AccessMode, DriveConfig, MountKind, ProviderKind};
    use clouddrive_core::{Account, CachePolicy, BandwidthLimit};
    use uuid::Uuid;

    fn sample_account() -> Account {
        Account {
            id: Uuid::new_v4(),
            provider: ProviderKind::GoogleDrive,
            label: "Google Drive pessoal".into(),
            remote_user: Some("usuario@example.com".into()),
            secret_key: format!("acct-{}", Uuid::new_v4()),
            connected_at: chrono::Utc::now(),
        }
    }

    fn sample_drive(account_id: Uuid, letter: Option<char>) -> DriveConfig {
        DriveConfig {
            id: Uuid::new_v4(),
            label: "Unidade de teste".into(),
            letter,
            mount_dir: None,
            kind: MountKind::NetworkDrive,
            provider: ProviderKind::GoogleDrive,
            account_id,
            root_remote_id: String::new(),
            access_mode: AccessMode::ReadWrite,
            auto_mount: true,
            cache_policy: CachePolicy::default(),
            bandwidth: BandwidthLimit::default(),
        }
    }

    #[tokio::test]
    async fn migrations_rodam_duas_vezes_sem_erro() {
        let store = SettingsStore::open_in_memory().await.unwrap();
        // Segunda abertura do mesmo banco não pode falhar por migration repetida.
        drop(store);
        let store2 = SettingsStore::open_in_memory().await.unwrap();
        assert!(store2.list_accounts().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn conta_roundtrip() {
        let store = SettingsStore::open_in_memory().await.unwrap();
        let acc = sample_account();
        store.upsert_account(&acc).await.unwrap();

        let loaded = store.get_account(acc.id).await.unwrap().expect("conta deve existir");
        assert_eq!(loaded.label, "Google Drive pessoal");
        assert_eq!(loaded.provider, ProviderKind::GoogleDrive);
        assert_eq!(loaded.remote_user.as_deref(), Some("usuario@example.com"));
        assert_eq!(loaded.secret_key, acc.secret_key);

        // upsert não duplica
        store.upsert_account(&acc).await.unwrap();
        assert_eq!(store.list_accounts().await.unwrap().len(), 1);

        store.delete_account(acc.id).await.unwrap();
        assert!(store.get_account(acc.id).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn unidade_roundtrip_e_letra_unica() {
        let store = SettingsStore::open_in_memory().await.unwrap();
        let acc = sample_account();
        store.upsert_account(&acc).await.unwrap();

        let d1 = sample_drive(acc.id, Some('G'));
        store.upsert_drive(&d1).await.unwrap();

        let loaded = store.get_drive(d1.id).await.unwrap().expect("unidade deve existir");
        assert_eq!(loaded.letter, Some('G'));
        assert_eq!(loaded.kind, MountKind::NetworkDrive);
        assert!(loaded.cache_policy.encrypt);
        assert!(loaded.auto_mount);

        // Segunda unidade com a mesma letra deve ser rejeitada pelo índice único.
        let d2 = sample_drive(acc.id, Some('g'));
        assert!(store.upsert_drive(&d2).await.is_err());

        // Letra normalizada para maiúscula mesmo quando gravada minúscula.
        let mut d3 = sample_drive(acc.id, Some('h'));
        d3.letter = Some('h');
        store.upsert_drive(&d3).await.unwrap();
        assert_eq!(store.get_drive(d3.id).await.unwrap().unwrap().letter, Some('H'));
    }

    #[tokio::test]
    async fn excluir_conta_remove_unidades_em_cascata() {
        let store = SettingsStore::open_in_memory().await.unwrap();
        let acc = sample_account();
        store.upsert_account(&acc).await.unwrap();
        let drive = sample_drive(acc.id, Some('I'));
        store.upsert_drive(&drive).await.unwrap();

        store.delete_account(acc.id).await.unwrap();
        assert!(store.get_drive(drive.id).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn settings_tipadas_roundtrip() {
        let store = SettingsStore::open_in_memory().await.unwrap();

        // valor padrão quando ausente
        let lang: String = store.get_setting("ui.language", "pt-BR".to_string()).await.unwrap();
        assert_eq!(lang, "pt-BR");

        store.set_setting("ui.language", &"en").await.unwrap();
        let lang: String = store.get_setting("ui.language", "pt-BR".to_string()).await.unwrap();
        assert_eq!(lang, "en");

        // tipo estruturado
        store.set_setting("bandwidth.global_down", &20_000_000u64).await.unwrap();
        let v: u64 = store.get_setting("bandwidth.global_down", 0u64).await.unwrap();
        assert_eq!(v, 20_000_000);
    }
}
