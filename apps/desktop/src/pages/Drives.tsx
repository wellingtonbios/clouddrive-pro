import { useCallback, useEffect, useMemo, useState } from "react";
import { useTranslation } from "react-i18next";
import { listen } from "@tauri-apps/api/event";
import { api, Account, Drive, DaemonEventPayload } from "../api";

// Estado transitório por unidade — botões mostram progresso honesto.
type BusyState = Record<string, "mounting" | "unmounting" | undefined>;

const LETTERS = "DEFGHIJKLMNOPQRSTUVWXYZ".split("");

export default function DrivesPage() {
  const { t } = useTranslation();
  const [drives, setDrives] = useState<Drive[]>([]);
  const [accounts, setAccounts] = useState<Account[]>([]);
  const [mounted, setMounted] = useState<string[]>([]);
  const [busy, setBusy] = useState<BusyState>({});
  const [error, setError] = useState<string | null>(null);
  const [showCreate, setShowCreate] = useState(false);
  const [newAccount, setNewAccount] = useState("");
  const [newLetter, setNewLetter] = useState("");
  const [creating, setCreating] = useState(false);

  const refresh = useCallback(() => {
    Promise.all([api.listDrives(), api.listMounts(), api.listAccounts()])
      .then(([d, m, a]) => {
        setDrives(d);
        setMounted(m);
        setAccounts(a);
      })
      .catch((e) => setError(String(e)));
  }, []);

  useEffect(() => {
    refresh();
  }, [refresh]);

  // Montagem/desmontagem chegam por evento — inclusive as do auto-mount,
  // que acontecem sem nenhuma ação desta janela.
  useEffect(() => {
    const unlisten = listen<DaemonEventPayload>("daemon-event", (ev) => {
      const kind = ev.payload.kind;
      if (kind === "drive_mounted" || kind === "drive_unmounted" || kind === "drive_error") {
        refresh();
      }
    });
    return () => {
      unlisten.then((fn) => fn());
    };
  }, [refresh]);

  const usedLetters = useMemo(
    () => new Set(drives.map((d) => d.letter).filter(Boolean)),
    [drives]
  );
  const freeLetters = useMemo(
    () => LETTERS.filter((l) => !usedLetters.has(l)),
    [usedLetters]
  );

  const setBusyFor = (id: string, value: BusyState[string]) =>
    setBusy((b) => ({ ...b, [id]: value }));

  const mount = async (id: string) => {
    setBusyFor(id, "mounting");
    setError(null);
    try {
      await api.mountDrive(id);
    } catch (e) {
      setError(String(e));
    } finally {
      setBusyFor(id, undefined);
      refresh();
    }
  };

  const unmount = async (id: string) => {
    setBusyFor(id, "unmounting");
    setError(null);
    try {
      await api.unmountDrive(id);
    } catch (e) {
      setError(String(e));
    } finally {
      setBusyFor(id, undefined);
      refresh();
    }
  };

  const remove = async (drive: Drive) => {
    if (!window.confirm(t("drives.confirmDelete"))) return;
    setError(null);
    try {
      await api.deleteDrive(drive.id);
      refresh();
    } catch (e) {
      setError(String(e));
    }
  };

  const toggleAutomount = async (drive: Drive) => {
    try {
      await api.setDriveAutomount(drive.id, !drive.auto_mount);
      refresh();
    } catch (e) {
      setError(String(e));
    }
  };

  const create = async () => {
    if (!newAccount || !newLetter) return;
    setCreating(true);
    setError(null);
    try {
      const id = await api.createDrive(newAccount, newLetter);
      setShowCreate(false);
      setNewAccount("");
      setNewLetter("");
      // Já monta de uma vez — criar unidade e não usar não faz sentido.
      await api.mountDrive(id).catch((e) => setError(String(e)));
      refresh();
    } catch (e) {
      setError(String(e));
    } finally {
      setCreating(false);
    }
  };

  const accountLabel = (accountId: string) => {
    const acc = accounts.find((a) => a.id === accountId);
    return acc?.remote_user ?? acc?.label ?? accountId.slice(0, 8);
  };

  return (
    <div>
      <div className="mb-6 flex items-center justify-between">
        <h1 className="text-2xl font-semibold">{t("drives.title")}</h1>
        {!showCreate && (
          <button
            onClick={() => setShowCreate(true)}
            className="rounded-md bg-sky-600 px-4 py-2 text-sm font-medium text-white hover:bg-sky-700"
          >
            + {t("drives.create")}
          </button>
        )}
      </div>

      {error && (
        <div className="mb-4 rounded-md border border-red-200 bg-red-50 p-3 text-sm text-red-700 dark:border-red-900 dark:bg-red-950 dark:text-red-300">
          {error}
        </div>
      )}

      {showCreate && (
        <div className="mb-6 rounded-lg border border-sky-200 bg-sky-50 p-4 dark:border-sky-900 dark:bg-slate-900">
          <h2 className="mb-3 font-medium">{t("drives.createTitle")}</h2>
          {accounts.length === 0 ? (
            <p className="text-sm text-slate-500">{t("drives.noAccounts")}</p>
          ) : (
            <div className="flex flex-wrap items-end gap-3">
              <label className="flex flex-col text-sm">
                <span className="mb-1 text-slate-600 dark:text-slate-400">{t("drives.selectAccount")}</span>
                <select
                  value={newAccount}
                  onChange={(e) => setNewAccount(e.target.value)}
                  className="rounded-md border border-slate-300 bg-white px-3 py-2 dark:border-slate-700 dark:bg-slate-800"
                >
                  <option value="">—</option>
                  {accounts.map((a) => (
                    <option key={a.id} value={a.id}>
                      {a.provider === "google_drive" ? "Google Drive" : "OneDrive"} ·{" "}
                      {a.remote_user ?? a.label}
                    </option>
                  ))}
                </select>
              </label>
              <label className="flex flex-col text-sm">
                <span className="mb-1 text-slate-600 dark:text-slate-400">{t("drives.selectLetter")}</span>
                <select
                  value={newLetter}
                  onChange={(e) => setNewLetter(e.target.value)}
                  className="rounded-md border border-slate-300 bg-white px-3 py-2 dark:border-slate-700 dark:bg-slate-800"
                >
                  <option value="">—</option>
                  {freeLetters.map((l) => (
                    <option key={l} value={l}>
                      {l}:
                    </option>
                  ))}
                </select>
              </label>
              <button
                onClick={create}
                disabled={!newAccount || !newLetter || creating}
                className="rounded-md bg-sky-600 px-4 py-2 text-sm font-medium text-white hover:bg-sky-700 disabled:opacity-50"
              >
                {creating ? t("drives.mounting") : t("drives.createButton")}
              </button>
              <button
                onClick={() => setShowCreate(false)}
                className="rounded-md px-4 py-2 text-sm text-slate-600 hover:bg-slate-100 dark:text-slate-400 dark:hover:bg-slate-800"
              >
                {t("drives.cancel")}
              </button>
            </div>
          )}
        </div>
      )}

      {drives.length === 0 ? (
        <div className="rounded-lg border border-dashed border-slate-300 bg-white p-10 text-center dark:border-slate-700 dark:bg-slate-900">
          <p className="font-medium text-slate-700 dark:text-slate-300">{t("drives.empty")}</p>
          <p className="mt-2 text-sm text-slate-500 dark:text-slate-400">{t("drives.emptyHint")}</p>
        </div>
      ) : (
        <div className="space-y-3">
          {drives.map((drive) => {
            const isMounted = mounted.includes(drive.id);
            const state = busy[drive.id];
            return (
              <div
                key={drive.id}
                className="flex items-center justify-between rounded-lg border border-slate-200 bg-white p-4 dark:border-slate-800 dark:bg-slate-900"
              >
                <div className="flex items-center gap-4">
                  <div
                    className={`flex h-12 w-12 items-center justify-center rounded-lg text-lg font-bold ${
                      isMounted
                        ? "bg-emerald-100 text-emerald-700 dark:bg-emerald-950 dark:text-emerald-300"
                        : "bg-slate-100 text-slate-400 dark:bg-slate-800 dark:text-slate-500"
                    }`}
                  >
                    {drive.letter}:
                  </div>
                  <div>
                    <div className="flex items-center gap-2 font-medium">
                      {drive.label}
                      <span
                        className={`rounded-full px-2 py-0.5 text-xs ${
                          isMounted
                            ? "bg-emerald-100 text-emerald-700 dark:bg-emerald-950 dark:text-emerald-300"
                            : "bg-slate-100 text-slate-500 dark:bg-slate-800 dark:text-slate-400"
                        }`}
                      >
                        {isMounted ? t("drives.mounted") : t("drives.unmounted")}
                      </span>
                    </div>
                    <div className="text-sm text-slate-500">
                      {drive.provider === "google_drive" ? "Google Drive" : "OneDrive"} ·{" "}
                      {accountLabel(drive.account_id)} ·{" "}
                      {drive.access_mode === "read_write" ? t("drives.readwrite") : t("drives.readonly")}
                    </div>
                    <label className="mt-1 flex cursor-pointer items-center gap-2 text-xs text-slate-500">
                      <input
                        type="checkbox"
                        checked={drive.auto_mount}
                        onChange={() => toggleAutomount(drive)}
                        className="rounded"
                      />
                      {t("drives.autoMount")}
                    </label>
                  </div>
                </div>
                <div className="flex items-center gap-2">
                  {isMounted ? (
                    <button
                      onClick={() => unmount(drive.id)}
                      disabled={state !== undefined}
                      className="rounded-md border border-slate-300 px-3 py-1.5 text-sm hover:bg-slate-100 disabled:opacity-50 dark:border-slate-700 dark:hover:bg-slate-800"
                    >
                      {state === "unmounting" ? t("drives.unmounting") : t("drives.unmount")}
                    </button>
                  ) : (
                    <button
                      onClick={() => mount(drive.id)}
                      disabled={state !== undefined}
                      className="rounded-md bg-sky-600 px-3 py-1.5 text-sm font-medium text-white hover:bg-sky-700 disabled:opacity-50"
                    >
                      {state === "mounting" ? t("drives.mounting") : t("drives.mount")}
                    </button>
                  )}
                  <button
                    onClick={() => remove(drive)}
                    className="rounded-md px-3 py-1.5 text-sm text-red-600 hover:bg-red-50 dark:text-red-400 dark:hover:bg-red-950"
                  >
                    {t("drives.delete")}
                  </button>
                </div>
              </div>
            );
          })}
        </div>
      )}
    </div>
  );
}
