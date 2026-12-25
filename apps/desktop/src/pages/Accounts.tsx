import { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { api, Account } from "../api";

export default function AccountsPage() {
  const { t } = useTranslation();
  const [accounts, setAccounts] = useState<Account[]>([]);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    api
      .listAccounts()
      .then(setAccounts)
      .catch((e) => setError(String(e)));
  }, []);

  return (
    <div>
      <h1 className="mb-6 text-2xl font-semibold">{t("accounts.title")}</h1>
      {accounts.length === 0 ? (
        <div className="rounded-lg border border-dashed border-slate-300 bg-white p-10 text-center dark:border-slate-700 dark:bg-slate-900">
          <p className="font-medium text-slate-700 dark:text-slate-300">{t("accounts.empty")}</p>
          <p className="mt-2 text-sm text-slate-500 dark:text-slate-400">{t("accounts.emptyHint")}</p>
          {error && <p className="mt-2 text-xs text-slate-400">{error}</p>}
        </div>
      ) : (
        <div className="space-y-3">
          {accounts.map((account) => (
            <div
              key={account.id}
              className="flex items-center justify-between rounded-lg border border-slate-200 bg-white p-4 dark:border-slate-800 dark:bg-slate-900"
            >
              <div>
                <div className="font-medium">{account.label}</div>
                <div className="text-sm text-slate-500">
                  {account.provider} {account.remote_user ? `· ${account.remote_user}` : ""}
                </div>
              </div>
            </div>
          ))}
        </div>
      )}
    </div>
  );
}
