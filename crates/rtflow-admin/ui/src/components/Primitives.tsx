import React from "react";
import { Search } from "lucide-react";
import { statusInfo } from "../lib/format";

export function Badge({ children, cls = "" }: { children: React.ReactNode; cls?: string }) {
  return <span className={`badge ${cls}`}>{children}</span>;
}

export function StateBadge({ state }: { state?: string | null }) {
  const { label, cls } = statusInfo(state);
  return <Badge cls={cls}>{label}</Badge>;
}

export type ButtonVariant = "primary" | "default" | "ghost" | "danger" | "dangerStrong" | "ghostDanger";
export type ButtonSize = "small" | "medium" | "large" | "icon";

export function btnClasses({ variant = "default", size = "small", strong = false, block = false, className = "" }: {
  variant?: ButtonVariant | "" | string; size?: ButtonSize | ""; strong?: boolean; block?: boolean; className?: string;
} = {}): string {
  const v = strong && variant === "danger" ? "danger strong"
    : variant === "dangerStrong" ? "danger strong"
    : variant === "ghostDanger" ? "ghost danger"
    : variant === "default" || variant === "" ? "" : variant;
  const s = size === "large" ? "large" : size === "icon" ? "icon-only" : size === "medium" || size === "" ? "" : "small";
  return ["btn", s, v, block ? "block" : "", className].filter(Boolean).join(" ");
}

export function Button({ children, variant = "default", size = "small", strong = false, block = false, className = "", ...rest }:
  React.ButtonHTMLAttributes<HTMLButtonElement> & { variant?: ButtonVariant | "" | string; size?: ButtonSize | ""; strong?: boolean; block?: boolean }) {
  return <button className={btnClasses({ variant, size, strong, block, className })} {...rest}>{children}</button>;
}

export function ButtonLink({ children, variant = "default", size = "small", strong = false, block = false, className = "", ...rest }:
  React.AnchorHTMLAttributes<HTMLAnchorElement> & { variant?: ButtonVariant | "" | string; size?: ButtonSize | ""; strong?: boolean; block?: boolean }) {
  return <a className={btnClasses({ variant, size, strong, block, className })} {...rest}>{children}</a>;
}

export function Empty({ title, hint, action }: { title: string; hint: string; action?: React.ReactNode }) {
  return <div className="empty"><h2>{title}</h2><div className="faint">{hint}</div>{action && <div className="actions" style={{ justifyContent: "center", marginTop: 14 }}>{action}</div>}</div>;
}

export function ErrorBanner({ children }: { children: React.ReactNode }) {
  return <div className="error-banner" role="alert">{children}</div>;
}

export function Field({ label, hint, children, className = "" }: { label: string; hint?: string; children: React.ReactNode; className?: string }) {
  let controlId: string | undefined;
  let rendered = children;
  if (React.Children.count(children) === 1 && React.isValidElement(children)) {
    const childProps = children.props as { id?: string; name?: string };
    controlId = childProps.id || (childProps.name ? `f-${childProps.name}` : undefined);
    if (controlId && !childProps.id) rendered = React.cloneElement(children as React.ReactElement<{ id?: string }>, { id: controlId });
  }
  return <div className={`field ${className}`.trim()}><label htmlFor={controlId}>{label}</label>{rendered}{hint && <span className="hint">{hint}</span>}</div>;
}

export function CheckLine({ name, label, checked, onChange, disabled }: {
  name?: string; label: string; checked: boolean; onChange?: (checked: boolean) => void; disabled?: boolean;
}) {
  return <label className="checkline"><input type="checkbox" name={name} checked={checked} disabled={disabled}
    onChange={(e) => onChange?.(e.target.checked)} /> {label}</label>;
}

export function TextInput({ id, name, value, onChange, required, placeholder, disabled, type = "text", autoComplete = "off" }: {
  id?: string; name?: string; value: string; onChange?: (value: string) => void; required?: boolean; placeholder?: string;
  disabled?: boolean; type?: string; autoComplete?: string;
}) {
  return <input className="input" id={id} name={name} type={type} value={value} required={required} placeholder={placeholder}
    disabled={disabled} autoComplete={autoComplete} spellCheck={false}
    onChange={(e) => onChange?.(e.target.value)} />;
}

export function Panel({ title, sub, actions, children, className = "" }: {
  title?: string; sub?: React.ReactNode; actions?: React.ReactNode; children: React.ReactNode; className?: string;
}) {
  return <section className={`panel ${className}`.trim()}>
    {(title || actions || sub) && <div className="panel-head">{title && <h2>{title}</h2>}{sub && <span className="sub">{sub}</span>}
      {actions && <div style={{ marginLeft: "auto", display: "flex", gap: 7, alignItems: "center", flexWrap: "wrap" }}>{actions}</div>}</div>}
    {children}</section>;
}

export function Segmented<T extends string>({ items, value, onChange, attr }: {
  items: { value: T; label: string }[]; value: T; onChange: (value: T) => void; attr?: string;
}) {
  return <div className="seg" {...(attr ? { "data-seg": attr } : {})}>{items.map((item) => (
    <button key={item.value} type="button" className={value === item.value ? "active" : ""}
      aria-pressed={value === item.value} onClick={() => onChange(item.value)}>{item.label}</button>
  ))}</div>;
}

export function Pager({ page, pages, range, onPrev, onNext, prevAttr, nextAttr }: {
  page: number; pages: number; range: string; onPrev: () => void; onNext: () => void;
  prevAttr?: string; nextAttr?: string;
}) {
  return <div className="pager"><span className="meta">{range}</span><div className="pager-buttons">
    <Button variant="ghost" disabled={page <= 1} onClick={onPrev} {...(prevAttr ? { "data-prev": prevAttr } : {})}>上一页</Button>
    <span className="meta">{page} / {pages}</span>
    <Button variant="ghost" disabled={page >= pages} onClick={onNext} {...(nextAttr ? { "data-next": nextAttr } : {})}>下一页</Button>
  </div></div>;
}

export function SortHeader({ field, label, sort, onSort }: {
  field: string; label: string; sort: { field: string; dir: number }; onSort: (field: string) => void;
}) {
  const arrow = sort.field === field ? (sort.dir > 0 ? " ↑" : " ↓") : " ↕";
  return <button className="sort-btn" data-sort={field} onClick={() => onSort(field)}>{label}{arrow}</button>;
}

export function KV({ items }: { items: [string, React.ReactNode][] }) {
  return <dl className="kv">{items.map(([label, value], i) => <React.Fragment key={`${label}-${i}`}><dt>{label}</dt><dd>{value}</dd></React.Fragment>)}</dl>;
}

export function DetailGrid({ items }: { items: { label: string; value: React.ReactNode; mono?: boolean }[] }) {
  return <div className="detail-grid">{items.map((item, i) => <div className="detail-item" key={`${item.label}-${i}`}>
    <span>{item.label}</span><strong className={item.mono ? "mono" : ""}>{item.value}</strong></div>)}</div>;
}

export function Toolbar({ children }: { children: React.ReactNode }) {
  return <div className="toolbar">{children}</div>;
}

export function SearchBox({ value, onChange, label, placeholder, attr }: {
  value: string; onChange: (value: string) => void; label: string; placeholder?: string; attr?: string;
}) {
  return <div className="search"><span className="icon" aria-hidden="true"><Search size={15} /></span><input className="input" type="search" value={value} aria-label={label}
    placeholder={placeholder} onChange={(e) => onChange(e.target.value)} {...(attr ? { [attr]: true } : {})} /></div>;
}

export function Endpoint({ label, url, onCopy }: { label: string; url: string; onCopy: (text: string) => void }) {
  return <div className="endpoint"><span className="endpoint-label">{label}</span><code title={url}>{url}</code>
    <Button variant="ghost" onClick={() => onCopy(url)}>复制</Button></div>;
}
