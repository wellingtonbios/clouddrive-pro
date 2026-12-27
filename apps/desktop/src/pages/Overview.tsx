import { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { useAppStore } from "../store";
import { api, BackendAvailability } from "../api";

function formatUptime(secs: number): string {
  const h = Math.floor(secs / 3600);
  const m = Math.floor((secs % 3600) / 60);
  if (h > 0) return `${h}h ${m}min`;
  if (m > 0) return `${m}min ${secs % 60}s`;
  return `${secs}s`;
}

export default function OverviewPage() {
  const { t } = useTranslation();
  const { daemon, refreshDaemonStatus } = useAppStore();
  const [starting, setStarting] = useState(false);
  const [startError, setStartError] = useState<string | null>(null);
  const [backends, setBackends] = useState<BackendAvailability[] | null>(null);

  useEffect(() => {
    api.detectFsBackends().then(setBackends).catch(() => setBackends([]));
  }, []);

  const winfspMissing = backends !== null && backends.some((b) => b.kind.toLowerCase().includes("winfsp") && !b.installed);

  const startDaemon = async () => {
    setStarting(true);
    setStartError(null);
    try {
      await api.startDaemon();
      await refreshDaemonStatus();
    } catch (e) {
      setStartError(String(e));
    } finally {
      setStarting(false);
    }
  };

  const cards = [
    { label: t("dashboard.accounts"), value: daemon?.status?.accounts ?? 0 },
    { label: t("dashboard.drivesMounted"), value: daemon?.status?.drives_mounted ?? 0 },
    { label: t("dashboard.drivesConfigured"), value: daemon?.status?.drives_configured ?? 0 },
    { label: t("dashboard.transfersActive"), value: daemon?.status?.transfers_active ?? 0 },
  ];

  return (
    <div>
      <h1 className="mb-6 text-2xl font-semibold">{t("nav.overview")}</h1>

      {winfspMissing && (
        <div className="mb-6 rounded-lg border-2 border-red-300 bg-red-50 p-5 dark:border-red-800 dark:bg-red-950/40">
          <div className="font-medium text-red-800 dark:text-red-200">{t("overview.winfspMissingTitle")}</div>
          <p className="mt-1 text-sm text-red-700 dark:text-red-300">{t("overview.winfspMissingDesc")}</p>
          <button
            onClick={() => api.openUrl("https://winfsp.dev/rel/")}
            className="mt-3 rounded-md bg-red-600 px-4 py-1.5 text-sm font-medium text-white hover:bg-red-700"
          >
            {t("overview.winfspDownload")}
          </button>
        </div>
      )}

      {/* Status do serviço — dado real, consultado via IPC a cada 5s */}
      <div className="mb-6 rounded-lg border border-slate-200 bg-white p-5 dark:border-slate-800 dark:bg-slate-900">
        <div className="flex items-center justify-between">
          <div className="flex items-center gap-3">
            <span
              className={`inline-block h-3 w-3 rounded-full ${daemon?.online ? "bg-emerald-500" : "bg-slate-400"}`}
            />
            <div>
              <div className="font-medium">{t("dashboard.daemon")}</div>
              <div className="text-sm text-slate-500">
                {daemon?.online ? t("dashboard.online") : t("dashboard.offline")}
                {daemon?.status && (
                  <>
                    {" · "}
                    {t("dashboard.version")} {daemon.status.version}
                    {" · "}
                    {t("dashboard.uptime")} {formatUptime(daemon.status.uptime_secs)}
                  </>
                )}
              </div>
            </div>
          </div>
          {!daemon?.online && (
            <button
              onClick={startDaemon}
              disabled={starting}
              className="rounded-md bg-brand-600 px-4 py-2 text-sm font-medium text-white hover:bg-brand-700 disabled:opacity-50"
            >
              {starting ? t("dashboard.starting") : t("dashboard.start")}
            </button>
          )}
        </div>
        {!daemon?.online && (
          <p className="mt-3 text-sm text-slate-500 dark:text-slate-400">
            {daemon?.detail ?? t("dashboard.offlineHint")}
          </p>
        )}
        {startError && <p className="mt-3 text-sm text-red-600">{startError}</p>}
      </div>

      {/* Cartões de contagem — dados reais do SQLite via daemon */}
      <div className="grid grid-cols-2 gap-4 lg:grid-cols-4">
        {cards.map((card) => (
          <div
            key={card.label}
            className="rounded-lg border border-slate-200 bg-white p-5 dark:border-slate-800 dark:bg-slate-900"
          >
            <div className="text-3xl font-semibold">{card.value}</div>
            <div className="mt-1 text-sm text-slate-500">{card.label}</div>
          </div>
        ))}
      </div>
    </div>
  );
}
