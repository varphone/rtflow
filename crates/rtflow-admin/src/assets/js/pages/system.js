import { apiV1 } from "../api.js";
import { bytes, esc, uptime } from "../format.js";
import { confirmDialog, copyText, hasOpenLayers, toast } from "../ui.js";

export async function render(params, ctx) {
  const settled = await Promise.allSettled([apiV1("/system"), apiV1("/config"), apiV1("/storage")]);
  if (settled[0].status === "rejected") throw settled[0].reason;
  const system = settled[0].value;
  const config = settled[1].status === "fulfilled" ? settled[1].value : { toml: "" };
  const storage = settled[2].status === "fulfilled" ? settled[2].value : {};
  if (settled[1].status === "rejected") ctx.toast("服务配置加载失败，TOML 视图显示为空（请勿直接保存空配置）", "bad");
  if (settled[2].status === "rejected") ctx.toast("存储信息加载失败", "bad");
  let schema = null;
  try { schema = await apiV1("/config/schema"); } catch (_) { /* schema is auxiliary */ }
  const schemaSections = schema?.sections || [];
  const schemaFieldCount = schemaSections.reduce((total, section) => total + (section.fields?.length || 0), 0);
  let configJson = null;
  try { configJson = (await apiV1("/config-json")).config || null; } catch (_) { /* fall back to TOML view */ }
  const secretField = (name) => /password|secret|token/i.test(name);
  const fieldWidget = (sectionName, fieldName, value) => {
    const path = `${sectionName}.${fieldName}`;
    const id = `cfg-${path}`;
    const secret = secretField(fieldName);
    if (typeof value === "boolean") return `<input type="checkbox" id="${esc(id)}" data-cfg-path="${esc(path)}" ${value ? "checked" : ""}>`;
    if (typeof value === "number") return `<input class="input" type="number" step="any" id="${esc(id)}" data-cfg-path="${esc(path)}" value="${value}">`;
    if (typeof value === "string") return `<input class="input" type="${secret ? "password" : "text"}" id="${esc(id)}" data-cfg-path="${esc(path)}" value="${esc(value)}" ${secret ? 'autocomplete="new-password"' : ""}>`;
    if (value === null || value === undefined) return `<input class="input" type="${secret ? "password" : "text"}" id="${esc(id)}" data-cfg-path="${esc(path)}" value="" placeholder="${secret ? "留空保持当前值" : "（空）"}" ${secret ? 'autocomplete="new-password"' : ""}>`;
    return `<textarea class="input" rows="3" spellcheck="false" id="${esc(id)}" data-cfg-path="${esc(path)}" data-cfg-json="1">${esc(JSON.stringify(value))}</textarea>`;
  };
  const buildFormHtml = (cfg) => schemaSections.map((section) => {
    const sectionValue = cfg?.[section.name];
    if (!sectionValue || typeof sectionValue !== "object" || Array.isArray(sectionValue)) return "";
    return `<div class="form-section"><h3>${esc(section.name)}</h3><div class="field-row">${(section.fields || []).map((field) => `<div class="field"><label for="cfg-${esc(section.name)}.${esc(field.name)}">${esc(field.name)}</label>${fieldWidget(section.name, field.name, sectionValue[field.name])}</div>`).join("")}</div></div>`;
  }).join("");
  const defaultText = (value) => {
    if (value === null || value === undefined) return "—";
    const text = typeof value === "string" ? value : JSON.stringify(value);
    return text.length > 60 ? text.slice(0, 57) + "…" : text;
  };
  const featureInfo = {
    admin: ["管理控制台", "内置管理 API 与 SPA 控制台"],
    hls: ["HLS", "HLS / LL-HLS 切片与播放"],
    "http-flv": ["HTTP-FLV", "HTTP-FLV 低延迟播放"],
    webrtc: ["WebRTC", "WebRTC 播放输出"],
    dash: ["DASH", "MPEG-DASH 播放"],
    rtsp: ["RTSP", "RTSP 推流/拉流"],
    rtmp: ["RTMP", "RTMP 推流/播放"],
    srt: ["SRT", "SRT 推流/拉流"],
    record: ["录制", "录制为 VOD"],
  };
  const backupFile = `rtflow-backup-${new Date().toISOString().slice(0, 10)}.db`;
  const backupCommand = `rtflow-server --db-backup ${backupFile}`;
  const verifyCommand = `sqlite3 ${backupFile} "PRAGMA integrity_check;"`;
  const features = (system.features || []).map((feature) => {
    const [label, description] = featureInfo[feature] || [feature, feature];
    return `<span class="badge" title="${esc(description)}">${esc(label)}</span>`;
  }).join("");
  return {
    title: "系统",
    subtitle: "服务配置可编辑并热重载，存储诊断只读。",
    actions: `<button class="btn small" data-download-diagnostic>下载诊断</button><button class="btn small" data-copy-diagnostic>复制诊断信息</button>`,
    html: `<div class="stack">
      <div class="two-col">
        <section class="panel"><div class="panel-head"><h2>服务配置</h2><span class="sub">TOML · 可编辑${schemaFieldCount ? ` · ${schemaSections.length} 段/${schemaFieldCount} 字段` : ""}</span><div class="seg" style="margin-left:auto"><button data-config-view="form" aria-pressed="${configJson ? "true" : "false"}" class="${configJson ? "active" : ""}">表单</button><button data-config-view="toml" aria-pressed="${configJson ? "false" : "true"}" class="${configJson ? "" : "active"}">TOML 源码</button></div><div class="actions">${ctx.readonly ? "" : `<button class="btn small" data-save-config>保存并重载</button>`}<button class="btn small ghost" data-copy-config ${configJson ? "hidden" : ""}>复制</button><button class="btn small ghost" data-download-config ${configJson ? "hidden" : ""}>下载</button></div></div>
          <div class="panel-body"><p class="note">编辑后点「保存并重载」写回 <code>rtflow.toml</code> 并触发 SIGHUP（路径/录制/点播目录等热生效；监听、TLS、日志与鉴权变更需重启，见重载报告）。脱敏字段（<redacted>）保存前需补回真实值。</p>
          <div data-config-form-view ${configJson ? "" : "hidden"}>${configJson ? buildFormHtml(configJson) : ""}</div>
          <div data-config-toml-view ${configJson ? "hidden" : ""}>
          <label class="sr-only" for="config-toml">服务配置 TOML</label>
          <textarea id="config-toml" class="code" style="width:100%;height:420px;box-sizing:border-box" spellcheck="false" aria-label="服务配置 TOML" ${ctx.readonly ? "disabled" : ""}>${esc(config.toml || "")}</textarea>
          </div>
          <div class="form-error" data-config-error role="alert" hidden></div>
          <div class="note" data-reload-report>最近重载：读取中…</div></div></section>
        <div class="stack">
          <section class="panel"><div class="panel-head"><h2>运行</h2></div><div class="panel-body"><dl class="kv">
            <dt>版本</dt><dd class="mono">${esc(system.version || "—")}</dd><dt>运行时长</dt><dd data-system-uptime>${esc(uptime(system.uptime_seconds))}</dd>
            <dt>在线流</dt><dd class="mono" data-system-mounts>${Number(system.mounts || 0)}</dd><dt>控制台路径</dt><dd class="mono base-value"><span>${esc(system.base_path || "/admin")}</span><button class="copy-inline" data-copy-value="${esc(system.base_path || "/admin")}" aria-label="复制控制台路径" title="复制">⧉</button></dd>
            <dt>HLS 前缀</dt><dd class="mono base-value"><span>${esc(system.hls_prefix || "/hls")}</span><button class="copy-inline" data-copy-value="${esc(system.hls_prefix || "/hls")}" aria-label="复制 HLS 前缀" title="复制">⧉</button></dd>
            <dt>RTSP 基地址</dt><dd class="mono base-value"><span title="${esc(system.rtsp_base || "")}">${esc(system.rtsp_base || "—")}</span>${system.rtsp_base ? `<button class="copy-inline" data-copy-base="${esc(system.rtsp_base)}" aria-label="复制 RTSP 基地址" title="复制">⧉</button>` : ""}</dd>
            <dt>RTMP 基地址</dt><dd class="mono base-value"><span title="${esc(system.rtmp_base || "")}">${esc(system.rtmp_base || "—")}</span>${system.rtmp_base ? `<button class="copy-inline" data-copy-base="${esc(system.rtmp_base)}" aria-label="复制 RTMP 基地址" title="复制">⧉</button>` : ""}</dd></dl></div></section>
          <section class="panel"><div class="panel-head"><h2>存储</h2></div><div class="panel-body"><dl class="kv">
            <dt>Schema</dt><dd class="mono">v${Number(storage.schema_version || 0)}</dd><dt>数据库大小</dt><dd class="mono" data-storage-bytes>${bytes(storage.bytes)}</dd>
            <dt>备份</dt><dd class="mono" style="overflow-wrap:anywhere">${esc(backupCommand)}</dd>
            <dt>校验</dt><dd class="mono base-value wrap"><span title="${esc(verifyCommand)}">${esc(verifyCommand)}</span><button class="copy-inline" data-copy-value="${esc(verifyCommand)}" aria-label="复制校验命令" title="复制">⧉</button></dd></dl>
            <div class="actions" style="margin-top:10px"><button class="btn small ghost" data-copy-backup>复制备份命令</button></div>
            <p class="note" data-system-stale hidden>状态更新失败，以下显示的是上次成功获取的数据。</p>
            <p class="note" style="margin:10px 0 0">备份包含路径、密钥、代理、SRT 与录制索引，不包含录制媒体文件；建议在低峰期执行。</p></div></section>
          <section class="panel"><div class="panel-head"><h2>构建特性</h2></div><div class="panel-body"><div class="feature-list">${features || '<span class="faint">无</span>'}</div></div></section>
        </div>
      </div>
      <section class="panel"><div class="panel-head"><h2>配置结构</h2><span class="sub">字段与默认值（只读参考）</span><div class="actions" style="margin-left:auto"><input class="input" type="search" data-schema-search aria-label="搜索配置字段" placeholder="搜索字段或配置段" style="width:220px"></div></div><div class="panel-body"><div data-schema-body style="max-height:420px;overflow:auto">${schemaSections.length ? schemaSections.map((section) => `<div data-schema-section><h3>${esc(section.name)}</h3><dl class="kv">${(section.fields || []).map((field) => `<dt class="mono" data-schema-field="${esc(section.name)}.${esc(field.name)}" title="${esc(field.type || "")}">${esc(field.name)}</dt><dd class="mono">${esc(defaultText(field.default))}</dd>`).join("")}</dl></div>`).join("") : '<p class="note">配置结构不可用。</p>'}</div></div></section>
      <section class="panel"><div class="panel-head"><h2>安全</h2></div><div class="panel-body">
        <div class="security-grid">
          <div><span>会话 Cookie</span><b class="badge ok">HttpOnly · SameSite=Strict</b></div>
          <div><span>CSRF</span><b class="badge ok">写操作校验</b></div>
          <div><span>控制台模式</span><b class="badge ${system.readonly ? "" : "ok"}">${system.readonly ? "只读" : "可写"}</b></div>
          <div><span>传输</span><b class="badge warn">建议 HTTPS 反向代理</b></div>
        </div>
        <p class="note" style="margin:12px 0 0">生产环境建议启用 HTTPS，并设置 <code>secure_cookies</code>；管理员密码与 TLS 证书仅通过 <code>rtflow.toml</code> 修改。</p>
      </div></section>
    </div>`,
    mount(root) {
      const ta = root.querySelector("#config-toml");
      if (ctx.readonly) root.querySelectorAll("[data-cfg-path]").forEach((input) => { input.disabled = true; });
      let latestSystem = system;
      let latestStorage = storage;
      const buildDiagnostic = () => [
        `rtflow ${latestSystem.version || ""}`,
        `time: ${new Date().toISOString()}`,
        `url: ${location.href}`,
        `uptime: ${uptime(latestSystem.uptime_seconds)}`,
        `mounts: ${Number(latestSystem.mounts || 0)}`,
        `schema: v${Number(latestStorage.schema_version || 0)}`,
        `database: ${bytes(latestStorage.bytes)}`,
        `features: ${(latestSystem.features || []).join(", ")}`,
        `hls: ${latestSystem.hls_prefix || "/hls"}`,
        `rtsp: ${latestSystem.rtsp_base || "-"}`,
        `rtmp: ${latestSystem.rtmp_base || "-"}`,
        `user-agent: ${navigator.userAgent}`,
      ].join("\n");
      const uptimeNode = root.querySelector("[data-system-uptime]");
      const mountsNode = root.querySelector("[data-system-mounts]");
      const storageNode = root.querySelector("[data-storage-bytes]");
      let startedAt = Date.now();
      let baseUptime = Number(system.uptime_seconds || 0);
      const tick = () => {
        if (document.hidden) return;
        if (uptimeNode) uptimeNode.textContent = uptime(baseUptime + (Date.now() - startedAt) / 1000);
      };
      const timer = setInterval(async () => {
        tick();
        if (document.hidden || hasOpenLayers()) return;
        try {
          const [latest, latestStorage] = await Promise.all([apiV1("/system"), apiV1("/storage")]);
          if (mountsNode) mountsNode.textContent = String(Number(latest.mounts || 0));
          if (storageNode) storageNode.textContent = bytes(latestStorage.bytes);
          latestSystem = latest;
          latestStorage = latestStorage;
          const staleNode = root.querySelector("[data-system-stale]");
          if (staleNode) staleNode.hidden = true;
          if (latest.uptime_seconds !== undefined) {
            baseUptime = Number(latest.uptime_seconds || 0);
            startedAt = Date.now();
          }
        } catch (_) {
          const staleNode = root.querySelector("[data-system-stale]");
          if (staleNode) staleNode.hidden = false;
        }
      }, 15000);
      const schemaSearch = root.querySelector("[data-schema-search]");
      schemaSearch?.addEventListener("input", () => {
        const needle = schemaSearch.value.trim().toLowerCase();
        root.querySelectorAll("[data-schema-section]").forEach((section) => {
          let any = false;
          section.querySelectorAll("[data-schema-field]").forEach((node) => {
            const hit = !needle || node.dataset.schemaField.toLowerCase().includes(needle);
            node.hidden = !hit;
            if (node.nextElementSibling) node.nextElementSibling.hidden = !hit;
            if (hit) any = true;
          });
          section.hidden = !any;
        });
      });
      const copyDiagBtn = root.querySelector("[data-copy-diagnostic]");
      if (copyDiagBtn) copyDiagBtn.onclick = async () => {
        try { await copyText(buildDiagnostic()); toast("诊断信息已复制", "ok"); } catch (_) { toast("复制失败", "bad"); }
      };
      const downloadDiagBtn = root.querySelector("[data-download-diagnostic]");
      if (downloadDiagBtn) downloadDiagBtn.onclick = () => {
        const now = new Date().toISOString().replace(/[:.]/g, "-").slice(0, 19);
        const url = URL.createObjectURL(new Blob([buildDiagnostic()], { type: "text/plain;charset=utf-8" }));
        const link = document.createElement("a");
        link.href = url;
        link.download = `rtflow-diagnostic-${now}.txt`;
        link.click();
        setTimeout(() => URL.revokeObjectURL(url), 1000);
        toast("诊断信息已下载", "ok");
      };
      const copyConfigBtn = root.querySelector("[data-copy-config]");
      if (copyConfigBtn) copyConfigBtn.onclick = async () => {
        try { await copyText(ta?.value || ""); toast("配置已复制", "ok"); } catch (_) { toast("复制失败", "bad"); }
      };
      root.querySelectorAll("[data-copy-base]").forEach((button) => button.onclick = async () => {
        try { await copyText(button.dataset.copyBase); toast("地址已复制", "ok"); } catch (_) { toast("复制失败", "bad"); }
      });
      root.querySelectorAll("[data-copy-value]").forEach((button) => button.onclick = async () => {
        try { await copyText(button.dataset.copyValue); toast("已复制", "ok"); } catch (_) { toast("复制失败", "bad"); }
      });
      root.querySelector("[data-copy-backup]").onclick = async () => {
        try { await copyText(backupCommand); toast("命令已复制", "ok"); } catch (_) { toast("复制失败", "bad"); }
      };
      const downloadConfigBtn = root.querySelector("[data-download-config]");
      if (downloadConfigBtn) downloadConfigBtn.onclick = () => {
        const url = URL.createObjectURL(new Blob([ta?.value || ""], { type: "text/plain;charset=utf-8" }));
        const link = document.createElement("a");
        link.href = url;
        link.download = "rtflow.toml";
        document.body.appendChild(link);
        link.click();
        link.remove();
        URL.revokeObjectURL(url);
        toast("配置已下载", "ok");
      };
      const reportNode = root.querySelector("[data-reload-report]");
      let lastFinished = 0;
      const renderReport = (report) => {
        if (!reportNode || !report) return;
        const applied = report.applied || [];
        const restart = report.restart_required || [];
        const when = report.finished_at_unix_ms ? new Date(report.finished_at_unix_ms).toLocaleString() : "尚未发生";
        reportNode.textContent = "最近重载（" + when + "）：已生效 " + applied.length + " 项" + (restart.length ? "，需重启 " + restart.length + " 项（" + restart.join("、") + "）" : "") + (report.error ? "；重载错误：" + report.error : "");
        if (typeof report.finished_at_unix_ms === "number") lastFinished = report.finished_at_unix_ms;
      };
      const loadReport = async () => {
        try { renderReport(await apiV1("/config/reloads")); } catch (_) { /* keep placeholder */ }
      };
      loadReport();
      let configView = configJson ? "form" : "toml";
      let currentConfigJson = configJson ? JSON.parse(JSON.stringify(configJson)) : null;
      const setConfigView = (mode) => {
        configView = mode;
        const formView = root.querySelector("[data-config-form-view]");
        const tomlView = root.querySelector("[data-config-toml-view]");
        if (formView) formView.hidden = mode !== "form";
        if (tomlView) tomlView.hidden = mode !== "toml";
        root.querySelectorAll("[data-config-view]").forEach((button) => {
          const active = button.dataset.configView === mode;
          button.classList.toggle("active", active);
          button.setAttribute("aria-pressed", String(active));
        });
        root.querySelector("[data-copy-config]")?.toggleAttribute("hidden", mode === "form");
        root.querySelector("[data-download-config]")?.toggleAttribute("hidden", mode === "form");
      };
      root.querySelectorAll("[data-config-view]").forEach((button) => {
        button.onclick = () => setConfigView(button.dataset.configView);
      });
      const collectForm = () => {
        const out = JSON.parse(JSON.stringify(currentConfigJson));
        const formView = root.querySelector("[data-config-form-view]");
        for (const input of formView.querySelectorAll("[data-cfg-path]")) {
          const [section, field] = input.dataset.cfgPath.split(".");
          if (!out[section] || typeof out[section] !== "object") out[section] = {};
          if (input.type === "checkbox") {
            out[section][field] = input.checked;
          } else if (input.dataset.cfgJson) {
            const raw = input.value.trim();
            if (!raw) out[section][field] = null;
            else {
              try { out[section][field] = JSON.parse(raw); }
              catch (_) { throw new Error("字段 " + input.dataset.cfgPath + " 不是合法 JSON"); }
            }
          } else if (input.type === "number") {
            if (input.value.trim() === "") throw new Error("字段 " + input.dataset.cfgPath + " 不能为空");
            out[section][field] = Number(input.value);
          } else if (secretField(field)) {
            out[section][field] = input.value === "" ? null : input.value;
          } else {
            out[section][field] = input.value === "" && out[section][field] == null ? null : input.value;
          }
        }
        return out;
      };
      const saveBtn = root.querySelector("[data-save-config]");
      if (saveBtn) saveBtn.onclick = async () => {
        const errorBox = root.querySelector("[data-config-error]");
        const showError = (message) => {
          if (errorBox) { errorBox.hidden = false; errorBox.textContent = message; }
        };
        if (errorBox) errorBox.hidden = true;
        let request;
        try {
          if (configView === "form") {
            request = { url: "/config-json", body: collectForm() };
          } else {
            const text = ta?.value || "";
            const redactedLines = text.split("\n").map((line, index) => [index + 1, line]).filter(([, line]) => line.includes("<redacted>")).map(([line]) => line);
            if (redactedLines.length) {
              showError("配置仍含脱敏占位 <redacted>（行 " + redactedLines.join("、") + "），请补回真实值后再保存，服务端也会拒绝保存。");
              toast("配置含脱敏字段，已阻止保存", "bad");
              return;
            }
            request = { url: "/config", body: { toml: text } };
          }
        } catch (e) {
          showError(e.message || String(e));
          toast(e.message || String(e), "bad");
          return;
        }
        if (!await confirmDialog({ title: "保存配置", message: "将写回 rtflow.toml 并触发热重载。监听、TLS、日志与鉴权等变更需重启后生效（结果见下方重载报告）。确认保存？", confirmLabel: "保存并重载" })) return;
        const beforeFinished = lastFinished;
        saveBtn.disabled = true;
        saveBtn.classList.add("loading");
        saveBtn.setAttribute("aria-busy", "true");
        try {
          const res = await apiV1(request.url, { method: "PUT", body: request.body });
          toast(res.reload_signalled ? "配置已保存并已触发重载" : "配置已保存；当前平台需手动重启或发送 SIGHUP", "ok");
          if (configView === "form") {
            try {
              const fresh = (await apiV1("/config-json")).config;
              if (fresh) {
                currentConfigJson = fresh;
                const formView = root.querySelector("[data-config-form-view]");
                if (formView) formView.innerHTML = buildFormHtml(fresh);
              }
            } catch (_) { /* keep current form state */ }
          }
          const deadline = Date.now() + 6000;
          let reportSeen = false;
          while (Date.now() < deadline) {
            await new Promise((resolve) => setTimeout(resolve, 600));
            try {
              const report = await apiV1("/config/reloads");
              renderReport(report);
              if (report?.finished_at_unix_ms > beforeFinished) {
                reportSeen = true;
                if (report.error) toast("重载失败：" + report.error, "bad");
                else toast("重载完成：已生效 " + (report.applied || []).length + " 项" + ((report.restart_required || []).length ? "，" + report.restart_required.length + " 项需重启" : ""), "ok");
                break;
              }
            } catch (_) { /* retry until deadline */ }
          }
          if (!reportSeen) toast("配置已保存，暂未收到重载报告，请稍后刷新页面查看", "");
        } catch (e) {
          showError("保存失败：" + (e.message || e));
          toast("保存失败: " + (e.message || e), "bad");
        } finally {
          saveBtn.disabled = false;
          saveBtn.classList.remove("loading");
          saveBtn.removeAttribute("aria-busy");
        }
      };
      return () => clearInterval(timer);
    },
  };
}
