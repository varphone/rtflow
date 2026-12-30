import React, { useEffect, useMemo, useRef, useState } from "react";
import * as Icons from "lucide-react";
import { apiV1 } from "../lib/api";
import { useApp } from "../store/AppContext";
import { getOverlays } from "./Overlays";

export type IconName = "Search" | "ArrowRight" | "Play" | "Route" | "Film" | "SlidersHorizontal" | "ArrowUpDown" | "ChevronLeft" | "ChevronRight" | "Star" | "Bookmark" | "X" | "Download" | "Upload" | "RefreshCw" | "Sun" | "Clock" | "Keyboard" | "Copy" | "Power" | "Filter" | "Settings" | "LayoutGrid" | "Activity" | "KeyRound" | "Radio" | "Video" | "ShieldCheck" | "HardDrive" | "ScrollText";

const ICON_MAP = {
  Search: Icons.Search, ArrowRight: Icons.ArrowRight, Play: Icons.Play, Route: Icons.Route, Film: Icons.Film,
  SlidersHorizontal: Icons.SlidersHorizontal, ArrowUpDown: Icons.ArrowUpDown, ChevronLeft: Icons.ChevronLeft,
  ChevronRight: Icons.ChevronRight, Star: Icons.Star, Bookmark: Icons.Bookmark, X: Icons.X,
  Download: Icons.Download, Upload: Icons.Upload, RefreshCw: Icons.RefreshCw, Sun: Icons.Sun,
  Clock: Icons.Clock, Keyboard: Icons.Keyboard, Copy: Icons.Copy, Power: Icons.Power, Filter: Icons.Filter,
  Settings: Icons.Settings, LayoutGrid: Icons.LayoutGrid, Activity: Icons.Activity, KeyRound: Icons.KeyRound,
  Radio: Icons.Radio, Video: Icons.Video, ShieldCheck: Icons.ShieldCheck, HardDrive: Icons.HardDrive,
  ScrollText: Icons.ScrollText,
} as const;

export interface Command {
  label: string;
  hint?: string;
  icon?: IconName;
  group: string;
  keywords?: string;
  shortcut?: string;
  run: () => void;
}

export interface RouteMeta { route: string; label: string; group: string; }

let resourceCache: Command[] = [];
let resourceFetchedAt = 0;
const RESOURCE_TTL_MS = 10000;

function Icon({ name }: { name?: IconName }) {
  const Component = (name && ICON_MAP[name]) || ICON_MAP.ChevronRight;
  return <Component size={16} className="command-icon-svg" aria-hidden="true" />;
}

async function loadResources(): Promise<Command[]> {
  const [streams, vods, paths] = await Promise.all([
    apiV1<{ items?: unknown[] } | unknown[]>("/streams").then((p) => (Array.isArray(p) ? p : p.items || [])),
    apiV1<{ items?: unknown[] } | unknown[]>("/vods").then((p) => (Array.isArray(p) ? p : p.items || [])),
    apiV1<unknown[] | { items?: unknown[] }>("/paths/config").then((p) => (Array.isArray(p) ? p : p.items || [])),
  ]);
  const list = (value: unknown) => Array.isArray(value) ? value : [];
  const asObj = (value: unknown): Record<string, unknown> => value && typeof value === "object" ? value as Record<string, unknown> : {};
  return [
    ...list(streams).slice(0, 8).map((raw) => { const s = asObj(raw); const path = String(s.path || ""); return {
      label: `流 · ${String(s.name || path)}`, hint: `${path} · ${String((asObj(s.video).codec) || "媒体")}`,
      icon: "Play" as const, group: "直播流", keywords: "live stream",
      run: () => { location.hash = `#/live?q=${encodeURIComponent(path)}`; },
    }; }),
    ...list(paths).slice(0, 6).map((raw) => { const p = asObj(raw); const name = String(p.name || ""); return {
      label: `路径 · /${name}`, hint: "配置 / 路径", icon: "Route" as const, group: "路径", keywords: "path config",
      run: () => { location.hash = `#/config/paths?q=${encodeURIComponent(name)}`; },
    }; }),
    ...list(vods).slice(0, 6).map((raw) => { const v = asObj(raw); const title = String(v.title || ""); return {
      label: `点播 · ${title}`, hint: "运行 / 点播", icon: "Film" as const, group: "点播", keywords: "vod recording",
      run: () => { location.hash = `#/vod?q=${encodeURIComponent(title)}`; },
    }; }),
  ];
}

export function openCommandPalette(routes: RouteMeta[], actions: Command[], context: Command[], onSavedViews: () => void) {
  const { palette } = getOverlays();
  return palette(() => <PaletteBody routes={routes} actions={actions} context={context} onSavedViews={onSavedViews} />);
}

function PaletteBody({ routes, actions, context, onSavedViews }: {
  routes: RouteMeta[]; actions: Command[]; context: Command[]; onSavedViews: () => void;
}) {
  const { dataVersion, theme, density, timeMode } = useApp();
  const { closeTop } = getOverlays();
  const [input, setInput] = useState("");
  const [selected, setSelected] = useState(0);
  const [resources, setResources] = useState<Command[]>(resourceCache);
  const inputRef = useRef<HTMLInputElement>(null);
  useEffect(() => { inputRef.current?.focus(); }, []);
  useEffect(() => {
    if (resourceCache.length && Date.now() - resourceFetchedAt < RESOURCE_TTL_MS) return;
    let active = true;
    loadResources().then((items) => {
      if (!active) return;
      resourceCache = items; resourceFetchedAt = Date.now(); setResources(items);
    }).catch(() => {});
    return () => { active = false; };
  }, [dataVersion]);

  const all = useMemo<Command[]>(() => [
    ...routes.map((r) => ({ label: r.label, hint: `${r.group} / ${r.label}`, icon: "ArrowRight" as const, group: "页面", keywords: r.route, run: () => { location.hash = `#/${r.route}`; } })),
    ...resources,
    ...actions.map((a) => a.label === "管理保存的视图" ? { ...a, run: onSavedViews } : a),
    ...context,
  ], [routes, resources, actions, context, onSavedViews]);

  const filtered = useMemo(() => {
    const q = input.trim().toLowerCase();
    return q ? all.filter((c) => `${c.label} ${c.hint || ""} ${c.keywords || ""}`.toLowerCase().includes(q)) : all;
  }, [all, input]);
  const clamped = Math.max(0, Math.min(selected, filtered.length - 1));
  const run = (command: Command) => { closeTop(); command.run(); };
  let group = "";
  return <div className="modal-backdrop" data-palette-backdrop onMouseDown={(e) => { if (e.target === e.currentTarget) closeTop(); }}>
    <div className="command-palette" role="dialog" aria-modal="true" aria-label="命令面板">
      <div className="command-input"><Icon name="Search" /><input ref={inputRef} className="input" value={input}
        placeholder="搜索页面、流、点播或路径…" autoComplete="off" spellCheck={false} aria-label="搜索命令"
        aria-expanded="true" aria-controls="command-list"
        aria-activedescendant={filtered[clamped] ? `command-item-${clamped}` : undefined}
        onChange={(e) => { setInput(e.target.value); setSelected(0); }}
        onKeyDown={(e) => {
          if (e.key === "ArrowDown") { e.preventDefault(); setSelected((n) => Math.min(n + 1, filtered.length - 1)); }
          else if (e.key === "ArrowUp") { e.preventDefault(); setSelected((n) => Math.max(n - 1, 0)); }
          else if (e.key === "Enter" && filtered[clamped]) { e.preventDefault(); run(filtered[clamped]); }
        }} /></div>
      <div className="command-list" id="command-list" role="listbox" aria-label="命令">
        {!filtered.length ? <div className="command-empty">没有匹配项</div> : filtered.map((command, index) => {
          const heading = command.group && command.group !== group ? <div className="command-group">{command.group}</div> : null;
          group = command.group || group;
          return <React.Fragment key={`${command.group}-${command.label}-${index}`}>{heading}
            <button type="button" role="option" id={`command-item-${index}`} aria-selected={index === clamped}
              className={`command-item${index === clamped ? " active" : ""}`} onMouseEnter={() => setSelected(index)}
              onClick={() => run(command)}>
              <span className="command-icon"><Icon name={command.icon} /></span>
              <span><strong>{command.label}</strong>{command.hint && <small>{command.hint}</small>}</span>
              {command.shortcut && <span className="command-shortcut">{command.shortcut}</span>}</button></React.Fragment>;
        })}
      </div>
      <div className="command-foot"><span>↑↓ 选择</span><span>Enter 打开</span><span>Esc 关闭</span>
        <span style={{ marginLeft: "auto" }}>{timeMode === "relative" ? "相对时间" : "绝对时间"} · {density === "compact" ? "紧凑" : "舒适"} · {theme}</span></div>
    </div></div>;
}
