//! Montagem e desmontagem de unidades dentro do daemon.
//!
//! O daemon é o dono das montagens: sobrevive à UI, desmonta tudo no
//! encerramento e serializa o ciclo de vida por unidade. O `DriveConfig`
//! persistido descreve a unidade; a montagem materializa
//! `provedor → CloudFs → backend WinFsp → letra do Windows`.

use clouddrive_core::{Error, Result};
use clouddrive_mount::{CloudFs, MountBackend, MountOptions, WinfspBackend};
use std::sync::Arc;
use tracing::{info, warn};
use uuid::Uuid;

use crate::accounts;
use crate::server::DaemonState;


/// Orçamento padrão do cache de disco: 2 GiB, validade de 7 dias.
/// Tornar configurável via Settings é trabalho da tela de Cache.
const CACHE_MAX_BYTES: u64 = 2 * 1024 * 1024 * 1024;
const CACHE_TTL: std::time::Duration = std::time::Duration::from_secs(7 * 24 * 3600);

/// Cache de disco compartilhado, inicializado sob demanda. A chave AES-256
/// é gerada uma única vez e guardada no cofre do sistema operacional —
/// sem cofre, o cache de disco é desligado (degradação explícita, nunca
/// escrita em claro silenciosa).
async fn shared_cache(state: &Arc<DaemonState>) -> Option<Arc<clouddrive_cache::DiskCache>> {
    {
        let guard = state.disk_cache.lock().await;
        if let Some(cache) = guard.as_ref() {
            return Some(cache.clone());
        }
    }

    let cache = build_cache(state).await;
    if let Some(cache) = &cache {
        state.disk_cache.lock().await.replace(cache.clone());
    }
    cache
}

async fn build_cache(state: &Arc<DaemonState>) -> Option<Arc<clouddrive_cache::DiskCache>> {
    use base64::Engine;
    let key_b64 = tokio::task::spawn_blocking(|| {
        let entry = keyring::Entry::new(clouddrive_auth::KEYRING_SERVICE, "cache-key").ok()?;
        match entry.get_password() {
            Ok(existing) => Some(existing),
            Err(_) => {
                let key = clouddrive_cache::CacheCipher::generate_key();
                let encoded = base64::engine::general_purpose::STANDARD.encode(key);
                entry.set_password(&encoded).ok()?;
                Some(encoded)
            }
        }
    })
    .await
    .ok()
    .flatten();

    let Some(key_b64) = key_b64 else {
        warn!("cofre do SO indisponível — cache de disco criptografado desligado");
        return None;
    };
    let key_bytes = base64::engine::general_purpose::STANDARD.decode(key_b64).ok()?;
    let Ok(key_arr) = <[u8; 32]>::try_from(key_bytes.as_slice()) else {
        warn!("chave de cache no cofre com tamanho inválido — cache desligado");
        return None;
    };

    let dir = clouddrive_settings::paths::data_dir().ok()?.join("cache");
    let budget_mb: u64 = state
        .store
        .get_setting("cache.budget_mb", CACHE_MAX_BYTES / (1024 * 1024))
        .await
        .unwrap_or(CACHE_MAX_BYTES / (1024 * 1024));
    match clouddrive_cache::DiskCache::open(
        dir,
        budget_mb * 1024 * 1024,
        CACHE_TTL,
        Some(clouddrive_cache::CacheCipher::new(key_arr)),
    ) {
        Ok(cache) => {
            info!(bytes = cache.total_bytes(), entradas = cache.len(), "cache de disco aberto");
            Some(Arc::new(cache))
        }
        Err(e) => {
            warn!(erro = %e, "falha ao abrir cache de disco — seguindo sem ele");
            None
        }
    }
}


/// Gerenciador de bloqueios com identidade estável do dispositivo — o id é
/// gerado uma única vez e persistido; o nome amigável é o hostname, que é
/// o que o usuário verá na mensagem de conflito ("em edição no dispositivo X").
async fn shared_locks(state: &Arc<DaemonState>) -> Arc<clouddrive_locking::LockManager> {
    {
        let guard = state.locks.lock().await;
        if let Some(locks) = guard.as_ref() {
            return locks.clone();
        }
    }

    let device_id: Uuid = state
        .store
        .get_setting("device.id", Uuid::nil())
        .await
        .unwrap_or_default();
    let device_id = if device_id.is_nil() {
        let fresh = Uuid::new_v4();
        let _ = state.store.set_setting("device.id", &fresh).await;
        fresh
    } else {
        device_id
    };
    let hostname = hostname::get()
        .ok()
        .and_then(|h| h.into_string().ok())
        .unwrap_or_else(|| "este computador".into());

    let locks = Arc::new(clouddrive_locking::LockManager::new(device_id, hostname));
    state.locks.lock().await.replace(locks.clone());
    locks
}

/// Monta a unidade descrita pelo `DriveConfig` persistido.
/// Erro se já estiver montada — montagem dupla da mesma letra corromperia
/// o mapeamento de handles.
pub async fn mount_drive(state: &Arc<DaemonState>, drive_id: Uuid) -> Result<String> {
    // Trava de montagem: duas chamadas concorrentes para a mesma unidade
    // não podem correr ao mesmo tempo.
    let _serialization = state.mount_lock.lock().await;

    if state.mounts.lock().await.contains_key(&drive_id) {
        return Err(Error::Mount("unidade já está montada".into()));
    }

    let drive = state
        .store
        .get_drive(drive_id)
        .await?
        .ok_or_else(|| Error::NotFound("unidade não configurada".into()))?;

    let provider = accounts::provider_for(state, drive.account_id).await?;
    let log = state.access_log.clone();
    let locks = shared_locks(state).await;
    // Temporários de write-back vivem no data_dir ao lado do cache — e
    // são varridos na subida do daemon (órfãos de crash são lixo seguro).
    let wb_dir = clouddrive_settings::paths::data_dir()
        .map(|d| d.join("writeback"))
        .unwrap_or_else(|_| std::env::temp_dir().join("clouddrive-writeback"));
    clouddrive_mount::writeback::sweep_dir(&wb_dir);
    let fs = match shared_cache(state).await {
        Some(cache) => CloudFs::new(provider)
            .with_writeback_dir(wb_dir.clone())
            .with_disk_cache(cache)
            .with_access_log(drive_id, log)
            .with_locks(locks),
        None => CloudFs::new(provider)
            .with_writeback_dir(wb_dir.clone())
            .with_access_log(drive_id, log)
            .with_locks(locks),
    };
    let backend = WinfspBackend::new(tokio::runtime::Handle::current())?;

    let availability = backend.availability();
    if !availability.installed {
        return Err(Error::Mount(format!(
            "WinFsp indisponível: {}",
            availability.blocker.unwrap_or_else(|| "não instalado".into())
        )));
    }

    let options = MountOptions {
        drive_letter: drive.letter,
        mount_dir: drive.mount_dir.clone(),
        volume_label: drive.label.clone(),
        network_drive: true,
        read_only: false,
    };
    let mount_point = drive.mount_point_display();

    let handle = backend.mount(Box::new(fs), options).await?;
    state.mounts.lock().await.insert(drive_id, handle);
    info!(unidade = %drive_id, ponto = %mount_point, "unidade montada");
    Ok(mount_point)
}

/// Desmonta idempotente: unidade não montada não é erro.
pub async fn unmount_drive(state: &Arc<DaemonState>, drive_id: Uuid) -> Result<()> {
    let handle = state.mounts.lock().await.remove(&drive_id);
    if let Some(handle) = handle {
        handle.unmount().await?;
        info!(unidade = %drive_id, "unidade desmontada");
    }
    Ok(())
}

/// Desmonta tudo no encerramento do daemon — montagens presas são um
/// problema operacional visível ao usuário (letra morta no Explorer).
pub async fn unmount_all(state: &Arc<DaemonState>) {
    let mut mounts = state.mounts.lock().await;
    let handles: Vec<(Uuid, _)> = mounts.drain().collect();
    drop(mounts);
    for (id, handle) in handles {
        if let Err(e) = handle.unmount().await {
            warn!(unidade = %id, erro = %e, "falha ao desmontar no encerramento");
        }
    }
}

/// Monta na subida do daemon todas as unidades marcadas com `auto_mount`.
///
/// Roda em tarefa de fundo para não atrasar o servidor IPC. Cada unidade tem
/// até 3 tentativas espaçadas — o caso transitório real é o boot do Windows,
/// quando o serviço do WinFsp pode ainda não estar pronto. Rede indisponível
/// NÃO falha a montagem (o acesso falha por operação, como em qualquer disco
/// de rede), então não há retry específico para isso. Falhas definitivas
/// (sem credenciais, conta removida) são logadas e a unidade fica desmontada
/// para montagem manual — nunca derrubam o daemon.
pub async fn automount(state: Arc<DaemonState>, mut shutdown: tokio::sync::watch::Receiver<bool>) {
    let drives = match state.store.list_drives().await {
        Ok(d) => d,
        Err(e) => {
            warn!(erro = %e, "auto-mount: falha ao listar unidades");
            return;
        }
    };

    for drive in drives.into_iter().filter(|d| d.auto_mount) {
        for attempt in 1..=3u32 {
            if *shutdown.borrow() {
                return;
            }
            match mount_drive(&state, drive.id).await {
                Ok(ponto) => {
                    info!(unidade = %drive.id, ponto = %ponto, "auto-mount concluído");
                    state.emit(clouddrive_ipc::protocol::DaemonEvent::DriveMounted { id: drive.id });
                    break;
                }
                Err(e) if attempt < 3 => {
                    info!(unidade = %drive.id, tentativa = attempt, erro = %e, "auto-mount: nova tentativa em breve");
                    tokio::select! {
                        _ = shutdown.changed() => return,
                        _ = tokio::time::sleep(std::time::Duration::from_secs(15)) => {}
                    }
                }
                Err(e) => {
                    warn!(unidade = %drive.id, erro = %e, "auto-mount falhou definitivamente — unidade disponível para montagem manual");
                }
            }
        }
    }
}
