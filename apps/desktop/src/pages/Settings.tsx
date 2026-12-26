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

  useEffect(() => {
    api.detectFsBackends().then(setBackends).catch(() => {});
    api.getAutostart().then(setAutostartState).catch(() => {});
  }, []);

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
