export const BASE = window.__ADMIN_BASE__ || "/admin";

let csrf = "";
let readonlyMode = false;

export function setCsrf(value: string): void { csrf = value || ""; }
export function setReadonly(value: boolean): void { readonlyMode = Boolean(value); }

export class ApiError extends Error {
  status: number;
  body: Record<string, unknown>;
  constructor(message: string, status: number, body: Record<string, unknown> = {}) {
    super(message);
    this.status = status;
    this.body = body;
  }
}

interface RequestOptions {
  method?: string;
  body?: unknown;
  headers?: Record<string, string>;
  signal?: AbortSignal;
  timeoutMs?: number;
  v1?: boolean;
}

async function request<T>(path: string, opts: RequestOptions = {}): Promise<T> {
  const method = opts.method || "GET";
  if (readonlyMode && method !== "GET" && method !== "HEAD") {
    throw new ApiError("只读模式下禁止修改", 403);
  }
  const headers: Record<string, string> = { Accept: "application/json", ...(opts.headers || {}) };
  if (opts.body !== undefined) headers["Content-Type"] = "application/json";
  if (method !== "GET" && csrf) headers["X-CSRF-Token"] = csrf;
  const controller = new AbortController();
  const timer = setTimeout(() => controller.abort(), opts.timeoutMs ?? 20000);
  const onExternalAbort = () => controller.abort();
  opts.signal?.addEventListener("abort", onExternalAbort, { once: true });
  let response: Response;
  try {
    response = await fetch((opts.v1 ? BASE + "/api/v1" : BASE + "/api") + path, {
      method,
      credentials: "same-origin",
      headers,
      body: opts.body === undefined ? undefined : JSON.stringify(opts.body),
      signal: controller.signal,
    });
  } catch (error) {
    if (error instanceof DOMException && error.name === "AbortError" && !opts.signal?.aborted) {
      throw new ApiError("请求超时，请稍后重试", 0);
    }
    throw new ApiError("网络连接失败，请检查服务状态", 0);
  } finally {
    clearTimeout(timer);
    opts.signal?.removeEventListener("abort", onExternalAbort);
  }
  const text = await response.text();
  let payload: Record<string, unknown> = {};
  try { payload = text ? JSON.parse(text) : {}; } catch { payload = { message: text }; }
  if (response.status === 401) window.dispatchEvent(new CustomEvent("rtflow:unauthorized"));
  if (!response.ok) {
    const message = String(payload.error || payload.message || `请求失败 (${response.status})`);
    throw new ApiError(message, response.status, payload);
  }
  return payload as T;
}

export const apiV1 = <T>(path: string, opts: Omit<RequestOptions, "v1"> = {}): Promise<T> =>
  request<T>(path, { ...opts, v1: true });
