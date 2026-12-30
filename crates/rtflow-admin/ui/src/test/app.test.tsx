import { describe, expect, it, vi } from "vitest";
import { fireEvent, render, screen, waitFor, within } from "@testing-library/react";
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

  it("opens and closes the mobile sidebar and navigates correctly", async () => {
    window.location.hash = "#/overview";
    window.matchMedia = ((query: string) => ({
      matches: query.includes("max-width: 820px"), media: query, onchange: null,
      addEventListener() {}, removeEventListener() {}, addListener() {}, removeListener() {}, dispatchEvent: () => false,
    })) as typeof window.matchMedia;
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
    const menu = screen.getByRole("button", { name: "打开菜单" });
    fireEvent.click(menu);
    expect(document.getElementById("sidebar")).toHaveClass("open");
    expect(document.body).toHaveClass("nav-open");
    const nav = screen.getByRole("link", { name: "直播流" });
    expect(nav.getAttribute("href")).toBe("#/live");
    fireEvent.click(nav);
    await waitFor(() => expect(document.getElementById("sidebar")).not.toHaveClass("open"));
  });


  it("closes the command palette with Escape", async () => {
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
    fireEvent.click(screen.getByRole("button", { name: "搜索 Ctrl K 打开命令面板" }));
    expect(await screen.findByRole("dialog", { name: "命令面板" })).toBeInTheDocument();
    fireEvent.keyDown(document, { key: "Escape" });
    await waitFor(() => expect(screen.queryByRole("dialog", { name: "命令面板" })).not.toBeInTheDocument());
  });

  it("opens form drawers from page actions", async () => {
    window.location.hash = "#/config/paths";
    const session = { authenticated: true, title: "rtflow", username: "admin", csrf: "tok", readonly: false, version: "0.13.0", features: [] };
    vi.spyOn(globalThis, "fetch").mockImplementation(async (input) => {
      const path = String(input);
      const data = path.endsWith("/session") ? session : path.includes("/paths/config") ? []
        : path.includes("/system") ? {} : path.includes("/streams") ? { items: [], total: 0, live_total: 0 }
        : path.includes("/proxies") ? { proxies: [] } : path.includes("/srt/") ? { items: [] }
        : path.includes("/recordings") ? [] : path.includes("/audit") ? { events: [], total: 0 } : {};
      return new Response(JSON.stringify(data), { status: 200 });
    });
    render(<App />);
    await waitFor(() => expect(screen.getByRole("heading", { name: "路径" })).toBeInTheDocument());
    fireEvent.click(screen.getAllByRole("button", { name: "新建路径" })[0]);
    expect(await screen.findByRole("dialog", { name: "新建路径" })).toBeInTheDocument();
  });

  it("marks the active sidebar item after navigation", async () => {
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
    const sidebar = screen.getByRole("complementary", { name: "主导航" });
    const overviewLink = within(sidebar).getByRole("link", { name: "概览" });
    expect(overviewLink).toHaveAttribute("aria-current", "page");
    expect(overviewLink).toHaveClass("active");
    fireEvent.click(within(sidebar).getByRole("link", { name: "直播流" }));
    await waitFor(() => expect(within(sidebar).getByRole("link", { name: "直播流" })).toHaveAttribute("aria-current", "page"));
    expect(within(sidebar).getByRole("link", { name: "直播流" })).toHaveClass("active");
    expect(within(sidebar).getByRole("link", { name: "概览" })).not.toHaveAttribute("aria-current");
  });
});
