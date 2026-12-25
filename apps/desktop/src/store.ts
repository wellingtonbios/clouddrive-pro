import { create } from "zustand";
import { api, DaemonConnectionStatus } from "./api";

type Theme = "light" | "dark";

interface AppState {
  theme: Theme;
  setTheme: (theme: Theme) => void;
  daemon: DaemonConnectionStatus | null;
  refreshDaemonStatus: () => Promise<void>;
}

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
      set({ daemon });
    } catch {
      set({ daemon: { online: false, status: null, detail: "erro ao consultar o serviço" } });
    }
  },
}));
