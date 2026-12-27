import { invoke } from "@tauri-apps/api/core";

// Tipos espelhando o protocolo IPC do daemon (crates/ipc).
export interface DaemonStatus {
  version: string;
  uptime_secs: number;
  accounts: number;
  drives_configured: number;
  drives_mounted: number;
  transfers_active: number;
  cache_bytes: number;
}

export interface DaemonConnectionStatus {
  online: boolean;
  status: DaemonStatus | null;
  detail: string | null;
}

export interface BackendAvailability {
  kind: "win_fsp" | "dokan" | "fuse3";
  installed: boolean;
  version: string | null;
  blocker: string | null;
}

export interface Drive {
  id: string;
  label: string;
  letter: string | null;
  mount_dir: string | null;
  kind: string;
  provider: string;
  account_id: string;
  access_mode: "read_write" | "read_only";
  auto_mount: boolean;
}

export interface Account {
  id: string;
  provider: string;
  label: string;
  remote_user: string | null;
  connected_at: string;
}

export interface RemoteFileEntry {
  id: string;
  parent_id: string | null;
  name: string;
  kind: "file" | "folder" | "shortcut";
  size: number;
  mime_type: string | null;
  modified_at: string | null;
  shared: boolean;
}

export interface RemoteFilesPage {
  entries: RemoteFileEntry[];
  next_page: string | null;
}

export interface Quota {
  total_bytes: number | null;
  used_bytes: number | null;
}


export interface AccessEvent {
  at: string;
  drive_id: string;
  path: string;
  pid: number;
  process_name: string | null;
  operation: "read" | "write" | "create" | "delete" | "rename" | "open" | "close" | "list_directory";
  bytes: number;
  success: boolean;
}

export interface TransferTask {
  id: string;
  kind: "upload" | "download" | "copy" | "move";
  source: { account_id: string | null; locator: string; display_path: string };
  destination: { account_id: string | null; locator: string; display_path: string };
  total_bytes: number;
  transferred_bytes: number;
  state: "pending" | "running" | "paused" | "completed" | "failed" | "cancelled";
  error: string | null;
}

export interface TransferHistoryEntry {
  id: string;
  kind: string;
  source_display: string;
  destination_display: string;
  size_bytes: number;
  status: string;
  error: string | null;
  started_at: string;
  finished_at: string;
}

// Eventos do daemon reemitidos pelo shell (campo `kind` em snake_case).
// Campos opcionais conforme a variante — o frontend só lê o que lhe interessa.
export interface DaemonEventPayload {
  kind: string;
  account?: Account;
  provider?: string;
  message?: string;
  id?: string;
  transferred?: number;
  total?: number;
  success?: boolean;
  error?: string | null;
}

export interface LanShareState {
  enabled: boolean;
  port: number;
  token: string;
}

export const api = {
  getDaemonStatus: () => invoke<DaemonConnectionStatus>("get_daemon_status"),
  startDaemon: () => invoke<string>("start_daemon"),
  listAccounts: () => invoke<Account[]>("list_accounts"),
  listDrives: () => invoke<Drive[]>("list_drives"),
  getSetting: (key: string) => invoke<unknown>("get_setting", { key }),
  setSetting: (key: string, value: unknown) => invoke<void>("set_setting", { key, value }),
  getCacheStats: () =>
    invoke<{ used_bytes: number; entries: number; budget_bytes: number; encrypted: boolean; available: boolean }>("get_cache_stats"),
  clearCache: () => invoke<void>("clear_cache"),
  detectFsBackends: () => invoke<BackendAvailability[]>("detect_fs_backends"),
  connectAccount: (provider: string) => invoke<string>("connect_account", { provider }),
  openUrl: (url: string) => invoke<void>("open_url", { url }),
  disconnectAccount: (id: string) => invoke<void>("disconnect_account", { id }),
  listRemoteFiles: (accountId: string, parent?: string) =>
    invoke<RemoteFilesPage>("list_remote_files", { accountId, parent: parent ?? null }),
  getAccountQuota: (accountId: string) => invoke<Quota>("get_account_quota", { accountId }),
  listMounts: () => invoke<string[]>("list_mounts"),
  mountDrive: (id: string) => invoke<void>("mount_drive", { id }),
  unmountDrive: (id: string) => invoke<void>("unmount_drive", { id }),
  deleteDrive: (id: string) => invoke<void>("delete_drive", { id }),
  createDrive: (accountId: string, letter: string) => invoke<string>("create_drive", { accountId, letter }),
  setDriveAutomount: (id: string, enabled: boolean) => invoke<void>("set_drive_automount", { id, enabled }),
  copyRemoteFile: (sourceAccount: string, sourceFile: string, destAccount: string, destFolder: string, isMove = false) =>
    invoke<string>("copy_remote_file", { sourceAccount, sourceFile, destAccount, destFolder, isMove }),
  listTransfers: () => invoke<TransferTask[]>("list_transfers"),
  cancelTransfer: (id: string) => invoke<void>("cancel_transfer", { id }),
  listTransferHistory: () => invoke<TransferHistoryEntry[]>("list_transfer_history"),
  setTransferLimits: (downloadBps: number, uploadBps: number) =>
    invoke<void>("set_transfer_limits", { downloadBps, uploadBps }),
  listAccessEvents: () => invoke<AccessEvent[]>("list_access_events"),
  getLanShare: () => invoke<LanShareState>("get_lan_share"),
  setLanShare: (enabled: boolean) => invoke<void>("set_lan_share", { enabled }),
  getAutostart: () => invoke<boolean>("get_autostart"),
  setAutostart: (enabled: boolean) => invoke<void>("set_autostart", { enabled }),
};
