import React, { createContext, useCallback, useContext, useEffect, useMemo, useRef, useState } from "react";
import { apiV1, setCsrf, setReadonly } from "../lib/api";
import type { SessionView } from "../lib/types";

export const hasOpenLayers = (): boolean => (document.getElementById("modal-root")?.childElementCount || 0) > 0;

export interface ToastItem { id: number; message: string; kind: "" | "ok" | "bad"; }

interface AppState {
  session: SessionView | null;
  setSession: (s: SessionView | null) => void;
  login: (username: string, password: string) => Promise<void>;
  logout: () => Promise<void>;
  readonly: boolean;
  theme: "dark" | "light" | "system";
  setTheme: (v: "dark" | "light" | "system") => void;
  density: "comfortable" | "compact";
  setDensity: (v: "comfortable" | "compact") => void;
  timeMode: "absolute" | "relative";
  toggleTimeMode: () => void;
  toasts: ToastItem[];
  toast: (message: string, kind?: "" | "ok" | "bad") => void;
  dismissToast: (id: number) => void;
  layerCount: number;
  pushLayer: () => void;
  popLayer: () => void;
  canAutoRefresh: () => boolean;
  counts: { live: number; proxies: number; srt: number };
  refreshCounts: () => Promise<void>;
  healthOk: boolean;
  dataVersion: number;
  bumpData: () => void;
}

const AppCtx = createContext<AppState | null>(null);

function preference<T extends string>(key: string, allowed: readonly T[], fallback: T): T {
  const value = localStorage.getItem(key) as T | null;
  return value && allowed.includes(value) ? value : fallback;
}

export function AppProvider({ children }: { children: React.ReactNode }) {
  const [session, setSessionState] = useState<SessionView | null>(null);
  const [theme, setThemeState] = useState<"dark" | "light" | "system">(() => preference("rtflow-theme", ["dark", "light", "system"] as const, "dark"));
  const [density, setDensityState] = useState<"comfortable" | "compact">(() => preference("rtflow-density", ["comfortable", "compact"] as const, "comfortable"));
  const [timeMode, setTimeMode] = useState<"absolute" | "relative">(() => localStorage.getItem("rtflow-time") === "relative" ? "relative" : "absolute");
  const [toasts, setToasts] = useState<ToastItem[]>([]);
  const [layers, setLayers] = useState(0);
  const [counts, setCounts] = useState({ live: 0, proxies: 0, srt: 0 });
  const [healthOk, setHealthOk] = useState(true);
  const [dataVersion, setDataVersion] = useState(0);
  const toastSeq = useRef(0);
  const layerRef = useRef(0);

  const setSession = useCallback((value: SessionView | null) => {
    const authenticated = Boolean(value?.authenticated);
    setSessionState(authenticated ? value : null);
    setReadonly(authenticated && Boolean(value?.readonly));
    setCsrf(authenticated ? (value?.csrf || "") : "");
  }, []);

  const dismissToast = useCallback((id: number) => setToasts((prev) => prev.filter((t) => t.id !== id)), []);
  const toast = useCallback((message: string, kind: "" | "ok" | "bad" = "") => {
    const id = ++toastSeq.current;
    setToasts((prev) => [...prev.slice(-2), { id, message, kind }]);
    setTimeout(() => dismissToast(id), 3600);
  }, [dismissToast]);

  const pushLayer = useCallback(() => { layerRef.current += 1; setLayers(layerRef.current); }, []);
  const popLayer = useCallback(() => { layerRef.current = Math.max(0, layerRef.current - 1); setLayers(layerRef.current); }, []);
  const canAutoRefresh = useCallback(() => !document.hidden && layerRef.current === 0, []);
  const bumpData = useCallback(() => setDataVersion((v) => v + 1), []);

  const setTheme = useCallback((value: "dark" | "light" | "system") => {
    setThemeState(value);
    localStorage.setItem("rtflow-theme", value);
  }, []);
  const setDensity = useCallback((value: "comfortable" | "compact") => {
    setDensityState(value);
    localStorage.setItem("rtflow-density", value);
  }, []);
  const toggleTimeMode = useCallback(() => {
    setTimeMode((prev) => {
      const next = prev === "relative" ? "absolute" : "relative";
      localStorage.setItem("rtflow-time", next);
      return next;
    });
  }, []);

  const login = useCallback(async (username: string, password: string) => {
    await apiV1("/login", { method: "POST", body: { username, password } });
    const next = await apiV1<SessionView>("/session");
    setSession(next);
  }, [setSession]);

  const logout = useCallback(async () => {
    try { await apiV1("/logout", { method: "POST" }); } catch { /* ignore */ }
    setSession(null);
  }, [setSession]);

  const refreshCounts = useCallback(async () => {
    try {
      const [overview, proxies, pulls, pushes] = await Promise.all([
        apiV1<{ mounts: number }>("/overview"),
        apiV1<{ proxies: unknown[] }>("/proxies"),
        apiV1<{ items: unknown[] }>("/srt/pulls"),
        apiV1<{ items: unknown[] }>("/srt/pushes"),
      ]);
      setCounts({
        live: Number(overview.mounts || 0),
        proxies: (proxies.proxies || []).length,
        srt: (pulls.items || []).length + (pushes.items || []).length,
      });
    } catch { /* best effort */ }
  }, []);

  const refreshHealth = useCallback(async () => {
    try { const res = await fetch("/healthz", { cache: "no-store" }); setHealthOk(res.ok); }
    catch { setHealthOk(false); }
  }, []);

  useEffect(() => {
    const resolved = theme === "system"
      ? (window.matchMedia("(prefers-color-scheme: light)").matches ? "light" : "dark")
      : theme;
    document.documentElement.dataset.theme = resolved;
    document.documentElement.dataset.themePref = theme;
    window.matchMedia("(prefers-color-scheme: light)").addEventListener("change", () => {
      if (preference("rtflow-theme", ["dark", "light", "system"] as const, "dark") === "system") {
        document.documentElement.dataset.theme = window.matchMedia("(prefers-color-scheme: light)").matches ? "light" : "dark";
      }
    });
  }, [theme]);

  useEffect(() => { document.documentElement.dataset.density = density; }, [density]);

  useEffect(() => {
    const onUnauthorized = () => setSession(null);
    window.addEventListener("rtflow:unauthorized", onUnauthorized);
    return () => window.removeEventListener("rtflow:unauthorized", onUnauthorized);
  }, [setSession]);

  useEffect(() => {
    if (!session) return;
    refreshCounts(); refreshHealth();
    const countTimer = setInterval(() => { if (!document.hidden) refreshCounts(); }, 10000);
    const healthTimer = setInterval(() => { if (!document.hidden) refreshHealth(); }, 30000);
    const onVisibility = () => { if (!document.hidden) refreshCounts(); };
    const onOnline = () => refreshHealth();
    document.addEventListener("visibilitychange", onVisibility);
    window.addEventListener("online", onOnline);
    return () => {
      clearInterval(countTimer); clearInterval(healthTimer);
      document.removeEventListener("visibilitychange", onVisibility);
      window.removeEventListener("online", onOnline);
    };
  }, [session, refreshCounts, refreshHealth]);

  useEffect(() => {
    document.body.classList.toggle("modal-open", layers > 0);
    const gap = layers > 0 ? window.innerWidth - document.documentElement.clientWidth : 0;
    document.body.style.setProperty("--scrollbar-gap", gap > 0 ? `${gap}px` : "0px");
  }, [layers]);

  const value = useMemo<AppState>(() => ({
    session, setSession, login, logout, readonly: Boolean(session?.readonly),
    theme, setTheme, density, setDensity, timeMode, toggleTimeMode,
    toasts, toast, dismissToast, layerCount: layers, pushLayer, popLayer, canAutoRefresh,
    counts, refreshCounts, healthOk, dataVersion, bumpData,
  }), [session, setSession, login, logout, theme, setTheme, density, setDensity, timeMode,
    toggleTimeMode, toasts, toast, dismissToast, layers, pushLayer, popLayer, canAutoRefresh,
    counts, refreshCounts, healthOk, dataVersion, bumpData]);

  return <AppCtx.Provider value={value}>{children}</AppCtx.Provider>;
}

export function useApp(): AppState {
  const ctx = useContext(AppCtx);
  if (!ctx) throw new Error("useApp must be used inside AppProvider");
  return ctx;
}

/** In-place data polling that never swaps the underlying page while a dialog is open. */
export function useAutoRefresh(fn: () => void | Promise<void>, intervalMs: number, extraGate?: () => boolean) {
  const { canAutoRefresh } = useApp();
  const ref = useRef(fn);
  ref.current = fn;
  useEffect(() => {
    const timer = setInterval(() => {
      if (!canAutoRefresh() || (extraGate && !extraGate())) return;
      void ref.current();
    }, intervalMs);
    return () => clearInterval(timer);
  }, [intervalMs, canAutoRefresh, extraGate]);
}
