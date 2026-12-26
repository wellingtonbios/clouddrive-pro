# CloudDrive Pro

Plataforma multiplataforma que monta armazenamento em nuvem (Google Drive, Microsoft OneDrive) como unidades de disco virtuais reais no Windows, Linux e Android — leitura sob demanda, transferências inteligentes entre nuvens, cache criptografado e gerenciamento centralizado de dispositivos.

> **Estado atual: produto Windows instalável (v0.1.0)** — instalador NSIS por usuário (sem admin): instala, abre, o serviço sobe sozinho e as nuvens montam automaticamente como letras no Explorer. Validado em ciclo limpo de instalação: escrita/leitura íntegras byte a byte, transferências nuvem→nuvem, cache criptografado persistente, monitoramento por processo com PID real, locks distribuídos e compartilhamento LAN. Linux e Android permanecem roadmap. Veja [docs/architecture.md](docs/architecture.md) para as decisões técnicas.

## Instalar e usar (Windows)

1. Pré-requisito: **WinFsp** instalado (<https://winfsp.dev>) — driver de filesystem em modo usuário.
2. Execute `CloudDrive Pro_0.1.0_x64-setup.exe` (gerado em `target/release/bundle/nsis/` pelo `pnpm tauri:build`) — instalação por usuário, sem privilégios de administrador.
3. Abra o CloudDrive Pro: o serviço inicia sozinho e as unidades configuradas montam automaticamente. Fechar a janela mantém tudo rodando na bandeja do sistema; "Sair" no menu da bandeja encerra de verdade.
4. Configurações: autostart no login do Windows (chave Run em HKCU), compartilhamento LAN somente leitura com token, tema e idioma.

## Visão geral da arquitetura

```
apps/desktop (Tauri 2 + React)          apps/android (Fase 7)
        │ cliente IPC                            │ UniFFI
        ▼                                        ▼
crates/daemon (clouddrived) — processo de fundo: montagens, transferências, cache, servidor IPC
        │
        ├── crates/core      tipos de domínio + trait StorageProvider
        ├── crates/auth      OAuth2 + PKCE, cofre de tokens do SO
        ├── crates/settings  SQLite (sqlx) — contas, unidades, filas, histórico
        ├── crates/cache     cache em disco com AES-256-GCM, LRU, TTL
        ├── crates/transfer  controle de banda (token bucket), modelo de filas
        ├── crates/mount     abstração de FS virtual (backends WinFsp/Dokan/FUSE3)
        ├── crates/locking   bloqueio de arquivos multi-dispositivo
        ├── crates/monitor   monitoramento de acesso a arquivos por processo
        └── crates/ipc       protocolo daemon↔UI (named pipes / unix sockets)
```

Princípio central: **a UI é apenas uma cliente do daemon**. Fechar a janela nunca desmonta unidades nem interrompe transferências. Comunicação com as nuvens é sempre direta (HTTPS/TLS) — não existe servidor central.

## Pré-requisitos de desenvolvimento (Windows)

| Ferramenta | Versão verificada | Observação |
|---|---|---|
| Rust (MSVC) | 1.101+ | `rustup` com host `x86_64-pc-windows-msvc` |
| Visual Studio Build Tools | 2026 (MSVC 14.51) | workload C++ + Windows 10/11 SDK |
| Node.js | 24+ | para o frontend da UI desktop |
| pnpm | 12+ | `npm install -g pnpm` |
| WebView2 | presente no Windows 10/11 | exigido pelo Tauri |
| WinFsp | 2026 v2.2 | montagem de unidades (Fase 3) — driver + serviço |
| libclang | pacote pip `libclang` | exigido pelo bindgen do `winfsp-sys` no build — exportar `LIBCLANG_PATH` apontando para `.../site-packages/clang/native` antes de compilar |

## Como compilar e testar

```powershell
# IMPORTANTE: o target-dir é redirecionado para fora do OneDrive em
# .cargo/config.toml — ajuste o caminho para a sua máquina ou exporte
# CARGO_TARGET_DIR. Compilar dentro do OneDrive degrada muito o desempenho.

# testes do núcleo Rust (inclui teste E2E do daemon via IPC real)
cargo test --workspace

# rodar o daemon manualmente (debug em primeiro plano)
cargo run -p clouddrive-daemon --bin clouddrived

# interface desktop
cd apps/desktop
pnpm install
pnpm tauri dev
```

## Problemas conhecidos de ambiente (Windows)

### Smart App Control bloqueia a compilação do Rust

Se `cargo build`/`cargo test` falhar com erro do tipo
`Uma política de Controle de Aplicativo bloqueou este arquivo. (os error 4551)`
em `build_script_build.exe` de crates aleatórios, o **Smart App Control (SAC)**
do Windows está ligado. O SAC bloqueia executáveis recém-compilados sem
reputação na nuvem da Microsoft — e todo script de build do Rust é exatamente
isso. O bloqueio é aleatório (um crate diferente a cada build) e **não existe
lista de exclusões**. Em máquina de desenvolvimento, a solução é desativar o
SAC (decisão irreversível sem reinstalar o Windows; o antivírus Defender e
demais proteções continuam ativos):

```powershell
# executar como administrador, depois reiniciar o PC
reg add "HKLM\SYSTEM\CurrentControlSet\Control\CI\Policy" /v VerifiedAndReputablePolicyState /t REG_DWORD /d 0 /f
```

Confirmação do diagnóstico: eventos 3077/3118 em
`Microsoft-Windows-CodeIntegrity/Operational` no Visualizador de Eventos,
mencionando `cargo.exe` e a Policy ID `{0283ac0f-fff1-49ae-ada1-8a933130cad6}`.

## Estrutura de fases

| Fase | Escopo | Estado |
|---|---|---|
| 1 — Fundação | workspace, crates, SQLite, logs, IPC, shell desktop | **concluída** |
| 2 — Integração com nuvem | OAuth Google/Microsoft real, operações de API | **concluída** |
| 3 — Montagem Windows | backend WinFsp, unidades reais via daemon+IPC, auto-mount, tela de unidades | **concluída** |
| 4 — Transferências e cache | filas, streaming nuvem→nuvem, criptografia | pendente |
| 5 — Recursos avançados | locks distribuídos, monitoramento, compartilhamento LAN | pendente |
| 6 — Linux | FUSE3, pacotes DEB/RPM | pendente |
| 7 — Android | Kotlin + UniFFI + DocumentsProvider | pendente |
| 8 — Distribuição | instaladores, atualização, documentação final | pendente |

## Segurança

- Tokens OAuth vivem exclusivamente no Windows Credential Manager / Secret Service — nunca no SQLite nem em arquivos.
- Cache local criptografado com AES-256-GCM; chave no cofre do SO.
- O pipe IPC local é protegido por token aleatório por usuário.
- Escopos mínimos possíveis para as operações de montagem (ver docs/architecture.md para a justificativa do escopo `drive` completo).

## Licenciamento

MIT — ver [LICENSE](LICENSE). O uso do WinFsp se enquadra na exceção FLOSS do seu licenciamento GPLv3, que exige licença open source no projeto e o aviso de copyright do WinFsp na interface/documentação:

> Este produto inclui componentes do **WinFsp — Windows File System Proxy, Copyright (C) Bill Zissimopoulos** — https://github.com/winfsp/winfsp

Os bindings Rust (`winfsp-rs`, LGPL-3.0) são atendidos por vinculação dinâmica: o binário não embute a DLL — carrega `winfsp-x64.dll` em runtime via delay-load, e o código-fonte completo deste projeto é público, permitindo o relinking exigido pela LGPL.
