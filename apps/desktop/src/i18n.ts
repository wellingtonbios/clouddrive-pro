import i18n from "i18next";
import { initReactI18next } from "react-i18next";

// Idiomas exigidos pela especificação (seção 15): português e inglês.
// pt-BR é o padrão do produto.
const resources = {
  "pt-BR": {
    translation: {
      app: { name: "CloudDrive Pro" },
      nav: {
        overview: "Visão geral",
        drives: "Minhas unidades",
        accounts: "Contas conectadas",
        transfers: "Transferências",
        cache: "Cache",
        monitoring: "Monitoramento",
        devices: "Dispositivos",
        sharing: "Compartilhamento",
        security: "Segurança",
        settings: "Configurações",
      },
      dashboard: {
        daemon: "Serviço em segundo plano",
        online: "Em execução",
        offline: "Parado",
        start: "Iniciar serviço",
        starting: "Iniciando…",
        accounts: "Contas conectadas",
        drivesMounted: "Unidades montadas",
        drivesConfigured: "Unidades configuradas",
        transfersActive: "Transferências ativas",
        downloadSpeed: "Velocidade de download",
        uploadSpeed: "Velocidade de upload",
        uptime: "Tempo de atividade",
        version: "Versão do serviço",
        offlineHint:
          "O serviço em segundo plano não está em execução. Ele é quem mantém as unidades montadas e as transferências — inicie-o para continuar.",
      },
      common: {
        comingInPhase: "Esta funcionalidade será implementada na {{phase}}.",
        empty: "Nenhum item por enquanto.",
        retry: "Tentar novamente",
        save: "Salvar",
        cancel: "Cancelar",
        close: "Fechar",
      },
      drives: {
        title: "Minhas unidades",
        empty: "Nenhuma unidade configurada ainda.",
        emptyHint:
          "As unidades são criadas após conectar uma conta de nuvem (Fase 2) e a montagem real no Explorador de Arquivos chega na Fase 3.",
        letter: "Letra",
        provider: "Provedor",
        mode: "Permissão",
        readwrite: "Leitura e escrita",
        readonly: "Somente leitura",
      },
      accounts: {
        title: "Contas conectadas",
        empty: "Nenhuma conta conectada ainda.",
        emptyHint:
          "Conecte seu Google Drive ou OneDrive — o navegador abrirá para você autorizar o acesso diretamente com o provedor.",
        connectGoogle: "Conectar Google Drive",
        connectOneDrive: "Conectar OneDrive",
        waitingBrowser:
          "Autorize no navegador que acabou de abrir — esta janela atualiza sozinha quando a conexão concluir.",
        disconnect: "Desconectar",
        browseFiles: "Ver arquivos",
        hideFiles: "Ocultar arquivos",
        loading: "Carregando…",
        folderEmpty: "Pasta vazia.",
      },
      transfers: {
        title: "Transferências",
        empty: "Nenhuma transferência em andamento.",
        hint: "O motor de transferências com filas, retomada e controle de banda chega na Fase 4.",
      },
      cachePage: {
        title: "Cache",
        hint: "O cache inteligente com criptografia AES-256-GCM será configurável aqui na Fase 4.",
      },
      monitoring: {
        title: "Monitoramento",
        hint: "O monitoramento de processos que acessam as unidades (seção 9 da especificação) chega na Fase 5, junto com a montagem real.",
      },
      devices: {
        title: "Dispositivos",
        empty: "Nenhum dispositivo registrado ainda.",
        hint: "O registro e a sincronização de configurações entre dispositivos chegam na Fase 5.",
      },
      sharing: {
        title: "Compartilhamento",
        hint: "O compartilhamento de unidades na rede local (WebDAV/HTTPS) chega na Fase 5.",
      },
      security: {
        title: "Segurança",
        tokenStorage: "Armazenamento de tokens",
        tokenStorageDesc:
          "Os tokens OAuth das suas contas ficam no Cofre de Credenciais do Windows — nunca no banco de dados nem em arquivos de texto.",
        cacheEncryption: "Criptografia do cache",
        cacheEncryptionDesc:
          "Arquivos temporários do cache são criptografados com AES-256-GCM. A chave fica no cofre do sistema operacional.",
        tls: "Comunicação",
        tlsDesc: "Toda comunicação com Google e Microsoft usa TLS 1.2 ou superior, diretamente do seu dispositivo.",
        noServer: "Sem servidor central",
        noServerDesc: "Seus arquivos e credenciais nunca passam por servidores nossos — não existem servidores nossos.",
      },
      settingsPage: {
        title: "Configurações",
        language: "Idioma",
        languageDesc: "Idioma da interface (salvo no serviço, sincronizado entre janelas)",
        theme: "Tema",
        themeLight: "Claro",
        themeDark: "Escuro",
        diagnostics: "Diagnóstico",
        backends: "Backends de disco virtual detectados",
        installed: "instalado",
        notInstalled: "não instalado",
        version: "versão",
      },
    },
  },
  en: {
    translation: {
      app: { name: "CloudDrive Pro" },
      nav: {
        overview: "Overview",
        drives: "My drives",
        accounts: "Connected accounts",
        transfers: "Transfers",
        cache: "Cache",
        monitoring: "Monitoring",
        devices: "Devices",
        sharing: "Sharing",
        security: "Security",
        settings: "Settings",
      },
      dashboard: {
        daemon: "Background service",
        online: "Running",
        offline: "Stopped",
        start: "Start service",
        starting: "Starting…",
        accounts: "Connected accounts",
        drivesMounted: "Mounted drives",
        drivesConfigured: "Configured drives",
        transfersActive: "Active transfers",
        downloadSpeed: "Download speed",
        uploadSpeed: "Upload speed",
        uptime: "Uptime",
        version: "Service version",
        offlineHint:
          "The background service is not running. It keeps your drives mounted and transfers going — start it to continue.",
      },
      common: {
        comingInPhase: "This feature will be implemented in {{phase}}.",
        empty: "No items yet.",
        retry: "Retry",
        save: "Save",
        cancel: "Cancel",
        close: "Close",
      },
      drives: {
        title: "My drives",
        empty: "No drives configured yet.",
        emptyHint:
          "Drives are created after connecting a cloud account (Phase 2); real mounting in File Explorer arrives in Phase 3.",
        letter: "Letter",
        provider: "Provider",
        mode: "Permission",
        readwrite: "Read and write",
        readonly: "Read-only",
      },
      accounts: {
        title: "Connected accounts",
        empty: "No accounts connected yet.",
        emptyHint:
          "Connect your Google Drive or OneDrive — the browser will open for you to authorize access directly with the provider.",
        connectGoogle: "Connect Google Drive",
        connectOneDrive: "Connect OneDrive",
        waitingBrowser:
          "Authorize in the browser window that just opened — this window updates itself when the connection completes.",
        disconnect: "Disconnect",
        browseFiles: "Browse files",
        hideFiles: "Hide files",
        loading: "Loading…",
        folderEmpty: "Empty folder.",
      },
      transfers: {
        title: "Transfers",
        empty: "No transfers in progress.",
        hint: "The transfer engine with queues, resume and bandwidth control arrives in Phase 4.",
      },
      cachePage: {
        title: "Cache",
        hint: "The smart cache with AES-256-GCM encryption will be configurable here in Phase 4.",
      },
      monitoring: {
        title: "Monitoring",
        hint: "Monitoring of processes accessing the drives (spec section 9) arrives in Phase 5, together with real mounting.",
      },
      devices: {
        title: "Devices",
        empty: "No devices registered yet.",
        hint: "Device registration and settings sync across devices arrive in Phase 5.",
      },
      sharing: {
        title: "Sharing",
        hint: "LAN drive sharing (WebDAV/HTTPS) arrives in Phase 5.",
      },
      security: {
        title: "Security",
        tokenStorage: "Token storage",
        tokenStorageDesc:
          "Your accounts' OAuth tokens live in the Windows Credential Manager — never in the database or plain text files.",
        cacheEncryption: "Cache encryption",
        cacheEncryptionDesc:
          "Temporary cache files are encrypted with AES-256-GCM. The key lives in the operating system's secure storage.",
        tls: "Communication",
        tlsDesc: "All communication with Google and Microsoft uses TLS 1.2 or higher, directly from your device.",
        noServer: "No central server",
        noServerDesc: "Your files and credentials never pass through our servers — there are no servers of ours.",
      },
      settingsPage: {
        title: "Settings",
        language: "Language",
        languageDesc: "Interface language (saved in the service, synced across windows)",
        theme: "Theme",
        themeLight: "Light",
        themeDark: "Dark",
        diagnostics: "Diagnostics",
        backends: "Detected virtual disk backends",
        installed: "installed",
        notInstalled: "not installed",
        version: "version",
      },
    },
  },
};

i18n.use(initReactI18next).init({
  resources,
  lng: "pt-BR",
  fallbackLng: "en",
  interpolation: { escapeValue: false },
});

export default i18n;
