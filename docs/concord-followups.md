# Concord 内核升级待办（Follow-ups）

记录当前为了兼容固定版本 Concord 二进制而在客户端侧保留的过渡性兼容逻辑，以及后续内核升级后的清理步骤。

## 1. 远端订阅 `dns.listen` 自指回环兼容（`hosts` 域名别名展开）

- **上游追踪 Issue**：[concord-net/concord#48](https://github.com/concord-net/concord/issues/48)（`Proxy dial queries the original hostname when a hosts alias needs DNS resolution`，Open；`mihomo v1.19.35` 亦存在相同差异，上游是否修改待确认）
- **引入背景**：部分订阅（如华云 `api-huacloud.dev`）在 `hosts` 中为代理节点域名配置了域名到域名的 CNAME 别名（例如 `*.aws-agent.com: *.apt-agent.dev`），并同时设置 `dns.listen`（如 `0.0.0.0:7874` / `127.0.0.1:7874`）与 `dns.proxy-server-nameserver: [udp://127.0.0.1:7874]`，以此把节点解析绕回本地 DNS Server 展开 `hosts` 别名。
- **为什么在 Concord `v0.1.1+3` 下必须保留回环 `dns.listen`**：
  - Concord 的直连解析路径 `crates/dns/src/engine.rs` 中 `Resolver::lookup_with`（及 `cached_with`）仅调用 `self.hosts.lookup(host).ips()`，在 `crates/dns/src/hosts.rs` 里 `HostLookup::ips()` 遇到 `Hosted::Alias` 直接返回 `None`，不会展开 `hosts` 中的域名别名。
  - 域名别名只会在 DNS Server 路径 `crates/dns/src/enhance.rs` 的 `Resolver::serve`（经由 `dns.listen` 或 `dialer.rs::local()` 短路）中展开。
  - 若客户端在编译期直接删除 `dns.listen` 而不处理自指上游，所有代理节点拨号与测速都会直接向未监听的 `127.0.0.1:<port>` 发 UDP 请求，立刻触发 `Connection refused (os error 61)`。
- **当前客户端过渡方案（方案 B）**：
  - 实现位置：`native/src/config/compile.rs`（`sanitize_untrusted_dns_listen`、`strip_dns_listen`），并在 `native/src/engine/service.rs`（`isolate`）与 `native/src/engine/service/preview.rs`（`preview_runtime_config`）共用 `strip_dns_listen`。
  - 行为：
    1. 当 `!control_dns`、订阅启用了 `dns.enable: true`、`dns.listen` 为非特权端口（`>= 1024`）且订阅的 `proxy-server-nameserver` / `proxy-server-nameserver-policy` / `direct-nameserver` / `nameserver-policy` 中确实存在指向该 `dns.listen` 的回环上游时，将 `dns.listen` 收敛到本机回环地址（如 `0.0.0.0:7874` / `:7874` 改写为 `127.0.0.1:7874`），既不暴露局域网端口，又保留 `hosts` 域名别名解析。
    2. 其他情况（无自指引用、端口 `< 1024`、`dns.enable: false`、Standby 待机隔离 `isolate()`、预览配置 `preview_runtime_config()`）统一通过 `strip_dns_listen` 删除 `dns.listen` 并同步清理指向该被删端口的回环上游，避免残留死回环导致 `os error 61`。
  - 已知局限：保留回环 `dns.listen` 仍会在操作系统上实际绑定该非特权回环端口；若用户本机恰好有其他进程占用同一端口，Concord 绑定失败后仍无法命中进程内短路。
- **后续 Concord 升级后的根治方案**：
  1. 在 Concord 上游修改 `crates/dns/src/engine.rs` 的 `Resolver::lookup_with` 与 `cached_with`：改为读取 `self.hosts.lookup(host).resolve()`（`HostLookup::follow` 已经支持多跳展开与防环）；命中 `Hosted::Alias(target)` 时直接以 `target` 继续后续解析（同时注意遵守 `use_hosts` 开关，并保持 `cached_with` 行为一致）。
  2. 将 `scripts/native-concord.json` 与 `scripts/build-concord-worker.mjs` 升级到包含该改动的 Concord 版本后，清理客户端侧过渡逻辑：
     - 删除 `native/src/config/compile.rs` 中的 `sanitize_untrusted_dns_listen` 与 `rewrite_mismatched_self_refs` 回环保留分支，在 `merge_control` 中对 `!control_dns` 直接调用 `strip_dns_listen(dns)`（保持零额外端口监听，且自动剥离自指回环上游使节点回落到 `nameserver`）；
     - 同步检查 `base_profile_and_guard`，避免仅含自指回环的 `proxy-server-nameserver` 误触发订阅 DNS 保护；
     - 更新 `native/src/config/compile.rs` 中对应的单元测试并移除本条待办。
