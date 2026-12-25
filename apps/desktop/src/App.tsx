import { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { useAppStore } from "./store";
import { api } from "./api";
import i18n from "./i18n";
import OverviewPage from "./pages/Overview";
import DrivesPage from "./pages/Drives";
import AccountsPage from "./pages/Accounts";
import SettingsPage from "./pages/Settings";
import SecurityPage from "./pages/Security";
import PlaceholderPage from "./pages/Placeholder";

type PageId =
  | "overview"
  | "drives"
  | "accounts"
  | "transfers"
  | "cache"
  | "monitoring"
  | "devices"
  | "sharing"
  | "security"
  | "settings";

const NAV_ITEMS: { id: PageId; icon: string }[] = [
  { id: "overview", icon: "▤" },
  { id: "drives", icon: "▦" },
  { id: "accounts", icon: "◉" },
  { id: "transfers", icon: "⇅" },
  { id: "cache", icon: "◫" },
  { id: "monitoring", icon: "◔" },
  { id: "devices", icon: "⛬" },
  { id: "sharing", icon: "⇄" },
  { id: "security", icon: "⛨" },
  { id: "settings", icon: "⚙" },
];

export default function App() {
  const { t } = useTranslation();
  const [page, setPage] = useState<PageId>("overview");
  const { theme, refreshDaemonStatus } = useAppStore();

  useEffect(() => {
    // Idioma persistido no daemon (compartilhado entre janelas/dispositivos).
    api
      .getSetting("ui.language")
      .then((value) => {
        if (typeof value === "string" && value !== i18n.language) {
          i18n.changeLanguage(value);
        }
      })
      .catch(() => {});
    refreshDaemonStatus();
    const interval = setInterval(refreshDaemonStatus, 5000);
    return () => clearInterval(interval);
  }, [refreshDaemonStatus]);

  useEffect(() => {
    document.documentElement.classList.toggle("dark", theme === "dark");
  }, [theme]);

  return (
    <div className="flex h-full bg-slate-100 text-slate-900 dark:bg-slate-950 dark:text-slate-100">
      <aside className="flex w-56 flex-col border-r border-slate-200 bg-white dark:border-slate-800 dark:bg-slate-900">
        <div className="flex items-center gap-2 px-5 py-5">
          <div className="flex h-9 w-9 items-center justify-center rounded-lg bg-brand-600 font-bold text-white">
            C
          </div>
          <div>
            <div className="text-sm font-semibold leading-tight">{t("app.name")}</div>
            <div className="text-xs text-slate-500">v0.1.0 · Fase 2</div>
          </div>
        </div>
        <nav className="flex-1 space-y-0.5 px-2">
          {NAV_ITEMS.map((item) => (
            <button
              key={item.id}
              onClick={() => setPage(item.id)}
              className={`flex w-full items-center gap-3 rounded-md px-3 py-2 text-left text-sm transition-colors ${
                page === item.id
                  ? "bg-brand-50 font-medium text-brand-700 dark:bg-brand-900/40 dark:text-brand-100"
                  : "text-slate-600 hover:bg-slate-100 dark:text-slate-300 dark:hover:bg-slate-800"
              }`}
            >
              <span className="w-4 text-center">{item.icon}</span>
              {t(`nav.${item.id}`)}
            </button>
          ))}
        </nav>
      </aside>
      <main className="flex-1 overflow-y-auto p-8">
        {page === "overview" && <OverviewPage />}
        {page === "drives" && <DrivesPage />}
        {page === "accounts" && <AccountsPage />}
        {page === "security" && <SecurityPage />}
        {page === "settings" && <SettingsPage />}
        {page === "transfers" && <PlaceholderPage titleKey="transfers.title" hintKey="transfers.hint" />}
        {page === "cache" && <PlaceholderPage titleKey="cachePage.title" hintKey="cachePage.hint" />}
        {page === "monitoring" && <PlaceholderPage titleKey="monitoring.title" hintKey="monitoring.hint" />}
        {page === "devices" && <PlaceholderPage titleKey="devices.title" hintKey="devices.hint" />}
        {page === "sharing" && <PlaceholderPage titleKey="sharing.title" hintKey="sharing.hint" />}
      </main>
    </div>
  );
}
