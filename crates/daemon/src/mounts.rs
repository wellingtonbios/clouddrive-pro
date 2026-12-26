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
    let fs = CloudFs::new(provider);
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
