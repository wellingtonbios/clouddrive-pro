//! Conexão e sessões de contas de nuvem.
//!
//! Fluxo de conexão (separação de responsabilidades UI↔daemon):
//! 1. UI pede `ConnectAccount` — o daemon inicia o OAuth loopback e responde
//!    imediatamente com a URL de autorização;
//! 2. a UI abre a URL no navegador do sistema (ela é a camada que tem shell);
//! 3. o daemon aguarda o callback em tarefa de fundo, troca o código, grava
//!    os tokens no cofre do SO (nunca no SQLite), descobre o usuário remoto
//!    e persiste a conta;
//! 4. o resultado chega à UI pelos eventos `account_connected` /
//!    `account_connect_failed` — nunca por resposta síncrona, porque o
//!    consentimento no navegador é inerentemente assíncrono.
//!
//! Credenciais OAuth (client_id/secret) NÃO são embutidas no binário
//! (ADR-008): vêm das configurações do app (futura tela de setup) ou, em
//! desenvolvimento, de variáveis de ambiente / arquivo `.env` na raiz do
//! repositório — que o daemon carrega sozinho para não exigir export manual.

use clouddrive_auth::{OAuthClient, OAuthProviderConfig, Session};
use clouddrive_core::{Account, Error, ProviderKind, Result, StorageProvider};
use clouddrive_settings::SettingsStore;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use tracing::{info, warn};
use uuid::Uuid;

/// Tempo máximo aguardando o usuário concluir o consentimento no navegador.
const OAUTH_CALLBACK_TIMEOUT: Duration = Duration::from_secs(5 * 60);

/// Chaves de configuração onde o usuário pode cadastrar seus próprios
/// clientes OAuth pela UI (prevalência sobre o ambiente — ADR-008).
pub mod setting_keys {
    pub const GOOGLE_CLIENT_ID: &str = "oauth.google.client_id";
    pub const GOOGLE_CLIENT_SECRET: &str = "oauth.google.client_secret";
    pub const MICROSOFT_CLIENT_ID: &str = "oauth.microsoft.client_id";
}

/// Carrega variáveis de um arquivo `.env` para o processo, SEM sobrescrever
/// variáveis já definidas no ambiente. Procura a partir do diretório de
/// trabalho e do executável, subindo até 6 níveis — cobre `cargo run` na
// raiz do workspace e execução do binário isolado.
/// Ignora comentários e linhas malformadas silenciosamente.
pub fn load_dotenv() {
    if std::env::var_os("GOOGLE_CLIENT_ID").is_some() && std::env::var_os("AZURE_CLIENT_ID").is_some() {
        return; // ambiente já configurado — nada a fazer
    }
    let mut roots: Vec<std::path::PathBuf> = Vec::new();
    if let Ok(cwd) = std::env::current_dir() {
        roots.push(cwd);
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            roots.push(dir.to_path_buf());
        }
    }
    for root in roots {
        let mut dir: Option<&Path> = Some(root.as_path());
        for _ in 0..6 {
            if let Some(d) = dir {
                let candidate = d.join(".env");
                if candidate.is_file() {
                    return parse_env_file(&candidate);
                }
                dir = d.parent();
            }
        }
    }
}

fn parse_env_file(path: &Path) {
    let Ok(content) = std::fs::read_to_string(path) else { return };
    let mut loaded = 0u32;
    for line in content.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some((key, value)) = line.split_once('=') {
            let key = key.trim();
            let value = value.trim().trim_matches('"').trim_matches('\'');
            if !key.is_empty() && std::env::var_os(key).is_none() {
                // Segurança: variáveis carregadas do .env nunca são logadas.
                std::env::set_var(key, value);
                loaded += 1;
            }
        }
    }
    if loaded > 0 {
        info!(path = %path.display(), variaveis = loaded, "variáveis carregadas do arquivo .env");
    }
}

/// Resolve a configuração OAuth de um provedor: configurações do app têm
/// prioridade; variáveis de ambiente são o caminho de desenvolvimento.
pub async fn oauth_config(store: &SettingsStore, provider: ProviderKind) -> Result<OAuthProviderConfig> {
    fn configured(v: String) -> Option<String> {
        let v = v.trim().to_string();
        (!v.is_empty()).then_some(v)
    }
    match provider {
        ProviderKind::GoogleDrive => {
            let client_id = store
                .get_setting(setting_keys::GOOGLE_CLIENT_ID, String::new())
                .await
                .ok()
                .and_then(configured)
                .or_else(|| std::env::var("GOOGLE_CLIENT_ID").ok().and_then(configured));
            let client_secret = store
                .get_setting(setting_keys::GOOGLE_CLIENT_SECRET, String::new())
                .await
                .ok()
                .and_then(configured)
                .or_else(|| std::env::var("GOOGLE_CLIENT_SECRET").ok().and_then(configured));
            let client_id = client_id.ok_or_else(|| {
                Error::Config(
                    "client OAuth do Google não configurado: defina oauth.google.client_id nas configurações ou GOOGLE_CLIENT_ID no ambiente (ver docs/setup-google-cloud.md)".into(),
                )
            })?;
            Ok(OAuthProviderConfig::google(client_id, client_secret))
        }
        ProviderKind::OneDrive => {
            let client_id = store
                .get_setting(setting_keys::MICROSOFT_CLIENT_ID, String::new())
                .await
                .ok()
                .and_then(configured)
                .or_else(|| std::env::var("AZURE_CLIENT_ID").ok().and_then(configured));
            let client_id = client_id.ok_or_else(|| {
                Error::Config(
                    "client OAuth da Microsoft não configurado: defina oauth.microsoft.client_id nas configurações ou AZURE_CLIENT_ID no ambiente (ver docs/setup-azure-entra.md)".into(),
                )
            })?;
            Ok(OAuthProviderConfig::microsoft(client_id))
        }
        other => Err(Error::Unsupported(format!(
            "provedor {other:?} ainda não é suportado nesta versão — Google Drive e OneDrive são os primeiros"
        ))),
    }
}

/// Inicia a conexão de uma conta: vincula o loopback e devolve a URL de
/// autorização para a UI abrir no navegador. A conclusão acontece em tarefa
/// de fundo e é anunciada por evento.
pub async fn begin_connect(
    state: &Arc<crate::server::DaemonState>,
    provider: ProviderKind,
) -> Result<String> {
    let config = oauth_config(&state.store, provider).await?;
    let client = OAuthClient::new();
    let request = client.begin_authorization(&config).await?;
    let url = request.url.to_string();

    let state = Arc::clone(state);
    tokio::spawn(async move {
        let outcome = finish_connect(&state, &config, request).await;
        match outcome {
            Ok(account) => {
                info!(provedor = ?provider, conta = %account.id, "conta conectada com sucesso");
                state.emit(clouddrive_ipc::protocol::DaemonEvent::AccountConnected { account });
            }
            Err(e) => {
                warn!(provedor = ?provider, erro = %e, "falha na conexão de conta");
                state.emit(clouddrive_ipc::protocol::DaemonEvent::AccountConnectFailed {
                    provider,
                    message: e.to_string(),
                });
            }
        }
    });

    Ok(url)
}

/// Aguarda o callback OAuth, troca o código, persiste tokens no cofre,
/// descobre o usuário remoto e grava a conta no SQLite.
async fn finish_connect(
    state: &Arc<crate::server::DaemonState>,
    config: &OAuthProviderConfig,
    request: clouddrive_auth::AuthorizationRequest,
) -> Result<Account> {
    let grant = request.wait_for_callback(OAUTH_CALLBACK_TIMEOUT).await?;
    let client = OAuthClient::new();
    let tokens = client.exchange_code(config, &grant).await?;

    // Dedup por identidade remota: reconectar a mesma conta atualiza os
    // tokens da existente em vez de criar duplicata.
    let remote_user = fetch_remote_user(config.provider, &tokens.access_token).await;
    let existing = state.store.list_accounts().await.unwrap_or_default();
    let duplicate = existing.iter().find(|a| {
        a.provider == config.provider
            && remote_user.is_some()
            && a.remote_user.as_deref() == remote_user.as_deref()
    });

    let (id, secret_key) = match duplicate {
        Some(acc) => (acc.id, acc.secret_key.clone()),
        None => (Uuid::new_v4(), format!("{}-{}", provider_slug(config.provider), Uuid::new_v4())),
    };

    let session = Session::new(config.clone(), secret_key.clone(), state.token_store.clone());
    session.store_initial(&tokens).await?;

    let label = match &remote_user {
        Some(user) => format!("{} — {}", provider_name(config.provider), user),
        None => provider_name(config.provider).to_string(),
    };
    let account = Account {
        id,
        provider: config.provider,
        label,
        remote_user,
        secret_key: secret_key.clone(),
        connected_at: chrono::Utc::now(),
    };
    state.store.upsert_account(&account).await?;

    // Sessão pronta em cache para uso imediato.
    state.sessions.lock().await.insert(id, Arc::new(session));
    Ok(account)
}

fn provider_slug(provider: ProviderKind) -> &'static str {
    match provider {
        ProviderKind::GoogleDrive => "gdrive",
        ProviderKind::OneDrive => "onedrive",
        _ => "provider",
    }
}

fn provider_name(provider: ProviderKind) -> &'static str {
    match provider {
        ProviderKind::GoogleDrive => "Google Drive",
        ProviderKind::OneDrive => "OneDrive",
        _ => "Provedor",
    }
}

/// Identifica o usuário recém-autenticado consultando o provedor.
/// Falha aqui NÃO impede a conexão — a conta funciona sem rótulo remoto.
async fn fetch_remote_user(provider: ProviderKind, access_token: &str) -> Option<String> {
    let http = reqwest::Client::new();
    let (url, pick): (&str, fn(&serde_json::Value) -> Option<String>) = match provider {
        ProviderKind::GoogleDrive => (
            "https://www.googleapis.com/drive/v3/about?fields=user",
            |v| {
                v.pointer("/user/emailAddress")
                    .and_then(|e| e.as_str())
                    .map(|s| s.to_string())
                    .or_else(|| v.pointer("/user/displayName").and_then(|e| e.as_str()).map(|s| s.to_string()))
            },
        ),
        ProviderKind::OneDrive => (
            "https://graph.microsoft.com/v1.0/me?$select=userPrincipalName,displayName,mail",
            |v| {
                v.get("userPrincipalName")
                    .and_then(|e| e.as_str())
                    .map(|s| s.to_string())
                    .or_else(|| v.get("mail").and_then(|e| e.as_str()).map(|s| s.to_string()))
                    .or_else(|| v.get("displayName").and_then(|e| e.as_str()).map(|s| s.to_string()))
            },
        ),
        _ => return None,
    };
    let resp = http.get(url).bearer_auth(access_token).send().await.ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let body: serde_json::Value = resp.json().await.ok()?;
    pick(&body)
}

/// Sessão de tokens da conta, construída sob demanda e cacheada em memória.
/// O cofre do SO continua sendo a fonte da verdade — o cache aqui é apenas
/// do objeto de sessão (a leitura do token em si sempre consulta o cofre).
pub async fn session_for(state: &Arc<crate::server::DaemonState>, account: &Account) -> Result<Arc<Session>> {
    if let Some(session) = state.sessions.lock().await.get(&account.id) {
        return Ok(session.clone());
    }
    let config = oauth_config(&state.store, account.provider).await?;
    let session = Arc::new(Session::new(config, account.secret_key.clone(), state.token_store.clone()));
    state.sessions.lock().await.insert(account.id, session.clone());
    Ok(session)
}

/// Fábrica de provedores: monta o cliente real da nuvem para uma conta.
pub async fn provider_for(
    state: &Arc<crate::server::DaemonState>,
    account_id: Uuid,
) -> Result<Arc<dyn StorageProvider>> {
    let account = state
        .store
        .get_account(account_id)
        .await?
        .ok_or_else(|| Error::NotFound("conta não encontrada".into()))?;

    // Fail-fast local: sem tokens no cofre, qualquer operação falharia na
    // primeira chamada à nuvem — melhor recusar já com mensagem clara do que
    // montar uma letra morta no Explorer (rede indisponível não é testada
    // aqui de propósito: a montagem offline é legítima e os erros de acesso
    // aparecem por operação).
    let tokens = state.token_store.load(&account.secret_key).await?;
    if tokens.is_none() {
        return Err(Error::NotAuthenticated);
    }

    let session = session_for(state, &account).await?;
    match account.provider {
        ProviderKind::GoogleDrive => Ok(Arc::new(clouddrive_provider_gdrive::GoogleDriveProvider::new(session))),
        ProviderKind::OneDrive => Ok(Arc::new(clouddrive_provider_onedrive::OneDriveProvider::new(session))),
        other => Err(Error::Unsupported(format!("provedor {other:?} não suportado nesta versão"))),
    }
}

/// Desconecta uma conta: apaga tokens do cofre, sessão em memória e o
/// registro — nesta ordem para nunca deixar segredo órfão de dono.
pub async fn disconnect(state: &Arc<crate::server::DaemonState>, account_id: Uuid) -> Result<()> {
    let account = state
        .store
        .get_account(account_id)
        .await?
        .ok_or_else(|| Error::NotFound("conta não encontrada".into()))?;
    state.sessions.lock().await.remove(&account_id);
    if let Err(e) = state.token_store.delete(&account.secret_key).await {
        // Não aborta: a remoção do registro é mais importante que a limpeza
        // ideal do cofre — um token órfão sem conta associada é inerte.
        warn!(erro = %e, "falha ao remover tokens do cofre (continuando desconexão)");
    }
    state.store.delete_account(account_id).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn env_file_carrega_sem_sobrescrever() {
        let dir = tempfile::tempdir().unwrap();
        let env_path = dir.path().join(".env");
        std::fs::write(&env_path, "CDV_TESTE_AAA=do-arquivo\n# comentário\n\nCDV_TESTE_BBB=\"com-aspas\"\n").unwrap();

        // Pré-existente no ambiente deve prevalecer sobre o arquivo.
        std::env::set_var("CDV_TESTE_AAA", "do-ambiente");
        parse_env_file(&env_path);

        assert_eq!(std::env::var("CDV_TESTE_AAA").unwrap(), "do-ambiente");
        assert_eq!(std::env::var("CDV_TESTE_BBB").unwrap(), "com-aspas");
        std::env::remove_var("CDV_TESTE_AAA"); std::env::remove_var("CDV_TESTE_BBB");
    }
}
