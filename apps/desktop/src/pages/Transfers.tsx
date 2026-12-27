import { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { listen } from "@tauri-apps/api/event";
import { api, Account, RemoteFileEntry, TransferTask, TransferHistoryEntry, DaemonEventPayload } from "../api";
import { useAppStore } from "../store";

function formatSize(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  if (bytes < 1024 * 1024 * 1024) return `${(bytes / 1024 / 1024).toFixed(1)} MB`;
  return `${(bytes / 1024 / 1024 / 1024).toFixed(2)} GB`;
}

function stateLabel(state: string, t: (k: string) => string): string {
  const key = `transfers.state.${state}`;
  const label = t(key);
  return label === key ? state : label;
}

// ---------------------------------------------------------------------------
// Navegador remoto reutilizável: escolhe arquivo OU pasta em uma conta.
// ---------------------------------------------------------------------------

interface BrowserProps {
  accountId: string;
  pickMode: "file" | "folder" | "any";
  onPick: (locator: string, name: string, kind: string) => void;
  onClose: () => void;
}

function RemoteBrowser({ accountId, pickMode, onPick, onClose }: BrowserProps) {
  const { t } = useTranslation();
  const [entries, setEntries] = useState<RemoteFileEntry[]>([]);
  // Caminho de navegação: ids de pasta da raiz até a atual.
  const [path, setPath] = useState<{ id: string; name: string }[]>([]);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let cancelled = false;
    setLoading(true);
    setError(null);
    const parent = path.length > 0 ? path[path.length - 1].id : undefined;
    api
      .listRemoteFiles(accountId, parent)
      .then((page) => {
        if (!cancelled) setEntries(page.entries);
      })
      .catch((e) => !cancelled && setError(String(e)))
      .finally(() => !cancelled && setLoading(false));
    return () => {
      cancelled = true;
    };
  }, [accountId, path]);

  const sorted = [...entries].sort((a, b) =>
    (a.kind === "folder") === (b.kind === "folder") ? a.name.localeCompare(b.name) : a.kind === "folder" ? -1 : 1,
  );

  return (
    <div className="flex flex-col gap-2">
      {/* trilha de navegação */}
      <div className="flex flex-wrap items-center gap-1 text-xs text-slate-500">
        <button className="hover:text-brand-600" onClick={() => setPath([])}>
          {t("transfers.root")}
        </button>
        {path.map((seg, i) => (
          <span key={i}>
            {" / "}
            <button className="hover:text-brand-600" onClick={() => setPath(path.slice(0, i + 1))}>
              {seg.name}
            </button>
          </span>
        ))}
      </div>

      <div className="h-56 overflow-y-auto rounded-lg border border-slate-200 dark:border-slate-700">
        {loading && <div className="p-4 text-sm text-slate-400">{t("common.loading")}</div>}
        {error && <div className="p-4 text-sm text-rose-500">{error}</div>}
        {!loading && !error && sorted.length === 0 && (
          <div className="p-4 text-sm text-slate-400">{t("transfers.emptyFolder")}</div>
        )}
        {!loading &&
          !error &&
          sorted.map((item) => {
            const pickable =
              pickMode === "any" ? true : pickMode === "file" ? item.kind !== "folder" : item.kind === "folder";
            return (
              <div
                key={item.id}
                className="flex items-center justify-between border-b border-slate-100 px-3 py-1.5 text-sm last:border-0 dark:border-slate-800"
              >
                <button
                  className="flex-1 truncate text-left hover:text-brand-600"
                  onClick={() => item.kind === "folder" && setPath([...path, { id: item.id, name: item.name }])}
                  disabled={item.kind !== "folder"}
                >
                  {item.kind === "folder" ? "📁 " : "📄 "}
                  {item.name}
                  {item.size != null && (
                    <span className="ml-2 text-xs text-slate-400">{formatSize(item.size)}</span>
                  )}
                </button>
                {pickable && (
                  <button
                    className="ml-2 rounded bg-brand-50 px-2 py-0.5 text-xs font-medium text-brand-700 hover:bg-brand-100 dark:bg-brand-900/40 dark:text-brand-100"
                    onClick={() => onPick(item.id, item.name, item.kind)}
                  >
                    {t("transfers.select")}
                  </button>
                )}
              </div>
            );
          })}
      </div>

      {pickMode === "folder" && (
        <button
          className="self-start rounded-lg bg-brand-600 px-3 py-1.5 text-sm font-medium text-white hover:bg-brand-700"
          onClick={() =>
            onPick(
              path.length > 0 ? path[path.length - 1].id : "root",
              path.length > 0 ? path[path.length - 1].name : "/",
              "folder",
            )
          }
        >
          {t("transfers.useThisFolder")}
        </button>
      )}

      <button className="self-end text-xs text-slate-400 hover:text-slate-600" onClick={onClose}>
        {t("common.cancel")}
      </button>
    </div>
  );
}

// ---------------------------------------------------------------------------
// Assistente de cópia: origem → destino → confirmação.
// ---------------------------------------------------------------------------

interface WizardProps {
  accounts: Account[];
  onDone: () => void;
  onClose: () => void;
}

function CopyWizard({ accounts, onDone, onClose }: WizardProps) {
  const { t } = useTranslation();
  const [srcAccount, setSrcAccount] = useState("");
  const [srcFile, setSrcFile] = useState<{ id: string; name: string; isFolder: boolean } | null>(null);
  const [isMove, setIsMove] = useState(false);
  const [dstAccount, setDstAccount] = useState("");
  const [dstFolder, setDstFolder] = useState<{ id: string; name: string } | null>(null);
  const [browsing, setBrowsing] = useState<"src" | "dst" | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const ready = srcAccount && srcFile && dstAccount && dstFolder && !busy;

  const submit = async () => {
    if (!ready) return;
    setBusy(true);
    setError(null);
    try {
      await api.copyRemoteFile(srcAccount, srcFile!.id, dstAccount, dstFolder!.id, isMove);
      onDone();
    } catch (e) {
      setError(String(e));
      setBusy(false);
    }
  };

  const selectClass =
    "w-full rounded-lg border border-slate-300 bg-white px-3 py-2 text-sm dark:border-slate-600 dark:bg-slate-800";

  return (
    <div className="fixed inset-0 z-50 flex items-center justify-center bg-black/40 p-6">
      <div className="w-full max-w-xl rounded-2xl bg-white p-6 shadow-2xl dark:bg-slate-900">
        <h2 className="mb-4 text-lg font-semibold">{t("transfers.newCopy")}</h2>

        {browsing ? (
          <>
            <div className="mb-2 text-sm font-medium text-slate-500">
              {browsing === "src" ? t("transfers.pickSourceFile") : t("transfers.pickDestFolder")}
            </div>
            <RemoteBrowser
              accountId={browsing === "src" ? srcAccount : dstAccount}
              pickMode={browsing === "src" ? "any" : "folder"}
              onPick={(id, name, kind) => {
                if (browsing === "src") setSrcFile({ id, name, isFolder: kind === "folder" });
                else setDstFolder({ id, name });
                setBrowsing(null);
              }}
              onClose={() => setBrowsing(null)}
            />
          </>
        ) : (
          <div className="flex flex-col gap-4">
            <div>
              <label className="mb-1 block text-xs font-medium uppercase text-slate-500">
                {t("transfers.sourceAccount")}
              </label>
              <select
                className={selectClass}
                value={srcAccount}
                onChange={(e) => {
                  setSrcAccount(e.target.value);
                  setSrcFile(null);
                }}
              >
                <option value="">{t("transfers.chooseAccount")}</option>
                {accounts.map((a) => (
                  <option key={a.id} value={a.id}>
                    {a.label || a.remote_user || a.provider}
                  </option>
                ))}
              </select>
              <button
                className="mt-1 text-xs text-brand-600 hover:underline disabled:text-slate-400"
                disabled={!srcAccount}
                onClick={() => setBrowsing("src")}
              >
                {srcFile ? `${srcFile.isFolder ? "📁" : "📄"} ${srcFile.name}` : t("transfers.pickSourceFile")}
              </button>
            </div>

            <div>
              <label className="mb-1 block text-xs font-medium uppercase text-slate-500">
                {t("transfers.destAccount")}
              </label>
              <select
                className={selectClass}
                value={dstAccount}
                onChange={(e) => {
                  setDstAccount(e.target.value);
                  setDstFolder(null);
                }}
              >
                <option value="">{t("transfers.chooseAccount")}</option>
                {accounts.map((a) => (
                  <option key={a.id} value={a.id}>
                    {a.label || a.remote_user || a.provider}
                  </option>
                ))}
              </select>
              <button
                className="mt-1 text-xs text-brand-600 hover:underline disabled:text-slate-400"
                disabled={!dstAccount}
                onClick={() => setBrowsing("dst")}
              >
                {dstFolder ? `📁 ${dstFolder.name}` : t("transfers.pickDestFolder")}
              </button>
            </div>

            <div>
              <label className="mb-1 block text-xs font-medium uppercase text-slate-500">
                {t("transfers.operation")}
              </label>
              <div className="flex gap-2">
                {([
                  { id: false, label: t("transfers.opCopy") },
                  { id: true, label: t("transfers.opMove") },
                ] as const).map((op) => (
                  <button
                    key={String(op.id)}
                    onClick={() => setIsMove(op.id)}
                    className={`rounded-lg border px-4 py-1.5 text-sm transition-colors ${
                      isMove === op.id
                        ? "border-brand-600 bg-brand-50 text-brand-700 dark:bg-brand-900/40 dark:text-brand-100"
                        : "border-slate-300 text-slate-600 hover:bg-slate-50 dark:border-slate-700 dark:text-slate-300 dark:hover:bg-slate-800"
                    }`}
                  >
                    {op.label}
                  </button>
                ))}
              </div>
              {isMove && (
                <p className="mt-1 text-xs text-amber-600 dark:text-amber-400">{t("transfers.moveWarning")}</p>
              )}
            </div>

            {error && <div className="rounded-lg bg-rose-50 p-3 text-sm text-rose-600 dark:bg-rose-950/40">{error}</div>}

            <div className="flex justify-end gap-2">
              <button
                className="rounded-lg px-4 py-2 text-sm text-slate-500 hover:bg-slate-100 dark:hover:bg-slate-800"
                onClick={onClose}
              >
                {t("common.cancel")}
              </button>
              <button
                className="rounded-lg bg-brand-600 px-4 py-2 text-sm font-medium text-white hover:bg-brand-700 disabled:opacity-40"
                disabled={!ready}
                onClick={submit}
              >
                {busy ? t("common.loading") : t("transfers.enqueue")}
              </button>
            </div>
          </div>
        )}
      </div>
    </div>
  );
}

// ---------------------------------------------------------------------------
// Página principal
// ---------------------------------------------------------------------------

export default function TransfersPage() {
  const { t } = useTranslation();
  const { daemon } = useAppStore();
  const [tasks, setTasks] = useState<TransferTask[]>([]);
  const [history, setHistory] = useState<TransferHistoryEntry[]>([]);
  const [accounts, setAccounts] = useState<Account[]>([]);
  const [wizardOpen, setWizardOpen] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const refresh = () => {
    api.listTransfers().then(setTasks).catch(() => {});
    api.listTransferHistory().then(setHistory).catch(() => {});
  };

  useEffect(() => {
    refresh();
    api.listAccounts().then(setAccounts).catch(() => {});
    const unlisten = listen<DaemonEventPayload>("daemon-event", (ev) => {
      if (ev.payload.kind.startsWith("transfer_")) refresh();
    });
    const interval = setInterval(refresh, 2000);
    return () => {
      unlisten.then((f) => f());
      clearInterval(interval);
    };
  }, []);

  const active = tasks.filter((x) => x.state === "pending" || x.state === "running" || x.state === "paused");

  return (
    <div className="mx-auto max-w-4xl">
      <div className="mb-6 flex items-center justify-between">
        <div>
          <h1 className="text-2xl font-semibold">{t("transfers.title")}</h1>
          <p className="mt-1 text-sm text-slate-500">{t("transfers.subtitle")}</p>
        </div>
        <button
          className="rounded-xl bg-brand-600 px-4 py-2.5 text-sm font-medium text-white shadow-sm hover:bg-brand-700 disabled:opacity-40"
          disabled={!daemon?.online || accounts.length === 0}
          onClick={() => setWizardOpen(true)}
        >
          {t("transfers.newCopy")}
        </button>
      </div>

      {error && <div className="mb-4 rounded-xl bg-rose-50 p-4 text-sm text-rose-600 dark:bg-rose-950/40">{error}</div>}

      {/* fila ativa */}
      <section className="mb-8">
        <h2 className="mb-3 text-sm font-semibold uppercase tracking-wide text-slate-500">
          {t("transfers.queue")}
        </h2>
        {active.length === 0 ? (
          <div className="rounded-xl border border-dashed border-slate-300 p-6 text-center text-sm text-slate-400 dark:border-slate-700">
            {t("transfers.queueEmpty")}
          </div>
        ) : (
          <div className="space-y-2">
            {active.map((task) => {
              const pct = task.total_bytes > 0 ? Math.min(100, (task.transferred_bytes / task.total_bytes) * 100) : 0;
              return (
                <div
                  key={task.id}
                  className="rounded-xl border border-slate-200 bg-white p-4 dark:border-slate-800 dark:bg-slate-900"
                >
                  <div className="mb-2 flex items-center justify-between text-sm">
                    <span className="font-medium">
                      {task.source.display_path} → {task.destination.display_path}
                    </span>
                    <span className="flex items-center gap-2">
                      <span className="text-xs uppercase text-slate-400">{stateLabel(task.state, t)}</span>
                      <button
                        className="text-xs text-rose-500 hover:underline"
                        onClick={() => api.cancelTransfer(task.id).then(refresh).catch((e) => setError(String(e)))}
                      >
                        {t("transfers.cancel")}
                      </button>
                    </span>
                  </div>
                  <div className="h-2 overflow-hidden rounded-full bg-slate-100 dark:bg-slate-800">
                    <div
                      className="h-full rounded-full bg-brand-500 transition-all"
                      style={{ width: `${pct}%` }}
                    />
                  </div>
                  <div className="mt-1 text-xs text-slate-400">
                    {formatSize(task.transferred_bytes)} / {formatSize(task.total_bytes)} ({pct.toFixed(0)}%)
                  </div>
                </div>
              );
            })}
          </div>
        )}
      </section>

      {/* histórico */}
      <section>
        <h2 className="mb-3 text-sm font-semibold uppercase tracking-wide text-slate-500">
          {t("transfers.history")}
        </h2>
        {history.length === 0 ? (
          <div className="rounded-xl border border-dashed border-slate-300 p-6 text-center text-sm text-slate-400 dark:border-slate-700">
            {t("transfers.historyEmpty")}
          </div>
        ) : (
          <div className="overflow-hidden rounded-xl border border-slate-200 dark:border-slate-800">
            <table className="w-full text-sm">
              <thead className="bg-slate-50 text-left text-xs uppercase text-slate-500 dark:bg-slate-800">
                <tr>
                  <th className="px-4 py-2">{t("transfers.colTransfer")}</th>
                  <th className="px-4 py-2">{t("transfers.colSize")}</th>
                  <th className="px-4 py-2">{t("transfers.colStatus")}</th>
                  <th className="px-4 py-2">{t("transfers.colWhen")}</th>
                </tr>
              </thead>
              <tbody>
                {history.map((h) => (
                  <tr key={h.id} className="border-t border-slate-100 dark:border-slate-800">
                    <td className="px-4 py-2">
                      {h.source_display} → {h.destination_display}
                      {h.error && <div className="text-xs text-rose-500">{h.error}</div>}
                    </td>
                    <td className="px-4 py-2 text-slate-500">{formatSize(h.size_bytes)}</td>
                    <td className="px-4 py-2">
                      <span
                        className={`rounded-full px-2 py-0.5 text-xs font-medium ${
                          h.status === "Completed" || h.status === "completed"
                            ? "bg-emerald-50 text-emerald-700 dark:bg-emerald-950/50 dark:text-emerald-300"
                            : "bg-rose-50 text-rose-600 dark:bg-rose-950/50"
                        }`}
                      >
                        {stateLabel(h.status.toLowerCase(), t)}
                      </span>
                    </td>
                    <td className="px-4 py-2 text-xs text-slate-400">
                      {new Date(h.finished_at).toLocaleString()}
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        )}
      </section>

      {wizardOpen && (
        <CopyWizard
          accounts={accounts}
          onClose={() => setWizardOpen(false)}
          onDone={() => {
            setWizardOpen(false);
            refresh();
          }}
        />
      )}
    </div>
  );
}
