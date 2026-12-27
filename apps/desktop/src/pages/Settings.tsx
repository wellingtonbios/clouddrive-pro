import { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import i18n from "../i18n";
import { api, BackendAvailability } from "../api";
import { useAppStore } from "../store";

/**
 * Configurações — a primeira página com funcionalidade completa de ponta
 * a ponta na Fase 1: idioma é persistido no SQLite através do daemon
 * (UI → IPC → daemon → SQLite), tema é local, e o diagnóstico de backends
 * executa detecção real de WinFsp/Dokan no sistema.
 */
export default function SettingsPage() {
  const { t } = useTranslation();
  const { theme, setTheme } = useAppStore();
  const [language, setLanguage] = useState(i18n.language);
  const [saveState, setSaveState] = useState<"idle" | "saving" | "error">("idle");
  const [backends, setBackends] = useState<BackendAvailability[]>([]);
  const [autostart, setAutostartState] = useState<boolean>(false);
  const [autostartBusy, setAutostartBusy] = useState(false);
  const [oauthGoogleId, setOauthGoogleId] = useState("");
  const [oauthGoogleSecret, setOauthGoogleSecret] = useState("");
  const [oauthMsId, setOauthMsId] = useState("");
  const [oauthState, setOauthState] = useState<"idle" | "saving" | "saved" | "error">("idle");
  const [cacheStats, setCacheStats] = useState<{ used_bytes: number; entries: number; budget_bytes: number; encrypted: boolean; available: boolean } | null>(null);
  const [cacheBudgetMb, setCacheBudgetMb] = useState<string>("2048");
  const [cacheBusy, setCacheBusy] = useState(false);
  const [cacheMsg, setCacheMsg] = useState<string | null>(null);

  useEffect(() => {
    api.detectFsBackends().then(setBackends).catch(() => {});
    api.getAutostart().then(setAutostartState).catch(() => {});
    api.getSetting("oauth.google.client_id").then((v) => typeof v === "string" && setOauthGoogleId(v)).catch(() => {});
    api.getSetting("oauth.google.client_secret").then((v) => typeof v === "string" && setOauthGoogleSecret(v)).catch(() => {});
    api.getSetting("oauth.microsoft.client_id").then((v) => typeof v === "string" && setOauthMsId(v)).catch(() => {});
    api.getCacheStats().then(setCacheStats).catch(() => {});
    api.getSetting("cache.budget_mb").then((v) => typeof v === "number" && setCacheBudgetMb(String(v))).catch(() => {});
  }, []);

  const saveOauth = async () => {
    setOauthState("saving");
    try {
      await api.setSetting("oauth.google.client_id", oauthGoogleId.trim());
      await api.setSetting("oauth.google.client_secret", oauthGoogleSecret.trim());
      await api.setSetting("oauth.microsoft.client_id", oauthMsId.trim());
      setOauthState("saved");
      setTimeout(() => setOauthState("idle"), 3000);
    } catch {
      setOauthState("error");
    }
  };

  const changeLanguage = async (lang: string) => {
    setLanguage(lang);
    i18n.changeLanguage(lang);
    setSaveState("saving");
    try {
      await api.setSetting("ui.language", lang);
      setSaveState("idle");
    } catch {
      setSaveState("error");
    }
  };

  const toggleAutostart = async () => {
    setAutostartBusy(true);
    try {
      await api.setAutostart(!autostart);
      setAutostartState(!autostart);
    } catch {
      // estado visual não mente: só muda quando o daemon/registro confirma
    } finally {
      setAutostartBusy(false);
    }
  };

  return (
    <div>
      <h1 className="mb-6 text-2xl font-semibold">{t("settingsPage.title")}</h1>

      <div className="space-y-6">
        <section className="rounded-lg border border-slate-200 bg-white p-5 dark:border-slate-800 dark:bg-slate-900">
          <h2 className="mb-1 font-medium">{t("settingsPage.language")}</h2>
          <p className="mb-4 text-sm text-slate-500">{t("settingsPage.languageDesc")}</p>
          <div className="flex gap-2">
            {[
              { code: "pt-BR", label: "Português (Brasil)" },
              { code: "en", label: "English" },
            ].map((lang) => (
              <button
                key={lang.code}
                onClick={() => changeLanguage(lang.code)}
                className={`rounded-md border px-4 py-2 text-sm transition-colors ${
                  language.startsWith(lang.code.split("-")[0]) && (lang.code !== "en" || language === "en")
                    ? "border-brand-600 bg-brand-50 text-brand-700 dark:bg-brand-900/40 dark:text-brand-100"
                    : "border-slate-300 text-slate-600 hover:bg-slate-50 dark:border-slate-700 dark:text-slate-300 dark:hover:bg-slate-800"
                }`}
              >
                {lang.label}
              </button>
            ))}
          </div>
          {saveState === "error" && (
            <p className="mt-2 text-sm text-amber-600">
              {t("dashboard.offline")} — {t("settingsPage.languageDesc")}
            </p>
          )}
        </section>

        <section className="rounded-lg border border-slate-200 bg-white p-5 dark:border-slate-800 dark:bg-slate-900">
          <h2 className="mb-1 font-medium">{t("settingsPage.startup")}</h2>
          <p className="mb-4 text-sm text-slate-500">{t("settingsPage.startupDesc")}</p>
          <label className="flex items-center gap-3 text-sm">
            <input
              type="checkbox"
              checked={autostart}
              disabled={autostartBusy}
              onChange={toggleAutostart}
              className="h-4 w-4"
            />
            {t("settingsPage.startupToggle")}
          </label>
        </section>

        <section className="rounded-lg border border-slate-200 bg-white p-5 dark:border-slate-800 dark:bg-slate-900">
          <h2 className="mb-4 font-medium">{t("settingsPage.theme")}</h2>
          <div className="flex gap-2">
            {(
              [
                { id: "light", label: t("settingsPage.themeLight") },
                { id: "dark", label: t("settingsPage.themeDark") },
              ] as const
            ).map((opt) => (
              <button
                key={opt.id}
                onClick={() => setTheme(opt.id)}
                className={`rounded-md border px-4 py-2 text-sm transition-colors ${
                  theme === opt.id
                    ? "border-brand-600 bg-brand-50 text-brand-700 dark:bg-brand-900/40 dark:text-brand-100"
                    : "border-slate-300 text-slate-600 hover:bg-slate-50 dark:border-slate-700 dark:text-slate-300 dark:hover:bg-slate-800"
                }`}
              >
                {opt.label}
              </button>
            ))}
          </div>
        </section>

        <section className="rounded-lg border border-slate-200 bg-white p-5 dark:border-slate-800 dark:bg-slate-900">
          <h2 className="mb-1 font-medium">{t("settingsPage.oauthTitle")}</h2>
          <p className="mb-4 text-sm text-slate-500">{t("settingsPage.oauthDesc")}</p>

          <div className="space-y-4">
            <div>
              <h3 className="mb-2 text-sm font-medium text-slate-700 dark:text-slate-300">Google Drive</h3>
              <div className="space-y-2">
                <input
                  type="text"
                  value={oauthGoogleId}
                  onChange={(e) => setOauthGoogleId(e.target.value)}
                  placeholder="Client ID — xxxx.apps.googleusercontent.com"
                  className="w-full rounded-md border border-slate-300 bg-white px-3 py-1.5 font-mono text-xs dark:border-slate-700 dark:bg-slate-800"
                />
                <input
                  type="password"
                  value={oauthGoogleSecret}
                  onChange={(e) => setOauthGoogleSecret(e.target.value)}
                  placeholder="Client Secret"
                  className="w-full rounded-md border border-slate-300 bg-white px-3 py-1.5 font-mono text-xs dark:border-slate-700 dark:bg-slate-800"
                />
              </div>
            </div>

            <div>
              <h3 className="mb-2 text-sm font-medium text-slate-700 dark:text-slate-300">Microsoft OneDrive</h3>
              <input
                type="text"
                value={oauthMsId}
                onChange={(e) => setOauthMsId(e.target.value)}
                placeholder="Application (client) ID — GUID do registro no Entra"
                className="w-full rounded-md border border-slate-300 bg-white px-3 py-1.5 font-mono text-xs dark:border-slate-700 dark:bg-slate-800"
              />
            </div>

            <div className="flex items-center gap-3">
              <button
                onClick={saveOauth}
                disabled={oauthState === "saving"}
                className="rounded-md bg-brand-600 px-4 py-1.5 text-sm font-medium text-white hover:bg-brand-700 disabled:opacity-50"
              >
                {oauthState === "saving" ? t("common.saving") : t("common.save")}
              </button>
              {oauthState === "saved" && <span className="text-sm text-emerald-600">{t("settingsPage.oauthSaved")}</span>}
              {oauthState === "error" && <span className="text-sm text-red-600">{t("settingsPage.oauthError")}</span>}
            </div>
            <p className="text-xs leading-relaxed text-slate-500 dark:text-slate-400">{t("settingsPage.oauthHint")}</p>
          </div>
        </section>

        <section className="rounded-lg border border-slate-200 bg-white p-5 dark:border-slate-800 dark:bg-slate-900">
          <h2 className="mb-1 font-medium">{t("settingsPage.cacheTitle")}</h2>
          <p className="mb-4 text-sm text-slate-500">{t("settingsPage.cacheDesc")}</p>

          {cacheStats && (
            <div className="mb-4 flex flex-wrap gap-x-8 gap-y-1 text-sm">
              <span>
                {t("settingsPage.cacheUsed")}:{" "}
                <strong>{cacheStats.used_bytes >= 1073741824 ? `${(cacheStats.used_bytes / 1073741824).toFixed(2)} GB` : `${(cacheStats.used_bytes / 1048576).toFixed(1)} MB`}</strong>
                {" "}({cacheStats.entries} {t("settingsPage.cacheEntries")})
              </span>
              <span>
                {t("settingsPage.cacheEncryption")}:{" "}
                <strong>{cacheStats.encrypted ? t("settingsPage.cacheEncryptedYes") : t("settingsPage.cacheEncryptedNo")}</strong>
              </span>
            </div>
          )}

          <div className="flex flex-wrap items-end gap-3">
            <label className="text-sm">
              {t("settingsPage.cacheBudget")}
              <input
                type="number"
                min={256}
                max={102400}
                value={cacheBudgetMb}
                onChange={(e) => setCacheBudgetMb(e.target.value)}
                className="ml-2 w-24 rounded-md border border-slate-300 bg-white px-2 py-1 dark:border-slate-700 dark:bg-slate-800"
              />
              <span className="ml-1 text-slate-500">MB</span>
            </label>
            <button
              disabled={cacheBusy}
              onClick={async () => {
                setCacheBusy(true);
                setCacheMsg(null);
                try {
                  const mb = Math.max(256, parseInt(cacheBudgetMb, 10) || 2048);
                  await api.setSetting("cache.budget_mb", mb);
                  setCacheStats(await api.getCacheStats());
                  setCacheMsg(t("settingsPage.cacheBudgetSaved"));
                } catch {
                  setCacheMsg(t("settingsPage.oauthError"));
                } finally {
                  setCacheBusy(false);
                }
              }}
              className="rounded-md bg-brand-600 px-3 py-1.5 text-sm font-medium text-white hover:bg-brand-700 disabled:opacity-50"
            >
              {t("common.save")}
            </button>
            <button
              disabled={cacheBusy}
              onClick={async () => {
                if (!confirm(t("settingsPage.cacheClearConfirm"))) return;
                setCacheBusy(true);
                setCacheMsg(null);
                try {
                  await api.clearCache();
                  setCacheStats(await api.getCacheStats());
                  setCacheMsg(t("settingsPage.cacheCleared"));
                } catch {
                  setCacheMsg(t("settingsPage.oauthError"));
                } finally {
                  setCacheBusy(false);
                }
              }}
              className="rounded-md border border-red-300 px-3 py-1.5 text-sm text-red-600 hover:bg-red-50 disabled:opacity-50 dark:border-red-800 dark:hover:bg-red-950/40"
            >
              {t("settingsPage.cacheClear")}
            </button>
            {cacheMsg && <span className="text-sm text-emerald-600">{cacheMsg}</span>}
          </div>
        </section>

        <section className="rounded-lg border border-slate-200 bg-white p-5 dark:border-slate-800 dark:bg-slate-900">
          <h2 className="mb-1 font-medium">{t("settingsPage.diagnostics")}</h2>
          <p className="mb-4 text-sm text-slate-500">{t("settingsPage.backends")}</p>
          <ul className="space-y-2">
            {backends.map((backend) => (
              <li key={backend.kind} className="flex items-center gap-3 text-sm">
                <span
                  className={`inline-block h-2.5 w-2.5 rounded-full ${backend.installed ? "bg-emerald-500" : "bg-slate-400"}`}
                />
                <span className="font-medium">{backend.kind}</span>
                <span className="text-slate-500">
                  {backend.installed
                    ? `${t("settingsPage.installed")}${backend.version ? ` (${t("settingsPage.version")} ${backend.version})` : ""}`
                    : backend.blocker ?? t("settingsPage.notInstalled")}
                </span>
              </li>
            ))}
          </ul>
        </section>
      </div>
    </div>
  );
}
