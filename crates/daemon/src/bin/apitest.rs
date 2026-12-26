//! apitest — arnês de conformidade de provedores contra a nuvem REAL.
//!
//! Uso:
//!   apitest <conta-id>     executa a bateria completa de ida e volta na conta
//!
//! Diferente dos testes unitários com wiremock (que validam o protocolo que
//! ESPERAMOS), este arnês valida o protocolo que o servidor REAL fala: sobe,
//! lê, renomeia, copia, move e apaga arquivos de verdade numa pasta temporária
//! exclusiva, verificando integridade byte a byte. É a prova de ponta a ponta
//! da Fase 2 e ferramenta permanente de diagnóstico — deve passar para qualquer
//! conta conectada, a qualquer momento.
//!
//! Tudo é criado dentro de uma pasta `cdv-apitest-<uuid>` na raiz e removido
//! ao final. Se o processo morrer no meio, a pasta órfã é inofensiva e visível.

use bytes::Bytes;
use clouddrive_core::{ByteRange, ByteStream, FileId, StorageProvider, WriteOptions};
use clouddrive_daemon::{accounts, server::DaemonState};
use clouddrive_settings::{paths, SettingsStore};
use futures::StreamExt;
use std::sync::Arc;
use std::time::Instant;

/// Padrão dependente de posição: detecta desalinhamento, truncamento e
/// repetição de bloco — período 251 (primo) não coincide com potências de 2.
fn pattern(len: usize) -> Vec<u8> {
    (0..len).map(|i| ((i as u64 * 31 + 7) % 251) as u8).collect()
}

fn stream_of(data: Vec<u8>) -> ByteStream {
    Box::pin(futures::stream::once(async move { Ok(Bytes::from(data)) }))
}

async fn collect(stream: ByteStream) -> clouddrive_core::Result<Vec<u8>> {
    let mut out = Vec::new();
    let mut stream = stream;
    while let Some(chunk) = stream.next().await {
        out.extend_from_slice(&chunk?);
    }
    Ok(out)
}

struct Report {
    pass: u32,
    fail: u32,
}

impl Report {
    fn check(&mut self, stage: &str, ok: bool, detail: &str) {
        if ok {
            self.pass += 1;
            println!("  ✓ {stage}");
        } else {
            self.fail += 1;
            println!("  ✗ {stage}: {detail}");
        }
    }
}

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    // Modo auxiliar de limpeza: apaga um item remoto pelo id.
    // Uso: apitest probe <conta-id> <url-graph> — GET crua autenticada,
    // imprime status e corpo. Ferramenta de diagnóstico de protocolo real.
    if args.first().map(String::as_str) == Some("probe") {
        let (Some(id_str), Some(url)) = (args.get(1), args.get(2)) else {
            eprintln!("uso: apitest probe <conta-id> <url>");
            std::process::exit(2);
        };
        let account_id = uuid::Uuid::parse_str(id_str).expect("uuid");
        accounts::load_dotenv();
        let db_path = paths::database_path().expect("caminho do banco");
        let store = SettingsStore::open(&db_path).await.expect("abrir banco");
        let (shutdown_tx, _) = tokio::sync::watch::channel(false);
        let state = Arc::new(DaemonState::new(store, "apitest".into(), shutdown_tx));
        let account = state
            .store
            .get_account(account_id)
            .await
            .expect("conta")
            .expect("conta existe");
        let session = accounts::session_for(&state, &account).await.expect("sessao");
        let token = session.access_token().await.expect("token");
        let resp = reqwest::Client::new()
            .get(url)
            .bearer_auth(token)
            .send()
            .await
            .expect("http");
        println!("status: {}", resp.status());
        let body = resp.text().await.unwrap_or_default();
        println!("{}", &body[..body.len().min(30000)]);
        std::process::exit(0);
    }

    // Uso: apitest rm <conta-id> <item-id>
    if args.first().map(String::as_str) == Some("rm") {
        let (Some(id_str), Some(item)) = (args.get(1), args.get(2)) else {
            eprintln!("uso: apitest rm <conta-id> <item-id>");
            std::process::exit(2);
        };
        let Ok(account_id) = uuid::Uuid::parse_str(id_str) else {
            eprintln!("id de conta inválido: {id_str}");
            std::process::exit(2);
        };
        accounts::load_dotenv();
        let db_path = paths::database_path().expect("caminho do banco");
        let store = SettingsStore::open(&db_path).await.expect("abrir banco");
        let (shutdown_tx, _) = tokio::sync::watch::channel(false);
        let state = Arc::new(DaemonState::new(store, "apitest".into(), shutdown_tx));
        let provider = accounts::provider_for(&state, account_id).await.expect("provedor");
        match provider.delete(item).await {
            Ok(()) => {
                println!("✓ item removido: {item}");
                std::process::exit(0);
            }
            Err(e) => {
                eprintln!("✗ falha ao remover: {e}");
                std::process::exit(1);
            }
        }
    }

    let Some(id_str) = args.first() else {
        eprintln!("uso: apitest <conta-id> | apitest rm <conta-id> <item-id>");
        std::process::exit(2);
    };
    let Ok(account_id) = uuid::Uuid::parse_str(id_str) else {
        eprintln!("id de conta inválido: {id_str}");
        std::process::exit(2);
    };

    accounts::load_dotenv();
    let db_path = match paths::database_path() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("falha ao localizar banco: {e}");
            std::process::exit(1);
        }
    };
    let store = match SettingsStore::open(&db_path).await {
        Ok(s) => s,
        Err(e) => {
            eprintln!("falha ao abrir banco: {e}");
            std::process::exit(1);
        }
    };
    let (shutdown_tx, _) = tokio::sync::watch::channel(false);
    let state = Arc::new(DaemonState::new(store, "apitest".into(), shutdown_tx));

    let provider = match accounts::provider_for(&state, account_id).await {
        Ok(p) => p,
        Err(e) => {
            eprintln!("falha ao montar provedor: {e}");
            std::process::exit(1);
        }
    };

    println!("provedor: {:?}", provider.kind());
    println!("capacidades: {:?}", provider.capabilities());
    println!();

    let code = run_suite(provider).await;
    std::process::exit(code);
}

async fn run_suite(provider: Arc<dyn StorageProvider>) -> i32 {
    let started = Instant::now();
    let mut rep = Report { pass: 0, fail: 0 };
    let tag = &uuid::Uuid::new_v4().to_string()[..8];
    let folder_name = format!("cdv-apitest-{tag}");

    // Raiz e pasta de teste exclusiva.
    let root = match provider.root_id().await {
        Ok(r) => r,
        Err(e) => {
            println!("  ✗ root_id: {e}");
            return 1;
        }
    };
    rep.check("root_id", true, "");

    let folder = match provider.create_folder(&root, &folder_name).await {
        Ok(f) => f,
        Err(e) => {
            println!("  ✗ create_folder: {e}");
            return 1;
        }
    };
    rep.check("create_folder", folder.is_dir(), "entrada não é pasta");
    let parent: FileId = folder.id.clone();

    // Guarda de limpeza: mesmo se algo falhar no meio, tentamos apagar a pasta.
    let result = run_body(&*provider, &parent, &mut rep).await;
    if let Err(e) = &result {
        rep.check("bateria completa sem abortar", false, &format!("abortada com: {e}"));
    }

    match provider.delete(&parent).await {
        Ok(()) => rep.check("cleanup: pasta de teste removida", true, ""),
        Err(e) => rep.check("cleanup: pasta de teste removida", false, &e.to_string()),
    }

    println!();
    println!(
        "resultado: {} passaram, {} falharam em {:.1}s — {}",
        rep.pass,
        rep.fail,
        started.elapsed().as_secs_f32(),
        if rep.fail == 0 && result.is_ok() { "CONFORME" } else { "FALHAS" }
    );
    if rep.fail == 0 && result.is_ok() { 0 } else { 1 }
}

async fn run_body(
    provider: &dyn StorageProvider,
    parent: &FileId,
    rep: &mut Report,
) -> clouddrive_core::Result<()> {
    // --- Arquivo pequeno: escrita simples + leitura integral + range ---
    let small = pattern(2048);
    let entry = provider
        .write_file(
            Some(parent),
            None,
            "pequeno.bin",
            stream_of(small.clone()),
            WriteOptions { size_hint: Some(small.len() as u64), ..Default::default() },
        )
        .await?;
    rep.check("write pequeno (2 KiB)", true, "");

    let list = provider.list_files(parent, None).await?;
    let found = list.entries.iter().find(|e| e.name == "pequeno.bin");
    rep.check(
        "list contém o arquivo com tamanho certo",
        found.is_some_and(|e| e.size == small.len() as u64),
        &format!("encontrado: {found:?}"),
    );

    let meta = provider.get_metadata(&entry.id).await?;
    rep.check(
        "get_metadata tamanho",
        meta.size == small.len() as u64,
        &format!("esperado {}, veio {}", small.len(), meta.size),
    );

    let back = collect(provider.read_file(&entry.id, None).await?).await?;
    rep.check(
        "read integral byte a byte",
        back == small,
        &format!("lidos {} bytes, esperados {}", back.len(), small.len()),
    );

    let slice = collect(
        provider.read_file(&entry.id, Some(ByteRange::new(100, 100))).await?,
    )
    .await?;
    rep.check(
        "read parcial bytes=100-199",
        slice == small[100..200],
        &format!("lidos {} bytes", slice.len()),
    );

    // --- Substituição de conteúdo de arquivo existente ---
    let novo = pattern(512);
    provider
        .write_file(
            None,
            Some(&entry.id),
            "pequeno.bin",
            stream_of(novo.clone()),
            WriteOptions { size_hint: Some(novo.len() as u64), ..Default::default() },
        )
        .await?;
    let back = collect(provider.read_file(&entry.id, None).await?).await?;
    rep.check(
        "overwrite: conteúdo substituído byte a byte",
        back == novo,
        &format!("lidos {} bytes, esperados {}", back.len(), novo.len()),
    );

    // --- Arquivo grande: exercita upload em partes (10 MiB cruza a fronteira
    // de chunk dos dois provedores) e download longo ---
    let big_len = 10 * 1024 * 1024usize;
    let big = pattern(big_len);
    let t0 = Instant::now();
    let big_entry = provider
        .write_file(
            Some(parent),
            None,
            "grande.bin",
            stream_of(big.clone()),
            WriteOptions { size_hint: Some(big.len() as u64), ..Default::default() },
        )
        .await?;
    let up_secs = t0.elapsed().as_secs_f32();
    rep.check(&format!("write grande (10 MiB) em {up_secs:.1}s"), true, "");

    let t0 = Instant::now();
    let big_back = collect(provider.read_file(&big_entry.id, None).await?).await?;
    let down_secs = t0.elapsed().as_secs_f32();
    rep.check(
        &format!("read grande byte a byte (10 MiB) em {down_secs:.1}s"),
        big_back == big,
        &format!("lidos {} bytes", big_back.len()),
    );

    // Range no meio do arquivo grande — prova que offsets longos funcionam.
    let off = 5 * 1024 * 1024 + 123;
    let mid = collect(
        provider.read_file(&big_entry.id, Some(ByteRange::new(off as u64, 1000))).await?,
    )
    .await?;
    rep.check(
        "read grande range no meio",
        mid == big[off..off + 1000],
        &format!("lidos {} bytes", mid.len()),
    );

    // --- rename / copy / move ---
    let renamed = provider.rename(&entry.id, "renomeado.bin").await?;
    rep.check(
        "rename",
        renamed.name == "renomeado.bin",
        &format!("nome veio '{}'", renamed.name),
    );

    let copy = provider.copy_file(&entry.id, parent, "copia.bin").await?;
    rep.check("copy server-side", copy.name == "copia.bin", &format!("nome veio '{}'", copy.name));
    let copy_back = collect(provider.read_file(&copy.id, None).await?).await?;
    rep.check("conteúdo da cópia íntegro", copy_back == novo, &format!("lidos {} bytes", copy_back.len()));

    let sub = provider.create_folder(parent, "subpasta").await?;
    let moved = provider.move_file(&copy.id, &sub.id).await?;
    rep.check(
        "move para subpasta",
        moved.parent_id.as_deref() == Some(sub.id.as_str()),
        &format!("pai veio {:?}", moved.parent_id),
    );
    let in_sub = provider.list_files(&sub.id, None).await?;
    rep.check(
        "subpasta contém o arquivo movido",
        in_sub.entries.iter().any(|e| e.id == copy.id),
        &format!("entradas: {}", in_sub.entries.len()),
    );

    // --- exclusões ---
    provider.delete(&entry.id).await?;
    let gone = provider.get_metadata(&entry.id).await;
    rep.check("delete: metadados somem ou marcam lixeira", gone.is_err() || gone.is_ok_and(|g| g.trashed), "ainda acessível");

    provider.delete(&big_entry.id).await?;
    provider.delete(&copy.id).await?;
    provider.delete(&sub.id).await?;
    rep.check("delete: demais itens removidos", true, "");

    Ok(())
}
