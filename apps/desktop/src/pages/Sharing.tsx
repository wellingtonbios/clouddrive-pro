import { useCallback, useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { api, type LanShareState } from "../api";

export default function SharingPage() {
  const { t } = useTranslation();
  const [state, setState] = useState<LanShareState | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [copied, setCopied] = useState(false);

  const refresh = useCallback(() => {
    api
      .getLanShare()
      .then(setState)
      .catch((e) => setError(String(e)));
  }, []);

  useEffect(refresh, [refresh]);

  const toggle = async () => {
    if (!state) return;
    setBusy(true);
    setError(null);
    try {
      await api.setLanShare(!state.enabled);
      refresh();
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  };

  const copyUrl = () => {
    if (!state) return;
    navigator.clipboard.writeText(`http://<seu-ip>:${state.port}/?token=${state.token}`);
    setCopied(true);
    setTimeout(() => setCopied(false), 2000);
  };

  return (
    <div className="flex-1 overflow-y-auto p-6">
      <h1 className="mb-1 text-xl font-semibold">{t("sharing.title")}</h1>
      <p className="mb-6 text-sm text-slate-500 dark:text-slate-400">{t("sharing.subtitle")}</p>

      {error && (
        <div className="mb-4 rounded-lg border border-red-300 bg-red-50 px-4 py-3 text-sm text-red-800 dark:border-red-800 dark:bg-red-950 dark:text-red-200">
          {error}
        </div>
      )}

      <div className="max-w-xl rounded-xl border border-slate-200 bg-white p-5 dark:border-slate-800 dark:bg-slate-900">
        <div className="flex items-center justify-between">
          <div>
            <h2 className="font-medium">{t("sharing.lanShare")}</h2>
            <p className="mt-1 text-sm text-slate-500 dark:text-slate-400">{t("sharing.description")}</p>
          </div>
          <button
            onClick={toggle}
            disabled={busy || !state}
            className={`relative h-6 w-11 rounded-full transition-colors ${
              state?.enabled ? "bg-brand-600" : "bg-slate-300 dark:bg-slate-700"
            } ${busy ? "opacity-50" : ""}`}
          >
            <span
              className={`absolute top-0.5 h-5 w-5 rounded-full bg-white transition-transform ${
                state?.enabled ? "translate-x-5" : "translate-x-0.5"
              }`}
            />
          </button>
        </div>

        {state?.enabled && (
          <div className="mt-5 space-y-3 border-t border-slate-200 pt-4 dark:border-slate-700">
            <div>
              <label className="text-xs font-medium uppercase tracking-wide text-slate-500">
                {t("sharing.port")}
              </label>
              <p className="font-mono text-sm">{state.port}</p>
            </div>
            <div>
              <label className="text-xs font-medium uppercase tracking-wide text-slate-500">
                {t("sharing.accessUrl")}
              </label>
              <div className="mt-1 flex items-center gap-2">
                <code className="flex-1 truncate rounded bg-slate-100 px-2 py-1.5 text-xs dark:bg-slate-800">
                  http://&lt;seu-ip&gt;:{state.port}/?token={state.token}
                </code>
                <button
                  onClick={copyUrl}
                  className="rounded-lg border border-slate-300 px-3 py-1.5 text-xs hover:bg-slate-100 dark:border-slate-700 dark:hover:bg-slate-800"
                >
                  {copied ? t("sharing.copied") : t("sharing.copy")}
                </button>
              </div>
            </div>
            <p className="text-xs leading-relaxed text-slate-500 dark:text-slate-400">
              {t("sharing.warning")}
            </p>
          </div>
        )}
      </div>
    </div>
  );
}
