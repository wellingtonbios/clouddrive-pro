# CloudDrive Pro — Arquitetura técnica e decisões (ADRs)

Este documento registra as decisões técnicas do projeto, conforme exigido pela
especificação (seção 23: "documentar todas as decisões técnicas"). Cada ADR
contém contexto, decisão, alternativas e consequências.

## ADR-001 — Núcleo compartilhado em Rust

**Contexto:** o produto roda em Windows, Linux e Android. Duplicar lógica de
provedores, cache e transferências em três linguagens seria insustentável.

**Decisão:** todo o domínio vive em crates Rust compartilhados. Desktop usa os
crates nativamente; Android consumirá via bindings UniFFI (Kotlin) na Fase 7.

**Consequências:** uma única implementação testada; o custo é a complexidade
de FFI no mobile, mitigada pelo UniFFI (geração automática com suporte async).

## ADR-002 — Processo daemon separado da interface

**Contexto:** unidades montadas precisam sobreviver ao fechamento da janela;
montagem automática no login não pode depender de alguém abrir a UI.

**Decisão:** `clouddrived` é o dono das montagens, do motor de transferências,
do cache e do servidor IPC. A UI desktop (Tauri) e futuros clientes são
apenas consumidores do protocolo IPC (named pipe no Windows, Unix socket no
Linux). No Android não há daemon — o núcleo roda embutido no processo do app.

**Alternativa rejeitada:** montar no processo da UI — fechar a janela
derrubaria as unidades e impediria a montagem antes do login (Fase 5+).

## ADR-003 — Backends de filesystem plugáveis; PoC WinFsp × Dokan na Fase 3

**Contexto:** o usuário decidiu (24/12/2026) avaliar empiricamente WinFsp e
Dokan antes da escolha definitiva para Windows.

**Decisão:** o crate `clouddrive-mount` define duas camadas desde o início:

1. `FileSystemOps` — as operações de FS implementadas UMA vez pelo núcleo
   (cache, leitura parcial, write-back, locks, monitoramento);
2. `MountBackend` — interface fina implementada por cada driver
   (winfsp / dokan / fuse3).

A Fase 3 começa com a PoC dos dois backends Windows contra o MESMO filesystem
virtual, medindo: estabilidade sob carga (grandes listagens, vídeo com seek,
edição Office), desempenho e qualidade dos bindings Rust. Critérios e
resultados serão registrados aqui mesmo.

**Fatores já conhecidos:** WinFsp é o que rclone usa em produção, tem bindings
Rust mantidos (`winfsp` 0.13, suporta async I/O), expõe o PID do processo
requisitante (necessário à seção 9 da spec) e é gratuito para este projeto
via exceção FLOSS — exige que o projeto permaneça sob licença open source
(atendido: MIT) e que o aviso de copyright do WinFsp conste na UI e na
documentação. Dokan é a alternativa de licença mais permissiva.

## ADR-004 — IPC local com token de autorização por usuário

**Decisão:** frames JSON delimitados por comprimento (u32 LE) sobre named
pipes/Unix sockets nativos do tokio — sem dependência extra. O nome do
endpoint é qualificado pelo usuário e toda conexão precisa abrir com
`Hello` contendo um token aleatório de 256 bits gerado na primeira execução
e gravado no diretório de dados (restrito ao usuário pelo perfil do SO).

**Justificativa:** sem o token, outro usuário da mesma máquina poderia
enviar comandos ao daemon. Avaliado e rejeitado: depender apenas de ACL do
pipe — o tokio não expõe security descriptors de forma portátil.

## ADR-005 — Bloqueio de arquivos híbrido em três camadas

**Contexto:** a spec (seção 8) exige bloqueio entre dispositivos "sem depender
exclusivamente de arquivos temporários na nuvem" e sem servidor central.

**Decisão:**
1. **Lock local** (implementado na Fase 1 em `clouddrive-locking`): serializa
   editores dentro do mesmo dispositivo, com TTL autoexpirável.
2. **Marcadores replicados na nuvem** (Fase 5): arquivos de lock em pasta
   oculta `.clouddrive/locks` — única mídia compartilhada disponível sem
   servidor, mas não como única linha de defesa.
3. **Escritas condicionais por ETag/versão** nas APIs dos provedores: a
   barreira final contra sobrescrita silenciosa (If-Match).

## ADR-006 — Logs sem dados sensíveis

**Decisão:** `tracing` estruturado em arquivo diário rotativo no diretório de
dados. Regra permanente: nunca logar tokens, Authorization headers, conteúdo
de arquivos ou chaves — apenas metadados operacionais (ids, tamanhos, status).

## ADR-007 — Segredos fora do banco de dados

**Decisão:** SQLite guarda contas, unidades, filas e histórico — mas tokens
OAuth vivem exclusivamente no cofre do SO (crate `keyring`), indexados pela
`secret_key` da conta. A chave de criptografia do cache também.

## ADR-008 — OAuth com loopback + PKCE (RFC 8252), clientes configuráveis

**Decisão:** fluxo nativo com redirect em `http://127.0.0.1:<porta efêmera>`,
PKCE S256 obrigatório, state anti-CSRF. Os client IDs NÃO são embutidos no
código: o usuário cria seu próprio projeto Google Cloud e registro no
Microsoft Entra (guias em docs/, entregues na Fase 2) e os cadastra no app.

**Riscos operacionais documentados:**
- Projeto Google em modo "Testing" tem refresh tokens que expiram em 7 dias —
  o guia orienta publicar como "In production" (uso pessoal, sem verificação).
- Escopo `drive` completo é restrito no Google, mas necessário: montar uma
  unidade de leitura/escrita com arquivos preexistentes não é possível com
  escopos menores (`drive.file` só alcança arquivos criados pelo próprio app).

## ADR-009 — Transferência nuvem→nuvem honesta

**Decisão:** entre provedores distintos (Google ↔ Microsoft) a transferência
SEMPRE passa pelo dispositivo — não existe canal server-to-server entre as
empresas. Implementamos streaming com backpressure (sem arquivo inteiro em
disco) e a UI informa isso explicitamente. Cópia server-side real existe
apenas dentro do mesmo provedor+conta (`files.copy` / Graph `copy`); entre
contas diferentes do mesmo provedor também é streaming, pois as APIs não
copiam cross-account. Ver `choose_copy_strategy` em `clouddrive-transfer`.

## ADR-010 — Configurações replicadas sem servidor central

**Decisão (design, implementação na Fase 5):** blob de configuração
criptografado (AES-256-GCM, chave derivada de senha-mestra via Argon2id)
gravado numa nuvem do próprio usuário, versionado. Tokens OAuth nunca entram
no blob — cada dispositivo autentica-se individualmente (seção 12 da spec).

## ADR-011 — Build fora do OneDrive

**Contexto:** este workspace é sincronizado pelo OneDrive; compilar Rust
geraria dezenas de milhares de arquivos em sincronização constante.

**Decisão:** `.cargo/config.toml` redireciona `target-dir` para
`C:/Users/welli/.clouddrive-build/target` nesta máquina. Em outras máquinas,
ajustar o caminho ou exportar `CARGO_TARGET_DIR` — documentado no README.

## ADR-012 — Interface comum de provedores desde o início

**Decisão:** `StorageProvider` (crates/core) cobre todas as operações da spec
seção 16. Os 14 provedores futuros (seção 3.2) já existem no enum
`ProviderKind`, forçando qualquer código novo a tratá-los de forma extensível.
Na V1 apenas GoogleDrive e OneDrive são implementados — o resto retorna
`Error::Unsupported` de forma explícita e honesta.

## ADR-013 — Tokens fragmentados no cofre do SO; redirect `localhost` para Microsoft

**Contexto:** a Fase 2 revelou na prática dois detalhes de plataforma que os
documentos oficiais não destacam:

1. O Windows Credential Manager limita segredos genéricos a **2560 bytes
   codificados em UTF-16** (cada char ASCII ocupa 2 bytes — teto útil de
   ~1280 chars). Tokens de conta Microsoft **pessoal** passam de 3 KiB e não
   cabem numa entrada.
2. Para contas Microsoft pessoais, o redirect loopback precisa ser
   literalmente `http://localhost` (registrado no Entra); `http://127.0.0.1`
   é rejeitado com `invalid_request`. Para o Google, `127.0.0.1` é o correto.

**Decisão:** o `KeyringTokenStore` fragmenta o JSON do token em pedaços com
orçamento de 2400 bytes UTF-16, gravados como entradas `<chave>#part<N>`; a
entrada principal guarda o marcador `__cdp_chunked:<n>`. Tokens pequenos
(Google) permanecem em entrada única — o formato é retrocompatível. No crate
`auth`, a URI de redirect usa `localhost` para Microsoft e `127.0.0.1` para
Google (RFC 8252 permite ambos; o Entra aceita qualquer porta em loopback).

**Consequências:** operações de cofre ficam multi-entrada (cleanup de
fragmentos obsoletos incluso); nenhum token jamais vai ao SQLite — mantido.

## ADR-014 — Provedores validados contra a nuvem real (arnês `apitest`)

**Contexto:** testes com mocks HTTP validam o protocolo que ESPERAMOS, não o
que o servidor fala — o mock reproduz o mesmo erro de quem implementa. Dois
bugs reais escaparam da suíte wiremock e foram apanhados só contra as nuvens
de verdade:

1. **Google `files.update` é PATCH, não PUT.** PUT na rota de upload
   resumível retorna 404 do servidor (combinação método+rota inexistente).
   Sobrescrita de conteúdo estava quebrada.
2. **Cópia OneDrive é assíncrona de verdade** (202 + URL de monitor). Em
   contas pessoais o monitor nunca emite redirect 303 nem `resourceLocation`:
   sinaliza conclusão com `status: "completed"` + `resourceId`, e o item se
   resolve por `/me/drive/items/{resourceId}`. Agravante: o reqwest segue
   redirects automaticamente — o polling do monitor exige cliente com
   `redirect::Policy::none()`, senão o sinal de conclusão se perde.

**Decisão:** `crates/daemon/src/bin/apitest.rs` é ferramenta permanente do
repositório — bateria de conformidade (19 etapas: escrita simples e fatiada
de 10 MiB com verificação byte a byte, ranges, overwrite, rename, cópia, move,
delete) executável contra qualquer conta real a qualquer momento. Todo
provedor novo passa pela bateria antes de ser dado como pronto. Ambos os
provedores atuais: **19/19 CONFORME** (Google 21s, OneDrive 18s).

**Consequências:** bugs de protocolo passam a ser descobertos em minutos, na
máquina do desenvolvedor, em vez de na montagem real da Fase 3.

## Decisões de UI/UX registradas

- **Sem funcionalidade simulada:** páginas de fases futuras informam a fase de
  chegada em vez de exibir botões que não funcionam (regra da spec seção 23).
- **Idiomas:** pt-BR padrão, inglês secundário; a preferência é persistida no
  daemon (SQLite) e não no navegador — sincroniza entre janelas/dispositivos.
- **Tauri 2 + React 18 + Tailwind:** shell leve (~10 MB vs ~150 MB do Electron).

## Pendências conscientes

| Item | Por quê | Quando |
|---|---|---|
| Montagem real de unidades | exige driver WinFsp/Dokan | Fase 3 |
| Shared Drives / bibliotecas SharePoint | escopo corporativo adicional | fase futura |
| Tela de setup das credenciais OAuth na UI | hoje vêm de `.env`/ambiente em dev | Fase 3/4 |
| Tray icon / autostart no login | depende das unidades existirem | Fase 3 |
| Eventos IPC reais (progresso etc.) | dependem do motor de transferências | Fase 4 |
| ACLs restritivas extras no pipe | hardening adicional ao token | Fase 5 |
| Bindings UniFFI / crate ffi | só faz sentido com o app Android | Fase 7 |
| Crate share (compartilhamento LAN) | — | Fase 5 |

## Estado da Fase 2 (concluída)

- Provedores Google Drive e OneDrive completos: listar, metadados, leitura
  integral e por range, escrita com upload resumível/fatiado, overwrite,
  mkdir, rename, move, copy server-side, delete, quota.
- Conexão de conta end-to-end pela UI/daemon: OAuth loopback + PKCE, tokens
  no cofre do SO, renovação automática serializada (`Session`), dedup por
  identidade remota, desconexão com limpeza do cofre.
- Validado contra as nuvens reais do desenvolvedor: **apitest 19/19 CONFORME
  nos dois provedores**; persistência entre reinícios do daemon confirmada.
- Ferramentas permanentes: `devcli` (ping/status/accounts/connect/ls/quota)
  e `apitest` (conformidade + `rm` para limpeza).
- Suíte `cargo test --workspace` verde; `clippy --all-targets -D warnings` limpo.
