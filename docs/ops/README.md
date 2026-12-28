# rtflow 运维：Prometheus 与告警

服务端在开启 http.metrics 后于 HTTP 监听端口暴露 /metrics（Prometheus 文本格式，版本 0.0.4）。
禁止公网直曝该端点：用内网抓取、反向代理鉴权或前置防火墙限制来源。

## 抓取配置示例（prometheus.yml）

    scrape_configs:
      - job_name: rtflow
        scrape_interval: 15s
        static_configs:
          - targets: ["127.0.0.1:13080"]
        metrics_path: /metrics

## 告警规则

prometheus-alerts.yml 含 9 条规则（无发布者、进程失联、鉴权失败突增、hook 失败、丢帧、SRT 握手失败、RTCP 丢包、TLS 证书过期、代理故障转移），在 Prometheus 的 rule_files 中引入即可。

## Grafana 仪表盘

grafana-dashboard.json 可直接导入（数据源需选择 Prometheus 类型），含路径在线数、会话数、帧丢弃率、SRT RTT、RTCP 丢包 p95、鉴权失败率、证书剩余天数与运行时长六个面板。

## 证书续期

HTTP/RTSP/RTMPS 的 TLS 证书文件支持热重载：certbot 或 acme.sh 原地续期后，服务在下一次连接检查（至多 5 秒节流）后自动加载新证书，失败时保留旧配置并告警日志。rtflow_tls_cert_expiry_days 指标 < 14 时应触发告警规则 RtflowTlsCertExpiring。

## 内置 TURN 的运维注意

[webrtc] 配置 turn_listen 后，服务在该 UDP 端口提供 TURN 中继，turn: URL 会自动注入给客户端（ice_username/ice_credential 需与 turn_username/turn_password 一致）。turn_listen 为通配地址时必须用 turn_public_addr 声明对外地址，否则 relay 地址不可达。

## 双实例 HA（主备）

两个实例用相同的 [ha] 配置互为 peer：主实例 role = "primary"，备实例 role = "standby"，peer_url 指向对方的 HTTP 基址。备实例监听照常绑定，但 Publisher 注册被门禁拒绝（Conflict），其余静态/代理/VOD 挂载不受影响。看门狗每 heartbeat_interval 向对方 GET /ha/heartbeat；连续不可达累计超过 failover_timeout 后备实例自动提升为主实例放开注册；恢复的主实例若发现对端也 active 会自动降级，避免双主。已连接的会话不迁移，发布端靠各自重连恢复；浏览器播放会话断开后重新 WHEP 即可。

    [ha]
    enabled = true
    role = "standby"
    peer_url = "http://10.0.0.1:13080"
    heartbeat_interval = "2s"
    failover_timeout = "10s"

rtflow_ha_active 指标反映当前是否接受发布注册，应急时可用它确认故障转移是否发生。
