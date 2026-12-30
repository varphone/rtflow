import { useEffect, useMemo, useState } from "react";
import { Link, Outlet, useLocation, useNavigate } from "react-router-dom";
import { apiV1 } from "../lib/api";
import { copyText } from "../lib/format";
import type { SessionView } from "../lib/types";
import { useApp } from "../store/AppContext";
import { getOverlays, useOverlays } from "./Overlays";
import { openCommandPalette, type Command, type IconName, type RouteMeta } from "./CommandPalette";
import { manageViews, saveCurrentView, savedViews } from "./SavedViews";
import { Button } from "./Primitives";
import * as Icons from "lucide-react";

const NAV_ICONS = {
  LayoutDashboard: Icons.LayoutDashboard, Radio: Icons.Radio, Film: Icons.Film, Route: Icons.Route,
  KeyRound: Icons.KeyRound, Video: Icons.Video, Activity: Icons.Activity, CircleDot: Icons.CircleDot,
  FlaskConical: Icons.FlaskConical, Settings: Icons.Settings, ScrollText: Icons.ScrollText, Network: Icons.Network,
} as const;

export interface RouteDef extends RouteMeta { icon: keyof typeof NAV_ICONS; }

export const ROUTES: RouteDef[] = [
  { route: "overview", label: "概览", group: "运行", icon: "LayoutDashboard" },
  { route: "live", label: "直播流", group: "运行", icon: "Radio" },
  { route: "vod", label: "点播", group: "运行", icon: "Film" },
  { route: "config/paths", label: "路径", group: "配置", icon: "Route" },
  { route: "config/keys", label: "推流密钥", group: "配置", icon: "KeyRound" },
  { route: "config/proxies", label: "RTSP 拉流", group: "配置", icon: "Video" },
  { route: "config/srt", label: "SRT", group: "配置", icon: "Activity" },
  { route: "config/recordings", label: "录制", group: "配置", icon: "CircleDot" },
  { route: "testing", label: "测试体验", group: "系统", icon: "FlaskConical" },
  { route: "system", label: "系统", group: "系统", icon: "Settings" },
  { route: "audit", label: "审计日志", group: "系统", icon: "ScrollText" },
  { route: "ha", label: "高可用", group: "系统", icon: "Network" },
];

const NAV_GROUPS = ["运行", "配置", "系统"] as const;
const VALID_ROUTES = new Set(ROUTES.map((r) => r.route));

export function LoginPage() {
  const { session, login } = useApp();
  const [username, setUsername] = useState("");
  const [password, setPassword] = useState("");
  const [show, setShow] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const navigate = useNavigate();
  useEffect(() => { if (session) navigate(location.hash.replace(/^#/, "") || "/overview", { replace: true }); }, [session, navigate]);
  const submit = async (event: React.FormEvent) => {
    event.preventDefault(); setBusy(true); setError("");
    try { await login(username, password); }
    catch (err) { setError(err instanceof Error ? err.message : String(err)); }
    finally { setBusy(false); }
  };
  return <main className="login-wrap"><div className="login-shell">
    <section className="login-aside">
      <div className="brand"><span className="brand-logo">R</span><span>{session?.title || "rtflow"}</span></div>
      <span className="login-kicker">CONTROL PLANE</span><h2>流媒体控制台</h2>
      <p>从一个界面管理发布、播放、录制与回源，掌握每条流的运行状态。</p>
      <ul className="login-points"><li><b>多协议</b><span>RTSP · RTMP · SRT · HLS · WebRTC</span></li>
        <li><b>运行可观测</b><span>实时吞吐、异常与审计记录</span></li>
        <li><b>安全可控</b><span>推流密钥、路径策略与只读模式</span></li></ul>
      <div className="login-aside-foot">SELF-HOSTED · {location.host}</div></section>
    <section className="login-card"><div className="brand login-mobile-brand"><span className="brand-logo">R</span><span>rtflow</span></div>
      <h1>登录</h1><p className="sub">使用管理员账号进入控制台。</p>
      <form id="login-form" className="stack" onSubmit={(e) => void submit(e)}>
        {error && <div className="form-error">{error}</div>}
        <div className="field"><label htmlFor="login-user">用户名</label><input className="input" id="login-user" required autoFocus
          autoComplete="username" value={username} onChange={(e) => setUsername(e.target.value)} /></div>
        <div className="field"><label htmlFor="login-pass">密码</label><div className="password-field">
          <input className="input" id="login-pass" type={show ? "text" : "password"} required autoComplete="current-password"
            value={password} onChange={(e) => setPassword(e.target.value)} />
          <button type="button" className="password-toggle" aria-label={show ? "隐藏密码" : "显示密码"} onClick={() => setShow(!show)}>
            {show ? <Icons.EyeOff size={16} /> : <Icons.Eye size={16} />}</button></div></div>
        <Button variant="primary" size="large" block type="submit" disabled={busy}>{busy ? "登录中…" : "登录"}</Button></form>
      <div className="login-foot"><span>rtflow admin</span><span className="login-hint">登录后按 <kbd>?</kbd> 查看快捷键</span></div>
    </section></div></main>;
}

export function ShellLayout() {
  const app = useApp();
  const { dialog } = useOverlays();
  const location = useLocation();
  const navigate = useNavigate();
  const [sidebarOpen, setSidebarOpen] = useState(false);
  const [collapsed, setCollapsed] = useState(() => localStorage.getItem("rtflow-sidebar") === "collapsed");
  const [userMenu, setUserMenu] = useState(false);
  const [booting, setBooting] = useState(!app.session);
  const narrow = () => window.matchMedia("(max-width: 820px)").matches;

  useEffect(() => {
    if (app.session) { setBooting(false); return; }
    let active = true;
    apiV1<SessionView>("/session").then((s) => { if (active) { app.setSession(s); setBooting(false); } }).catch(() => { if (active) setBooting(false); });
    return () => { active = false; };
  }, [app.session, app.setSession]);

  useEffect(() => {
    document.body.classList.toggle("nav-open", sidebarOpen);
    return () => document.body.classList.remove("nav-open");
  }, [sidebarOpen]);

  useEffect(() => {
    document.documentElement.dataset.sidebar = collapsed ? "collapsed" : "open";
    localStorage.setItem("rtflow-sidebar", collapsed ? "collapsed" : "open");
  }, [collapsed]);

  // HashRouter parses the hash into pathname; location.hash is always empty here.
  const current = location.pathname.replace(/^\//, "");
  const activeRoute = VALID_ROUTES.has(current) ? current : "overview";
  const meta = ROUTES.find((r) => r.route === activeRoute) || ROUTES[0];
  useEffect(() => { document.title = `${meta.label} · ${app.session?.title || "rtflow"}`; }, [meta.label, app.session?.title]);

  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      const target = event.target as HTMLElement | null;
      const typing = target && (target.isContentEditable || ["INPUT", "TEXTAREA", "SELECT"].includes(target.tagName));
      if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === "k") {
        event.preventDefault(); if (app.session && app.layerCount === 0) openPalette(); return;
      }
      if (!app.session || app.layerCount > 0) return;
      if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === "e") { event.preventDefault(); exportCurrentView(); return; }
      if (typing || event.ctrlKey || event.metaKey || event.altKey) return;
      if (event.key === "?") { event.preventDefault(); openShortcuts(); }
      else if (event.key === "/") { event.preventDefault(); document.querySelector<HTMLInputElement>(".toolbar input[type=search]")?.focus(); }
      else if (event.key.toLowerCase() === "r") { event.preventDefault(); navigate(0); }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [app.session, app.layerCount, navigate]);

  useEffect(() => { if (app.layerCount > 0) setUserMenu(false); }, [app.layerCount]);

  useEffect(() => {
    const onClick = () => setUserMenu(false);
    document.addEventListener("click", onClick);
    return () => document.removeEventListener("click", onClick);
  }, []);

  const exportCurrentView = () => {
    const button = document.querySelector<HTMLButtonElement>(
      "[data-action=export],[data-live-export],[data-vod-export],[data-rec-export],[data-proxy-export],[data-srt-export],[data-audit-export]"
    );
    if (button) { button.click(); return; }
    app.toast("当前页面不支持导出", "bad");
  };

  const contextCommands = useMemo<Command[]>(() => {
    const segs = [...document.querySelectorAll<HTMLButtonElement>(".toolbar .seg button")].map((b, i) => ({
      label: `筛选 · ${b.textContent?.trim() || ""}`, hint: "当前页面", icon: "Filter" as IconName, group: "筛选",
      run: () => document.querySelectorAll<HTMLButtonElement>(".toolbar .seg button")[i]?.click(),
    }));
    const sorts = [...document.querySelectorAll<HTMLButtonElement>(".panel [data-sort]")].map((b, i) => ({
      label: `排序 · ${b.textContent?.replace(/[↕↑↓]/g, "").trim() || ""}`, hint: "当前页面", icon: "ArrowUpDown" as IconName, group: "排序",
      run: () => document.querySelectorAll<HTMLButtonElement>(".panel [data-sort]")[i]?.click(),
    }));
    const paging: Command[] = [];
    const prev = document.querySelector<HTMLButtonElement>("[data-audit-prev]");
    const next = document.querySelector<HTMLButtonElement>("[data-audit-next]");
    if (prev && !prev.disabled) paging.push({ label: "分页 · 上一页", hint: "审计日志", icon: "ChevronLeft", group: "分页", run: () => document.querySelector<HTMLButtonElement>("[data-audit-prev]")?.click() });
    if (next && !next.disabled) paging.push({ label: "分页 · 下一页", hint: "审计日志", icon: "ChevronRight", group: "分页", run: () => document.querySelector<HTMLButtonElement>("[data-audit-next]")?.click() });
    return [...segs, ...sorts, ...paging];
  }, [location.pathname, location.search, app.dataVersion]);

  const actions: Command[] = useMemo(() => [
    { label: "刷新当前页面", hint: "重新加载当前数据", icon: "RefreshCw", shortcut: "R", group: "操作", run: () => navigate(0) },
    { label: "保存当前视图", hint: "保存页面与筛选条件到本地", icon: "Star", group: "操作", run: () => saveCurrentView(activeRoute, VALID_ROUTES) },
    { label: "管理保存的视图", hint: "查看或删除本地视图", icon: "Bookmark", group: "操作", run: () => manageViews(VALID_ROUTES) },
    { label: "导出当前视图", hint: "CSV（当前页面支持时）", icon: "Download", group: "操作", run: exportCurrentView },
    { label: "切换深浅主题", hint: "深色 / 浅色 / 跟随系统", icon: "Sun", group: "操作", run: () => app.setTheme(app.theme === "dark" ? "light" : app.theme === "light" ? "system" : "dark") },
    { label: "切换表格密度", hint: "舒适 / 紧凑", icon: "LayoutGrid", group: "操作", run: () => app.setDensity(app.density === "compact" ? "comfortable" : "compact") },
    { label: "切换时间显示", hint: app.timeMode === "relative" ? "当前：相对时间" : "当前：绝对时间", icon: "Clock", group: "操作", run: app.toggleTimeMode },
    { label: "键盘快捷键", hint: "查看可用快捷键", icon: "Keyboard", shortcut: "?", group: "操作", run: openShortcuts },
    { label: "复制当前页面地址", hint: "复制带 hash 的链接", icon: "Copy", group: "操作", run: () => void copyText(window.location.href).then(() => app.toast("链接已复制", "ok")).catch(() => app.toast("复制失败", "bad")) },
    { label: "退出登录", hint: "结束当前管理员会话", icon: "Power", group: "操作", run: () => void app.logout() },
  ], [activeRoute, app, navigate]);

  const openPalette = () => {
    const views = savedViews().map((v) => ({ label: `视图 · ${v.name}`, hint: v.hash, icon: "Star" as IconName, group: "视图", run: () => navigate(v.hash) }));
    openCommandPalette(ROUTES, actions, [...views, ...contextCommands], () => manageViews(VALID_ROUTES));
  };

  function openShortcuts() { dialog({
    title: "键盘快捷键",
    body: <div className="shortcut-list">{[
      [["Ctrl", "K"], "打开命令面板"], [["/"], "聚焦当前页面搜索"], [["↑", "↓"], "命令面板中选择"],
      [["Enter"], "执行命令"], [["Ctrl", "E"], "导出当前视图"], [["R"], "刷新当前页面"],
      [["Esc"], "关闭对话框 / 抽屉 / 侧栏"], [["?"], "打开本帮助"],
    ].map(([keys, desc]) => <div className="shortcut-row" key={String(desc)}>
      <span>{(keys as string[]).map((key) => <kbd key={key}>{key}</kbd>).join(" ")}</span><span>{desc}</span></div>)}</div>,
    footer: <Button size="medium" onClick={() => getOverlays().closeTop()}>关闭</Button>,
  }); }

  if (booting && !app.session) return <div className="stack" style={{ padding: 24 }}><div className="skeleton" style={{ height: 80 }} /></div>;
  if (!app.session) return <LoginPage />;

  const toggleSidebar = () => {
    if (narrow()) setSidebarOpen(!sidebarOpen);
    else setCollapsed(!collapsed);
  };

  return <div className="layout">
    <aside className={`sidebar${sidebarOpen ? " open" : ""}`} id="sidebar" aria-label="主导航">
      <a className="brand" href="#/overview" aria-label="Rrtflow 返回概览"><span className="brand-logo">R</span><span>rtflow</span></a>
      {NAV_GROUPS.map((group) => <nav className="nav-group" aria-label={group} key={group}><div className="nav-label">{group}</div>
        {ROUTES.filter((r) => r.group === group).map((r) => {
          const NavIcon = NAV_ICONS[r.icon];
          const countKey = r.route === "live" ? "live" : r.route === "config/proxies" ? "proxies" : r.route === "config/srt" ? "srt" : "";
          const count = countKey ? app.counts[countKey as keyof typeof app.counts] : 0;
          return <Link key={r.route} to={`/${r.route}`} className={`nav-item${activeRoute === r.route ? " active" : ""}`}
            aria-current={activeRoute === r.route ? "page" : undefined} onClick={() => setSidebarOpen(false)}>
            <NavIcon size={17} aria-hidden="true" /><span>{r.label}</span>
            {countKey && <span className="count">{count || ""}</span>}</Link>;
        })}</nav>)}
      <div className="sidebar-foot"><span>rtflow {app.session.version}</span><span>{app.session.readonly ? "只读模式" : "管理模式"}</span></div>
    </aside>
    <button className="sidebar-backdrop" aria-label="关闭菜单" onClick={() => setSidebarOpen(false)} />
    <div className="main">
      <header className="topbar">
        <Button variant="ghost" size="icon" className="menu-btn" onClick={toggleSidebar} aria-label="打开菜单"><Icons.Menu size={17} /></Button>
        <div className="crumbs" role="navigation" aria-label="面包屑"><span>{meta.group}</span><span>/</span><b>{meta.label}</b></div>
        <div className="top-actions">
          <button className="command-trigger" onClick={openPalette} aria-label="搜索 Ctrl K 打开命令面板"><Icons.Search size={16} /><span>搜索</span><kbd>Ctrl K</kbd></button>
          <a className="health" href="#/system" title={app.healthOk ? "服务运行正常" : "健康检查失败"} aria-label={app.healthOk ? "运行中 服务运行正常" : "异常 健康检查失败"}>
            <span className={`dot ${app.healthOk ? "ok" : "bad"}`} /><span data-health-label>{app.healthOk ? "运行中" : "异常"}</span></a>
          <button className="user-chip" aria-haspopup="menu" aria-expanded={userMenu} onClick={(e) => { e.stopPropagation(); setUserMenu(!userMenu); }}>
            <span className="avatar">{app.session.username.slice(0, 1).toUpperCase()}</span><span>{app.session.username}</span><span className="chev">▾</span></button>
          {userMenu && <div className="user-popover" role="menu" onClick={(e) => e.stopPropagation()}>
            <div className="user-popover-head"><b>{app.session.username}</b><span>{app.session.readonly ? "只读模式" : "管理员"}</span></div>
            <button role="menuitem" onClick={() => { setUserMenu(false); app.setTheme(app.theme === "dark" ? "light" : app.theme === "light" ? "system" : "dark"); }}><span>外观</span><b>{app.theme}</b></button>
            <button role="menuitem" onClick={() => { setUserMenu(false); app.setDensity(app.density === "compact" ? "comfortable" : "compact"); }}><span>表格密度</span><b>{app.density === "compact" ? "紧凑" : "舒适"}</b></button>
            <button role="menuitem" onClick={() => { setUserMenu(false); app.toggleTimeMode(); }}><span>时间显示</span><b>{app.timeMode === "relative" ? "相对" : "绝对"}</b></button>
            <button role="menuitem" onClick={() => { setUserMenu(false); saveCurrentView(activeRoute, VALID_ROUTES); }}><span>保存当前视图</span><b>★</b></button>
            <button role="menuitem" onClick={() => { setUserMenu(false); manageViews(VALID_ROUTES); }}><span>管理视图</span><b>☆</b></button>
            <button role="menuitem" onClick={() => { setUserMenu(false); openShortcuts(); }}><span>键盘快捷键</span><b>?</b></button>
            <button className="danger" onClick={() => void app.logout()}><span>退出登录</span></button></div>}
        </div>
      </header>
      <main className="content" id="content"><div id="page-content"><Outlet /></div></main>
      <div className="sr-only" aria-live="polite">{meta.label} 页面</div>
    </div></div>;
}

export function ToastHost() {
  const { toasts, dismissToast } = useApp();
  return <>{toasts.map((t) => <div key={t.id} className={`toast ${t.kind}`} onClick={() => dismissToast(t.id)}>
    <span className="toast-icon" aria-hidden="true">{t.kind === "bad" ? "✕" : t.kind === "ok" ? "✓" : "ℹ"}</span>
    <span className="toast-msg">{t.message}</span>
    <button type="button" className="toast-close" aria-label="关闭通知" onClick={(e) => { e.stopPropagation(); dismissToast(t.id); }}>×</button>
  </div>)}</>;
}
