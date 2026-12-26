//! Backend WinFsp: traduz chamadas do kernel Windows para `FileSystemOps`.
//!
//! ## Ponte sync↔async
//!
//! O WinFsp invoca os callbacks em threads dispatcher nativas (fora de
//! qualquer runtime tokio). Cada operação usa `Handle::block_on` para executar
//! o futuro da camada de nuvem no runtime multi-thread do processo. Isso é o
//! uso documentado de `block_on` — as threads dispatcher bloqueiam, os workers
//! tokio executam o I/O de rede. Nunca é chamado dentro de uma task tokio,
//! portanto não há risco de deadlock por reentrada.
//!
//! ## Semântica
//!
//! - Handles carregam o caminho normalizado; operações subsequentes resolvem
//!   pelo caminho (nuvem não tem handles). Renomeações externas invalidam
//!   handles abertos — limitação aceita da PoC, o refresh da sessão reabre.
//! - `read_directory` materializa a listagem completa no primeiro acesso do
//!   handle e a serve paginada respeitando o marker — iteração estável sem
//!   tempestade de requisições (Explorer enumera em lotes pequenos).
//! - Escrita: `write` acumula no write-back do CloudFs; `flush` consolida na
//!   nuvem com erro propagado; `cleanup` tenta flush final best-effort para
//!   aplicações que fecham sem flush explícito.

#![cfg(windows)]

use async_trait::async_trait;
use clouddrive_core::Error;
use parking_lot::Mutex;
use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use tracing::{debug, warn};
use widestring::U16CStr;
use windows::Win32::Foundation::{
    STATUS_ACCESS_DENIED, STATUS_DIRECTORY_NOT_EMPTY, STATUS_DISK_FULL, STATUS_END_OF_FILE,
    STATUS_INVALID_DEVICE_REQUEST, STATUS_INVALID_PARAMETER, STATUS_MEDIA_WRITE_PROTECTED,
    STATUS_OBJECT_NAME_COLLISION, STATUS_OBJECT_NAME_INVALID, STATUS_OBJECT_NAME_NOT_FOUND,
    STATUS_UNEXPECTED_NETWORK_ERROR,
};
use windows::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows::Win32::Security::{GetSecurityDescriptorLength, PSECURITY_DESCRIPTOR};
use windows::core::PCWSTR;
use winfsp::constants::FspCleanupFlags;
use winfsp::filesystem::{
    DirInfo, DirMarker, FileInfo, FileSecurity, FileSystemContext, OpenFileInfo, VolumeInfo,
    WideNameInfo,
};
use winfsp::host::{DebugMode, FileSystemHost, FileSystemParams, FineGuard, VolumeParams};
use winfsp::{FspError, Result as FspResult};

use crate::ops::{CallerContext, DirEntry, FileSystemOps, FsStat};

/// PID do processo originário da operação corrente, conforme exposto pelo
/// WinFsp (válido em Create/Open/Rename — retorna 0 nas demais). O TLS do
/// contexto de operação é mantido pelo executor async do winfsp-rs durante
/// o poll, então a chamada é segura dentro do corpo das operações.
#[cfg(windows)]
fn capture_originator_pid() -> u32 {
    // Segurança: função pura de leitura do TLS do WinFsp, sem efeitos
    // colaterais — documentada como válida durante o processamento da requisição.
    unsafe { winfsp_sys::FspFileSystemOperationProcessIdF() }
}

#[cfg(not(windows))]
fn capture_originator_pid() -> u32 {
    0
}
use crate::{BackendAvailability, BackendKind, MountBackend, MountHandle, MountOptions};

const FILE_ATTRIBUTE_DIRECTORY_U32: u32 = 0x10;
const FILE_ATTRIBUTE_ARCHIVE_U32: u32 = 0x20;
const FILE_DIRECTORY_FILE: u32 = 0x1;
const BACKSLASH: u16 = b'\\' as u16;
/// Epoch Unix→FILETIME: 11.644.473.600 segundos, em unidades de 100ns.
const UNIX_FILETIME_DELTA: u64 = 116_444_736_000_000_000;

/// SDDL da raiz: controle total para SYSTEM, Administrators e Everyone.
/// Num volume de nuvem pessoal o acesso real já é mediado pela conta —
/// as ACLs locais existem para não quebrar aplicativos que as consultam.
const ROOT_SDDL: &str = "O:BAG:BAD:P(A;;FA;;;SY)(A;;FA;;;BA)(A;;FA;;;WD)";

fn unix_to_filetime(unix: i64) -> u64 {
    if unix <= 0 {
        return 0;
    }
    (unix as u64).saturating_mul(10_000_000) + UNIX_FILETIME_DELTA
}

fn system_time_filetime() -> u64 {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    unix_to_filetime(now as i64)
}

/// Converte o erro unificado do núcleo para NTSTATUS coerente com o motivo.
fn map_error(err: &Error) -> FspError {
    let status = match err {
        Error::NotFound(_) => STATUS_OBJECT_NAME_NOT_FOUND.0,
        Error::AlreadyExists(_) => STATUS_OBJECT_NAME_COLLISION.0,
        Error::InvalidInput(_) => STATUS_OBJECT_NAME_INVALID.0,
        Error::PermissionDenied(_) | Error::NotAuthenticated | Error::TokenInvalid => {
            STATUS_ACCESS_DENIED.0
        }
        Error::Unsupported(_) => STATUS_INVALID_DEVICE_REQUEST.0,
        Error::CacheFull => STATUS_DISK_FULL.0,
        Error::Network(_) | Error::Offline | Error::RateLimited { .. } => {
            STATUS_UNEXPECTED_NETWORK_ERROR.0
        }
        _ => STATUS_INVALID_PARAMETER.0,
    };
    FspError::NTSTATUS(status)
}

fn stat_to_file_info(stat: &FsStat, readonly: bool) -> FileInfo {
    let attrs = if stat.is_dir {
        FILE_ATTRIBUTE_DIRECTORY_U32
    } else if readonly {
        FILE_ATTRIBUTE_ARCHIVE_U32 | 0x1 // FILE_ATTRIBUTE_READONLY
    } else {
        FILE_ATTRIBUTE_ARCHIVE_U32
    };
    let mtime = unix_to_filetime(stat.modified_unix);
    let ctime = unix_to_filetime(stat.created_unix);
    FileInfo {
        file_attributes: attrs,
        reparse_tag: 0,
        allocation_size: stat.size.div_ceil(4096) * 4096,
        file_size: stat.size,
        creation_time: if ctime > 0 { ctime } else { mtime },
        last_access_time: mtime,
        last_write_time: mtime,
        change_time: mtime,
        index_number: 0,
        hard_links: 0,
        ea_size: 0,
    }
}

fn u16cstr_to_string(s: &U16CStr) -> String {
    String::from_utf16_lossy(s.as_slice())
}

fn set_normalized_name(file_info: &mut OpenFileInfo, path: &str) {
    let wide: Vec<u16> = path.encode_utf16().collect();
    file_info.set_normalized_name(&wide, Some(BACKSLASH));
}

/// Listagem materializada de um diretório: pares (nome UTF-16, metadados).
type DirEntries = Vec<(Vec<u16>, FileInfo)>;

/// Handle de arquivo aberto: carrega o caminho normalizado e o estado da
/// enumeração de diretório em andamento.
pub struct CloudHandle {
    /// Caminho mutável: rename atualiza o handle aberto para operações
    /// subsequentes atingirem o novo nome (dança salvar-como do Office).
    path: parking_lot::RwLock<String>,
    /// PID do processo que abriu/criou — atribui leituras e escritas
    /// subsequentes ao aplicativo real (WinFsp só informa PID em create/open).
    pid: u32,
    is_dir: bool,
    /// Listagem materializada do diretório (nome UTF-16, FileInfo) na ordem
    /// em que deve ser servida; `.` e `..` ocupam as duas primeiras posições.
    dir_entries: Mutex<Option<DirEntries>>,
    /// Escritas passaram por este handle — cleanup decidirá o flush final.
    modified: AtomicBool,
}

/// Contexto do sistema de arquivos apresentado ao WinFsp.
pub struct CloudFsContext {
    ops: Arc<dyn FileSystemOps>,
    runtime: tokio::runtime::Handle,
    security: Vec<u8>,
    volume_label: Vec<u16>,
    read_only: bool,
}

impl CloudFsContext {
    fn new(
        ops: Arc<dyn FileSystemOps>,
        runtime: tokio::runtime::Handle,
        volume_label: &str,
        read_only: bool,
    ) -> FspResult<Self> {
        let security = build_security_descriptor()?;
        Ok(Self {
            ops,
            runtime,
            security,
            volume_label: volume_label.encode_utf16().collect(),
            read_only,
        })
    }

    /// Executa uma operação assíncrona da camada de nuvem na thread dispatcher
    /// do WinFsp, mapeando erros do núcleo para NTSTATUS.
    fn run<F, T>(&self, fut: F) -> FspResult<T>
    where
        F: std::future::Future<Output = clouddrive_core::Result<T>>,
    {
        self.runtime.block_on(fut).map_err(|e| {
            debug!(erro = %e, "operação de nuvem falhou");
            map_error(&e)
        })
    }

    fn write_guard(&self) -> FspResult<()> {
        if self.read_only {
            Err(FspError::NTSTATUS(STATUS_MEDIA_WRITE_PROTECTED.0))
        } else {
            Ok(())
        }
    }
}

/// Constrói o descritor de segurança compartilhado a partir do SDDL.
fn build_security_descriptor() -> FspResult<Vec<u8>> {
    let sddl: Vec<u16> = ROOT_SDDL.encode_utf16().chain(std::iter::once(0)).collect();
    let mut sd = PSECURITY_DESCRIPTOR::default();
    let ok = unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            PCWSTR(sddl.as_ptr()),
            SDDL_REVISION_1,
            &mut sd,
            None,
        )
    };
    if ok.is_err() {
        return Err(FspError::NTSTATUS(STATUS_INVALID_PARAMETER.0));
    }
    let len = unsafe { GetSecurityDescriptorLength(sd) } as usize;
    let bytes = unsafe { std::slice::from_raw_parts(sd.0 as *const u8, len) }.to_vec();
    unsafe {
        let _ = windows::Win32::Foundation::LocalFree(Some(windows::Win32::Foundation::HLOCAL(sd.0)));
    }
    Ok(bytes)
}

impl FileSystemContext for CloudFsContext {
    type FileContext = CloudHandle;

    /// Porta de entrada de toda resolução de nome: o kernel pergunta
    /// atributos e segurança antes de abrir/criar qualquer caminho.
    fn get_security_by_name(
        &self,
        file_name: &U16CStr,
        security_descriptor: Option<&mut [std::ffi::c_void]>,
        _reparse_point_resolver: impl FnOnce(&U16CStr) -> Option<FileSecurity>,
    ) -> FspResult<FileSecurity> {
        let path = u16cstr_to_string(file_name);
        let caller = CallerContext { pid: capture_originator_pid() };
        let stat = self.run(async { self.ops.stat(&path, caller).await })?;

        let attributes = if stat.is_dir {
            FILE_ATTRIBUTE_DIRECTORY_U32
        } else {
            FILE_ATTRIBUTE_ARCHIVE_U32
        };
        let sd_len = self.security.len() as u64;
        if let Some(buffer) = security_descriptor {
            if (buffer.len() as u64) >= sd_len {
                unsafe {
                    std::ptr::copy_nonoverlapping(
                        self.security.as_ptr(),
                        buffer.as_mut_ptr() as *mut u8,
                        self.security.len(),
                    );
                }
            }
        }
        Ok(FileSecurity {
            reparse: false,
            sz_security_descriptor: sd_len,
            attributes,
        })
    }

    fn open(
        &self,
        file_name: &U16CStr,
        _create_options: u32,
        _granted_access: u32,
        file_info: &mut OpenFileInfo,
    ) -> FspResult<Self::FileContext> {
        let path = u16cstr_to_string(file_name);
        let caller = CallerContext { pid: capture_originator_pid() };
        let stat = self.run(async { self.ops.stat(&path, caller).await })?;

        *file_info.as_mut() = stat_to_file_info(&stat, self.read_only);
        set_normalized_name(file_info, &crate::cloudfs::normalize_path(&path));
        debug!(path = %path, "open");
        Ok(CloudHandle {
            path: parking_lot::RwLock::new(crate::cloudfs::normalize_path(&path)),
            pid: caller.pid,
            is_dir: stat.is_dir,
            dir_entries: Mutex::new(None),
            modified: AtomicBool::new(false),
        })
    }

    fn create(
        &self,
        file_name: &U16CStr,
        create_options: u32,
        _granted_access: u32,
        _file_attributes: u32,
        _security_descriptor: Option<&[std::ffi::c_void]>,
        _allocation_size: u64,
        _extra_buffer: Option<&[u8]>,
        _extra_buffer_is_reparse_point: bool,
        file_info: &mut OpenFileInfo,
    ) -> FspResult<Self::FileContext> {
        self.write_guard()?;
        let path = crate::cloudfs::normalize_path(&u16cstr_to_string(file_name));
        let is_dir = (create_options & FILE_DIRECTORY_FILE) != 0;
        let caller = CallerContext { pid: capture_originator_pid() };

        if is_dir {
            self.run(async { self.ops.create_dir(&path, caller).await })?;
        } else {
            self.run(async { self.ops.create_file(&path, caller).await })?;
        }

        let stat = self.run(async { self.ops.stat(&path, caller).await })?;
        *file_info.as_mut() = stat_to_file_info(&stat, false);
        set_normalized_name(file_info, &path);
        debug!(path = %path, is_dir, "create");
        Ok(CloudHandle {
            path: parking_lot::RwLock::new(path),
            pid: caller.pid,
            is_dir,
            dir_entries: Mutex::new(None),
            modified: AtomicBool::new(true),
        })
    }

    fn close(&self, _context: Self::FileContext) {}

    /// Notificação de fechamento iminente: delete diferido e flush final.
    /// Cleanup não pode reportar erro — por isso o flush de verdade acontece
    /// no callback `flush`; aqui é só a rede de segurança para aplicações
    /// que fecham sem flush explícito (muitas fazem isso).
    fn cleanup(&self, context: &Self::FileContext, _file_name: Option<&U16CStr>, flags: u32) {
        let caller = CallerContext { pid: capture_originator_pid() };
        let ops = self.ops.clone();

        if FspCleanupFlags::FspCleanupDelete.is_flagged(flags) {
            let path = context.path.read().clone();
            let is_dir = context.is_dir;
            let result = self.runtime.block_on(async move {
                if is_dir {
                    ops.delete_dir(&path, caller).await
                } else {
                    ops.delete_file(&path, caller).await
                }
            });
            if let Err(e) = result {
                warn!(path = %context.path.read(), erro = %e, "cleanup: delete falhou");
            }
            return;
        }

        // Flush final best-effort quando o handle foi modificado — erros aqui
        // não podem ser reportados ao aplicativo (já teriam falhado no flush
        // explícito, se o aplicativo o fizesse).
        if context.modified.load(Ordering::SeqCst) && !context.is_dir {
            let path = context.path.read().clone();
            let result = self.runtime.block_on(async move { ops.flush(&path, caller).await });
            if let Err(e) = result {
                warn!(path = %context.path.read(), erro = %e, "cleanup: flush final falhou — dados podem não ter subido");
            }
        }
    }

    fn read(
        &self,
        context: &Self::FileContext,
        buffer: &mut [u8],
        offset: u64,
    ) -> FspResult<u32> {
        let direct = capture_originator_pid();
        let caller = CallerContext { pid: if direct != 0 { direct } else { context.pid } };
        let path = context.path.read().clone();
        let len = buffer.len();
        let ops = self.ops.clone();
        let data = self.run(async move { ops.read(&path, offset, len, caller).await })?;
        if data.is_empty() {
            // Fim de arquivo neste offset: o kernel espera o status exato.
            return Err(FspError::NTSTATUS(STATUS_END_OF_FILE.0));
        }
        buffer[..data.len()].copy_from_slice(&data);
        Ok(data.len() as u32)
    }

    fn write(
        &self,
        context: &Self::FileContext,
        buffer: &[u8],
        offset: u64,
        write_to_eof: bool,
        _constrained_io: bool,
        file_info: &mut FileInfo,
    ) -> FspResult<u32> {
        self.write_guard()?;
        let direct = capture_originator_pid();
        let caller = CallerContext { pid: if direct != 0 { direct } else { context.pid } };
        let path = context.path.read().clone();

        // write_to_eof: anexar — resolve o tamanho atual da verdade da sessão.
        let effective_offset = if write_to_eof {
            let stat = self.run(async { self.ops.stat(&path, caller).await })?;
            stat.size
        } else {
            offset
        };

        let data = buffer.to_vec();
        let written = self.run({
            let path = path.clone();
            async move { self.ops.write(&path, effective_offset, &data, caller).await }
        })?;
        context.modified.store(true, Ordering::SeqCst);

        let stat = self.run(async { self.ops.stat(&path, caller).await })?;
        *file_info = stat_to_file_info(&stat, false);
        Ok(written as u32)
    }

    fn flush(&self, context: Option<&Self::FileContext>, file_info: &mut FileInfo) -> FspResult<()> {
        let Some(handle) = context else { return Ok(()) };
        if handle.is_dir {
            return Ok(());
        }
        let caller = CallerContext { pid: capture_originator_pid() };
        let path = handle.path.read().clone();
        self.run(async move { self.ops.flush(&path, caller).await })?;
        let path = handle.path.read().clone();
        let stat = self.run(async move { self.ops.stat(&path, caller).await })?;
        *file_info = stat_to_file_info(&stat, false);
        debug!(path = %handle.path.read(), "flush consolidado na nuvem");
        Ok(())
    }

    fn get_file_info(
        &self,
        context: &Self::FileContext,
        file_info: &mut FileInfo,
    ) -> FspResult<()> {
        let caller = CallerContext { pid: capture_originator_pid() };
        let path = context.path.read().clone();
        let stat = self.run(async move { self.ops.stat(&path, caller).await })?;
        *file_info = stat_to_file_info(&stat, self.read_only);
        Ok(())
    }

    fn set_basic_info(
        &self,
        _context: &Self::FileContext,
        _file_attributes: u32,
        _creation_time: u64,
        _last_access_time: u64,
        _last_write_time: u64,
        _change_time: u64,
        file_info: &mut FileInfo,
    ) -> FspResult<()> {
        // Nuvens não expõem escrita de timestamps arbitrários de forma
        // consistente. Aceitar silenciosamente preserva a compatibilidade —
        // copiadores e o próprio Explorer gravam tempos rotineiramente e
        // falhariam em massa se recusássemos. O mtime real é o do upload.
        let caller = CallerContext { pid: capture_originator_pid() };
        let path = _context.path.read().clone();
        let stat = self.run(async move { self.ops.stat(&path, caller).await })?;
        *file_info = stat_to_file_info(&stat, self.read_only);
        Ok(())
    }

    fn set_file_size(
        &self,
        context: &Self::FileContext,
        new_size: u64,
        set_allocation_size: bool,
        file_info: &mut FileInfo,
    ) -> FspResult<()> {
        self.write_guard()?;
        // allocation size é detalhe físico — só o EOF lógico importa na nuvem.
        if set_allocation_size {
            return Ok(());
        }
        let caller = CallerContext { pid: capture_originator_pid() };
        let path = context.path.read().clone();
        self.run(async move { self.ops.truncate(&path, new_size, caller).await })?;
        context.modified.store(true, Ordering::SeqCst);
        let path = context.path.read().clone();
        let stat = self.run(async move { self.ops.stat(&path, caller).await })?;
        *file_info = stat_to_file_info(&stat, false);
        Ok(())
    }

    fn overwrite(
        &self,
        context: &Self::FileContext,
        _file_attributes: u32,
        _replace_file_attributes: bool,
        _allocation_size: u64,
        _extra_buffer: Option<&[u8]>,
        file_info: &mut FileInfo,
    ) -> FspResult<()> {
        self.write_guard()?;
        let direct = capture_originator_pid();
        let caller = CallerContext { pid: if direct != 0 { direct } else { context.pid } };
        let path = context.path.read().clone();
        self.run(async move { self.ops.truncate(&path, 0, caller).await })?;
        context.modified.store(true, Ordering::SeqCst);
        let path = context.path.read().clone();
        let stat = self.run(async move { self.ops.stat(&path, caller).await })?;
        *file_info = stat_to_file_info(&stat, false);
        debug!(path = %context.path.read(), "overwrite (truncado)");
        Ok(())
    }

    fn rename(
        &self,
        context: &Self::FileContext,
        _file_name: &U16CStr,
        new_file_name: &U16CStr,
        replace_if_exists: bool,
    ) -> FspResult<()> {
        self.write_guard()?;
        let caller = CallerContext { pid: capture_originator_pid() };
        let from = context.path.read().clone();
        let to = crate::cloudfs::normalize_path(&u16cstr_to_string(new_file_name));

        if replace_if_exists {
            // Windows exige substituição atômica; a nuvem não a tem — a
            // aproximação honesta é remover o destino antes. Conflitos de
            // pasta não-vazia são recusados pelo provedor.
            if let Ok(target) = self.run(async { self.ops.stat(&to, caller).await }) {
                let is_dir = target.is_dir;
                let to_clone = to.clone();
                let res = self.run(async move {
                    if is_dir {
                        self.ops.delete_dir(&to_clone, caller).await
                    } else {
                        self.ops.delete_file(&to_clone, caller).await
                    }
                });
                if let Err(e) = res {
                    warn!(erro = ?e, "rename: não consegui remover destino existente");
                    return Err(FspError::NTSTATUS(STATUS_ACCESS_DENIED.0));
                }
            }
        }
        let (from_arg, to_arg) = (from.clone(), to.clone());
        self.run(async move { self.ops.rename(&from_arg, &to_arg, caller).await })?;
        // O handle acompanha o novo nome — escritas/leituras subsequentes
        // neste handle aberto devem atingir o arquivo renomeado.
        *context.path.write() = to.clone();
        debug!(de = %from, para = %to, "rename");
        Ok(())
    }

    fn set_delete(
        &self,
        context: &Self::FileContext,
        _file_name: &U16CStr,
        delete_file: bool,
    ) -> FspResult<()> {
        if !delete_file {
            return Ok(());
        }
        self.write_guard()?;
        let direct = capture_originator_pid();
        let caller = CallerContext { pid: if direct != 0 { direct } else { context.pid } };
        let path = context.path.read().clone();
        // Verificação prévia: pasta não-vazia deve recusar aqui (o Explorer
        // depende do erro neste ponto para abortar antes do cleanup).
        if context.is_dir {
            let entries = self.run(async { self.ops.read_dir(&path, caller).await })?;
            if !entries.is_empty() {
                return Err(FspError::NTSTATUS(STATUS_DIRECTORY_NOT_EMPTY.0));
            }
        }
        Ok(())
    }

    fn read_directory(
        &self,
        context: &Self::FileContext,
        _pattern: Option<&U16CStr>,
        marker: DirMarker,
        buffer: &mut [u8],
    ) -> FspResult<u32> {
        // Materializa a listagem no primeiro acesso do handle.
        {
            let mut entries_guard = context.dir_entries.lock();
            if entries_guard.is_none() {
                let caller = CallerContext { pid: capture_originator_pid() };
                let path = context.path.read().clone();
                let stat_path = path.clone();
                let remote = self.run(async move { self.ops.read_dir(&path, caller).await })?;
                let mut entries: Vec<(Vec<u16>, FileInfo)> = Vec::with_capacity(remote.len() + 2);

                // `.` e `..` — aplicações antigas ainda os esperam.
                let self_path = stat_path.clone();
                let self_stat = self.run(async move { self.ops.stat(&self_path, caller).await })?;
                let dot_info = stat_to_file_info(&self_stat, self.read_only);
                let parent_path = crate::cloudfs::parent_of(&stat_path);
                let parent_stat = self
                    .run(async move { self.ops.stat(&parent_path, caller).await })
                    .unwrap_or(self_stat.clone());
                let dotdot_info = stat_to_file_info(&parent_stat, self.read_only);
                entries.push((vec![b'.' as u16], dot_info));
                entries.push((vec![b'.' as u16, b'.' as u16], dotdot_info));

                for DirEntry { name, is_dir, size, modified_unix, readonly } in remote {
                    let stat = FsStat { is_dir, size, modified_unix, created_unix: modified_unix };
                    entries.push((
                        name.encode_utf16().collect(),
                        stat_to_file_info(&stat, readonly || self.read_only),
                    ));
                }
                *entries_guard = Some(entries);
            }
        }

        let entries_guard = context.dir_entries.lock();
        let entries = entries_guard.as_ref().expect("listagem materializada");

        // Posição inicial: logo após o marker (busca case-insensitive).
        fn lower16(v: &[u16]) -> Vec<u16> {
            v.iter()
                .map(|&c| if (b'A' as u16..=b'Z' as u16).contains(&c) { c + 32 } else { c })
                .collect()
        }
        let start = if marker.is_none() {
            0
        } else {
            let marker_name: Vec<u16> = marker
                .inner_as_cstr()
                .map(|m| m.as_slice().to_vec())
                .unwrap_or_default();
            let marker_lower = lower16(&marker_name);
            match entries
                .iter()
                .position(|(name, _)| lower16(name) == marker_lower)
            {
                Some(idx) => idx + 1,
                None => entries.len(),
            }
        };

        let mut cursor = 0u32;
        let mut dir_info: DirInfo<255> = DirInfo::new();
        for (name, info) in entries.iter().skip(start) {
            dir_info.reset();
            *dir_info.file_info_mut() = info.clone();
            dir_info
                .set_name_raw(name.as_slice())
                .map_err(|_| FspError::NTSTATUS(STATUS_OBJECT_NAME_INVALID.0))?;
            if !dir_info.append_to_buffer(buffer, &mut cursor) {
                return Ok(cursor);
            }
        }
        DirInfo::<255>::finalize_buffer(buffer, &mut cursor);
        Ok(cursor)
    }

    fn get_dir_info_by_name(
        &self,
        context: &Self::FileContext,
        file_name: &U16CStr,
        out_dir_info: &mut DirInfo,
    ) -> FspResult<()> {
        let child_name = u16cstr_to_string(file_name);
        let full = format!(
            "{}\\{}",
            context.path.read().trim_end_matches('\\'),
            child_name
        );
        let caller = CallerContext { pid: capture_originator_pid() };
        let stat = self.run(async { self.ops.stat(&full, caller).await })?;
        out_dir_info.reset();
        *out_dir_info.file_info_mut() = stat_to_file_info(&stat, self.read_only);
        out_dir_info
            .set_name_raw(file_name.as_slice())
            .map_err(|_| FspError::NTSTATUS(STATUS_OBJECT_NAME_INVALID.0))?;
        Ok(())
    }

    fn get_volume_info(&self, out_volume_info: &mut VolumeInfo) -> FspResult<()> {
        let (total, free) = self.run(async { self.ops.volume_stats().await })?;
        out_volume_info.total_size = total;
        out_volume_info.free_size = free;
        let label_os = OsString::from_wide(&self.volume_label);
        out_volume_info.set_volume_label(&label_os);
        Ok(())
    }
}

/// Backend de montagem WinFsp.
pub struct WinfspBackend {
    runtime: tokio::runtime::Handle,
    /// Token de inicialização: a DLL winfsp-x64.dll é carregada da pasta de
    /// instalação (resolvida pelo registro, feature `system`) antes de
    /// qualquer uso — sem isso o delayload falha com STATUS_DLL_NOT_FOUND.
    _init: winfsp::FspInit,
}

impl WinfspBackend {
    pub fn new(runtime: tokio::runtime::Handle) -> Result<Self, Error> {
        load_winfsp_dll()?;
        let init = winfsp::winfsp_init()
            .map_err(|e| Error::Mount(format!("WinFsp não pôde ser carregado — está instalado? {e:?}")))?;
        Ok(Self { runtime, _init: init })
    }
}

/// A DLL do WinFsp não fica no PATH do sistema — vive em `<InstallDir>\bin`.
/// Carregamos explicitamente pelo caminho completo lido do registro; uma vez
/// carregada no processo, os imports delay-loaded do crate resolvem para o
/// mesmo módulo. Isso dispensa o feature `system` do winfsp-rs (que exigiria
/// os headers de desenvolvedor, ausentes numa instalação runtime-only).
fn load_winfsp_dll() -> Result<(), Error> {
    use windows::Win32::System::LibraryLoader::LoadLibraryW;
    use windows::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW};
    use windows::core::w;

    let mut buf = [0u16; 512];
    let mut size = (buf.len() * 2) as u32;
    let mut install_dir: Option<String> = None;
    for subkey in [w!("SOFTWARE\\WOW6432Node\\WinFsp"), w!("SOFTWARE\\WinFsp")] {
        let status = unsafe {
            RegGetValueW(
                HKEY_LOCAL_MACHINE,
                subkey,
                w!("InstallDir"),
                RRF_RT_REG_SZ,
                None,
                Some(buf.as_mut_ptr().cast()),
                Some(&mut size),
            )
        };
        if status.is_ok() {
            let len = size as usize / 2;
            install_dir = Some(String::from_utf16_lossy(&buf[..len.saturating_sub(1)]));
            break;
        }
    }
    let dir = install_dir
        .ok_or_else(|| Error::Mount("WinFsp não encontrado no registro — está instalado?".into()))?;
    let dll = format!("{dir}\\bin\\winfsp-x64.dll");
    let wide: Vec<u16> = dll.encode_utf16().chain(std::iter::once(0)).collect();
    let handle = unsafe { LoadLibraryW(windows::core::PCWSTR(wide.as_ptr())) };
    match handle {
        Ok(_) => {
            debug!(dll = %dll, "winfsp-x64.dll carregada");
            Ok(())
        }
        Err(e) => Err(Error::Mount(format!("falha ao carregar {dll}: {e}"))),
    }
}

#[async_trait]
impl MountBackend for WinfspBackend {
    fn kind(&self) -> BackendKind {
        BackendKind::WinFsp
    }

    fn availability(&self) -> BackendAvailability {
        crate::detect::detect_backends()
            .into_iter()
            .find(|b| b.kind == BackendKind::WinFsp)
            .unwrap_or(BackendAvailability {
                kind: BackendKind::WinFsp,
                installed: false,
                version: None,
                blocker: Some("detecção indisponível".into()),
            })
    }

    async fn mount(
        &self,
        fs: Box<dyn FileSystemOps>,
        options: MountOptions,
    ) -> clouddrive_core::Result<Box<dyn MountHandle>> {
        options.validate()?;
        let ops: Arc<dyn FileSystemOps> = Arc::from(fs);

        let mut volume_params = VolumeParams::new();
        volume_params
            .sector_size(512)
            .sectors_per_allocation_unit(8)
            .volume_creation_time(system_time_filetime())
            .volume_serial_number(0x43445021)
            // Metadados de nuvem mudam por fora — TTL curto no kernel para
            // o Explorer não ficar preso a informação velha demais.
            .file_info_timeout(1000)
            .case_sensitive_search(false)
            .case_preserved_names(true)
            .unicode_on_disk(true)
            .persistent_acls(true)
            .pass_query_directory_filename(true)
            .post_cleanup_when_modified_only(true)
            .filesystem_name("CloudDrive");

        let context = CloudFsContext::new(
            ops,
            self.runtime.clone(),
            &options.volume_label,
            options.read_only,
        )
        .map_err(|e| Error::Mount(format!("falha ao inicializar contexto WinFsp: {e:?}")))?;

        let fs_params = FileSystemParams {
            use_dir_info_by_name: true,
            volume_params,
            debug_mode: DebugMode::none(),
        };

        let mut host =
            FileSystemHost::<CloudFsContext, FineGuard>::new_with_options(fs_params, context)
                .map_err(|e| Error::Mount(format!("falha ao criar host WinFsp: {e:?}")))?;

        let mountpoint = if let Some(letter) = options.drive_letter {
            format!("{}:", letter.to_ascii_uppercase())
        } else if let Some(dir) = &options.mount_dir {
            dir.clone()
        } else {
            return Err(Error::Mount("nem letra de unidade nem diretório informados".into()));
        };

        host.mount(&mountpoint)
            .map_err(|e| Error::Mount(format!("falha ao montar em {mountpoint}: {e:?}")))?;
        host.start()
            .map_err(|e| Error::Mount(format!("falha ao iniciar dispatcher WinFsp: {e:?}")))?;

        debug!(mountpoint = %mountpoint, "unidade WinFsp montada e dispatcher iniciado");
        Ok(Box::new(WinfspMountHandle {
            host: Some(host),
            mountpoint,
        }))
    }
}

/// Handle de montagem WinFsp: `unmount` para o dispatcher e desmonta.
/// Idempotente — montagens parciais não devem vazar.
struct WinfspMountHandle {
    host: Option<FileSystemHost<CloudFsContext, FineGuard>>,
    mountpoint: String,
}

#[async_trait]
impl MountHandle for WinfspMountHandle {
    fn mount_point_display(&self) -> String {
        self.mountpoint.clone()
    }

    async fn unmount(mut self: Box<Self>) -> clouddrive_core::Result<()> {
        if let Some(mut host) = self.host.take() {
            host.stop();
            debug!(mountpoint = %self.mountpoint, "unidade WinFsp desmontada");
        }
        Ok(())
    }
}

