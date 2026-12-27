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

**Resultado da PoC (Fase 3, medido contra OneDrive e Google Drive reais):**
WinFsp validado de ponta a ponta pelo caminho real do produto — daemon monta
via IPC (`devcli mount`), a letra aparece no Windows e sustenta listagem,
leitura íntegra byte a byte (SHA-256 conferido em arquivo de 2,4 MB), escrita
com upload confirmado na nuvem, rename, delete e a dança salvar-como do
Office (tmp → write → rename). Desmontagem limpa tanto por IPC quanto por
morte abrupta do processo (o driver desfaz o dispositivo sozinho).
**Decisão: WinFsp adotado; a avaliação comparativa do Dokan fica
indefinidamente suspensa** — não há ganho esperado que justifique o custo de
manter dois backends Windows enquanto o validado não apresentar limitação
concreta. A licença LGPL-3.0 do crate `winfsp-rs` é atendida por relinkagem
dinâmica: o binário carrega `winfsp-x64.dll` em runtime via delay-load e o
projeto é open source (MIT) com avisos de copyright na documentação.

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

## ADR-015 — Montagem real: `CloudFs`, write-back e caches com invalidação disciplinada

**Contexto:** entre as APIs REST dos provedores e o kernel do Windows existe
um abismo semântico — o kernel espera resolução de caminhos case-insensitive,
metadados instantâneos, leituras de ~4 KiB e semântica de close-flush; as
nuvens oferecem ids opacos, latência de centenas de ms e upload de arquivo
inteiro. A Fase 3 mediu o custo de ignorar isso: 2,4 MB lidos pelo Explorer
em **539 s** (cada read de 4 KiB virava uma requisição HTTP síncrona).

**Decisão — arquitetura em camadas dentro de `clouddrive-mount`:**

1. **`CloudFs`** implementa `FileSystemOps` sobre qualquer `StorageProvider`:
   normalização de caminhos Windows, resolução componente a componente com
   case-insensitivity, write-back (escritas vão para buffer local e sobem no
   flush/close), leitura por ranges e estatísticas de volume.
2. **Cache de segmentos de leitura:** reads são servidos de segmentos de
   1 MiB baixados uma única vez — a mesma leitura de 2,4 MB caiu para
   **3,7 s (145×)** com hash idêntico. O kernel lê sequencialmente, então o
   segmento seguinte quase sempre já é necessário: cache hit massivo.
3. **Caches de metadados com invalidação disciplinada** — positiva (TTL
   curto) e negativa (caminhos inexistentes, essencial porque o Windows
   sonda arquivos antes de criá-los). Dois bugs reais ensinaram a regra de
   ouro: **toda mutação invalida o cache negativo do caminho afetado** —
   create+flush e rename precisam invalidar o DESTINO, não só a origem; a
   dança do Office falhava porque a sonda negativa pré-rename sobrevivia.
4. **`WinfspBackend`** é a camada fina: implementa `FileSystemContext` do
   `winfsp-rs` traduzindo cada callback para `FileSystemOps` via `block_on`
   na runtime tokio do daemon. Handles abertos carregam o caminho em
   `RwLock<String>` porque rename precisa atualizar o caminho de handles já
   abertos (imutáveis nos callbacks).

**Requisitos de build/runtime descobertos (permanentes):**

- `winfsp-sys` usa bindgen → exige **libclang** no build; nesta máquina vem
  do pacote pip `libclang` (`LIBCLANG_PATH` apontando para
  `.../site-packages/clang/native`). Documentado no README.
- A DLL `winfsp-x64.dll` NÃO pode ser importada estaticamente: o processo
  nem inicia sem o driver. O binário final precisa de **delay-load** —
  `build.rs` no crate do daemon invoca `winfsp::build::winfsp_link_delayload()`
  (link-args de dependências não propagam no cargo; tem que ser no crate final).
- Guards de `parking_lot` nunca atravessam `.await`/`block_on` — clonar o
  caminho antes (clippy `await_holding_lock` reforça; risco real de stall de
  rede segurando lock de handle).

## Decisões de UI/UX registradas

- **Sem funcionalidade simulada:** páginas de fases futuras informam a fase de
  chegada em vez de exibir botões que não funcionam (regra da spec seção 23).
- **Idiomas:** pt-BR padrão, inglês secundário; a preferência é persistida no
  daemon (SQLite) e não no navegador — sincroniza entre janelas/dispositivos.
- **Tauri 2 + React 18 + Tailwind:** shell leve (~10 MB vs ~150 MB do Electron).

## Pendências conscientes

| Item | Por quê | Quando |
|---|---|---|
| Shared Drives / bibliotecas SharePoint | escopo corporativo adicional | fase futura |
| Tela de setup das credenciais OAuth na UI | hoje vêm de `.env`/ambiente em dev | Fase 4 |
| Tray icon / autostart no login | depende das unidades existirem | Fase 4 |
| Eventos IPC reais (progresso etc.) | dependem do motor de transferências | Fase 4 |
| ACLs restritivas extras no pipe | hardening adicional ao token | Fase 5 |
| Bindings UniFFI / crate ffi | só faz sentido com o app Android | Fase 7 |
| Crate share (compartilhamento LAN) | — | Fase 5 |
| Avaliação comparativa Dokan | suspensa: WinFsp validado, sem ganho esperado | só se WinFsp limitar |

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

## Estado da Fase 3 (concluída)

- `CloudFs` completo com 12 testes unitários verdes: resolução de caminhos,
  caches positivo/negativo, write-back, ranges, segmentos de 1 MiB.
- Backend WinFsp implementado e validado contra as nuvens REAIS pelos dois
  provedores: montagem em letra (G:/H:), listagem, leitura íntegra
  (SHA-256 byte a byte), escrita com confirmação na nuvem, rename, delete,
  dança do Office, desmontagem limpa por IPC e por morte do processo.
- Leitura sequencial de 2,4 MB: **539 s → 3,7 s** após cache de segmentos.
- Integração daemon: `devcli drive-add/mount/unmount/drive-del` operam via
  IPC; o daemon é dono das montagens e desmonta tudo no encerramento;
  montagem sem credenciais no cofre falha rápido com `NotAuthenticated` em
  vez de letra morta (bug achado pelo teste e2e).
- **Auto-mount validado ao vivo:** reiniciar o daemon sobe as unidades
  marcadas sem nenhum comando — as letras reaparecem no Windows sozinhas
  (3 tentativas espaçadas cobrem o boot, quando o serviço WinFsp pode ainda
  não estar pronto; falhas definitivas viram log e montagem manual).
- **Tela de unidades na UI desktop:** criar (conta + letra livre), montar,
  desmontar, remover e alternar auto-mount — estado de montagem em tempo real
  via `ListMounts` + eventos `drive_mounted`/`drive_unmounted`.

## ADR-016 — Hardening de produção: bandeja, autostart, migração OAuth, LAN share e instalador NSIS

**Status**: aceito — validado em Windows 11 real (2025-12).

### Contexto

As fases 1–5 provaram a tecnologia; faltava o caminho de produção: o usuário
final instala, e tudo funciona sem terminal nem `.env`. Esta ADR registra as
decisões de empacotamento e operação doméstica.

### Decisões

**Bandeja do sistema (tray)**: fechar a janela esconde para a bandeja — o
daemon é o processo de fundo real e continua montado. Encerrar tudo é escolha
explícita no menu da bandeja ("Sair" encerra UI + daemon, desmontando as
unidades limpa e honestamente).

**Autostart**: chave `Run` do registro por usuário (`HKCU`, sem admin),
lançando com `--minimized` — a UI sobe direto na bandeja e o auto-mount do
daemon recria as letras sozinho.

**Credenciais OAuth sem `.env`**: na primeira subida, o daemon importa as
credenciais disponíveis no ambiente/`.env` para as settings cifradas do
usuário (sem sobrescrever valores já configurados). O app instalado reutiliza
o banco por usuário e funciona sem qualquer arquivo de desenvolvimento.

**Compartilhamento LAN (seção 11)**: servidor HTTP/1.1 mínimo implementado à
mão — escopo deliberadamente estrito: apenas GET, connection-close (sem
keep-alive/chunked/pipelining), Range para downloads parciais, token aleatório
de 128 bits obrigatório em toda requisição (query ou Bearer). Superfície
pequena é superfície auditável. Liga/desliga dinamicamente pela UI sem reinício.
A resolução de caminhos anda pelas listagens do provedor — independe de a
unidade estar montada. Validado E2E: arquivo semeado via filesystem montado,
baixado via LAN com hash SHA-256 idêntico byte a byte; requisições sem token
recebem 403; desligar fecha a porta imediatamente.

**Instalador NSIS por usuário**: `perUser` (sem exigir admin), daemon embutido
como sidecar `externalBin` ao lado do executável da UI — o descobridor do
daemon (`start_daemon`) já procura essa posição por padrão.

**WinFsp permanece pré-requisito externo**: seu instalador exige admin e
reboot potencial — embutí-lo violaria o princípio de instalação por usuário e
a licença de redistribuição precisa ser revista. A UI deve orientar quando a
montagem falhar por driver ausente.

### Consequências

- Instalar e usar não requer terminal, `.env` nem conhecimento de Rust.
- A fragmentação de build (`libclang` via pip) foi resolvida de forma
  persistente em `.cargo/config.toml` (`[env] LIBCLANG_PATH`).
- Compartilhamento LAN é somente leitura nesta versão — escrita pela LAN
  exigiria escritas condicionais remotas e fica para revisão futura.

## ADR-017 — Pastas compartilhadas de outras contas (`remoteItem`) com identidade composta `drive|item`

**Status**: aceito — validado contra a nuvem real com a pasta compartilhada do usuário (2025-12).

### Contexto

No OneDrive, "Adicionar atalho a Meus arquivos" cria um item cujo conteúdo
vive no drive de OUTRA conta. A Graph representa isso com a faceta
`remoteItem`: o item local é só um elo — sem tratamento, ele aparecia como
arquivo morto e a navegação era impossível (relato real do usuário: no
RaiDrive funciona, aqui não).

Duas armadilhas reais descobertas por probing direto da API (ferramenta nova:
`apitest probe <conta> <url>` — GET crua autenticada):

1. **IDs de contas pessoais já contêm `!` nativamente** (`{cid}!{sufixo}`) —
   a primeira escolha de separador `!` truncava todo endereçamento e quebrou
   até a listagem da raiz. Separador final: `|`, que jamais aparece em IDs.
2. **Filhos de itens remotos não carregam marcador algum** — um arquivo dentro
   da pasta compartilhada é devolvido com id cru e, sem contexto, cairia no
   `/me/drive` errado. O provedor propaga o contexto do drive: todo entry
   resolvido sob um pai composto `drive|item` é reembrulhado no mesmo drive,
   inclusive resultados de escrita, rename, move e cópia.

### Decisão

- Entry de atalho remoto: `kind = Folder` (quando `remoteItem.folder`), id
  composto `{driveId}|{itemId}`, `shared = true`.
- Endereçamento: id com `|` → `/drives/{drive}/items/{item}`; sem `|` →
  `/me/drive` (inalterado). Endereçamento por caminho (`/{nome}:/`) funciona
  em endpoints `/drives/` — criação de arquivos dentro de pastas remotas usa
  o mesmo código.
- `parentReference` em copy/move ganha `driveId` quando o destino é remoto.
- Cópia assíncrona resolve o `resourceId` no drive de destino correto.

### Validado na nuvem real

Navegação profunda com acentos (`Filmes/1 - Ação` — pasta de 739 GB de outra
conta), leitura de vídeo com magic bytes MKV corretos, escrita e remoção de
arquivo na pasta compartilhada — tudo pelo filesystem montado H:.

### Limitação honesta

`Personal Vault` também é remoteItem, mas o drive de cofre exige
desbloqueio/identidade extra da Microsoft — navegar nele pode falhar com
erro de permissão honesto até tratamento específico. Escrita em pastas
compartilhadas depende da permissão dada pelo dono (erro 403 honesto se
somente leitura).

---

## ADR-018: Write-back sem teto — spillover para disco criptografado

### Contexto

O write-back em memória impunha teto de 256 MiB por arquivo — inviável para
o caso de uso central (vídeos). Upload em nuvem é sempre do conteúdo
completo, então algum buffer é inevitável; a questão era onde ele vive.

### Decisão

`crates/mount/src/writeback.rs`: buffer híbrido memória→disco.

1. Arquivos pequenos (< 32 MiB) ficam em memória — caminho rápido inalterado.
2. Ao cruzar o limiar, o conteúdo migra para arquivo temporário em
   `data_dir/writeback/`, criptografado em segmentos independentes de 4 MiB
   com AES-256-GCM (mesmo formato do cache de leitura). A chave é EFÊMERA
   por buffer — o temporário nunca precisa ser lido após flush ou crash,
   logo nenhuma persistência de chave é exigida e nenhum texto claro toca
   o disco em momento algum.
3. Segmentos nunca escritos dentro do comprimento lógico leem como zeros
   (semântica esparsa do NTFS) — escritas com lacuna não pagam cifra de
   zeros.
4. O flush alimenta o provedor em stream sequencial de segmentos via
   `flush_snapshot` (handle de arquivo clonado + cifra clonada): memória
   limitada a um segmento por arquivo independentemente do tamanho, e
   falha de upload preserva o buffer integralmente (nada é consumido).
5. Órfãos de crash são varridos na subida do daemon — sem metadados em
   memória, o temporário é lixo seguro por construção.

### Validado

Arquivo de 300 MiB (impossível antes) copiado pelo Explorer para H::
SHA-256 lido de volta idêntico à fonte, memória do daemon estável em
~24-32 MB durante toda a operação, nenhum texto claro no temporário
(verificado em teste de unidade).

### Limitação honesta

Escritas que chegarem DURANTE o upload do flush podem se misturar ao
conteúdo lido (tearing) — o padrão real do Windows é escrever tudo e só
então fechar, e a alternativa (snapshot em memória) é impossível nos
arquivos grandes que este modo existe para atender. rclone vfs tem o
mesmo comportamento.

---

## ADR-019: Operação assistida — maturação Windows

### Contexto

Instalação em máquina nova tinha três lacunas de uso real: credenciais
OAuth só entravam por migração de desenvolvimento, WinFsp ausente falhava
sem orientação, e o cache de disco era invisível e incontrolável.

### Decisão

1. Tela de credenciais OAuth em Configurações — client id/secret por
   provedor persistidos nas settings do daemon (cadeia já existente de
   resolução settings→env). Valem para contas conectadas dali em diante.
2. Banner proativo na Visão Geral quando WinFsp não está instalado, com
   botão para o download oficial — o modo de falha anterior (montagem
   simplesmente não acontece) era indistinguível de bug.
3. Gerenciamento de cache: uso/orçamento/criptografia visíveis em
   Configurações, orçamento ajustável com efeito IMEDIATO (`AtomicU64` no
   `DiskCache` — o cache é compartilhado por Arc entre todas as montagens,
   então uma escritinha no atômico reconfigura tudo sem remontar), e
   limpeza sob demanda. `cache_bytes` do status passou a reportar o real.

### Validado

Reduzir o orçamento de 2048 para 20 MB evictou 33,5→19 MB na hora (LRU);
limpeza zerou; estatísticas refletem uso real em daemon vivo.

---

## ADR-020: Transferência de pastas — expansão recursiva e move nativo

### Contexto

A cópia nuvem→nuvem aceitava somente arquivos avulsos. O caso real do
usuário é mover/copiar pastas inteiras (ex.: temporadas de vídeo) entre
contas e provedores.

### Decisão

1. **Expansão no enfileiramento**: copiar/mover uma pasta percorre a árvore
   na origem e enfileira uma tarefa por arquivo — progresso, pausa e
   cancelamento individuais, sem nenhuma mudança no motor. A estrutura de
   pastas é espelhada no destino com semântica de mescla (mesmo nome =
   mesma pasta, como o Explorer).
2. **Move de pasta na mesma conta não expande**: é `move_file` server-side
   de metadados — atômico, instantâneo, zero tráfego.
3. **Move expandido (cross-account)**: cada tarefa de arquivo apaga sua
   origem após copiar; um zelador em memória remove as pastas vazias da
   origem quando TODAS as tarefas do grupo saem da fila, da mais profunda
   para a mais rasa. Reinício do daemon interrompe o zelador — sobram
   pastas vazias inócuas, nunca perda de dados.
4. UI: o assistente permite escolher arquivo OU pasta na origem e oferece
   Copiar/Mover com aviso explícito da remoção da origem.

### Bugs reais caçados na validação (todos corrigidos)

1. **Ressurreição zumbi**: a persistência oportunista de progresso usava
   INSERT...ON CONFLICT — transferências instantâneas finalizavam, saíam
   da fila e eram ressuscitadas como Running eterno pelo upsert tardio.
   Corrigido com UPDATE puro via `json_set` que jamais reinsere.
2. **Tempestade de resolução**: o cache negativo só era gravado quando a
   falha ocorria no último componente do caminho. Após mover uma pasta,
   as sondas do Windows a caminhos profundos (centenas por segundo, loop
   quente que saturava CPU e congelava a unidade) viravam rede toda vez.
   Agora qualquer falha de componente negativa o caminho completo.
3. **Condição invertida do zelador**: tarefas terminais saem da fila, e a
   condição exigia grupo não-vazio — esperava para sempre. Invertido.
4. **Dupla instância do daemon**: named pipes do Windows aceitam múltiplos
   servidores no mesmo nome — dois daemons dividiam clientes aleatoriamente
   (comandos ora em código novo, ora em velho). O daemon agora sonda o
   IPC como cliente na subida e recusa-se a subir duplicado.

### Validado nas nuvens reais

- Cópia de pasta Google→OneDrive: estrutura espelhada, conteúdo íntegro.
- Move de pasta na mesma conta OneDrive: atômico, imediato.
- Move cross-account OneDrive→Google: arquivos copiados e removidos da
  origem, zelador limpou as pastas vazias (log `pastas=2`).
