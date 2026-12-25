# CloudDrive Pro — executa todas as verificações da fase atual.
# Uso: pwsh scripts/test.ps1  (a partir da raiz do projeto)

$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
$env:PATH = "$env:USERPROFILE\.cargo\bin;$env:PATH"

Write-Host "==> cargo test --workspace" -ForegroundColor Cyan
cargo test --workspace --manifest-path "$root\Cargo.toml"
if ($LASTEXITCODE -ne 0) { throw "testes Rust falharam" }

Write-Host "==> cargo clippy (warnings como erros)" -ForegroundColor Cyan
cargo clippy --workspace --manifest-path "$root\Cargo.toml" -- -D warnings
if ($LASTEXITCODE -ne 0) { throw "clippy reprovou" }

Write-Host "==> build do frontend" -ForegroundColor Cyan
Set-Location "$root\apps\desktop"
pnpm build
if ($LASTEXITCODE -ne 0) { throw "build do frontend falhou" }

# Nota: o shell Tauri (apps/desktop/src-tauri) é membro do workspace Cargo,
# portanto já foi compilado e verificado pelos passos de teste e clippy acima.

Write-Host "`nTudo verde." -ForegroundColor Green
