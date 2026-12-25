import { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { api, Drive } from "../api";

export default function DrivesPage() {
  const { t } = useTranslation();
  const [drives, setDrives] = useState<Drive[]>([]);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    api
      .listDrives()
      .then(setDrives)
      .catch((e) => setError(String(e)));
  }, []);

  return (
    <div>
      <h1 className="mb-6 text-2xl font-semibold">{t("drives.title")}</h1>
      {drives.length === 0 ? (
        <div className="rounded-lg border border-dashed border-slate-300 bg-white p-10 text-center dark:border-slate-700 dark:bg-slate-900">
          <p className="font-medium text-slate-700 dark:text-slate-300">{t("drives.empty")}</p>
          <p className="mt-2 text-sm text-slate-500 dark:text-slate-400">{t("drives.emptyHint")}</p>
          {error && <p className="mt-2 text-xs text-slate-400">{error}</p>}
        </div>
      ) : (
        <div className="space-y-3">
          {drives.map((drive) => (
            <div
              key={drive.id}
              className="flex items-center justify-between rounded-lg border border-slate-200 bg-white p-4 dark:border-slate-800 dark:bg-slate-900"
            >
              <div>
                <div className="font-medium">{drive.label}</div>
                <div className="text-sm text-slate-500">
                  {drive.letter ? `${drive.letter}:` : drive.mount_dir} · {drive.provider} ·{" "}
                  {drive.access_mode === "read_write" ? t("drives.readwrite") : t("drives.readonly")}
                </div>
              </div>
            </div>
          ))}
        </div>
      )}
    </div>
  );
}
