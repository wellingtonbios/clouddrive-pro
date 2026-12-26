fn main() {
    // /DELAYLOAD da winfsp-x64.dll: link-args de dependências não propagam
    // para o link final (limitação do cargo), então o crate do binário
    // precisa emitir a diretiva — é o contrato documentado do winfsp-rs.
    // Sem isso a DLL entra na tabela de imports normal e o processo morre
    // na partida com STATUS_DLL_NOT_FOUND em qualquer máquina sem a DLL
    // no PATH (todas — o WinFsp instala em diretório próprio).
    #[cfg(windows)]
    winfsp::build::winfsp_link_delayload();
}
