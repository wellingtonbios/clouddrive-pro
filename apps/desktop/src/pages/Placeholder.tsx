import { useTranslation } from "react-i18next";

/**
 * Páginas de funcionalidades de fases futuras — honestas sobre o estado,
 * sem botões que simulam funcionalidade inexistente (regra da spec seção 23).
 */
export default function PlaceholderPage({ titleKey, hintKey }: { titleKey: string; hintKey: string }) {
  const { t } = useTranslation();
  return (
    <div>
      <h1 className="mb-6 text-2xl font-semibold">{t(titleKey)}</h1>
      <div className="rounded-lg border border-dashed border-slate-300 bg-white p-10 text-center dark:border-slate-700 dark:bg-slate-900">
        <p className="text-sm text-slate-500 dark:text-slate-400">{t(hintKey)}</p>
      </div>
    </div>
  );
}
