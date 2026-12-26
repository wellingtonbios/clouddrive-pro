//! Resolução de nome de processo a partir do PID (Windows: Toolhelp/API de
//! processo; demais plataformas: melhor esforço via /proc).

#[cfg(windows)]
pub fn resolve_process_name(pid: u32) -> Option<String> {
    if pid == 0 {
        return None;
    }
    use std::ffi::c_void;

    // Kernel32 — APIs estáveis do Windows, sem dependência de features do
    // crate windows. QueryFullProcessImageNameW devolve o caminho completo;
    // o nome do executável é o último componente.
    #[link(name = "kernel32")]
    extern "system" {
        fn OpenProcess(access: u32, inherit: i32, pid: u32) -> *mut c_void;
        fn CloseHandle(handle: *mut c_void) -> i32;
        fn QueryFullProcessImageNameW(handle: *mut c_void, flags: u32, buf: *mut u16, size: *mut u32) -> i32;
    }

    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            return None;
        }
        let mut buf = [0u16; 1024];
        let mut size = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(handle, 0, buf.as_mut_ptr(), &mut size);
        CloseHandle(handle);
        if ok == 0 || size == 0 {
            return None;
        }
        let path = String::from_utf16_lossy(&buf[..size as usize]);
        // Apenas o nome do executável — WINWORD.EXE, não o caminho completo.
        path.rsplit(['\\', '/']).next().map(str::to_string)
    }
}

#[cfg(not(windows))]
pub fn resolve_process_name(pid: u32) -> Option<String> {
    if pid == 0 {
        return None;
    }
    let comm = std::fs::read_to_string(format!("/proc/{pid}/comm")).ok()?;
    Some(comm.trim().to_string())
}
