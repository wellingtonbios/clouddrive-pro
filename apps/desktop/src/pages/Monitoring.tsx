import { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { api, AccessEvent } from "../api";

function formatSize(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  return `${(bytes / 1024 / 1024).toFixed(1)} MB`;
}

const OP_COLORS: Record<string, string> = {
  read: "bg-sky-50 text-sky-700 dark:bg-sky-950/50 dark:text-sky-300",
  write: "bg-amber-50 text-amber-700 dark:bg-amber-950/50 dark:text-amber-300",
  create: "bg-emerald-50 text-emerald-700 dark:bg-emerald-950/50 dark:text-emerald-300",
  delete: "bg-rose-50 text-rose-700 dark:bg-rose-950/50 dark:text-rose-300",
  rename: "bg-violet-50 text-violet-700 dark:bg-violet-950/50 dark:text-violet-300",
  list_directory: "bg-slate-100 text-slate-600 dark:bg-slate-800 dark:text-slate-300",
};

export default function MonitoringPage() {
  const { t } = useTranslation();
  const [events, setEvents] = useState<AccessEvent[]>([]);
  const [filter, setFilter] = useState("");
  const [live, setLive] = useState(true);

  useEffect(() => {
    const load = () => api.listAccessEvents().then(setEvents).catch(() => {});
    load();
    if (!live) return;
    const interval = setInterval(load, 2000);
    return () => clearInterval(interval);
  }, [live]);

  const filtered = filter
    ? events.filter(
        (e) =>
          e.path.toLowerCase().includes(filter.toLowerCase()) ||
          (e.process_name ?? "").toLowerCase().includes(filter.toLowerCase()),
      )
    : events;

  // Agregado por processo — visão "quem mais acessa".
  const byProcess = new Map<string, { count: number; bytes: number }>();
  for (const e of events) {
    const key = e.process_name ?? "?";
    const entry = byProcess.get(key) ?? { count: 0, bytes: 0 };
    entry.count += 1;
    entry.bytes += e.bytes;
    byProcess.set(key, entry);
  }
  const topProcesses = [...byProcess.entries()].sort((a, b) => b[1].bytes - a[1].bytes).slice(0, 5);

  return (
    <div className="mx-auto max-w-5xl">
      <div className="mb-6 flex items-center justify-between">
        <div>
          <h1 className="text-2xl font-semibold">{t("monitoring.title")}</h1>
          <p className="mt-1 text-sm text-slate-500">{t("monitoring.subtitle")}</p>
        </div>
        <label className="flex items-center gap-2 text-sm text-slate-500">
          <input type="checkbox" checked={live} onChange={(e) => setLive(e.target.checked)} />
          {t("monitoring.live")}
        </label>
      </div>

      {/* agregado por processo */}
      {topProcesses.length > 0 && (
        <div className="mb-6 grid grid-cols-2 gap-3 sm:grid-cols-3 lg:grid-cols-5">
          {topProcesses.map(([name, agg]) => (
            <div
              key={name}
              className="rounded-xl border border-slate-200 bg-white p-3 dark:border-slate-800 dark:bg-slate-900"
            >
              <div className="truncate text-sm font-medium">{name}</div>
              <div className="text-xs text-slate-400">
                {agg.count} {t("monitoring.ops")} · {formatSize(agg.bytes)}
              </div>
            </div>
          ))}
        </div>
      )}

      <input
        className="mb-3 w-full rounded-lg border border-slate-300 bg-white px-3 py-2 text-sm dark:border-slate-600 dark:bg-slate-800"
        placeholder={t("monitoring.filterPlaceholder")}
        value={filter}
        onChange={(e) => setFilter(e.target.value)}
      />

      <div className="overflow-hidden rounded-xl border border-slate-200 dark:border-slate-800">
        <table className="w-full text-sm">
          <thead className="bg-slate-50 text-left text-xs uppercase text-slate-500 dark:bg-slate-800">
            <tr>
              <th className="px-4 py-2">{t("monitoring.colTime")}</th>
              <th className="px-4 py-2">{t("monitoring.colProcess")}</th>
              <th className="px-4 py-2">{t("monitoring.colOp")}</th>
              <th className="px-4 py-2">{t("monitoring.colPath")}</th>
              <th className="px-4 py-2">{t("monitoring.colBytes")}</th>
            </tr>
          </thead>
          <tbody>
            {filtered.length === 0 && (
              <tr>
                <td colSpan={5} className="px-4 py-8 text-center text-slate-400">
                  {t("monitoring.empty")}
                </td>
              </tr>
            )}
            {filtered.map((e, i) => (
              <tr key={i} className="border-t border-slate-100 dark:border-slate-800">
                <td className="px-4 py-1.5 text-xs text-slate-400">
                  {new Date(e.at).toLocaleTimeString()}
                </td>
                <td className="px-4 py-1.5 font-medium">
                  {e.process_name ?? t("monitoring.unknownProcess")}
                  <span className="ml-1 text-xs text-slate-400">{e.pid > 0 ? `(${e.pid})` : ""}</span>
                </td>
                <td className="px-4 py-1.5">
                  <span className={`rounded-full px-2 py-0.5 text-xs font-medium ${OP_COLORS[e.operation] ?? OP_COLORS.list_directory}`}>
                    {t(`monitoring.op.${e.operation}`)}
                  </span>
                </td>
                <td className="max-w-64 truncate px-4 py-1.5 text-slate-500" title={e.path}>
                  {e.path}
                </td>
                <td className="px-4 py-1.5 text-xs text-slate-400">{e.bytes > 0 ? formatSize(e.bytes) : ""}</td>
              </tr>
            ))}
          </tbody>
        </table>
      </div>
    </div>
  );
}
