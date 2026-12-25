//! clouddrive-provider-gdrive — integração real com a Google Drive API v3.
//!
//! ## Implementação (Fase 2)
//!
//! Todas as operações de `StorageProvider` contra a API real:
//! - listagem paginada com `pageToken` e campos mínimos (seção 17);
//! - download com HTTP Range (essencial para leitura sob demanda — seção 7);
//! - upload exclusivamente por sessão resumível em partes de 8 MiB, com
//!   retentativa por parte — o mesmo caminho serve para arquivos pequenos
//!   e grandes, sem bifurcação multipart (ver ADR-013);
//! - `delete` move para a lixeira (reversível — proteção contra exclusão
//!   acidental, seção 18) em vez de apagar definitivamente;
//! - 401 dispara refresh forçado do token e uma única nova tentativa —
//!   o único ponto de renovação continua sendo o crate `auth`.
//!
//! Limitações documentadas: arquivos nativos do Google (Docs/Sheets/Slides)
//! não têm conteúdo binário endereçável — leitura retorna `Error::Unsupported`
//! com a mensagem da própria API; `if_match_version` é verificado por
//! pré-leitura de metadados (a API não aceita escrita condicional de conteúdo),
//! com janela de corrida documentada no ADR-013 e coberta pela camada de locks.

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

/// Endpoints de produção da Drive API v3.
pub mod endpoints {
    pub const API_BASE: &str = "https://www.googleapis.com/drive/v3";
    pub const UPLOAD_BASE: &str = "https://www.googleapis.com/upload/drive/v3";
    /// Campos solicitados em todas as listagens — pedir só o necessário
    /// reduz latência e tráfego (seção 17).
    pub const FILE_FIELDS: &str =
        "id,name,mimeType,size,parents,createdTime,modifiedTime,md5Checksum,trashed,shared,version,shortcutDetails";
    pub const MIME_FOLDER: &str = "application/vnd.google-apps.folder";
    pub const MIME_SHORTCUT: &str = "application/vnd.google-apps.shortcut";
}

/// Partes de 8 MiB: múltiplo de 256 KiB como a API exige para partes
/// intermediárias, e grande o bastante para poucas requisições por GB.
pub const UPLOAD_CHUNK_SIZE: u64 = 8 * 1024 * 1024;
/// Tamanho máximo documentado de arquivo no Drive: 5 TiB.
pub const MAX_FILE_SIZE: u64 = 5 * 1024 * 1024 * 1024 * 1024;
const PAGE_SIZE: u32 = 1000;

/// Traduz uma resposta de erro HTTP da API do Google para o erro unificado.
/// Centralizado aqui para que TODAS as operações classifiquem igual
/// (seção 18: rate limit, permissão, não encontrado...).
pub fn classify_http_error(status: u16, body: &str) -> Error {
    // A API do Google devolve JSON {"error": {"message": "...", "errors": [{"reason": "..."}]}}.
    let parsed = serde_json::from_str::<serde_json::Value>(body).ok();
    let message = parsed
        .as_ref()
        .and_then(|v| v.pointer("/error/message"))
        .and_then(|v| v.as_str())
        .unwrap_or(body)
        .to_string();
    let reason = parsed
        .as_ref()
        .and_then(|v| v.pointer("/error/errors/0/reason"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();

    // Arquivos nativos do Google não têm binário: a API responde 400/403
    // orientando exportação — traduzimos para Unsupported acionável.
    let native_export = message.to_lowercase().contains("export") || reason == "fileNotDownloadable";

    match (status, reason.as_str()) {
        (401, _) => Error::TokenInvalid,
        (403, "rateLimitExceeded") | (403, "userRateLimitExceeded") | (429, _) => {
            Error::RateLimited { retry_after_ms: 5_000 }
        }
        (403, _) if native_export => Error::Unsupported(
            "arquivos nativos do Google (Docs/Sheets/Slides) não têm conteúdo binário — exportação entra em fase futura".into(),
        ),
        (403, "insufficientFilePermissions") | (403, "insufficientPermissions") => Error::PermissionDenied(message),
        (403, _) => Error::PermissionDenied(message),
        (400, _) if native_export => Error::Unsupported(
            "arquivos nativos do Google (Docs/Sheets/Slides) não têm conteúdo binário — exportação entra em fase futura".into(),
        ),
        (404, _) => Error::NotFound(message),
        (409, _) => Error::Conflict(message),
        (412, _) => Error::Conflict(format!("escrita condicional falhou (arquivo alterado em outro dispositivo): {message}")),
        (507, _) => Error::provider("google_drive", "cota de armazenamento esgotada", Some(status)),
        (s, _) if s >= 500 => Error::provider("google_drive", message, Some(status)),
        _ => Error::provider("google_drive", message, Some(status)),
    }
}

/// O provedor: um por conta conectada. Tokens vêm da `Session` — o provedor
/// nunca toca em keyring, OAuth ou refresh diretamente (separação de camadas).
pub struct GoogleDriveProvider {
    session: Arc<Session>,
    http: reqwest::Client,
    api_base: String,
    upload_base: String,
}

impl GoogleDriveProvider {
    pub fn new(session: Arc<Session>) -> Self {
        Self::with_endpoints(session, endpoints::API_BASE, endpoints::UPLOAD_BASE)
    }

    /// Construtor com endpoints explícitos — usado pelos testes contra
    /// servidores mock locais e por nenhum outro código.
    pub fn with_endpoints(session: Arc<Session>, api_base: impl Into<String>, upload_base: impl Into<String>) -> Self {
        Self {
            session,
            http: reqwest::Client::builder()
                .user_agent(concat!("CloudDrivePro/", env!("CARGO_PKG_VERSION")))
                .build()
                .expect("cliente HTTP deve construir"),
            api_base: api_base.into(),
            upload_base: upload_base.into(),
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
            tracing::info!("token rejeitado pela API (401) — forçando renovação");
            let renewed = self.session.force_refresh().await?;
            return configure(self.http.request(method.clone(), url).bearer_auth(&renewed))
                .send()
                .await
                .map_err(|e| Error::classify_network(e.to_string()));
        }
        Ok(resp)
    }

    /// Consome uma resposta de erro classificando-a no erro unificado.
    async fn classify_response(&self, resp: reqwest::Response) -> Error {
        let status = resp.status().as_u16();
        let body = resp.text().await.unwrap_or_default();
        classify_http_error(status, &body)
    }

    /// Ciclo completo de uma operação JSON idempotente, com retentativa de
    /// erros transitórios (rede, rate limit, 5xx) e classificação unificada.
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
                    .map_err(|e| Error::provider("google_drive", format!("resposta JSON inválida: {e}"), None));
            }
            Err(self.classify_response(resp).await)
        })
        .await
    }

    /// Inicia uma sessão de upload resumível e devolve a URI de sessão.
    async fn begin_upload_session(
        &self,
        existing_id: Option<&FileId>,
        metadata: Option<serde_json::Value>,
        mime_type: Option<&str>,
    ) -> Result<String> {
        let (method, url) = match existing_id {
            // files.update é PATCH — PUT nesta rota não existe na API e o
            // servidor responde 404 (descoberto pelo apitest contra a nuvem real).
            Some(id) => (
                Method::PATCH,
                format!("{}/files/{}?uploadType=resumable", self.upload_base, id),
            ),
            None => (Method::POST, format!("{}/files?uploadType=resumable", self.upload_base)),
        };
        let mime = mime_type.unwrap_or("application/octet-stream").to_string();

        with_retry(RetryPolicy::default(), tokio::time::sleep, || async {
            let metadata = metadata.clone();
            let resp = self
                .authed_response(&method, &url, &|r: RequestBuilder| {
                    let r = r.header("X-Upload-Content-Type", &mime);
                    match &metadata {
                        Some(body) => r.json(body),
                        None => r.header(reqwest::header::CONTENT_LENGTH, "0"),
                    }
                })
                .await?;
            if !resp.status().is_success() {
                return Err(self.classify_response(resp).await);
            }
            resp.headers()
                .get(reqwest::header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .map(|s| s.to_string())
                .ok_or_else(|| Error::provider("google_drive", "sessão de upload sem URI de retomada", None))
        })
        .await
    }

    /// Envia uma parte da sessão resumível com retentativa dos mesmos bytes
    /// (reenviar um intervalo já recebido é idempotente no protocolo).
    async fn upload_chunk(&self, session_uri: &str, offset: u64, bytes: bytes::Bytes, total: u64, is_final: bool) -> Result<Option<models::DriveFile>> {
        let len = bytes.len() as u64;
        let content_range = if total == 0 {
            "bytes */0".to_string()
        } else {
            format!("bytes {}-{}/{}", offset, offset + len - 1, total)
        };

        with_retry(RetryPolicy::default(), tokio::time::sleep, || {
            let bytes = bytes.clone();
            let content_range = content_range.clone();
            async move {
                let resp = self
                    .http
                    .put(session_uri)
                    .header(reqwest::header::CONTENT_LENGTH, len.to_string())
                    .header("Content-Range", &content_range)
                    .body(bytes)
                    .send()
                    .await
                    .map_err(|e| Error::classify_network(e.to_string()))?;

                let status = resp.status().as_u16();
                // 308 Resume Incomplete é o progresso esperado para partes intermediárias.
                if status == 308 && !is_final {
                    return Ok(None);
                }
                if status == 200 || status == 201 {
                    let file: models::DriveFile = resp
                        .json()
                        .await
                        .map_err(|e| Error::provider("google_drive", format!("resposta final de upload inválida: {e}"), None))?;
                    return Ok(Some(file));
                }
                if status == 404 {
                    return Err(Error::Conflict(
                        "sessão de upload expirou no servidor; o arquivo precisa ser reenviado".into(),
                    ));
                }
                let body = resp.text().await.unwrap_or_default();
                Err(classify_http_error(status, &body))
            }
        })
        .await
    }
}

#[async_trait]
impl StorageProvider for GoogleDriveProvider {
    fn kind(&self) -> ProviderKind {
        ProviderKind::GoogleDrive
    }

    fn capabilities(&self) -> ProviderCapabilities {
        ProviderCapabilities {
            range_read: true,
            server_side_copy: true,
            resumable_upload: true,
            max_file_size: Some(MAX_FILE_SIZE),
            shared_drives: false, // Shared Drives corporativos: fase futura
            upload_chunk_size: UPLOAD_CHUNK_SIZE,
        }
    }

    async fn list_files(&self, parent: &FileId, page: Option<PageToken>) -> Result<ListPage> {
        let query = format!("'{parent}' in parents and trashed = false");
        let mut params: Vec<(String, String)> = vec![
            ("q".into(), query),
            ("fields".into(), format!("nextPageToken,files({})", endpoints::FILE_FIELDS)),
            ("pageSize".into(), PAGE_SIZE.to_string()),
            ("orderBy".into(), "folder,name".into()),
        ];
        if let Some(token) = page {
            params.push(("pageToken".into(), token));
        }
        let url = format!("{}/files", self.api_base);
        let list: models::FileList = self
            .request_json(Method::GET, &url, |r| r.query(&params))
            .await?;
        Ok(ListPage {
            entries: list.files.unwrap_or_default().into_iter().map(|f| f.into_entry()).collect(),
            next_page: list.next_page_token,
        })
    }

    async fn get_metadata(&self, id: &FileId) -> Result<FileEntry> {
        let url = format!("{}/files/{}", self.api_base, id);
        let fields = endpoints::FILE_FIELDS;
        let file: models::DriveFile = self.request_json(Method::GET, &url, |r| r.query(&[("fields", fields)])).await?;
        Ok(file.into_entry())
    }

    async fn root_id(&self) -> Result<FileId> {
        // "root" é um alias aceito pela API em todos os endpoints — não exige
        // chamada de rede e continua opaco para as camadas superiores.
        Ok("root".into())
    }

    async fn read_file(&self, id: &FileId, range: Option<ByteRange>) -> Result<ByteStream> {
        let url = format!("{}/files/{}?alt=media", self.api_base, id);
        // Retentativa cobre apenas o estabelecimento da resposta; falhas no
        // meio do stream propagam como itens de erro para a camada superior.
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

        let stream = resp.bytes_stream().map(|item| {
            item.map_err(|e| Error::Network(format!("falha durante download: {e}")))
        });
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

        // A API exige Content-Range com o tamanho total em todas as partes.
        // Sem size_hint, materializamos com teto — documentado no módulo stream.
        let (stream, total): (ByteStream, u64) = match options.size_hint {
            Some(n) => (content, n),
            None => {
                let bytes = collect_capped(content, UNKNOWN_SIZE_BUFFER_CAP).await?;
                let total = bytes.len() as u64;
                (Box::pin(futures::stream::once(async move { Ok(bytes) })), total)
            }
        };

        // Escrita condicional por pré-verificação: a API não aceita If-Match
        // no conteúdo, então comparamos a versão antes de iniciar (a janela
        // de corrida restante é coberta pela camada de locks — ADR-013).
        if let (Some(id), Some(expected)) = (existing_id, &options.if_match_version) {
            let meta = self.get_metadata(id).await?;
            if meta.version.as_deref() != Some(expected.as_str()) {
                return Err(Error::Conflict(format!(
                    "arquivo alterado em outro dispositivo (versão atual {:?}, esperada {expected})",
                    meta.version
                )));
            }
        }

        let metadata = existing_id.is_none().then(|| {
            serde_json::json!({
                "name": name,
                "parents": [parent.expect("validado acima")],
            })
        });
        let session_uri = self
            .begin_upload_session(existing_id, metadata, options.mime_type.as_deref())
            .await?;

        let final_file = Arc::new(tokio::sync::Mutex::new(None::<models::DriveFile>));
        let captured = final_file.clone();
        for_each_chunk(stream, total, UPLOAD_CHUNK_SIZE, |offset, bytes, is_final| {
            let captured = captured.clone();
            let session_uri = session_uri.clone();
            async move {
                if let Some(file) = self.upload_chunk(&session_uri, offset, bytes, total, is_final).await? {
                    *captured.lock().await = Some(file);
                }
                Ok(())
            }
        })
        .await?;

        let file = final_file
            .lock()
            .await
            .take()
            .ok_or_else(|| Error::provider("google_drive", "upload concluído sem resposta final do servidor", None))?;
        Ok(file.into_entry())
    }

    async fn create_folder(&self, parent: &FileId, name: &str) -> Result<FileEntry> {
        let url = format!("{}/files", self.api_base);
        let body = serde_json::json!({
            "name": name,
            "mimeType": endpoints::MIME_FOLDER,
            "parents": [parent],
        });
        let fields = endpoints::FILE_FIELDS;
        let file: models::DriveFile = self
            .request_json(Method::POST, &url, |r| r.query(&[("fields", fields)]).json(&body))
            .await?;
        Ok(file.into_entry())
    }

    async fn rename(&self, id: &FileId, new_name: &str) -> Result<FileEntry> {
        let url = format!("{}/files/{}", self.api_base, id);
        let body = serde_json::json!({ "name": new_name });
        let fields = endpoints::FILE_FIELDS;
        let file: models::DriveFile = self
            .request_json(Method::PATCH, &url, |r| r.query(&[("fields", fields)]).json(&body))
            .await?;
        Ok(file.into_entry())
    }

    async fn move_file(&self, id: &FileId, new_parent: &FileId) -> Result<FileEntry> {
        // A API exige os pais atuais na remoção — leitura prévia necessária.
        let current = self.get_metadata(id).await?;
        let mut url = format!("{}/files/{}?addParents={}", self.api_base, id, new_parent);
        if let Some(old) = &current.parent_id {
            url.push_str(&format!("&removeParents={old}"));
        }
        let fields = endpoints::FILE_FIELDS;
        let file: models::DriveFile = self
            .request_json(Method::PATCH, &url, |r| {
                r.query(&[("fields", fields)])
                    .header(reqwest::header::CONTENT_LENGTH, "0")
            })
            .await?;
        Ok(file.into_entry())
    }

    async fn copy_file(&self, id: &FileId, new_parent: &FileId, new_name: &str) -> Result<FileEntry> {
        let url = format!("{}/files/{}/copy", self.api_base, id);
        let body = serde_json::json!({ "name": new_name, "parents": [new_parent] });
        let fields = endpoints::FILE_FIELDS;
        let file: models::DriveFile = self
            .request_json(Method::POST, &url, |r| r.query(&[("fields", fields)]).json(&body))
            .await?;
        Ok(file.into_entry())
    }

    async fn delete(&self, id: &FileId) -> Result<()> {
        // Lixeira, não exclusão definitiva: reversível pelo próprio Drive —
        // a proteção contra perda acidental vale mais que a higiene da lixeira.
        let url = format!("{}/files/{}", self.api_base, id);
        let body = serde_json::json!({ "trashed": true });
        let _: serde_json::Value = self.request_json(Method::PATCH, &url, |r| r.json(&body)).await?;
        Ok(())
    }

    async fn get_quota(&self) -> Result<Quota> {
        let url = format!("{}/about", self.api_base);
        let about: models::About = self
            .request_json(Method::GET, &url, |r| r.query(&[("fields", "storageQuota")]))
            .await?;
        let quota = about.storage_quota;
        Ok(Quota {
            total_bytes: quota.as_ref().and_then(|q| models::parse_u64(&q.limit)),
            used_bytes: quota.as_ref().and_then(|q| models::parse_u64(&q.usage)),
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

    /// Sessão de teste com token válido — nunca precisa renovar porque o
    /// mock aceita "token-teste" diretamente.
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
        let mut config = OAuthProviderConfig::google("x", None);
        config.token_url = format!("{}/token", server.uri());
        Arc::new(Session::new(config, "acct", store))
    }

    fn provider(session: Arc<Session>, server: &MockServer) -> GoogleDriveProvider {
        GoogleDriveProvider::with_endpoints(session, format!("{}/drive/v3", server.uri()), format!("{}/upload", server.uri()))
    }

    fn file_json(id: &str, name: &str, mime: &str) -> serde_json::Value {
        serde_json::json!({
            "id": id, "name": name, "mimeType": mime, "size": "100",
            "parents": ["root"], "modifiedTime": "2024-06-01T12:00:00.000Z", "version": "7"
        })
    }

    #[tokio::test]
    async fn listagem_paginada_mapeia_entradas_e_token() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/drive/v3/files"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "nextPageToken": "pagina2",
                "files": [
                    file_json("f1", "doc.pdf", "application/pdf"),
                    { "id": "p1", "name": "Fotos", "mimeType": "application/vnd.google-apps.folder" }
                ]
            })))
            .mount(&server)
            .await;

        let session = test_session(&server).await;
        let page = provider(session, &server).list_files(&"root".into(), None).await.unwrap();
        assert_eq!(page.entries.len(), 2);
        assert_eq!(page.next_page.as_deref(), Some("pagina2"));
        assert!(page.entries[1].is_dir());
    }

    #[tokio::test]
    async fn metadados_404_vira_not_found() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/drive/v3/files/inexistente"))
            .respond_with(ResponseTemplate::new(404).set_body_json(serde_json::json!({
                "error": { "message": "File not found", "errors": [{ "reason": "notFound" }] }
            })))
            .mount(&server)
            .await;

        let session = test_session(&server).await;
        let err = provider(session, &server).get_metadata(&"inexistente".into()).await.unwrap_err();
        assert!(matches!(err, Error::NotFound(_)));
    }

    #[tokio::test]
    async fn download_envia_range_e_entrega_bytes() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/drive/v3/files/arq1"))
            .and(header("range", "bytes=10-19"))
            .respond_with(ResponseTemplate::new(206).set_body_bytes(vec![7u8; 10]))
            .mount(&server)
            .await;

        let session = test_session(&server).await;
        let mut stream = provider(session, &server)
            .read_file(&"arq1".into(), Some(ByteRange::new(10, 10)))
            .await
            .unwrap();
        let mut data = Vec::new();
        while let Some(chunk) = stream.next().await {
            data.extend_from_slice(&chunk.unwrap());
        }
        assert_eq!(data, vec![7u8; 10]);
    }

    #[tokio::test]
    async fn upload_pequeno_fluxo_resumivel_completo() {
        let server = MockServer::start().await;
        // 1. Iniciação da sessão devolve a URI de retomada.
        Mock::given(method("POST"))
            .and(path("/upload/files"))
            .respond_with(
                ResponseTemplate::new(200).insert_header("location", format!("{}/sessao-xyz", server.uri())),
            )
            .expect(1)
            .mount(&server)
            .await;
        // 2. Parte única final devolve o recurso criado.
        Mock::given(method("PUT"))
            .and(path("/sessao-xyz"))
            .and(header("content-range", "bytes 0-4/5"))
            .respond_with(ResponseTemplate::new(200).set_body_json(file_json("novo1", "ola.txt", "text/plain")))
            .expect(1)
            .mount(&server)
            .await;

        let session = test_session(&server).await;
        let content: ByteStream = Box::pin(stream::iter(vec![Ok(bytes::Bytes::from_static(b"hello"))]));
        let entry = provider(session, &server)
            .write_file(
                Some(&"root".into()),
                None,
                "ola.txt",
                content,
                WriteOptions { size_hint: Some(5), mime_type: Some("text/plain".into()), ..Default::default() },
            )
            .await
            .unwrap();
        assert_eq!(entry.id, "novo1");
        assert_eq!(entry.name, "ola.txt");
    }

    #[tokio::test]
    async fn upload_partes_intermediarias_aceitam_308() {
        let server = MockServer::start().await;
        // files.update é PATCH — valida o método correto de início de sessão.
        Mock::given(method("PATCH"))
            .and(path("/upload/files/existente1"))
            .respond_with(
                ResponseTemplate::new(200).insert_header("location", format!("{}/sessao-big", server.uri())),
            )
            .mount(&server)
            .await;
        // Primeira parte (intermediária) → 308; segunda (final) → 200.
        Mock::given(method("PUT"))
            .and(path("/sessao-big"))
            .and(header("content-range", format!("bytes 0-{}/{}", UPLOAD_CHUNK_SIZE - 1, UPLOAD_CHUNK_SIZE + 3)))
            .respond_with(ResponseTemplate::new(308))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("PUT"))
            .and(path("/sessao-big"))
            .and(header(
                "content-range",
                format!("bytes {}-{}/{}", UPLOAD_CHUNK_SIZE, UPLOAD_CHUNK_SIZE + 2, UPLOAD_CHUNK_SIZE + 3),
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(file_json("existente1", "big.bin", "application/octet-stream")))
            .expect(1)
            .mount(&server)
            .await;

        let session = test_session(&server).await;
        let total = UPLOAD_CHUNK_SIZE + 3;
        let big = vec![0u8; total as usize];
        let content: ByteStream = Box::pin(stream::iter(vec![Ok(bytes::Bytes::from(big))]));
        let entry = provider(session, &server)
            .write_file(
                None,
                Some(&"existente1".into()),
                "big.bin",
                content,
                WriteOptions { size_hint: Some(total), ..Default::default() },
            )
            .await
            .unwrap();
        assert_eq!(entry.id, "existente1");
    }

    #[tokio::test]
    async fn escrita_condicional_aborta_em_versao_divergente() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/drive/v3/files/arq"))
            .respond_with(ResponseTemplate::new(200).set_body_json(file_json("arq", "a.txt", "text/plain")))
            .mount(&server)
            .await;

        let session = test_session(&server).await;
        let content: ByteStream = Box::pin(stream::iter(vec![Ok(bytes::Bytes::from_static(b"x"))]));
        let err = provider(session, &server)
            .write_file(
                None,
                Some(&"arq".into()),
                "a.txt",
                content,
                WriteOptions {
                    size_hint: Some(1),
                    if_match_version: Some("versao-antiga".into()),
                    ..Default::default()
                },
            )
            .await
            .unwrap_err();
        assert!(matches!(err, Error::Conflict(_)), "versão divergente deve abortar: {err:?}");
    }

    #[tokio::test]
    async fn delete_move_para_lixeira() {
        let server = MockServer::start().await;
        Mock::given(method("PATCH"))
            .and(path("/drive/v3/files/alvo"))
            .and(body_partial_json(serde_json::json!({ "trashed": true })))
            .respond_with(ResponseTemplate::new(200).set_body_json(file_json("alvo", "x", "text/plain")))
            .expect(1)
            .mount(&server)
            .await;

        let session = test_session(&server).await;
        provider(session, &server).delete(&"alvo".into()).await.unwrap();
    }

    #[tokio::test]
    async fn renomear_envia_patch_com_nome() {
        let server = MockServer::start().await;
        Mock::given(method("PATCH"))
            .and(path("/drive/v3/files/alvo"))
            .and(body_partial_json(serde_json::json!({ "name": "novo-nome.txt" })))
            .respond_with(ResponseTemplate::new(200).set_body_json(file_json("alvo", "novo-nome.txt", "text/plain")))
            .expect(1)
            .mount(&server)
            .await;

        let session = test_session(&server).await;
        let entry = provider(session, &server).rename(&"alvo".into(), "novo-nome.txt").await.unwrap();
        assert_eq!(entry.name, "novo-nome.txt");
    }

    #[tokio::test]
    async fn mover_envia_add_e_remove_parents() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/drive/v3/files/arq"))
            .respond_with(ResponseTemplate::new(200).set_body_json(file_json("arq", "a", "text/plain")))
            .mount(&server)
            .await;
        Mock::given(method("PATCH"))
            .and(path("/drive/v3/files/arq"))
            .and(query_param("addParents", "destino"))
            .and(query_param("removeParents", "root"))
            .respond_with(ResponseTemplate::new(200).set_body_json(file_json("arq", "a", "text/plain")))
            .expect(1)
            .mount(&server)
            .await;

        let session = test_session(&server).await;
        provider(session, &server).move_file(&"arq".into(), &"destino".into()).await.unwrap();
    }

    #[tokio::test]
    async fn copia_server_side() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/drive/v3/files/orig/copy"))
            .and(body_partial_json(serde_json::json!({ "name": "copia.txt", "parents": ["dest"] })))
            .respond_with(ResponseTemplate::new(200).set_body_json(file_json("copia1", "copia.txt", "text/plain")))
            .expect(1)
            .mount(&server)
            .await;

        let session = test_session(&server).await;
        let entry = provider(session, &server).copy_file(&"orig".into(), &"dest".into(), "copia.txt").await.unwrap();
        assert_eq!(entry.id, "copia1");
    }

    #[tokio::test]
    async fn quota_mapeada_de_about() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/drive/v3/about"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "storageQuota": { "limit": "16106127360", "usage": "5368709120" }
            })))
            .mount(&server)
            .await;

        let session = test_session(&server).await;
        let quota = provider(session, &server).get_quota().await.unwrap();
        assert_eq!(quota.total_bytes, Some(16106127360));
        assert_eq!(quota.used_bytes, Some(5368709120));
        assert_eq!(quota.available_bytes(), Some(10737418240));
    }

    #[tokio::test]
    async fn erro_401_forca_refresh_e_retenta_uma_vez() {
        let server = MockServer::start().await;
        // Endpoint de tokens entrega um token novo no refresh.
        Mock::given(method("POST"))
            .and(path("/token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "access_token": "token-renovado", "expires_in": 3600
            })))
            .mount(&server)
            .await;
        // A API rejeita o token velho e aceita apenas o renovado.
        Mock::given(method("GET"))
            .and(path("/drive/v3/files/arq"))
            .and(header("authorization", "Bearer token-velho"))
            .respond_with(ResponseTemplate::new(401).set_body_json(serde_json::json!({
                "error": { "message": "Invalid Credentials", "errors": [{ "reason": "authError" }] }
            })))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/drive/v3/files/arq"))
            .and(header("authorization", "Bearer token-renovado"))
            .respond_with(ResponseTemplate::new(200).set_body_json(file_json("arq", "a", "text/plain")))
            .expect(1)
            .mount(&server)
            .await;

        // Sessão começa com token velho, ainda não expirado localmente —
        // é o 401 da API que dispara o refresh forçado.
        let store: Arc<dyn TokenStore> = Arc::new(MemoryTokenStore::new());
        let stale = TokenSet {
            access_token: "token-velho".into(),
            refresh_token: Some("r".into()),
            expires_at: Some(chrono::Utc::now() + chrono::Duration::hours(1)),
            scopes: vec![],
            token_type: "Bearer".into(),
        };
        store.save("acct", &stale).await.unwrap();
        let mut config = OAuthProviderConfig::google("x", None);
        config.token_url = format!("{}/token", server.uri());
        let session = Arc::new(Session::new(config, "acct", store));

        let entry = provider(session, &server).get_metadata(&"arq".into()).await.unwrap();
        assert_eq!(entry.id, "arq");
    }

    #[tokio::test]
    async fn erro_500_e_retentado_automaticamente() {
        use std::sync::atomic::{AtomicU32, Ordering};
        use std::sync::Arc as StdArc;

        // Responder com estado: falha com 503 nas duas primeiras chamadas e
        // responde sucesso na terceira — prova que a retentativa interna vence.
        struct FlakyThenOk(StdArc<AtomicU32>);
        impl wiremock::Respond for FlakyThenOk {
            fn respond(&self, _req: &wiremock::Request) -> ResponseTemplate {
                let n = self.0.fetch_add(1, Ordering::SeqCst);
                if n < 2 {
                    ResponseTemplate::new(503).set_body_json(serde_json::json!({
                        "error": { "message": "Backend Error", "errors": [{ "reason": "backendError" }] }
                    }))
                } else {
                    ResponseTemplate::new(200).set_body_json(file_json("instavel", "a", "text/plain"))
                }
            }
        }

        let server = MockServer::start().await;
        let calls = StdArc::new(AtomicU32::new(0));
        Mock::given(method("GET"))
            .and(path("/drive/v3/files/instavel"))
            .respond_with(FlakyThenOk(calls.clone()))
            .mount(&server)
            .await;

        let session = test_session(&server).await;
        let entry = provider(session, &server).get_metadata(&"instavel".into()).await.unwrap();
        assert_eq!(entry.id, "instavel");
        assert_eq!(calls.load(Ordering::SeqCst), 3, "duas falhas transitórias + sucesso");
    }
}
