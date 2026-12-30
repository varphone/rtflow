import React, { createContext, useCallback, useContext, useEffect, useMemo, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { X } from "lucide-react";
import { useApp } from "../store/AppContext";
import { useLocation } from "react-router-dom";
import { Button, btnClasses } from "./Primitives";
import { copyText } from "../lib/format";

interface ConfirmOpts { title: string; message: string; confirmLabel?: string; danger?: boolean; level?: "normal" | "high"; requireText?: string; }
interface DialogOpts { title: string; body: React.ReactNode; footer?: React.ReactNode; wide?: boolean; onClose?: () => void; }
interface DrawerOpts {
  title: string;
  description?: string;
  body: React.ReactNode;
  submitLabel?: string;
  showSubmit?: boolean;
  onSubmit?: (data: FormData, helpers: { close: () => void }) => void | Promise<void>;
  onClose?: () => void;
  scrollKey?: string;
}
interface BulkFailure { name: string; message: string; }

interface OverlayApi {
  dialog: (opts: DialogOpts) => () => void;
  drawer: (opts: DrawerOpts) => () => void;
  confirm: (opts: ConfirmOpts) => Promise<boolean>;
  bulkResult: (title: string, okCount: number, failures: BulkFailure[], retry?: (items: BulkFailure[]) => Promise<void> | void) => void;
  secret: (title: string, value: string) => void;
  palette: (render: () => React.ReactNode) => () => void;
  closeTop: () => void;
}

const OverlayCtx = createContext<OverlayApi | null>(null);

interface Layer {
  id: number;
  kind: "dialog" | "drawer" | "palette";
  onEscape: () => void;
  render: () => React.ReactNode;
}

function trapFocus(root: HTMLElement, event: KeyboardEvent) {
  if (event.key !== "Tab") return;
  const nodes = [...root.querySelectorAll<HTMLElement>(
    "button:not([disabled]), input:not([disabled]), select:not([disabled]), textarea:not([disabled]), a[href], [tabindex]:not([tabindex='-1'])",
  )].filter((node) => node.offsetParent !== null || node.getClientRects().length > 0);
  if (!nodes.length) return;
  const first = nodes[0], last = nodes[nodes.length - 1];
  if (event.shiftKey && document.activeElement === first) { event.preventDefault(); last.focus(); }
  else if (!event.shiftKey && document.activeElement === last) { event.preventDefault(); first.focus(); }
}

function useLayerShell(onKeyDown?: (e: KeyboardEvent) => void) {
  const ref = useRef<HTMLDivElement>(null);
  useEffect(() => {
    const node = ref.current;
    if (!node) return;
    const key = (event: KeyboardEvent) => {
      if (event.key === "Tab") trapFocus(node, event);
      onKeyDown?.(event);
    };
    node.addEventListener("keydown", key);
    requestAnimationFrame(() => {
      const target = node.querySelector<HTMLElement>("[autofocus]")
        || node.querySelector<HTMLElement>("input, select, textarea")
        || node.querySelector<HTMLElement>(".drawer-body, .modal-body")
        || node.querySelector<HTMLElement>("button, [tabindex]");
      if (target) { if (!target.hasAttribute("tabindex")) target.tabIndex = -1; target.focus(); }
    });
    return () => node.removeEventListener("keydown", key);
  }, [onKeyDown]);
  return ref;
}

export function OverlayProvider({ children }: { children: React.ReactNode }) {
  const { pushLayer, popLayer, toast, session } = useApp();
  const [layers, setLayers] = useState<Layer[]>([]);
  const seq = useRef(0);
  const layersRef = useRef<Layer[]>([]);
  layersRef.current = layers;

  const remove = useCallback((id: number) => {
    if (!layersRef.current.some((l) => l.id === id)) return;
    const active = document.activeElement as HTMLElement | null;
    layersRef.current = layersRef.current.filter((l) => l.id !== id);
    setLayers((prev) => prev.filter((l) => l.id !== id));
    popLayer();
    if (active?.isConnected) requestAnimationFrame(() => active.focus());
  }, [popLayer]);

  const add = useCallback((kind: Layer["kind"], render: (close: () => void) => React.ReactNode, onEscape: (close: () => void) => void) => {
    const id = ++seq.current;
    let closeFn = () => {};
    closeFn = () => remove(id);
    const layer: Layer = { id, kind, onEscape: () => onEscape(closeFn), render: () => render(closeFn) };
    pushLayer();
    setLayers((prev) => [...prev, layer]);
    return closeFn;
  }, [pushLayer, remove]);

  // Session ended (logout/expiry): every layer must disappear with the shell.
  useEffect(() => {
    if (session) return;
    for (const layer of [...layersRef.current].reverse()) remove(layer.id);
  }, [session, remove]);

  // Navigation dismisses transient layers (drawers/dialogs belong to the page that opened them).
  const location = useLocation();
  const firstRoute = useRef(location.pathname);
  useEffect(() => {
    if (firstRoute.current === location.pathname) return;
    firstRoute.current = location.pathname;
    for (const layer of [...layersRef.current].reverse()) remove(layer.id);
  }, [location.pathname, remove]);

  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if (event.key !== "Escape") return;
      const top = layersRef.current[layersRef.current.length - 1];
      if (!top) return;
      event.preventDefault();
      top.onEscape();
    };
    document.addEventListener("keydown", onKey);
    return () => document.removeEventListener("keydown", onKey);
  }, []);

  const dialog = useCallback((opts: DialogOpts) => add("dialog", (close) => <DialogBox {...opts} close={close} />, (close) => { close(); }), [add]);

  const confirm = useCallback((opts: ConfirmOpts) => new Promise<boolean>((resolve) => {
    let settled = false;
    const settle = (value: boolean) => { if (!settled) { settled = true; resolve(value); } };
    add("dialog", (close) => (
      <ConfirmBox opts={opts} onCancel={() => { settle(false); close(); }} onConfirm={() => { settle(true); close(); }} />
    ), (close) => { settle(false); close(); });
  }), [add]);

  const drawer = useCallback((opts: DrawerOpts) => {
    const escapeRef: { fn: () => void } = { fn: () => {} };
    const close = add("drawer", (closeFn) => (
      <DrawerBox {...opts} close={closeFn} confirm={confirm}
        registerEscape={(fn) => { escapeRef.fn = fn; }} />
    ), () => { escapeRef.fn(); });
    escapeRef.fn = close;
    return close;
  }, [add, confirm]);

  const bulkResult = useCallback((title: string, okCount: number, failures: BulkFailure[], retry?: (items: BulkFailure[]) => Promise<void> | void) => {
    add("dialog", (close) => <BulkResultBox title={title} okCount={okCount} failures={failures} retry={retry} close={close} />, (close) => { close(); });
  }, [add]);

  const secret = useCallback((title: string, value: string) => {
    add("dialog", (close) => <SecretBox title={title} value={value} close={close} toast={toast} />, (close) => { close(); });
  }, [add, toast]);

  const palette = useCallback((render: () => React.ReactNode) => add("palette", () => render(), (close) => { close(); }), [add]);

  const closeTop = useCallback(() => {
    const top = layersRef.current[layersRef.current.length - 1];
    if (top) top.onEscape();
  }, []);

  const api = useMemo<OverlayApi>(() => ({ dialog, drawer, confirm, bulkResult, secret, palette, closeTop }), [dialog, drawer, confirm, bulkResult, secret, palette, closeTop]);
  activeOverlays = api;

  return <OverlayCtx.Provider value={api}>
    {children}
    {createPortal(<>{layers.map((layer) => <React.Fragment key={layer.id}>{layer.render()}</React.Fragment>)}</>, document.getElementById("modal-root") || document.body)}
  </OverlayCtx.Provider>;
}

let activeOverlays: OverlayApi | null = null;

/** Imperative access for non-component helpers (e.g. the media player). */
export function getOverlays(): OverlayApi {
  if (!activeOverlays) throw new Error("OverlayProvider is not mounted");
  return activeOverlays;
}

export function useOverlays(): OverlayApi {
  const ctx = useContext(OverlayCtx);
  if (!ctx) throw new Error("useOverlays must be used inside OverlayProvider");
  return ctx;
}

function DialogBox({ title, body, footer, wide, close }: DialogOpts & { close: () => void }) {
  const ref = useLayerShell();
  const footerNode = footer === undefined ? <Button size="medium" data-close-dialog onClick={close}>关闭</Button> : footer;
  return <div ref={ref} className="modal-backdrop" onMouseDown={(e) => { if (e.target === e.currentTarget) close(); }}>
    <div className={`modal${wide ? " wide" : ""}`} role="dialog" aria-modal="true" aria-label={title}>
      <div className="modal-head"><h2>{title}</h2><button className={btnClasses({ variant: "ghost", size: "icon" })} onClick={close} aria-label="关闭"><X size={16} /></button></div>
      <div className="modal-body">{body}</div>
      {footerNode && <div className="modal-foot">{footerNode}</div>}
    </div></div>;
}

function ConfirmBox({ opts, onCancel, onConfirm }: { opts: ConfirmOpts; onCancel: () => void; onConfirm: () => void }) {
  const [typed, setTyped] = useState("");
  const requireText = opts.requireText || "";
  const high = opts.level === "high" || Boolean(requireText);
  const canConfirm = !requireText || typed.trim() === requireText;
  return <div className="modal-backdrop" onMouseDown={(e) => { if (e.target === e.currentTarget) onCancel(); }}>
    <div className="modal" role="alertdialog" aria-modal="true" aria-label={opts.title}>
      <div className="modal-head"><h2>{opts.title}</h2><button className={btnClasses({ variant: "ghost", size: "icon" })} onClick={onCancel} aria-label="关闭"><X size={16} /></button></div>
      <div className="modal-body">
        <p className="note">{opts.message}</p>
        {requireText && <div className="field"><label htmlFor="confirm-typed">输入 <code>{requireText}</code> 以确认</label>
          <input className="input" id="confirm-typed" autoFocus autoComplete="off" spellCheck={false} value={typed} onChange={(e) => setTyped(e.target.value)} placeholder={requireText} /></div>}
      </div>
      <div className="modal-foot"><button className={btnClasses({ size: "medium" })} onClick={onCancel} autoFocus={!requireText}>取消</button>
        <Button variant={high ? "dangerStrong" : opts.danger ? "danger" : "primary"} size="medium" disabled={!canConfirm} onClick={onConfirm}>{opts.confirmLabel || "确认"}</Button></div>
    </div></div>;
}

function DrawerBox({ title, description, body, submitLabel = "保存", showSubmit = true, onSubmit, close, confirm, registerEscape }: DrawerOpts & { close: () => void; confirm: OverlayApi["confirm"]; registerEscape?: (fn: () => void) => void }) {
  const [dirty, setDirty] = useState(false);
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  const forceClose = useCallback(() => { close(); }, [close]);
  const requestClose = useCallback(async () => {
    if (dirty && !(await confirm({ title: "放弃修改？", message: "有未保存的修改，确定放弃？", confirmLabel: "放弃", danger: true, level: "high" }))) return;
    forceClose();
  }, [dirty, confirm, forceClose]);
  useEffect(() => { registerEscape?.(() => { void requestClose(); }); }, [registerEscape, requestClose]);
  const ref = useRef<HTMLDivElement>(null);
  useEffect(() => {
    const node = ref.current;
    if (!node) return;
    const onKey = (event: KeyboardEvent) => { if (event.key === "Tab") trapFocus(node, event); };
    node.addEventListener("keydown", onKey);
    return () => node.removeEventListener("keydown", onKey);
  }, []);
  const handleSubmit = async (event: React.FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    if (!onSubmit || busy) return;
    setError(""); setBusy(true);
    try { await onSubmit(new FormData(event.currentTarget), { close: forceClose }); }
    catch (err) { setError(err instanceof Error ? err.message : String(err)); }
    finally { setBusy(false); }
  };
  return <div ref={ref} className="drawer-backdrop" onMouseDown={(e) => { if (e.target === e.currentTarget) void requestClose(); }}>
    <aside className="drawer" role="dialog" aria-modal="true" aria-label={title}>
      <div className="drawer-head"><div><h2>{title}</h2>{description && <p>{description}</p>}</div>
        <button className={btnClasses({ variant: "ghost", size: "icon" })} style={{ marginLeft: "auto" }} onClick={() => void requestClose()} aria-label="关闭"><X size={16} /></button></div>
      <form className="drawer-form" style={{ display: "contents" }} onSubmit={handleSubmit} onInput={() => setDirty(true)}>
        <div className="drawer-body">
          {error && <div className="form-error" role="alert">{error}</div>}
          {body}
        </div>
        <div className="drawer-foot"><Button type="button" size="medium" onClick={() => void requestClose()}>{showSubmit ? "取消" : "关闭"}</Button>
          {showSubmit && <Button type="submit" variant="primary" size="medium" disabled={busy} aria-busy={busy}>{submitLabel}</Button>}</div>
      </form>
    </aside></div>;
}

function BulkResultBox({ title, okCount, failures, retry, close }: {
  title: string; okCount: number; failures: BulkFailure[];
  retry?: (items: BulkFailure[]) => Promise<void> | void; close: () => void;
}) {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const onRetry = async () => {
    if (!retry || busy) return;
    setBusy(true); setError("");
    try { await retry(failures); close(); }
    catch (err) { setError(err instanceof Error ? err.message : String(err)); }
    finally { setBusy(false); }
  };
  return <div className="modal-backdrop" onMouseDown={(e) => { if (e.target === e.currentTarget) close(); }}>
    <div className="modal" role="dialog" aria-modal="true" aria-label={title}>
      <div className="modal-head"><h2>{title}</h2><button className={btnClasses({ variant: "ghost", size: "icon" })} onClick={close} aria-label="关闭"><X size={16} /></button></div>
      <div className="modal-body"><div className="stack">
        <p className="note">成功 {okCount} 项，失败 {failures.length} 项。</p>
        {error && <div className="form-error" role="alert">{error}</div>}
        {failures.map((item) => <div className="detail-item" key={item.name}><span className="mono">{item.name}</span><strong className="cell-sub">{item.message}</strong></div>)}
      </div></div>
      <div className="modal-foot"><button className={btnClasses({ size: "medium" })} onClick={close}>关闭</button>{retry && <Button variant="primary" size="medium" disabled={busy} onClick={() => void onRetry()}>重试失败项</Button>}</div>
    </div></div>;
}

function SecretBox({ title, value, close, toast }: { title: string; value: string; close: () => void; toast: (m: string, k?: "" | "ok" | "bad") => void }) {
  const [failed, setFailed] = useState(false);
  const onCopy = async () => {
    try { await copyText(value); toast("密钥已复制，请妥善保存", "ok"); close(); }
    catch { setFailed(true); }
  };
  return <div className="modal-backdrop" onMouseDown={(e) => { if (e.target === e.currentTarget) close(); }}>
    <div className="modal" role="dialog" aria-modal="true" aria-label={title}>
      <div className="modal-head"><h2>{title}</h2><button className={btnClasses({ variant: "ghost", size: "icon" })} onClick={close} aria-label="关闭"><X size={16} /></button></div>
      <div className="modal-body"><div className="stack">
        <p className="note">请立即保存，关闭后无法再次查看。</p>
        <pre className="code">{value}</pre>
        {failed && <p className="form-error" role="alert">自动复制失败，密钥不会被丢弃：请手动选中上方文本复制，或点“我已保存”再关闭。</p>}
      </div></div>
      <div className="modal-foot"><button className={btnClasses({ size: "medium" })} onClick={close}>我已保存，关闭</button><Button variant="primary" size="medium" onClick={() => void onCopy()}>复制并关闭</Button></div>
    </div></div>;
}
