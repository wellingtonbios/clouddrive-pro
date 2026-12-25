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

export const api = {
  getDaemonStatus: () => invoke<DaemonConnectionStatus>("get_daemon_status"),
  startDaemon: () => invoke<string>("start_daemon"),
  listAccounts: () => invoke<Account[]>("list_accounts"),
  listDrives: () => invoke<Drive[]>("list_drives"),
  getSetting: (key: string) => invoke<unknown>("get_setting", { key }),
  setSetting: (key: string, value: unknown) => invoke<void>("set_setting", { key, value }),
  detectFsBackends: () => invoke<BackendAvailability[]>("detect_fs_backends"),
};
