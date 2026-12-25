# CloudDrive Pro — sobe o ambiente de desenvolvimento completo.
# Uso: pwsh scripts/dev.ps1  (a partir da raiz do projeto)
#
# 1. Compila o daemon
# 2. Inicia o daemon em segundo plano (janela separada)
# 3. Sobe a UI desktop em modo dev (vite + webview do Tauri)

$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
$env:PATH = "$env:USERPROFILE\.cargo\bin;$env:PATH"

Write-Host "==> Compilando o daemon..." -ForegroundColor Cyan
cargo build -p clouddrive-daemon --manifest-path "$root\Cargo.toml"
if ($LASTEXITCODE -ne 0) { throw "falha ao compilar o daemon" }

$targetDir = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { "C:\Users\welli\.clouddrive-build\target" }
$daemonExe = Join-Path $targetDir "debug\clouddrived.exe"

Write-Host "==> Iniciando clouddrived em nova janela..." -ForegroundColor Cyan
# WorkingDirectory na raiz do repo: o daemon carrega o .env (credenciais
# OAuth de desenvolvimento) procurando a partir do diretório de trabalho.
Start-Process -FilePath $daemonExe -WorkingDirectory $root

Write-Host "==> Subindo a interface desktop (pnpm tauri dev)..." -ForegroundColor Cyan
Set-Location "$root\apps\desktop"
pnpm tauri dev
