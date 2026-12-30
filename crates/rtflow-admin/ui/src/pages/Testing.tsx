import { useCallback, useEffect, useState } from "react";
import { apiV1 } from "../lib/api";
import { copyText, uptime } from "../lib/format";
import type { TestingView } from "../lib/types";
import { useApp, useAutoRefresh } from "../store/AppContext";
import { useOverlays } from "../components/Overlays";
import { Button, Empty, Panel } from "../components/Primitives";

const KINDS: Record<string, [string, string]> = {
  rtmp: ["RTMP 推流", "推送到本机 RTMP 服务"],
  rtsp_tcp: ["RTSP TCP 推流", "推送到本机 RTSP 服务（TCP）"],
  rtsp_udp: ["RTSP UDP 推流", "推送到本机 RTSP 服务（UDP）"],
  srt: ["SRT 推流", "推送到本机 SRT 监听"],
};

export default function TestingPage() {
  const { readonly, toast, bumpData } = useApp();
  const overlays = useOverlays();
  const [data, setData] = useState<TestingView | null>(null);
  const reload = useCallback(async () => {
    try { setData(await apiV1<TestingView>("/testing")); } catch (err) { toast(err instanceof Error ? err.message : String(err), "bad"); }
  }, [toast]);
  useEffect(() => { void reload(); }, [reload]);
  useAutoRefresh(() => reload(), 2000, () => !document.querySelector("details[open]"));
  if (!data) return <div className="skeleton" style={{ height: 160 }} />;
  const enabled = data.enabled === true;
  const active = (data.jobs || []).filter((j) => ["starting", "running", "stopping"].includes(j.state)).length;
  const start = (kind: string) => overlays.dialog({ title: KINDS[kind][0], footer: null, body: <StartForm kind={kind} data={data} onDone={() => { bumpData(); void reload(); }} /> });
  return <div className="stack">
    <div className="page-head"><div><h1>测试体验</h1><p>启动合成测试流，验证 RTMP/RTSP/SRT 接入与 HLS/DASH/WebRTC 播放。</p></div>
      <div className="actions">{enabled && <Button onClick={() => void reload()}>刷新</Button>}</div></div>
    {!enabled ? <Panel title="测试功能未启用"><div className="panel-body"><p className="note">在 <code>rtflow.toml</code> 中显式开启；默认关闭以避免管理台启动进程：</p>
      <pre className="code">{"[testing]\nenabled = true\nffmpeg = \"ffmpeg\"\nmax_jobs = 2"}</pre>
      <p className="note">启用后仅管理员可操作，且只允许固定测试源与本机目标地址。</p></div></Panel>
      : <><div className="two-col"><Panel title="快速测试推流" sub={`${active}/${data.max_jobs}`}><div className="panel-body"><p className="note">启动后 1–3 秒内直播页会出现对应 <code>/live/test-*</code>，可用 HLS/DASH/WebRTC 播放，或直接复制 RTSP 地址用 VLC/ffplay 拉流。</p>
        <div className="test-grid">{Object.entries(KINDS).map(([kind, [label, detail]]) => (
          <button className="panel test-card" key={kind} disabled={!enabled || readonly} onClick={() => start(kind)}>
            <span className="badge">{label}</span><b>{detail}</b><span className="note">testsrc2 · H.264 · AAC</span></button>))}</div></div></Panel>
        <Panel title="运行环境"><div className="panel-body"><dl className="kv">
          <dt>ffmpeg</dt><dd>{data.ffmpeg?.available ? <span className="badge ok">可用</span> : <span className="badge bad">不可用</span>}<div className="mono cell-sub">{data.ffmpeg?.version || data.ffmpeg?.error || ""}</div></dd>
          <dt>任务上限</dt><dd className="mono">{data.max_jobs}</dd><dt>默认时长</dt><dd className="mono">{data.default_duration_secs}s</dd>
          <dt>最大时长</dt><dd className="mono">{data.max_duration_secs}s</dd>
          <dt>RTSP 服务</dt><dd>{data.jobs.find((j) => j.urls?.rtsp)?.urls.rtsp ? <span className="mono">{data.jobs.find((j) => j.urls?.rtsp)?.urls.rtsp}</span> : "启动测试流后生成"}</dd>
        </dl><p className="note" style={{ marginTop: 10 }}>测试推流会占用 CPU 与带宽；这是单路体验工具，不是压测工具。</p></div></Panel></div>
        <Panel title="测试任务" sub="含 stderr 末尾"><div className="panel-body">{data.jobs.length ? <div className="table-wrap"><table className="data"><caption className="sr-only">测试任务</caption><thead><tr><th>类型 / mount</th><th>状态</th><th>PID / 运行</th><th>时长</th><th>操作</th></tr></thead><tbody>
          {data.jobs.map((job) => <tr key={job.id}><td className="mono">{job.kind}<div className="cell-sub mono">{job.mount}</div></td>
            <td><span className={`badge ${["running", "starting"].includes(job.state) ? "ok" : job.state === "stopping" ? "warn" : "bad"}`}>{job.state}</span>
              {job.exit_code != null && <div className="cell-sub">exit {job.exit_code}</div>}</td>
            <td className="mono">{job.pid || "—"}<div className="cell-sub">{uptime(Math.max(0, Math.round((Date.now() - Number(job.started_ms || Date.now())) / 1000)))}</div></td>
            <td className="mono">{job.duration_secs || 0}s</td><td><div className="row-actions">
              <Button onClick={() => { location.hash = `#/live?q=${encodeURIComponent(job.mount)}`; }}>打开直播</Button>
              <Button variant="ghost" onClick={() => void copyText(job.mount)}>复制 mount</Button>
              <Button variant="ghost" disabled={!job.urls?.rtsp} onClick={() => void copyText(job.urls?.rtsp || "")}>复制 RTSP</Button>
              {["starting", "running", "stopping"].includes(job.state) && !readonly && <Button variant="danger" onClick={async () => {
                if (!await overlays.confirm({ title: "停止测试推流", message: "停止这路测试推流？", confirmLabel: "停止", danger: true })) return;
                try { await apiV1("/testing/stop", { method: "POST", body: { id: Number(job.id) } }); toast("已发送停止请求", "ok"); bumpData(); void reload(); }
                catch (err) { toast(err instanceof Error ? err.message : String(err), "bad"); } }}>停止</Button>}</div>
              {job.stderr?.length > 0 && <details className="cell-sub"><summary>stderr</summary><pre className="code">{job.stderr.slice(-8).join("\n")}</pre></details>}</td></tr>)}
        </tbody></table></div> : <Empty title="暂无测试任务" hint="从上方选择一种推流方式开始" />}</div></Panel>
        <Panel title="播放与验证"><div className="panel-body"><div className="test-links">
          <div><b>RTSP</b><span>测试任务启动后，将行内 RTSP 地址复制到 VLC/ffplay；rtflow 自身即 RTSP 服务端。</span></div>
          <div><b>HLS / DASH</b><span>在“直播流”页找到测试 mount，点 HLS/DASH 播放。</span></div>
          <div><b>WebRTC</b><span>行内 mount 进入直播详情，点 WebRTC 预览；延迟最低。</span></div>
        </div></div></Panel></>}</div>;
}

function StartForm({ kind, data, onDone }: { kind: string; data: TestingView; onDone: () => void }) {
  const { toast } = useApp();
  const { closeTop } = useOverlays();
  const [width, setWidth] = useState("1280");
  const [height, setHeight] = useState("720");
  const [fps, setFps] = useState("30");
  const [bitrate, setBitrate] = useState("2500");
  const [duration, setDuration] = useState(String(data.default_duration_secs || 60));
  const [audio, setAudio] = useState(true);
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  const submit = async () => {
    setBusy(true); setError("");
    try { await apiV1("/testing/start", { method: "POST", body: { kind, width: Number(width), height: Number(height), fps: Number(fps),
      bitrate_kbps: Number(bitrate), audio, duration_secs: Number(duration) } });
      closeTop(); toast("测试推流已启动", "ok"); onDone(); }
    catch (err) { setError(err instanceof Error ? err.message : String(err)); }
    finally { setBusy(false); }
  };
  return <div className="stack"><p className="note">{KINDS[kind][1]}；输出为 testsrc2 测试画面 + 1 kHz 音频。</p>
    <div className="field-row"><div className="field"><label htmlFor="test-width">分辨率</label><div className="inline-fields"><input className="input" id="test-width" type="number" min="320" max="1920" step="2" value={width} onChange={(e) => setWidth(e.target.value)} /><span>×</span><input className="input" id="test-height" aria-label="高度" type="number" min="180" max="1080" step="2" value={height} onChange={(e) => setHeight(e.target.value)} /></div></div>
      <div className="field"><label htmlFor="test-fps">帧率</label><input className="input" id="test-fps" type="number" min="1" max="60" value={fps} onChange={(e) => setFps(e.target.value)} /></div></div>
    <div className="field-row"><div className="field"><label htmlFor="test-bitrate">视频码率 (kbps)</label><input className="input" id="test-bitrate" type="number" min="64" max="12000" value={bitrate} onChange={(e) => setBitrate(e.target.value)} /></div>
      <div className="field"><label htmlFor="test-duration">时长（秒）</label><input className="input" id="test-duration" type="number" min="1" max={data.max_duration_secs || 3600} value={duration} onChange={(e) => setDuration(e.target.value)} /></div></div>
    <label className="check"><input type="checkbox" checked={audio} onChange={(e) => setAudio(e.target.checked)} /> 包含 AAC 音频</label>
    {error && <div className="form-error" role="alert">{error}</div>}
    <div className="modal-foot" style={{ padding: 0, border: 0 }}><Button size="medium" onClick={closeTop}>取消</Button><Button variant="primary" size="medium" disabled={busy} onClick={() => void submit()}>开始推流</Button></div>
  </div>;
}
