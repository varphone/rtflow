import { openDrawer, field, textInput, checkbox, toast } from "../ui.js";
import { apiV1 } from "../api.js";
import { esc, uniqueName } from "../format.js";

const SCHEDULE_DAYS = [
  ["mon", "周一"],
  ["tue", "周二"],
  ["wed", "周三"],
  ["thu", "周四"],
  ["fri", "周五"],
  ["sat", "周六"],
  ["sun", "周日"],
];

const NEW_OUTPUTS = {
  read: true,
  hls: true,
  dash: false,
  flv: true,
  webrtc: false,
  record: false,
  max_readers: 0,
};

function upstreamRow(upstream = {}, index = 0, prefillPassword = false, passwordHint = "") {
  return `<div class="form-section" data-upstream-row>
    <div style="display:flex;align-items:center;gap:8px"><h3 style="margin:0">上游 ${index + 1}</h3>
      <button type="button" class="btn ghost small" data-remove-upstream style="margin-left:auto">移除</button></div>
    ${field("RTSP URL", textInput("url", upstream.url || "", `required placeholder="rtsp://192.0.2.10/live"`))}
    <div class="field-row">
      ${field("传输", `<select class="input" name="transport">
        <option value="tcp" ${upstream.transport === "tcp" ? "selected" : ""}>TCP</option>
        <option value="udp" ${upstream.transport === "udp" ? "selected" : ""}>UDP</option>
        <option value="auto" ${upstream.transport === "auto" ? "selected" : ""}>Auto</option>
      </select>`)}
      ${field("用户名", textInput("username", upstream.username || ""))}
    </div>
    <div class="field-row">
      ${field("请求超时（秒）", `<input class="input" type="number" min="0" step="0.1" name="req_timeout" value="${upstream.request_timeout_ms ? upstream.request_timeout_ms / 1000 : ""}" placeholder="默认 5">`)}
      ${field("媒体空闲超时（秒）", `<input class="input" type="number" min="0" step="0.1" name="media_idle_timeout" value="${upstream.media_idle_timeout_ms ? upstream.media_idle_timeout_ms / 1000 : ""}" placeholder="默认 15">`)}
    </div>
    ${field("密码", `<input class="input" type="password" name="password" autocomplete="new-password" spellcheck="false" value="${prefillPassword ? esc(upstream.password || "") : ""}" placeholder="${esc(passwordHint)}">`)}
    ${upstream.password && !prefillPassword ? `<label class="checkline"><input type="checkbox" name="clear_password"> 清除已保存密码</label>` : ""}
    <span class="hint" data-pw-url-warning hidden>URL 已变更：留空将按新 URL 匹配不到已保存密码，凭据可能丢失，请重新填写或勾选清除。</span>
  </div>`;
}

function outputChecks(outputs) {
  const item = (name, label, checked) => `<label class="checkline"><input type="checkbox" name="${name}" ${checked ? "checked" : ""}> ${label}</label>`;
  return `${item("output_read", "RTSP 观看", outputs.read !== false)}${item("output_hls", "HLS", outputs.hls)}${item("output_flv", "HTTP-FLV", outputs.flv)}${item("output_dash", "DASH", outputs.dash)}${item("output_webrtc", "WebRTC", outputs.webrtc)}`;
}

export function openProxyDrawer(existing, onSaved, options = {}) {
  const clone = options.clone === true && Boolean(existing);
  const source = existing || options.draft || { path: "", mode: "on-demand", idle_grace_ms: null, upstreams: [{ url: "", transport: "tcp" }] };
  const mount = clone ? { ...source, path: uniqueName(`${source.path}-copy`, options.taken || []) } : source;
  const editing = Boolean(existing) && !clone;
  const upstreams = mount.upstreams?.length ? mount.upstreams : [{ url: "", transport: "tcp" }];
  const prefillPassword = !existing && Boolean(options.draft);
  const passwordHint = editing ? "留空保持不变（URL 变更时旧密码无法自动匹配）" : clone ? "克隆不会复制原密码，请重新填写" : "";
  let drawerForm = null;
  const managed = Boolean(existing) && !clone ? Boolean(existing.managed) : true;
  const outputs = Object.assign({}, NEW_OUTPUTS, mount.outputs || {});
  const schedule = mount.schedule || { days: SCHEDULE_DAYS.map(([value]) => value), start: "08:00", end: "18:00" };
  const scheduleOn = Boolean(mount.schedule);
  openDrawer({
    title: clone ? "复制 RTSP 拉流" : (existing ? "编辑 RTSP 拉流" : "新增 RTSP 拉流"),
    description: clone ? "复制上游、模式与输出；路径不能与现有拉流源重复。" : "主动拉取第三方 RTSP 设备；密码只写不读。",
    body: `
      <div class="form-section">
        <h3>拉流</h3>
        ${field("路径", textInput("path", mount.path, `required ${editing ? "disabled" : ""} placeholder="/cameras/front"`), { hint: "作为直播、录制与点播的路径标识。" })}
        <div class="field-row">
          ${field("模式", `<select class="input" name="mode">
            <option value="on-demand" ${mount.mode === "on-demand" ? "selected" : ""}>按需</option>
            <option value="always" ${mount.mode === "always" ? "selected" : ""}>常连</option>
          </select>`, { hint: "常连会持续占用上游带宽。" })}
          ${field("空闲断开", textInput("idle_grace", mount.idle_grace_ms ? `${mount.idle_grace_ms / 1000}s` : "", "placeholder=\"5s\""))}
        </div>
        ${field("描述刷新间隔", textInput("description_refresh", mount.description_refresh_ms ? `${mount.description_refresh_ms / 1000}s` : "", "placeholder=\"留空沿用全局默认\""))}
        ${checkbox("enabled", "启用该拉流源", mount.enabled !== false)}
      </div>
      <div class="form-section">
        <h3>输出</h3>
        ${!managed ? `<label class="checkline"><input type="checkbox" data-manage-outputs> 由拉流源管理直播与录制输出</label>` : ""}
        <div data-outputs-fields ${!managed ? "hidden" : ""}>
          <div style="display:flex;flex-wrap:wrap;gap:10px 16px">${outputChecks(outputs)}</div>
          <label class="checkline"><input type="checkbox" name="output_record" ${outputs.record ? "checked" : ""}> 录制</label>
          <span class="hint">常连模式下无需观看即可持续录制；按需模式需要首次观看触发。</span>
          ${field("最大观看数", `<input class="input" type="number" min="0" name="output_max_readers" value="${Number(outputs.max_readers || 0)}">`, { hint: "0 表示不限制。" })}
        </div>
        ${!managed ? `<span class="hint">关闭时沿用“路径”页为该路径配置的输出策略。</span>` : ""}
      </div>
      <div class="form-section">
        <h3>定时</h3>
        <label class="checkline"><input type="checkbox" data-schedule-enabled ${scheduleOn ? "checked" : ""}> 启用定时拉流</label>
        <div data-schedule-fields ${scheduleOn ? "" : "hidden"}>
          <div style="display:flex;flex-wrap:wrap;gap:8px 14px">
            ${SCHEDULE_DAYS.map(([value, label]) => `<label class="checkline"><input type="checkbox" name="schedule_day_${value}" ${(schedule.days || []).includes(value) ? "checked" : ""}> ${label}</label>`).join("")}
          </div>
          <div class="field-row">
            ${field("开始", `<input class="input" type="time" name="schedule_start" value="${esc(schedule.start || "08:00")}">`)}
            ${field("结束", `<input class="input" type="time" name="schedule_end" value="${esc(schedule.end || "18:00")}">`)}
          </div>
          <span class="hint">按服务器本地时间执行；结束早于开始表示跨天。窗口外停止拉流并结束录制。</span>
        </div>
      </div>
      <div id="upstreams" class="form-list">${upstreams.map((upstream, index) => upstreamRow(upstream, index, prefillPassword, passwordHint)).join("")}</div>
      <button type="button" class="btn small" data-add-upstream>添加上游</button>`,
    submitLabel: editing ? "保存修改" : (clone ? "创建副本" : "创建拉流"),
    async onSubmit(data, { close }) {
      const scope = drawerForm || document;
      const rows = [...scope.querySelectorAll("#upstreams [data-upstream-row]")];
      const urls = rows.map((row) => {
        const clear = row.querySelector('[name="clear_password"]')?.checked;
        const entry = {
          url: row.querySelector("[name=url]").value,
          transport: row.querySelector("[name=transport]").value,
          username: clear ? null : row.querySelector("[name=username]").value || null,
          password: clear ? "" : row.querySelector("[name=password]").value || null,
        };
        const reqTimeout = Number.parseFloat(row.querySelector('[name="req_timeout"]')?.value);
        if (Number.isFinite(reqTimeout) && reqTimeout > 0) entry.request_timeout = `${reqTimeout}s`;
        const idleTimeout = Number.parseFloat(row.querySelector('[name="media_idle_timeout"]')?.value);
        if (Number.isFinite(idleTimeout) && idleTimeout > 0) entry.media_idle_timeout = `${idleTimeout}s`;
        return entry;
      });
      const manage = scope.querySelector("[data-manage-outputs]");
      const manageOutputs = !manage || manage.checked;
      const body = {
        path: editing ? mount.path : data.get("path"),
        enabled: data.get("enabled") === "on",
        mode: data.get("mode"),
        idle_grace: data.get("idle_grace") || null,
        upstreams: urls,
      };
      const descriptionRefresh = String(data.get("description_refresh") || "").trim();
      if (descriptionRefresh) body.description_refresh = descriptionRefresh;
      if (manageOutputs) {
        body.outputs = {
          read: data.get("output_read") === "on",
          hls: data.get("output_hls") === "on",
          flv: data.get("output_flv") === "on",
          dash: data.get("output_dash") === "on",
          webrtc: data.get("output_webrtc") === "on",
          record: data.get("output_record") === "on",
          max_readers: Number(data.get("output_max_readers") || 0),
        };
      }
      const scheduleOn = scope.querySelector("[data-schedule-enabled]")?.checked;
      if (scheduleOn) {
        const days = SCHEDULE_DAYS.filter(([value]) => data.get(`schedule_day_${value}`) === "on").map(([value]) => value);
        if (!days.length) throw new Error("定时拉流至少选择一天");
        if (data.get("schedule_start") === data.get("schedule_end")) throw new Error("定时窗口的开始与结束不能相同");
        body.schedule = {
          days,
          start: data.get("schedule_start"),
          end: data.get("schedule_end"),
        };
      } else {
        body.schedule = null;
      }
      await apiV1("/proxies", {
        method: editing ? "PATCH" : "POST",
        body,
        headers: editing && mount.revision ? { "If-Match": String(mount.revision) } : {},
      });
      close();
      toast(editing ? "拉流源已保存" : "拉流源已创建", "ok");
      onSaved();
    },
    onMount(root) {
      drawerForm = root.querySelector("form");
      const takeover = root.querySelector("[data-manage-outputs]");
      const fields = root.querySelector("[data-outputs-fields]");
      const record = root.querySelector('[name="output_record"]');
      const mode = root.querySelector('[name="mode"]');
      const scheduleToggle = root.querySelector("[data-schedule-enabled]");
      const scheduleFields = root.querySelector("[data-schedule-fields]");
      const syncSchedule = () => {
        if (scheduleToggle && scheduleFields) {
          scheduleFields.hidden = !scheduleToggle.checked;
          scheduleFields.querySelectorAll("input").forEach((input) => { input.disabled = !scheduleToggle.checked; });
        }
      };
      scheduleToggle?.addEventListener("change", syncSchedule);
      syncSchedule();
      const sync = () => {
        if (takeover && fields) {
          fields.hidden = !takeover.checked;
          fields.querySelectorAll("input, select").forEach((input) => { input.disabled = !takeover.checked; });
        }
      };
      takeover?.addEventListener("change", sync);
      record?.addEventListener("change", () => { if (record.checked && mode) mode.value = "always"; });
      sync();
      root.querySelectorAll("[data-upstream-row]").forEach((row, index) => {
        const original = upstreams[index];
        const urlInput = row.querySelector('[name="url"]');
        const pwInput = row.querySelector('[name="password"]');
        const clearBox = row.querySelector('[name="clear_password"]');
        const warning = row.querySelector("[data-pw-url-warning]");
        if (!original?.password || !urlInput || !pwInput || !warning) return;
        const syncWarning = () => {
          const urlChanged = urlInput.value.trim() !== (original.url || "");
          warning.hidden = !(urlChanged && !pwInput.value && !clearBox?.checked);
        };
        urlInput.addEventListener("input", syncWarning);
        pwInput.addEventListener("input", syncWarning);
        clearBox?.addEventListener("change", syncWarning);
      });
      root.querySelector("[data-add-upstream]").onclick = () => {
        const container = root.querySelector("#upstreams");
        container.insertAdjacentHTML("beforeend", upstreamRow({}, container.children.length));
      };
      root.addEventListener("click", (event) => {
        if (event.target.closest("[data-remove-upstream]")) {
          if (root.querySelectorAll("[data-upstream-row]").length > 1) {
            event.target.closest("[data-upstream-row]").remove();
          } else {
            toast("至少保留一个上游", "bad");
          }
        }
      });
    },
  });
}
