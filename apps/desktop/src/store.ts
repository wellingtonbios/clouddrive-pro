import { create } from "zustand";
import { api, DaemonConnectionStatus } from "./api";

type Theme = "light" | "dark";

interface AppState {
  theme: Theme;
  setTheme: (theme: Theme) => void;
  daemon: DaemonConnectionStatus | null;
  refreshDaemonStatus: () => Promise<void>;
}

// O daemon é o processo de fundo real — sem ele nada funciona. Se a consulta
// de status falha, tentamos subi-lo uma vez por vida do app (tentar a cada
// poll de 5s criaria processos órfãos em cascata quando o problema for real).
let daemonStartAttempted = false;

export const useAppStore = create<AppState>((set) => ({
  theme: "light",
  setTheme: (theme) => {
    set({ theme });
    document.documentElement.classList.toggle("dark", theme === "dark");
  },
  daemon: null,
  refreshDaemonStatus: async () => {
    try {
      const daemon = await api.getDaemonStatus();
      if (daemon.online || daemonStartAttempted) {
        set({ daemon });
        return;
      }
      // Status respondeu mas diz offline — mesma lógica de subida.
      daemonStartAttempted = true;
      await api.startDaemon().catch(() => {});
      await new Promise((r) => setTimeout(r, 1500));
      try {
        set({ daemon: await api.getDaemonStatus() });
      } catch {
        set({ daemon });
      }
    } catch {
      if (!daemonStartAttempted) {
        daemonStartAttempted = true;
        await api.startDaemon().catch(() => {});
        await new Promise((r) => setTimeout(r, 1500));
        try {
          const daemon = await api.getDaemonStatus();
          set({ daemon });
          return;
        } catch {
          // cai no estado offline abaixo
        }
      }
      set({ daemon: { online: false, status: null, detail: "erro ao consultar o serviço" } });
    }
  },
}));
