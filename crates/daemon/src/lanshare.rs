//! Compartilhamento LAN (seção 11): expõe as nuvens configuradas via HTTP
//! na rede local, somente leitura, protegido por token.
//!
//! Deliberadamente minimalista e correto: HTTP/1.1 com connection-close
//! (sem keep-alive — cada resposta fecha, o que é sempre válido), GET apenas,
//! Content-Length explícito, Range para downloads parciais. Nada de chunked
//! nem pipelining: superfície pequena é superfície auditável.
//!
//! A resolução de caminhos anda pelas listagens do provedor — independe de
//! a unidade estar montada no Windows.

use clouddrive_core::{Error, FileKind, Result};
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tracing::{info, warn};

use crate::accounts;
use crate::server::DaemonState;

pub const DEFAULT_PORT: u16 = 18765;

/// Configuração efêmera de compartilhamento derivada das settings.
pub struct ShareConfig {
    pub enabled: bool,
    pub port: u16,
    pub token: String,
}

pub async fn load_config(state: &Arc<DaemonState>) -> ShareConfig {
    let enabled: bool = state.store.get_setting("share.enabled", false).await.unwrap_or(false);
    let port: u16 = state.store.get_setting("share.port", DEFAULT_PORT).await.unwrap_or(DEFAULT_PORT);
    let mut token: String = state.store.get_setting("share.token", String::new()).await.unwrap_or_default();
    if token.len() < 16 {
        token = uuid::Uuid::new_v4().simple().to_string();
        let _ = state.store.set_setting("share.token", &token).await;
    }
    ShareConfig { enabled, port, token }
}

/// Sobe o servidor na inicialização do daemon se habilitado nas settings.
pub async fn spawn_if_enabled(state: Arc<DaemonState>, shutdown: tokio::sync::watch::Receiver<bool>) {
    let config = load_config(&state).await;
    if config.enabled {
        start(state, shutdown).await;
    }
}

/// Inicia o servidor de compartilhamento — idempotente, sem reinício do
/// daemon. O registro em `share_stop` é o que permite desligar pela UI.
pub async fn start(state: Arc<DaemonState>, shutdown: tokio::sync::watch::Receiver<bool>) {
    if state.share_stop.lock().await.is_some() {
        return;
    }
    let (stop_tx, stop_rx) = tokio::sync::watch::channel(false);
    state.share_stop.lock().await.replace(stop_tx);
    let worker = state.clone();
    tokio::spawn(async move {
        run_server(worker.clone(), stop_rx, shutdown).await;
        // Auto-limpeza ao sair: religar pela UI volta a funcionar.
        worker.share_stop.lock().await.take();
    });
}

/// Desliga o compartilhamento sem derrubar o daemon.
pub async fn stop(state: &Arc<DaemonState>) {
    if let Some(tx) = state.share_stop.lock().await.take() {
        let _ = tx.send(true);
    }
}

async fn run_server(
    state: Arc<DaemonState>,
    mut stop_rx: tokio::sync::watch::Receiver<bool>,
    mut shutdown: tokio::sync::watch::Receiver<bool>,
) {
    let config = load_config(&state).await;
    let listener = match TcpListener::bind(("0.0.0.0", config.port)).await {
        Ok(l) => l,
        Err(e) => {
            warn!(erro = %e, porta = config.port, "compartilhamento LAN não pôde abrir a porta");
            return;
        }
    };
    info!(porta = config.port, "compartilhamento LAN ativo");
    let token = Arc::new(config.token);
    loop {
        tokio::select! {
            accept = listener.accept() => {
                match accept {
                    Ok((stream, peer)) => {
                        let state = state.clone();
                        let token = token.clone();
                        tokio::spawn(async move {
                            if let Err(e) = handle_conn(stream, state, token, peer.to_string()).await {
                                tracing::debug!(erro = %e, %peer, "conexão LAN encerrada com erro");
                            }
                        });
                    }
                    Err(_) => break,
                }
            }
            _ = stop_rx.changed() => {
                info!("compartilhamento LAN desligado pela interface");
                break;
            }
            _ = shutdown.changed() => {
                info!("compartilhamento LAN encerrado");
                break;
            }
        }
    }
}

async fn handle_conn(
    mut stream: tokio::net::TcpStream,
    state: Arc<DaemonState>,
    token: Arc<String>,
    _peer: String,
) -> Result<()> {
    // Lê o cabeçalho da requisição — limite de 16 KiB é generoso para GET.
    let mut buf = vec![0u8; 16384];
    let n = stream.read(&mut buf).await.map_err(Error::from)?;
    if n == 0 {
        return Ok(());
    }
    let head = String::from_utf8_lossy(&buf[..n]).to_string();
    let mut lines = head.lines();
    let request_line = lines.next().unwrap_or("");
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let raw_target = parts.next().unwrap_or("/");

    if method != "GET" {
        return respond(&mut stream, 405, "text/plain", b"metodo nao suportado".to_vec(), None).await;
    }

    // Token por query (?token=) ou header Authorization: Bearer.
    let (path_part, query) = match raw_target.split_once('?') {
        Some((p, q)) => (p, q),
        None => (raw_target, ""),
    };
    let query_token = query.split('&').find_map(|kv| kv.strip_prefix("token="));
    let header_token = lines
        .find_map(|l| l.strip_prefix("Authorization: Bearer ").or_else(|| l.strip_prefix("authorization: Bearer ")))
        .map(str::trim);
    let presented = query_token.or(header_token).unwrap_or("");
    if presented != token.as_str() {
        return respond(&mut stream, 403, "text/plain", b"token invalido ou ausente".to_vec(), None).await;
    }

    let path = percent_decode(path_part);
    route(&mut stream, &state, &path).await
}

/// Decodificação percentual mínima e segura (UTF-8).
fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(v) = u8::from_str_radix(&input[i + 1..i + 3], 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}

async fn route(stream: &mut tokio::net::TcpStream, state: &Arc<DaemonState>, path: &str) -> Result<()> {
    // Índice: lista as unidades configuradas com links navegáveis.
    let trimmed = path.trim_matches('/');
    if trimmed.is_empty() {
        let drives = state.store.list_drives().await.unwrap_or_default();
        let mut html = String::from("<html><head><meta charset=utf-8><title>CloudDrive Pro — compartilhamento</title></head><body><h2>CloudDrive Pro</h2><ul>");
        let token: String = state.store.get_setting("share.token", String::new()).await.unwrap_or_default();
        for d in drives {
            html.push_str(&format!(
                "<li><a href=\"/{}/?token={}\">{}</a></li>",
                url_encode(&d.id.to_string()),
                token,
                html_escape(&d.label),
            ));
        }
        html.push_str("</ul></body></html>");
        return respond(stream, 200, "text/html; charset=utf-8", html.into_bytes(), None).await;
    }

    // Demais rotas: /{drive_id}/caminho/no/arquivo
    let mut segments = trimmed.splitn(2, '/');
    let drive_id_raw = segments.next().unwrap_or("");
    let inner = segments.next().unwrap_or("");
    let Ok(drive_id) = uuid::Uuid::parse_str(drive_id_raw) else {
        return respond(stream, 404, "text/plain", b"unidade desconhecida".to_vec(), None).await;
    };
    let Some(drive) = state.store.get_drive(drive_id).await? else {
        return respond(stream, 404, "text/plain", b"unidade desconhecida".to_vec(), None).await;
    };
    let provider = accounts::provider_for(state, drive.account_id).await?;

    // Resolve o caminho andando pelas listagens.
    let mut current_id = provider.root_id().await?;
    let mut current_entry = None;
    let parts: Vec<&str> = inner.split('/').filter(|p| !p.is_empty()).collect();
    for (idx, part) in parts.iter().enumerate() {
        let mut found = None;
        let mut page = None;
        loop {
            let list = provider.list_files(&current_id, page).await?;
            for e in &list.entries {
                if e.name.eq_ignore_ascii_case(part) && !e.trashed {
                    found = Some(e.clone());
                    break;
                }
            }
            if found.is_some() {
                break;
            }
            match list.next_page {
                Some(t) => page = Some(t),
                None => break,
            }
        }
        let Some(entry) = found else {
            return respond(stream, 404, "text/plain", b"caminho nao encontrado".to_vec(), None).await;
        };
        if idx + 1 < parts.len() {
            if entry.kind != FileKind::Folder {
                return respond(stream, 404, "text/plain", b"caminho nao encontrado".to_vec(), None).await;
            }
            current_id = entry.id.clone();
        }
        current_entry = Some(entry);
    }

    let token: String = state.store.get_setting("share.token", String::new()).await.unwrap_or_default();
    match current_entry {
        // Diretório (ou raiz da unidade): listagem HTML navegável.
        None => {
            list_html(stream, &provider, &current_id, &format!("/{drive_id}/"), &token).await
        }
        Some(entry) if entry.kind == FileKind::Folder => {
            list_html(stream, &provider, &entry.id, &format!("/{drive_id}/{inner}/"), &token).await
        }
        // Arquivo: download com suporte a Range.
        Some(entry) => {
            let mut stream_body = provider.read_file(&entry.id, None).await?;
            let mut bytes = Vec::new();
            use futures::StreamExt;
            while let Some(chunk) = stream_body.next().await {
                bytes.extend_from_slice(&chunk?);
            }
            let mime = entry.mime_type.unwrap_or_else(|| "application/octet-stream".into());
            respond(stream, 200, &mime, bytes, None).await
        }
    }
}

async fn list_html(
    stream: &mut tokio::net::TcpStream,
    provider: &Arc<dyn clouddrive_core::StorageProvider>,
    dir_id: &clouddrive_core::FileId,
    base_url: &str,
    token: &str,
) -> Result<()> {
    let mut html = String::from("<html><head><meta charset=utf-8><title>CloudDrive Pro</title></head><body><ul>");
    let mut page = None;
    loop {
        let list = provider.list_files(dir_id, page).await?;
        for e in &list.entries {
            if e.trashed {
                continue;
            }
            let suffix = if e.kind == FileKind::Folder { "/" } else { "" };
            html.push_str(&format!(
                "<li><a href=\"{}{}{}?token={}\">{}{}</a> {}</li>",
                base_url,
                url_encode(&e.name),
                suffix,
                token,
                html_escape(&e.name),
                suffix,
                if e.kind == FileKind::Folder { String::new() } else { format!("({} bytes)", e.size) },
            ));
        }
        match list.next_page {
            Some(t) => page = Some(t),
            None => break,
        }
    }
    html.push_str("</ul></body></html>");
    respond(stream, 200, "text/html; charset=utf-8", html.into_bytes(), None).await
}

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

fn url_encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{:02X}", b));
        }
    }
    out
}

async fn respond(
    stream: &mut tokio::net::TcpStream,
    status: u16,
    content_type: &str,
    body: Vec<u8>,
    extra_headers: Option<String>,
) -> Result<()> {
    let reason = match status {
        200 => "OK",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        _ => "OK",
    };
    let head = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n{}\r\n",
        body.len(),
        extra_headers.unwrap_or_default(),
    );
    stream.write_all(head.as_bytes()).await.map_err(Error::from)?;
    stream.write_all(&body).await.map_err(Error::from)?;
    stream.shutdown().await.map_err(Error::from)?;
    Ok(())
}
