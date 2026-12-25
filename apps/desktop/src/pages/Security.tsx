import { useTranslation } from "react-i18next";

/**
 * Página de segurança — descreve as garantias REAIS já implementadas
 * (cofre do SO, criptografia de cache, TLS). Quando a Fase 2 adicionar
 * contas, aqui entram revogação e desconexão.
 */
export default function SecurityPage() {
  const { t } = useTranslation();
  const items = [
    { title: t("security.tokenStorage"), desc: t("security.tokenStorageDesc"), icon: "⛨" },
    { title: t("security.cacheEncryption"), desc: t("security.cacheEncryptionDesc"), icon: "◈" },
    { title: t("security.tls"), desc: t("security.tlsDesc"), icon: "⚿" },
    { title: t("security.noServer"), desc: t("security.noServerDesc"), icon: "◎" },
  ];
  return (
    <div>
      <h1 className="mb-6 text-2xl font-semibold">{t("security.title")}</h1>
      <div className="grid gap-4 lg:grid-cols-2">
        {items.map((item) => (
          <div
            key={item.title}
            className="rounded-lg border border-slate-200 bg-white p-5 dark:border-slate-800 dark:bg-slate-900"
          >
            <div className="mb-2 flex items-center gap-2">
              <span className="text-brand-600">{item.icon}</span>
              <div className="font-medium">{item.title}</div>
            </div>
            <p className="text-sm text-slate-500 dark:text-slate-400">{item.desc}</p>
          </div>
        ))}
      </div>
    </div>
  );
}
