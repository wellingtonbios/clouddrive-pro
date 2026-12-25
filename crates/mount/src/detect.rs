//! Detecção de backends de filesystem virtual instalados.
//!
//! Usada pela PoC da Fase 3, pelo instalador (verificar pré-requisitos) e
//! pela tela de diagnóstico. No Windows, detecta WinFsp pelo registro de
//! desinstalação e Dokan pela presença da DLL do driver; no Linux, FUSE3
//! pela fusermount3 e /dev/fuse.

use crate::{BackendAvailability, BackendKind};

#[cfg(windows)]
pub fn detect_backends() -> Vec<BackendAvailability> {
    vec![detect_winfsp(), detect_dokan()]
}

#[cfg(not(windows))]
pub fn detect_backends() -> Vec<BackendAvailability> {
    vec![detect_fuse3()]
}

#[cfg(windows)]
fn detect_winfsp() -> BackendAvailability {
    // WinFsp registra versão e caminho em HKLM\SOFTWARE\WinFsp.
    let mut installed = false;
    let mut version = None;
    if let Ok(output) = std::process::Command::new("reg")
        .args(["query", r"HKLM\SOFTWARE\WinFsp", "/v", "Version"])
        .output()
    {
        let stdout = String::from_utf8_lossy(&output.stdout);
        if output.status.success() {
            installed = true;
            version = stdout
                .lines()
                .find_map(|l| l.split_whitespace().last().map(str::to_string));
        }
    }
    // Alternativa: presença da DLL principal.
    if !installed {
        let dll = r"C:\Program Files (x86)\WinFsp\bin\winfsp-x64.dll";
        if std::path::Path::new(dll).exists() {
            installed = true;
        }
    }
    BackendAvailability {
        kind: BackendKind::WinFsp,
        installed,
        version,
        blocker: if installed { None } else { Some("WinFsp não instalado — o instalador do CloudDrive o incluirá".into()) },
    }
}

#[cfg(windows)]
fn detect_dokan() -> BackendAvailability {
    // Dokan instala dokan2.dll em System32 e registra em HKLM\SOFTWARE\Dokan.
    let dll = r"C:\Windows\System32\dokan2.dll";
    let installed = std::path::Path::new(dll).exists();
    BackendAvailability {
        kind: BackendKind::Dokan,
        installed,
        version: None,
        blocker: if installed { None } else { Some("Dokan não instalado".into()) },
    }
}

#[cfg(not(windows))]
fn detect_fuse3() -> BackendAvailability {
    let fusermount = std::process::Command::new("fusermount3").arg("--version").output().ok();
    let dev_fuse = std::path::Path::new("/dev/fuse").exists();
    let installed = fusermount.is_some() && dev_fuse;
    BackendAvailability {
        kind: BackendKind::Fuse3,
        installed,
        version: fusermount.and_then(|o| String::from_utf8_lossy(&o.stdout).split_whitespace().last().map(str::to_string)),
        blocker: if installed {
            None
        } else {
            Some("instale o pacote fuse3 e verifique /dev/fuse".into())
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deteccao_nao_panica_e_retorna_plataforma() {
        // Mesmo sem nada instalado, a detecção deve responder sem erro —
        // ela alimenta a tela de diagnóstico exatamente nesses casos.
        let backends = detect_backends();
        assert!(!backends.is_empty());
        for b in &backends {
            if !b.installed {
                assert!(b.blocker.is_some(), "backend ausente deve explicar o bloqueio");
            }
        }
    }

    #[cfg(windows)]
    #[test]
    fn windows_reporta_winfsp_e_dokan() {
        let kinds: Vec<_> = detect_backends().iter().map(|b| b.kind).collect();
        assert!(kinds.contains(&BackendKind::WinFsp));
        assert!(kinds.contains(&BackendKind::Dokan));
    }
}
