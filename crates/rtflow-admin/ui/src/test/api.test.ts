import { afterEach, describe, expect, it, vi } from "vitest";
import { ApiError, apiV1, setCsrf, setReadonly } from "../lib/api";

afterEach(() => { setReadonly(false); setCsrf(""); vi.restoreAllMocks(); });

describe("api client", () => {
  it("blocks mutations locally in readonly mode", async () => {
    const fetchSpy = vi.spyOn(globalThis, "fetch");
    setReadonly(true);
    await expect(apiV1("/paths", { method: "POST", body: {} })).rejects.toThrow(ApiError);
    expect(fetchSpy).not.toHaveBeenCalled();
  });
  it("sends CSRF token on non-GET requests", async () => {
    const fetchSpy = vi.spyOn(globalThis, "fetch").mockResolvedValue(new Response(JSON.stringify({ ok: true }), { status: 200 }));
    setCsrf("token-123");
    await apiV1("/paths", { method: "POST", body: { name: "x" } });
    expect(fetchSpy).toHaveBeenCalledTimes(1);
    const init = fetchSpy.mock.calls[0][1] as RequestInit;
    expect((init.headers as Record<string, string>)["X-CSRF-Token"]).toBe("token-123");
  });
  it("dispatches unauthorized on 401 and throws ApiError", async () => {
    vi.spyOn(globalThis, "fetch").mockResolvedValue(new Response(JSON.stringify({ error: "unauthorized" }), { status: 401 }));
    const listener = vi.fn();
    window.addEventListener("rtflow:unauthorized", listener);
    await expect(apiV1("/session")).rejects.toMatchObject({ status: 401 });
    expect(listener).toHaveBeenCalledTimes(1);
    window.removeEventListener("rtflow:unauthorized", listener);
  });
});
