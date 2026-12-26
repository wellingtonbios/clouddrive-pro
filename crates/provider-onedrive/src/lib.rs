//! clouddrive-provider-onedrive — integração real com a Microsoft Graph API.
//!
//! ## Implementação (Fase 2)
//!
//! Todas as operações de `StorageProvider` contra `/me/drive` — endpoint que
//! cobre contas pessoais e OneDrive for Business com o mesmo código:
//! - listagem paginada por `@odata.nextLink` (o link opaco É o token de página);
//! - download com HTTP Range — a Graph responde 302 para URL pré-assinada e
//!   o cliente HTTP segue o redirect preservando o cabeçalho Range;
//! - upload simples (PUT content) até 4 MiB, upload session em fragmentos
//!   alinhados a 320 KiB acima disso, com retentativa por fragmento;
//! - escrita condicional com If-Match/eTag no caminho de upload simples e
//!   pré-verificação de versão nas sessões (janela de corrida coberta pela
//!   camada de locks — ADR-013);
//! - cópia server-side assíncrona com polling do monitor (a Graph copia em
//!   segundo plano; esperamos até 60 s e informamos com honestidade se o
//!   trabalho continuar além disso);
//! - `delete` move para a lixeira (comportamento nativo da API).
//!
//! Limitação documentada: pastas não podem ser copiadas server-side pela
//! Graph em contas pessoais — `copy_file` de pasta retorna o erro da API
//! traduzido, e o motor de transferências (Fase 4) faz a cópia recursiva.

use async_trait::async_trait;
use clouddrive_auth::Session;
use clouddrive_core::{
    collect_capped, for_each_chunk, with_retry, ByteRange, ByteStream, Error, FileEntry, FileId, ListPage, PageToken,
    ProviderCapabilities, ProviderKind, Quota, Result, RetryPolicy, StorageProvider, WriteOptions, UNKNOWN_SIZE_BUFFER_CAP,
};
use futures::StreamExt;
use reqwest::{Method, RequestBuilder, StatusCode};
use std::sync::Arc;

pub mod models;

pub mod endpoints {
    pub const GRAPH_BASE: &str = "https://graph.microsoft.com/v1.0";
    /// Campos do driveItem solicitados nas listagens.
    pub const ITEM_FIELDS: &str =
        "id,name,size,parentReference,createdDateTime,lastModifiedDateTime,eTag,file,folder,remoteItem,shared,deleted";
}

/// Teto do upload simples (PUT content) documentado pela Graph: 4 MiB.
pub const SIMPLE_UPLOAD_LIMIT: u64 = 4 * 1024 * 1024;
/// Fragmentos de upload session: 7.812,5 KiB — múltiplo exato de 320 KiB
/// (exigência da API para fragmentos intermediários) na casa dos 8 MiB.
pub const UPLOAD_FRAGMENT_SIZE: u64 = 320 * 1024 * 25;
/// Tamanho máximo documentado de arquivo no OneDrive: 250 GiB.
pub const MAX_FILE_SIZE: u64 = 250 * 1024 * 1024 * 1024;
const PAGE_SIZE: u32 = 200;
/// Tempo máximo aguardando a cópia server-side assíncrona.
const COPY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

/// Traduz erros HTTP da Graph API para o erro unificado.
/// Formato Graph: {"error": {"code": "...", "message": "..."}}.
pub fn classify_http_error(status: u16, body: &str) -> Error {
    let parsed = serde_json::from_str::<serde_json::Value>(body).ok();
    let code = parsed
        .as_ref()
        .and_then(|v| v.pointer("/error/code"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let message = parsed
        .as_ref()
        .and_then(|v| v.pointer("/error/message"))
        .and_then(|v| v.as_str())
        .unwrap_or(body)
        .to_string();

    match (status, code.as_str()) {
        (401, _) => Error::TokenInvalid,
        (429, _) => Error::RateLimited { retry_after_ms: 10_000 },
        (_, "nameAlreadyExists") => Error::Conflict(message),
        (403, _) => Error::PermissionDenied(message),
        (404, _) => Error::NotFound(message),
        (409, _) | (412, _) => Error::Conflict(format!("conflito de versão ou nome ({code}): {message}")),
        (416, _) => Error::Internal(format!("intervalo de bytes inválido ou fora do arquivo: {message}")),
        (507, _) => Error::provider("onedrive", "cota de armazenamento esgotada", Some(status)),
        (s, _) if s >= 500 => Error::provider("onedrive", message, Some(status)),
        _ => Error::provider("onedrive", format!("{code}: {message}"), Some(status)),
    }
}

/// Percent-encoding de segmento de path para endereçamento `/{nome}:/` da
/// Graph: tudo fora do conjunto não-reservado RFC 3986 vira %XX.
pub fn encode_path_segment(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for byte in name.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => out.push(byte as char),
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

pub struct OneDriveProvider {
    session: Arc<Session>,
    http: reqwest::Client,
    graph_base: String,
    root_cache: tokio::sync::OnceCell<String>,
}

impl OneDriveProvider {
    pub fn new(session: Arc<Session>) -> Self {
        Self::with_base(session, endpoints::GRAPH_BASE)
    }

    /// Construtor com endpoint explícito — usado pelos testes contra
    /// servidores mock locais e por nenhum outro código.
    pub fn with_base(session: Arc<Session>, graph_base: impl Into<String>) -> Self {
        Self {
            session,
            http: reqwest::Client::builder()
                .user_agent(concat!("CloudDrivePro/", env!("CARGO_PKG_VERSION")))
                .build()
                .expect("cliente HTTP deve construir"),
            graph_base: graph_base.into(),
            root_cache: tokio::sync::OnceCell::new(),
        }
    }

    /// Envia uma requisição autenticada. Em 401, força refresh do token e
    /// tenta UMA vez mais — loop impossível porque a segunda falha propaga.
    async fn authed_response(
        &self,
        method: &Method,
        url: &str,
        configure: &(dyn Fn(RequestBuilder) -> RequestBuilder + Send + Sync),
    ) -> Result<reqwest::Response> {
        let token = self.session.access_token().await?;
        let resp = configure(self.http.request(method.clone(), url).bearer_auth(&token))
            .send()
            .await
            .map_err(|e| Error::classify_network(e.to_string()))?;
        if resp.status() == StatusCode::UNAUTHORIZED {
            tracing::info!("token rejeitado pela Graph (401) — forçando renovação");
            let renewed = self.session.force_refresh().await?;
            return configure(self.http.request(method.clone(), url).bearer_auth(&renewed))
                .send()
                .await
                .map_err(|e| Error::classify_network(e.to_string()));
        }
        Ok(resp)
    }

    async fn classify_response(&self, resp: reqwest::Response) -> Error {
        let status = resp.status().as_u16();
        let body = resp.text().await.unwrap_or_default();
        classify_http_error(status, &body)
    }

    /// Ciclo completo de uma operação JSON idempotente, com retentativa de
    /// erros transitórios e classificação unificada.
    async fn request_json<T, F>(&self, method: Method, url: &str, configure: F) -> Result<T>
    where
        T: serde::de::DeserializeOwned,
        F: Fn(RequestBuilder) -> RequestBuilder + Send + Sync,
    {
        with_retry(RetryPolicy::default(), tokio::time::sleep, || async {
            let resp = self.authed_response(&method, url, &configure).await?;
            if resp.status().is_success() {
                return resp
                    .json::<T>()
                    .await
                    .map_err(|e| Error::provider("onedrive", format!("resposta JSON inválida: {e}"), None));
            }
            Err(self.classify_response(resp).await)
        })
        .await
    }

    /// Endereço de API de um item: IDs simples endereçam o drive do próprio
    /// usuário (`/me/drive`); IDs compostos `drive!item` endereçam itens
    /// remotos — pastas compartilhadas de outras contas — pelo endpoint
    /// `/drives/{drive}` (mesmo token delegado, o acesso vem do
    /// compartilhamento). É o que torna o atalho compartilhado navegável.
    fn item_url(&self, id: &str) -> String {
        match id.split_once(models::REMOTE_ID_SEP) {
            Some((drive, item)) => format!("{}/drives/{}/items/{}", self.graph_base, drive, item),
            None => format!("{}/me/drive/items/{}", self.graph_base, id),
        }
    }

    /// Drive remoto de um id composto, se houver.
    fn remote_drive_of(id: &str) -> Option<&str> {
        id.split_once(models::REMOTE_ID_SEP).map(|(d, _)| d)
    }

    /// Propaga o contexto de drive remoto para entradas devolvidas pela API:
    /// um item dentro de pasta compartilhada é nativamente remoto, mas a
    /// Graph o devolve com id cru — sem o marcador, endereçamentos futuros
    /// cairiam no `/me/drive` errado. Entradas que já são atalhos remotos
    /// (compostas por natureza própria) não são reembrulhadas.
    fn contextualize(entry: &mut FileEntry, drive: &str) {
        if !entry.id.contains(models::REMOTE_ID_SEP) {
            entry.id = format!("{drive}{}{}", models::REMOTE_ID_SEP, entry.id);
        }
    }

    /// URL de endereçamento por caminho dentro de uma pasta: `/items/{pai}:/{nome}:/...`.
    fn child_path_url(&self, parent: &FileId, name: &str, suffix: &str) -> String {
        format!(
            "{}:/{}:/{}",
            self.item_url(parent),
            encode_path_segment(name),
            suffix
        )
    }

    /// Envia um fragmento da upload session com retentativa dos mesmos bytes.
    async fn upload_fragment(
        &self,
        upload_url: &str,
        offset: u64,
        bytes: bytes::Bytes,
        total: u64,
        is_final: bool,
    ) -> Result<Option<models::DriveItem>> {
        let len = bytes.len() as u64;
        // A Graph exige o total em todos os fragmentos; arquivo vazio não usa
        // sessão (vai pelo caminho simples), então total > 0 aqui sempre.
        let content_range = format!("bytes {}-{}/{}", offset, offset + len - 1, total);

        with_retry(RetryPolicy::default(), tokio::time::sleep, || {
            let bytes = bytes.clone();
            let content_range = content_range.clone();
            async move {
                let resp = self
                    .http
                    .put(upload_url)
                    .header(reqwest::header::CONTENT_LENGTH, len.to_string())
                    .header("Content-Range", &content_range)
                    .body(bytes)
                    .send()
                    .await
                    .map_err(|e| Error::classify_network(e.to_string()))?;

                let status = resp.status().as_u16();
                // 202 Accepted: fragmento recebido, sessão aguarda mais.
                if status == 202 && !is_final {
                    return Ok(None);
                }
                if status == 200 || status == 201 {
                    let item: models::DriveItem = resp
                        .json()
                        .await
                        .map_err(|e| Error::provider("onedrive", format!("resposta final de upload inválida: {e}"), None))?;
                    return Ok(Some(item));
                }
                if status == 202 && is_final {
                    return Err(Error::provider(
                        "onedrive",
                        "servidor confirmou fragmentos mas não finalizou o arquivo — faltam bytes",
                        None,
                    ));
                }
                let body = resp.text().await.unwrap_or_default();
                Err(classify_http_error(status, &body))
            }
        })
        .await
    }

    /// Upload simples (PUT content) para arquivos de até SIMPLE_UPLOAD_LIMIT.
    async fn simple_upload(
        &self,
        parent: Option<&FileId>,
        existing_id: Option<&FileId>,
        name: &str,
        bytes: bytes::Bytes,
        if_match: Option<&str>,
    ) -> Result<FileEntry> {
        let url = match existing_id {
            Some(id) => format!("{}/content", self.item_url(id)),
            None => self.child_path_url(parent.expect("criação exige pai"), name, "content"),
        };
        let if_match = if_match.map(|s| s.to_string());
        let item: models::DriveItem = self
            .request_json(Method::PUT, &url, move |r| {
                let r = r.body(bytes.clone());
                match &if_match {
                    Some(tag) => r.header(reqwest::header::IF_MATCH, tag),
                    None => r,
                }
            })
            .await?;
        let mut entry = item.into_entry();
        let context = existing_id.and_then(|i| Self::remote_drive_of(i)).or_else(|| parent.and_then(|p| Self::remote_drive_of(p)));
        if let Some(drive) = context {
            Self::contextualize(&mut entry, drive);
        }
        Ok(entry)
    }

    /// Aguarda a conclusão da cópia assíncrona consultando o monitor.
    async fn wait_copy(&self, monitor_url: &str, dest_drive: Option<String>) -> Result<FileEntry> {
        let deadline = std::time::Instant::now() + COPY_TIMEOUT;
        let mut interval = std::time::Duration::from_millis(400);
        // Cliente sem seguimento de redirects: a conclusão da cópia é sinalizada
        // por 303 — se o cliente o seguir automaticamente, o sinal se perde e a
        // espera nunca termina (descoberto pelo apitest contra a nuvem real).
        let probe = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|e| Error::Internal(e.to_string()))?;
        loop {
            if std::time::Instant::now() > deadline {
                return Err(Error::provider(
                    "onedrive",
                    "a cópia server-side continua em andamento no servidor; o arquivo aparecerá no destino em instantes",
                    None,
                ));
            }
            // O monitor é pré-autenticado: não leva bearer (documentação Graph).
            // Falhas transitórias de rede não abortam a espera — a cópia em si
            // continua no servidor independente do nosso polling.
            let resp = match probe.get(monitor_url).send().await {
                Ok(r) => r,
                Err(e) => {
                    tracing::warn!(error = %e, "falha transitória consultando monitor de cópia");
                    tokio::time::sleep(interval).await;
                    interval = (interval * 2).min(std::time::Duration::from_secs(4));
                    continue;
                }
            };
            let status = resp.status();
            if status == StatusCode::SEE_OTHER || status == StatusCode::FOUND {
                if let Some(location) = resp.headers().get(reqwest::header::LOCATION).and_then(|v| v.to_str().ok()) {
                    let url = location.to_string();
                    let item: models::DriveItem = self.request_json(Method::GET, &url, |r| r).await?;
                    let mut entry = item.into_entry();
                if let Some(drive) = &dest_drive {
                    Self::contextualize(&mut entry, drive);
                }
                return Ok(entry);
                }
            }
            if status.is_success() {
                if let Ok(monitor) = resp.json::<models::CopyMonitor>().await {
                    // Caminho real das contas pessoais: completed + resourceId.
                    if monitor.status.as_deref() == Some("completed") {
                        if let Some(resource_id) = monitor.resource_id {
                            // A cópia terminou no drive de destino — se era
                            // remoto, o resourceId precisa do contexto dele.
                            let resource_ref = match &dest_drive {
                                Some(drive) => format!("{drive}{}{}", models::REMOTE_ID_SEP, resource_id),
                                None => resource_id,
                            };
                            let url = self.item_url(&resource_ref);
                            let item: models::DriveItem = self.request_json(Method::GET, &url, |r| {
                                r.query(&[("$select", endpoints::ITEM_FIELDS)])
                            })
                            .await?;
                            let mut entry = item.into_entry();
                if let Some(drive) = &dest_drive {
                    Self::contextualize(&mut entry, drive);
                }
                return Ok(entry);
                        }
                        if let Some(location) = monitor.resource_location {
                            let item: models::DriveItem = self.request_json(Method::GET, &location, |r| r).await?;
                            let mut entry = item.into_entry();
                if let Some(drive) = &dest_drive {
                    Self::contextualize(&mut entry, drive);
                }
                return Ok(entry);
                        }
                    }
                    if let Some(location) = monitor.resource_location {
                        let item: models::DriveItem = self.request_json(Method::GET, &location, |r| r).await?;
                        let mut entry = item.into_entry();
                if let Some(drive) = &dest_drive {
                    Self::contextualize(&mut entry, drive);
                }
                return Ok(entry);
                    }
                    if monitor.status.as_deref() == Some("failed") {
                        return Err(Error::provider("onedrive", "cópia server-side falhou no servidor", None));
                    }
                }
            }
            tokio::time::sleep(interval).await;
            interval = (interval * 2).min(std::time::Duration::from_secs(4));
        }
    }
}

#[async_trait]
impl StorageProvider for OneDriveProvider {
    fn kind(&self) -> ProviderKind {
        ProviderKind::OneDrive
    }

    fn capabilities(&self) -> ProviderCapabilities {
        ProviderCapabilities {
            range_read: true,
            server_side_copy: true,
            resumable_upload: true,
            max_file_size: Some(MAX_FILE_SIZE),
            shared_drives: false, // bibliotecas SharePoint corporativas: fase futura
            upload_chunk_size: UPLOAD_FRAGMENT_SIZE,
        }
    }

    async fn list_files(&self, parent: &FileId, page: Option<PageToken>) -> Result<ListPage> {
        // A paginação da Graph é um link opaco completo: o próprio nextLink
        // é o token — usar qualquer outra coisa quebraria o contrato.
        let url = match &page {
            Some(next_link) => next_link.clone(),
            None => format!("{}/children", self.item_url(parent)),
        };
        let select = endpoints::ITEM_FIELDS;
        let configure = move |r: RequestBuilder| {
            if page.is_some() {
                r
            } else {
                r.query(&[("$top", PAGE_SIZE.to_string()), ("$select", select.to_string())])
            }
        };
        let list: models::ItemList = self.request_json(Method::GET, &url, configure).await?;
        let mut entries: Vec<FileEntry> = list.value.unwrap_or_default().into_iter().map(|i| i.into_entry()).collect();
        if let Some(drive) = Self::remote_drive_of(parent) {
            for entry in &mut entries {
                Self::contextualize(entry, drive);
            }
        }
        Ok(ListPage {
            entries,
            next_page: list.next_link,
        })
    }

    async fn get_metadata(&self, id: &FileId) -> Result<FileEntry> {
        let url = self.item_url(id);
        let select = endpoints::ITEM_FIELDS;
        let item: models::DriveItem = self
            .request_json(Method::GET, &url, move |r| r.query(&[("$select", select)]))
            .await?;
        let mut entry = item.into_entry();
        if let Some(drive) = Self::remote_drive_of(id) {
            Self::contextualize(&mut entry, drive);
        }
        Ok(entry)
    }

    async fn root_id(&self) -> Result<FileId> {
        self.root_cache
            .get_or_try_init(|| async {
                let url = format!("{}/me/drive/root", self.graph_base);
                let item: models::DriveItem = self.request_json(Method::GET, &url, |r| r.query(&[("$select", "id")])).await?;
                Ok::<String, Error>(item.id)
            })
            .await
            .cloned()
    }

    async fn read_file(&self, id: &FileId, range: Option<ByteRange>) -> Result<ByteStream> {
        let url = format!("{}/content", self.item_url(id));
        // A Graph responde 302 para uma URL pré-assinada de download; o reqwest
        // segue o redirect automaticamente, preserva Range e remove o bearer
        // ao trocar de host — comportamento correto para URLs pré-assinadas.
        let resp = with_retry(RetryPolicy::default(), tokio::time::sleep, || async {
            let resp = self
                .authed_response(&Method::GET, &url, &|r| match range {
                    Some(rg) => r.header(reqwest::header::RANGE, rg.to_header_value()),
                    None => r,
                })
                .await?;
            if resp.status().is_success() {
                Ok(resp)
            } else {
                Err(self.classify_response(resp).await)
            }
        })
        .await?;

        let stream = resp
            .bytes_stream()
            .map(|item| item.map_err(|e| Error::Network(format!("falha durante download: {e}"))));
        Ok(Box::pin(stream))
    }

    async fn write_file(
        &self,
        parent: Option<&FileId>,
        existing_id: Option<&FileId>,
        name: &str,
        content: ByteStream,
        options: WriteOptions,
    ) -> Result<FileEntry> {
        if existing_id.is_none() && parent.is_none() {
            return Err(Error::Internal("criação de arquivo exige pasta de destino".into()));
        }

        // Materializamos quando o tamanho é desconhecido OU quando o arquivo é
        // pequeno e vai pelo caminho simples — os dois precisam dos bytes.
        let needs_buffer = options.size_hint.is_none_or(|n| n <= SIMPLE_UPLOAD_LIMIT);
        let (stream, total, buffered): (ByteStream, u64, Option<bytes::Bytes>) = if needs_buffer {
            let bytes = collect_capped(content, UNKNOWN_SIZE_BUFFER_CAP).await?;
            let total = bytes.len() as u64;
            (Box::pin(futures::stream::empty()), total, Some(bytes))
        } else {
            let total = options.size_hint.expect("verificado acima");
            (content, total, None)
        };

        // Upload simples para arquivos pequenos — menos requisições, If-Match nativo.
        if total <= SIMPLE_UPLOAD_LIMIT {
            let bytes = buffered.expect("caminho simples sempre materializa");
            return self
                .simple_upload(parent, existing_id, name, bytes, options.if_match_version.as_deref())
                .await;
        }

        // Escrita condicional em sessão: a API não aceita If-Match em upload
        // session — pré-verificação com janela de corrida documentada (ADR-013).
        if let (Some(id), Some(expected)) = (existing_id, &options.if_match_version) {
            let meta = self.get_metadata(id).await?;
            if meta.version.as_deref() != Some(expected.as_str()) {
                return Err(Error::Conflict(format!(
                    "arquivo alterado em outro dispositivo (versão atual {:?}, esperada {expected})",
                    meta.version
                )));
            }
        }

        // Upload session para arquivos grandes.
        let (session_url, conflict) = match existing_id {
            Some(id) => (
                format!("{}/createUploadSession", self.item_url(id)),
                "replace",
            ),
            None => (
                self.child_path_url(parent.expect("criação exige pai"), name, "createUploadSession"),
                "fail", // criação nunca sobrescreve um arquivo diferente de mesmo nome
            ),
        };
        let body = models::CreateUploadSessionBody {
            item: models::UploadSessionItem {
                conflict_behavior: conflict,
            },
        };
        let upload_session: models::UploadSession = self
            .request_json(Method::POST, &session_url, move |r| r.json(&body))
            .await?;

        // Se o arquivo era grande mas veio sem size_hint, buffered tem o conteúdo.
        let stream: ByteStream = match buffered {
            Some(bytes) => Box::pin(futures::stream::once(async move { Ok(bytes) })),
            None => stream,
        };

        let upload_url = upload_session.upload_url;
        let final_item = Arc::new(tokio::sync::Mutex::new(None::<models::DriveItem>));
        let captured = final_item.clone();
        for_each_chunk(stream, total, UPLOAD_FRAGMENT_SIZE, |offset, bytes, is_final| {
            let captured = captured.clone();
            let upload_url = upload_url.clone();
            async move {
                if let Some(item) = self.upload_fragment(&upload_url, offset, bytes, total, is_final).await? {
                    *captured.lock().await = Some(item);
                }
                Ok(())
            }
        })
        .await?;

        let item = final_item
            .lock()
            .await
            .take()
            .ok_or_else(|| Error::provider("onedrive", "upload concluído sem resposta final do servidor", None))?;
        let mut entry = item.into_entry();
        let context = existing_id.and_then(|i| Self::remote_drive_of(i)).or_else(|| parent.and_then(|p| Self::remote_drive_of(p)));
        if let Some(drive) = context {
            Self::contextualize(&mut entry, drive);
        }
        Ok(entry)
    }

    async fn create_folder(&self, parent: &FileId, name: &str) -> Result<FileEntry> {
        let url = format!("{}/children", self.item_url(parent));
        let body = models::CreateFolderBody {
            name,
            folder: serde_json::json!({}),
            conflict_behavior: "fail",
        };
        let item: models::DriveItem = self.request_json(Method::POST, &url, move |r| r.json(&body)).await?;
        let mut entry = item.into_entry();
        if let Some(drive) = Self::remote_drive_of(parent) {
            Self::contextualize(&mut entry, drive);
        }
        Ok(entry)
    }

    async fn rename(&self, id: &FileId, new_name: &str) -> Result<FileEntry> {
        let url = self.item_url(id);
        let body = models::RenameBody { name: new_name };
        let select = endpoints::ITEM_FIELDS;
        let item: models::DriveItem = self
            .request_json(Method::PATCH, &url, move |r| r.query(&[("$select", select)]).json(&body))
            .await?;
        let mut entry = item.into_entry();
        if let Some(drive) = Self::remote_drive_of(id) {
            Self::contextualize(&mut entry, drive);
        }
        Ok(entry)
    }

    async fn move_file(&self, id: &FileId, new_parent: &FileId) -> Result<FileEntry> {
        let url = self.item_url(id);
        let body = models::MoveBody {
            parent_reference: models::ParentRef::for_target(new_parent),
        };
        let select = endpoints::ITEM_FIELDS;
        let item: models::DriveItem = self
            .request_json(Method::PATCH, &url, move |r| r.query(&[("$select", select)]).json(&body))
            .await?;
        let mut entry = item.into_entry();
        if let Some(drive) = Self::remote_drive_of(new_parent) {
            Self::contextualize(&mut entry, drive);
        }
        Ok(entry)
    }

    async fn copy_file(&self, id: &FileId, new_parent: &FileId, new_name: &str) -> Result<FileEntry> {
        let url = format!("{}/copy", self.item_url(id));
        let body = models::CopyBody {
            parent_reference: models::ParentRef::for_target(new_parent),
            name: new_name,
        };
        // A cópia é um trabalho assíncrono: 202 + Location do monitor.
        // Sem retentativa do POST em si — reenviar criaria cópias duplicadas.
        let resp = self
            .authed_response(&Method::POST, &url, &move |r: RequestBuilder| r.json(&body))
            .await?;
        let status = resp.status();
        if status == StatusCode::ACCEPTED {
            let monitor = resp
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .ok_or_else(|| Error::provider("onedrive", "cópia aceita sem URL de monitoramento", None))?
                .to_string();
            return self.wait_copy(&monitor, Self::remote_drive_of(new_parent).map(str::to_string)).await;
        }
        if status.is_success() {
            // Algumas contas/versões respondem síncrono — aceitar com gratidão.
            let item: models::DriveItem = resp
                .json()
                .await
                .map_err(|e| Error::provider("onedrive", format!("resposta de cópia inválida: {e}"), None))?;
            let mut entry = item.into_entry();
            if let Some(drive) = Self::remote_drive_of(new_parent) {
                Self::contextualize(&mut entry, drive);
            }
            return Ok(entry);
        }
        Err(self.classify_response(resp).await)
    }

    async fn delete(&self, id: &FileId) -> Result<()> {
        // A Graph move para a lixeira nativamente (recuperável no OneDrive).
        let url = self.item_url(id);
        with_retry(RetryPolicy::default(), tokio::time::sleep, || async {
            let resp = self.authed_response(&Method::DELETE, &url, &|r| r).await?;
            if resp.status().is_success() {
                Ok(())
            } else {
                Err(self.classify_response(resp).await)
            }
        })
        .await
    }

    async fn get_quota(&self) -> Result<Quota> {
        let url = format!("{}/me/drive", self.graph_base);
        let drive: models::Drive = self
            .request_json(Method::GET, &url, |r| r.query(&[("$select", "quota")]))
            .await?;
        let quota = drive.quota;
        Ok(Quota {
            total_bytes: quota.as_ref().and_then(|q| q.total),
            used_bytes: quota.as_ref().and_then(|q| q.used),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clouddrive_auth::{MemoryTokenStore, OAuthProviderConfig, TokenSet, TokenStore};
    use futures::stream;
    use wiremock::matchers::{body_partial_json, header, method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    async fn test_session(server: &MockServer) -> Arc<Session> {
        let store: Arc<dyn TokenStore> = Arc::new(MemoryTokenStore::new());
        let valid = TokenSet {
            access_token: "token-teste".into(),
            refresh_token: Some("refresh".into()),
            expires_at: Some(chrono::Utc::now() + chrono::Duration::hours(1)),
            scopes: vec![],
            token_type: "Bearer".into(),
        };
        store.save("acct", &valid).await.unwrap();
        let mut config = OAuthProviderConfig::microsoft("x");
        config.token_url = format!("{}/token", server.uri());
        Arc::new(Session::new(config, "acct", store))
    }

    fn provider(session: Arc<Session>, server: &MockServer) -> OneDriveProvider {
        OneDriveProvider::with_base(session, server.uri())
    }

    fn item_json(id: &str, name: &str) -> serde_json::Value {
        serde_json::json!({
            "id": id, "name": name, "size": 100, "eTag": "etag1",
            "lastModifiedDateTime": "2024-06-01T12:00:00Z",
            "parentReference": { "id": "root-id" },
            "file": { "mimeType": "text/plain", "hashes": { "sha256Hash": "abc" } }
        })
    }

    #[tokio::test]
    async fn listagem_pagina_por_next_link() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/me/drive/items/root-id/children"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "value": [item_json("i1", "a.txt"), { "id": "pasta1", "name": "Pasta", "folder": { "childCount": 2 } }],
                "@odata.nextLink": format!("{}/proxima-pagina", server.uri())
            })))
            .mount(&server)
            .await;

        let session = test_session(&server).await;
        let page = provider(session, &server).list_files(&"root-id".into(), None).await.unwrap();
        assert_eq!(page.entries.len(), 2);
        assert!(page.entries[1].is_dir());
        assert!(page.next_page.as_ref().unwrap().contains("/proxima-pagina"));
    }

    #[tokio::test]
    async fn segunda_pagina_busca_a_url_opaca() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/proxima-pagina"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "value": [item_json("i2", "b.txt")]
            })))
            .expect(1)
            .mount(&server)
            .await;

        let session = test_session(&server).await;
        let token = format!("{}/proxima-pagina", server.uri());
        let page = provider(session, &server).list_files(&"root-id".into(), Some(token)).await.unwrap();
        assert_eq!(page.entries.len(), 1);
        assert_eq!(page.entries[0].name, "b.txt");
        assert!(page.next_page.is_none());
    }

    #[tokio::test]
    async fn root_id_e_cacheado() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/me/drive/root"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({ "id": "root-uuid" })))
            .expect(1) // uma única chamada mesmo com dois usos — cache funciona
            .mount(&server)
            .await;

        let session = test_session(&server).await;
        let p = provider(session, &server);
        assert_eq!(p.root_id().await.unwrap(), "root-uuid");
        assert_eq!(p.root_id().await.unwrap(), "root-uuid");
    }

    #[tokio::test]
    async fn download_segue_redirect_preservando_range() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/me/drive/items/arq/content"))
            .and(header("range", "bytes=0-9"))
            .respond_with(ResponseTemplate::new(302).insert_header("location", format!("{}/download-real", server.uri())))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/download-real"))
            .respond_with(ResponseTemplate::new(206).set_body_bytes(vec![3u8; 10]))
            .expect(1)
            .mount(&server)
            .await;

        let session = test_session(&server).await;
        let mut stream = provider(session, &server)
            .read_file(&"arq".into(), Some(ByteRange::new(0, 10)))
            .await
            .unwrap();
        let mut data = Vec::new();
        while let Some(chunk) = stream.next().await {
            data.extend_from_slice(&chunk.unwrap());
        }
        assert_eq!(data.len(), 10);
    }

    #[tokio::test]
    async fn upload_pequeno_usa_put_simples() {
        let server = MockServer::start().await;
        // Nome com espaço verifica o percent-encoding do path endereçado.
        // (caracteres acentuados são cobertos no teste unitário do encoder —
        // aqui evitamos ambiguidades de normalização de URL do mock).
        Mock::given(method("PUT"))
            .and(path("/me/drive/items/pai1:/relatorio%20final.txt:/content"))
            .respond_with(ResponseTemplate::new(200).set_body_json(item_json("novo1", "relatorio final.txt")))
            .expect(1)
            .mount(&server)
            .await;

        let session = test_session(&server).await;
        let content: ByteStream = Box::pin(stream::iter(vec![Ok(bytes::Bytes::from_static(b"dados"))]));
        let entry = provider(session, &server)
            .write_file(
                Some(&"pai1".into()),
                None,
                "relatorio final.txt",
                content,
                WriteOptions { size_hint: Some(5), ..Default::default() },
            )
            .await
            .unwrap();
        assert_eq!(entry.id, "novo1");
    }

    #[tokio::test]
    async fn upload_grande_usa_sessao_com_fragmentos() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/me/drive/items/pai1:/big.bin:/createUploadSession"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "uploadUrl": format!("{}/upload-session-1", server.uri())
            })))
            .expect(1)
            .mount(&server)
            .await;

        let total = UPLOAD_FRAGMENT_SIZE + 100;
        // Fragmento intermediário → 202; final → 201 com o item.
        Mock::given(method("PUT"))
            .and(path("/upload-session-1"))
            .and(header("content-range", format!("bytes 0-{}/{}", UPLOAD_FRAGMENT_SIZE - 1, total)))
            .respond_with(ResponseTemplate::new(202).set_body_json(serde_json::json!({
                "nextExpectedRanges": [format!("{}-", UPLOAD_FRAGMENT_SIZE)]
            })))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("PUT"))
            .and(path("/upload-session-1"))
            .and(header(
                "content-range",
                format!("bytes {}-{}/{}", UPLOAD_FRAGMENT_SIZE, total - 1, total),
            ))
            .respond_with(ResponseTemplate::new(201).set_body_json(item_json("big1", "big.bin")))
            .expect(1)
            .mount(&server)
            .await;

        let session = test_session(&server).await;
        let big = vec![0u8; total as usize];
        let content: ByteStream = Box::pin(stream::iter(vec![Ok(bytes::Bytes::from(big))]));
        let entry = provider(session, &server)
            .write_file(
                Some(&"pai1".into()),
                None,
                "big.bin",
                content,
                WriteOptions { size_hint: Some(total), ..Default::default() },
            )
            .await
            .unwrap();
        assert_eq!(entry.id, "big1");
    }

    #[tokio::test]
    async fn escrita_condicional_simples_envia_if_match() {
        let server = MockServer::start().await;
        Mock::given(method("PUT"))
            .and(path("/me/drive/items/arq/content"))
            .and(header("if-match", "etag-esperada"))
            .respond_with(ResponseTemplate::new(200).set_body_json(item_json("arq", "a.txt")))
            .expect(1)
            .mount(&server)
            .await;

        let session = test_session(&server).await;
        let content: ByteStream = Box::pin(stream::iter(vec![Ok(bytes::Bytes::from_static(b"xy"))]));
        provider(session, &server)
            .write_file(
                None,
                Some(&"arq".into()),
                "a.txt",
                content,
                WriteOptions {
                    size_hint: Some(2),
                    if_match_version: Some("etag-esperada".into()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn renomear_mover_e_apagar() {
        let server = MockServer::start().await;
        Mock::given(method("PATCH"))
            .and(path("/me/drive/items/arq"))
            .and(body_partial_json(serde_json::json!({ "name": "renomeado.txt" })))
            .respond_with(ResponseTemplate::new(200).set_body_json(item_json("arq", "renomeado.txt")))
            .mount(&server)
            .await;
        Mock::given(method("DELETE"))
            .and(path("/me/drive/items/lixo"))
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&server)
            .await;

        let session = test_session(&server).await;
        let p = provider(session, &server);
        let entry = p.rename(&"arq".into(), "renomeado.txt").await.unwrap();
        assert_eq!(entry.name, "renomeado.txt");
        p.delete(&"lixo".into()).await.unwrap();
    }

    #[tokio::test]
    async fn copia_assincrona_completa_via_monitor() {
        use std::sync::atomic::{AtomicU32, Ordering};
        use std::sync::Arc as StdArc;

        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/me/drive/items/orig/copy"))
            .respond_with(
                ResponseTemplate::new(202).insert_header("location", format!("{}/monitor-copy", server.uri())),
            )
            .expect(1)
            .mount(&server)
            .await;

        // Monitor: primeiro inProgress, depois completed com resourceLocation
        // absoluta — a URL real do item no próprio servidor de teste.
        struct MonitorJob(StdArc<AtomicU32>, String);
        impl wiremock::Respond for MonitorJob {
            fn respond(&self, _req: &wiremock::Request) -> ResponseTemplate {
                let n = self.0.fetch_add(1, Ordering::SeqCst);
                if n == 0 {
                    ResponseTemplate::new(202).set_body_json(serde_json::json!({ "status": "inProgress" }))
                } else {
                    ResponseTemplate::new(200).set_body_json(serde_json::json!({
                        "status": "completed",
                        "resourceLocation": self.1
                    }))
                }
            }
        }
        let counter = StdArc::new(AtomicU32::new(0));
        let item_url = format!("{}/me/drive/items/copia1", server.uri());
        Mock::given(method("GET"))
            .and(path("/monitor-copy"))
            .respond_with(MonitorJob(counter.clone(), item_url))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/me/drive/items/copia1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(item_json("copia1", "copia.txt")))
            .expect(1)
            .mount(&server)
            .await;

        let session = test_session(&server).await;
        let entry = provider(session, &server)
            .copy_file(&"orig".into(), &"dest".into(), "copia.txt")
            .await
            .unwrap();
        assert_eq!(entry.id, "copia1");
        assert!(counter.load(Ordering::SeqCst) >= 2, "monitor consultado até concluir");
    }

    #[tokio::test]
    async fn quota_mapeada_do_drive() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/me/drive"))
            .and(query_param("$select", "quota"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "quota": { "total": 1099511627776u64, "used": 510000000000u64 }
            })))
            .mount(&server)
            .await;

        let session = test_session(&server).await;
        let quota = provider(session, &server).get_quota().await.unwrap();
        assert_eq!(quota.total_bytes, Some(1099511627776));
    }

    #[tokio::test]
    async fn encode_path_segment_protege_caracteres() {
        assert_eq!(encode_path_segment("simples.txt"), "simples.txt");
        assert_eq!(encode_path_segment("com espaço.txt"), "com%20espa%C3%A7o.txt");
        assert_eq!(encode_path_segment("a/b#c?d"), "a%2Fb%23c%3Fd");
    }

    #[test]
    fn fragmento_e_multiplo_de_320kib() {
        assert_eq!(UPLOAD_FRAGMENT_SIZE % (320 * 1024), 0);
    }
    #[tokio::test]
    async fn listagem_de_pasta_remota_endereca_drive_da_origem() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/drives/drive-remoto/items/pasta-remota/children"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "value": [item_json("v1", "video.mp4")]
            })))
            .mount(&server)
            .await;

        let session = test_session(&server).await;
        let p = provider(session, &server);
        let page = p
            .list_files(&"drive-remoto|pasta-remota".to_string(), None)
            .await
            .unwrap();
        assert_eq!(page.entries.len(), 1);
        assert_eq!(page.entries[0].name, "video.mp4");
    }

    #[tokio::test]
    async fn copia_para_pasta_remota_informa_drive_no_corpo() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/me/drive/items/origem/copy"))
            .and(body_partial_json(serde_json::json!({
                "parentReference": { "id": "pasta-remota", "driveId": "drive-remoto" }
            })))
            .respond_with(ResponseTemplate::new(202).insert_header("Location", format!("{}/monitor", server.uri())))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/monitor"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "status": "completed", "resourceId": "copia-final"
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/drives/drive-remoto/items/copia-final"))
            .respond_with(ResponseTemplate::new(200).set_body_json(item_json("copia-final", "copia.txt")))
            .mount(&server)
            .await;

        let session = test_session(&server).await;
        let p = provider(session, &server);
        let entry = p
            .copy_file(&"origem".to_string(), &"drive-remoto|pasta-remota".to_string(), "copia.txt")
            .await
            .unwrap();
        // O id devolvido carrega o contexto do drive remoto de destino.
        assert_eq!(entry.id, "drive-remoto|copia-final");
        assert_eq!(entry.name, "copia.txt");
    }
}

