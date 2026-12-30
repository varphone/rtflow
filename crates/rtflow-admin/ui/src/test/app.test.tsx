import { describe, expect, it, vi } from "vitest";
import { render, screen, waitFor } from "@testing-library/react";
import App from "../App";

describe("admin shell", () => {
  it("renders the login page when unauthenticated", async () => {
    vi.spyOn(globalThis, "fetch").mockResolvedValue(new Response(JSON.stringify({ authenticated: false, title: "rtflow", username: "", csrf: "", readonly: false, version: "0.13.0", features: [] }), { status: 200 }));
    render(<App />);
    expect(await screen.findByRole("heading", { name: "登录" })).toBeInTheDocument();
  });
  it("renders overview when authenticated", async () => {
    window.location.hash = "#/overview";
    const session = { authenticated: true, title: "rtflow", username: "admin", csrf: "tok", readonly: false, version: "0.13.0", features: [] };
    vi.spyOn(globalThis, "fetch").mockImplementation(async (input) => {
      const path = String(input);
      const data = path.endsWith("/session") ? session : path.includes("/streams") ? { items: [], total: 0, live_total: 0 }
        : path.includes("/proxies") ? { proxies: [] } : path.includes("/srt/") ? { items: [] }
        : path.includes("/recordings") ? [] : path.includes("/system") ? {} : path.includes("/audit") ? { events: [], total: 0 } : {};
      return new Response(JSON.stringify(data), { status: 200 });
    });
    render(<App />);
    await waitFor(() => expect(screen.getByRole("heading", { name: "概览" })).toBeInTheDocument());
    expect(screen.getByRole("complementary", { name: "主导航" })).toBeInTheDocument();
  });
});
