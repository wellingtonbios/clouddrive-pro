import { useCallback, useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { listen } from "@tauri-apps/api/event";
import { api, Account, Quota, RemoteFileEntry, DaemonEventPayload } from "../api";

type ConnectState =
  | { phase: "idle" }
  | { phase: "waiting"; provider: string }
  | { phase: "error"; message: string };

function formatBytes(n: number | null): string {
  if (n === null) return "—";
  if (n >= 1e12) return `${(n / 1e12).toFixed(2)} TB`;
  if (n >= 1e9) return `${(n / 1e9).toFixed(1)} GB`;
  if (n >= 1e6) return `${(n / 1e6).toFixed(0)} MB`;
  return `${n} B`;
}

export default function AccountsPage() {
  const { t } = useTranslation();
  const [accounts, setAccounts] = useState<Account[]>([]);
  const [connectState, setConnectState] = useState<ConnectState>({ phase: "idle" });
  const [loadError, setLoadError] = useState<string | null>(null);
  const [quotas, setQuotas] = useState<Record<string, Quota | null>>({});
  const [browsing, setBrowsing] = useState<string | null>(null);

  const refresh = useCallback(() => {
    api
      .listAccounts()
      .then(setAccounts)
      .catch((e) => setLoadError(String(e)));
  }, []);

  useEffect(() => {
    refresh();
  }, [refresh]);

  // Eventos do daemon: conclusão/falha da conexão chega por aqui — o fluxo
  // OAuth no navegador é inerentemente assíncrono.
  useEffect(() => {
    const unlisten = listen<DaemonEventPayload>("daemon-event", (ev) => {
      const payload = ev.payload;
      if (payload.kind === "account_connected") {
        setConnectState({ phase: "idle" });
        refresh();
      } else if (payload.kind === "account_connect_failed") {
        setConnectState({ phase: "error", message: payload.message ?? "falha desconhecida" });
      } else if (payload.kind === "account_disconnected") {
        refresh();
      }
    });
    return () => {
      unlisten.then((fn) => fn());
    };
  }, [refresh]);

  // Cota sob demanda por conta — consulta real ao provedor.
  useEffect(() => {
    for (const account of accounts) {
      if (quotas[account.id] === undefined) {
        api
          .getAccountQuota(account.id)
          .then((quota) => setQuotas((q) => ({ ...q, [account.id]: quota })))
          .catch(() => setQuotas((q) => ({ ...q, [account.id]: null })));
      }
    }
  }, [accounts, quotas]);

  const connect = async (provider: string) => {
    setConnectState({ phase: "waiting", provider });
    try {
      const url = await api.connectAccount(provider);
      await api.openUrl(url);
    } catch (e) {
      setConnectState({ phase: "error", message: String(e) });
    }
  };

  const disconnect = async (account: Account) => {
    try {
      await api.disconnectAccount(account.id);
      refresh();
    } catch (e) {
      setConnectState({ phase: "error", message: String(e) });
    }
  };

  return (
    <div>
      <div className="mb-6 flex items-center justify-between">
        <h1 className="text-2xl font-semibold">{t("accounts.title")}</h1>
        <div className="flex gap-2">
          <button
            onClick={() => connect("google")}
            disabled={connectState.phase === "waiting"}
            className="rounded-md bg-white px-3 py-2 text-sm font-medium text-slate-700 shadow-sm ring-1 ring-slate-200 hover:bg-slate-50 disabled:opacity-50 dark:bg-slate-800 dark:text-slate-200 dark:ring-slate-700"
          >
            {t("accounts.connectGoogle")}
          </button>
          <button
            onClick={() => connect("onedrive")}
            disabled={connectState.phase === "waiting"}
            className="rounded-md bg-brand-600 px-3 py-2 text-sm font-medium text-white hover:bg-brand-700 disabled:opacity-50"
          >
            {t("accounts.connectOneDrive")}
          </button>
        </div>
      </div>

      {connectState.phase === "waiting" && (
        <div className="mb-4 rounded-lg border border-brand-200 bg-brand-50 p-4 text-sm text-brand-800 dark:border-brand-800 dark:bg-brand-900/30 dark:text-brand-200">
          {t("accounts.waitingBrowser")}
        </div>
      )}
      {connectState.phase === "error" && (
        <div className="mb-4 flex items-start justify-between rounded-lg border border-red-200 bg-red-50 p-4 text-sm text-red-800 dark:border-red-900 dark:bg-red-950/40 dark:text-red-200">
          <span>{connectState.message}</span>
          <button onClick={() => setConnectState({ phase: "idle" })} className="ml-4 font-medium underline">
            {t("common.close")}
          </button>
        </div>
      )}

      {accounts.length === 0 ? (
        <div className="rounded-lg border border-dashed border-slate-300 bg-white p-10 text-center dark:border-slate-700 dark:bg-slate-900">
          <p className="font-medium text-slate-700 dark:text-slate-300">{t("accounts.empty")}</p>
          <p className="mt-2 text-sm text-slate-500 dark:text-slate-400">{t("accounts.emptyHint")}</p>
          {loadError && <p className="mt-2 text-xs text-slate-400">{loadError}</p>}
        </div>
      ) : (
        <div className="space-y-3">
          {accounts.map((account) => {
            const quota = quotas[account.id];
            return (
              <div
                key={account.id}
                className="rounded-lg border border-slate-200 bg-white dark:border-slate-800 dark:bg-slate-900"
              >
                <div className="flex items-center justify-between p-4">
                  <div>
                    <div className="font-medium">{account.label}</div>
                    <div className="text-sm text-slate-500">
                      {account.provider === "google_drive" ? "Google Drive" : "OneDrive"}
                      {account.remote_user ? ` · ${account.remote_user}` : ""}
                    </div>
                    {quota && quota.total_bytes != null && (
                      <div className="mt-2 w-56">
                        <div className="h-1.5 overflow-hidden rounded-full bg-slate-200 dark:bg-slate-700">
                          <div
                            className="h-full rounded-full bg-brand-500"
                            style={{
                              width: `${Math.min(100, ((quota.used_bytes ?? 0) / quota.total_bytes) * 100)}%`,
                            }}
                          />
                        </div>
                        <div className="mt-1 text-xs text-slate-500">
                          {formatBytes(quota.used_bytes)} / {formatBytes(quota.total_bytes)}
                        </div>
                      </div>
                    )}
                  </div>
                  <div className="flex gap-2">
                    <button
                      onClick={() => setBrowsing(browsing === account.id ? null : account.id)}
                      className="rounded-md px-3 py-1.5 text-sm font-medium text-brand-700 hover:bg-brand-50 dark:text-brand-300 dark:hover:bg-brand-900/30"
                    >
                      {browsing === account.id ? t("accounts.hideFiles") : t("accounts.browseFiles")}
                    </button>
                    <button
                      onClick={() => disconnect(account)}
                      className="rounded-md px-3 py-1.5 text-sm font-medium text-red-600 hover:bg-red-50 dark:text-red-400 dark:hover:bg-red-950/40"
                    >
                      {t("accounts.disconnect")}
                    </button>
                  </div>
                </div>
                {browsing === account.id && <FileBrowser accountId={account.id} />}
              </div>
            );
          })}
        </div>
      )}
    </div>
  );
}

/// Navegador de arquivos remotos — prova real da Fase 2: listagem paginada
/// contra a API da nuvem, com descida em pastas e volta por trilha.
function FileBrowser({ accountId }: { accountId: string }) {
  const { t } = useTranslation();
  // Pilha de navegação: ids de pasta da raiz até a atual (undefined = raiz).
  const [trail, setTrail] = useState<{ id: string | undefined; name: string }[]>([{ id: undefined, name: "/" }]);
  const [entries, setEntries] = useState<RemoteFileEntry[] | null>(null);
  const [error, setError] = useState<string | null>(null);

  const current = trail[trail.length - 1];

  useEffect(() => {
    setEntries(null);
    setError(null);
    api
      .listRemoteFiles(accountId, current.id)
      .then((page) => setEntries(page.entries))
      .catch((e) => setError(String(e)));
  }, [accountId, current]);

  return (
    <div className="border-t border-slate-100 px-4 py-3 dark:border-slate-800">
      <div className="mb-2 flex items-center gap-1 text-xs text-slate-500">
        {trail.map((crumb, i) => (
          <span key={i}>
            {i > 0 && <span className="mx-1">/</span>}
            <button
              className="hover:text-brand-600 hover:underline"
              onClick={() => setTrail(trail.slice(0, i + 1))}
            >
              {crumb.name}
            </button>
          </span>
        ))}
      </div>
      {error && <p className="text-sm text-red-600">{error}</p>}
      {entries === null && !error && <p className="text-sm text-slate-400">{t("accounts.loading")}</p>}
      {entries !== null && entries.length === 0 && <p className="text-sm text-slate-400">{t("accounts.folderEmpty")}</p>}
      {entries !== null && entries.length > 0 && (
        <div className="max-h-72 overflow-y-auto">
          <table className="w-full text-sm">
            <tbody>
              {entries.map((entry) => (
                <tr key={entry.id} className="border-b border-slate-50 last:border-0 dark:border-slate-800/50">
                  <td className="py-1.5 pr-2">
                    {entry.kind === "folder" ? (
                      <button
                        className="font-medium text-brand-700 hover:underline dark:text-brand-300"
                        onClick={() => setTrail([...trail, { id: entry.id, name: entry.name }])}
                      >
                        📁 {entry.name}
                      </button>
                    ) : (
                      <span className="text-slate-700 dark:text-slate-300">
                        {entry.kind === "shortcut" ? "↪" : "📄"} {entry.name}
                      </span>
                    )}
                  </td>
                  <td className="w-24 py-1.5 text-right text-xs text-slate-400">
                    {entry.kind === "file" ? formatBytes(entry.size) : ""}
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      )}
    </div>
  );
}
