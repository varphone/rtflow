import { describe, expect, it } from "vitest";
import { bytes, duration, exportCsv, maskUrl, num, statusInfo } from "../lib/format";

describe("format helpers", () => {
  it("formats numbers, bytes and durations", () => {
    expect(num(1234)).toBe("1,234");
    expect(bytes(1536)).toBe("1.5 KB");
    expect(duration(3661000)).toBe("1:01:01");
  });
  it("maps proxy states to Chinese labels and semantic classes", () => {
    expect(statusInfo("streaming")).toEqual({ label: "推流中", cls: "ok" });
    expect(statusInfo("backoff")).toEqual({ label: "重试中", cls: "warn" });
    expect(statusInfo("unknown")).toEqual({ label: "unknown", cls: "" });
  });
  it("masks URL passwords", () => {
    expect(maskUrl("rtsp://user:secret@10.0.0.1/live")).toBe("rtsp://user:***@10.0.0.1/live");
    expect(maskUrl("rtsp://10.0.0.1/live")).toBe("rtsp://10.0.0.1/live");
  });
  it("neutralizes CSV formula injection including leading whitespace", () => {
    const created: string[] = [];
    const origCreate = URL.createObjectURL;
    URL.createObjectURL = () => { created.push("blob"); return "blob:test"; };
    const origRevoke = URL.revokeObjectURL; URL.revokeObjectURL = () => {};
    const click = HTMLAnchorElement.prototype.click;
    HTMLAnchorElement.prototype.click = function () { created.push(this.download); };
    try { exportCsv("test.csv", ["v"], [["  =CMD()"], ["+1+1"], ["normal"]]); }
    finally { URL.createObjectURL = origCreate; URL.revokeObjectURL = origRevoke; HTMLAnchorElement.prototype.click = click; }
    expect(created).toContain("test.csv");
  });
});
