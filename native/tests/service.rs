//! Offline actor and HTTP contract tests with synthetic data and loopback listeners.
//! Only the explicitly ignored Concord test requires a bundled sidecar.
use anyhow::{Context, Result, ensure};
use clash_club_native::{
    config::{Catalog, Kind},
    engine::{
        events::{Action, Change, Event, Status},
        service::Client,
    },
    storage::Workspace,
};
use serde_json::{Value, json};
use std::{net::TcpListener, time::Duration};
use tokio::{sync::mpsc::Receiver, time::timeout};

async fn next(rx: &mut Receiver<Event>) -> Result<Event> {
    timeout(Duration::from_secs(6), rx.recv())
        .await?
        .context("service stopped")
}
async fn status(rx: &mut Receiver<Event>) -> Result<Status> {
    loop {
        match next(rx).await? {
            Event::Ready(s) => return Ok(s),
            Event::Failure(s) => anyhow::bail!("{s}"),
            _ => {}
        }
    }
}
async fn approval(rx: &mut Receiver<Event>) -> Result<(u64, String)> {
    loop {
        match next(rx).await? {
            Event::Approval(Some(req)) => return Ok(req),
            Event::Failure(s) => anyhow::bail!("{s}"),
            _ => {}
        }
    }
}

#[test]
fn smart_group_conversion_preserves_existing_preferences() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let ws = Workspace::open(dir.path().into())?;
    let fresh = Catalog::load(&ws)?;
    assert_eq!(fresh.core(), "concord");
    assert_eq!(fresh.app["enableSmartOverride"], false);
    for (settings, expected) in [
        ("appTheme: dark", false),
        ("core: concord", false),
        ("core: mihomo-smart", true),
        ("core: mihomo\nenableSmartCore: true", true),
        ("core: concord\nenableSmartOverride: false", false),
        ("core: concord\nenableSmartOverride: true", true),
    ] {
        std::fs::write(dir.path().join("config.yaml"), settings)?;
        let loaded = Catalog::load(&ws)?;
        assert_eq!(loaded.core(), "concord");
        assert_eq!(loaded.app["enableSmartOverride"], expected);
    }
    Ok(())
}

#[tokio::test]
async fn start_requires_profile_and_shutdown_ignores_backpressure() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (c, mut rx) = Client::start(dir.path().into(), dir.path().join("missing"))?;
    let initial = status(&mut rx).await?;
    assert!(initial.pid.is_none());
    assert_eq!(initial.config.app["mcpEnabled"], false);
    for action in [Action::Check, Action::Start, Action::Restart] {
        c.send(action)?;
        loop {
            if let Event::Failure(e) = next(&mut rx).await? {
                assert!(e.contains("订阅"), "{e}");
                break;
            }
        }
    }
    assert!(!dir.path().join("work").exists());
    for _ in 0..35 {
        let _ = c.send(Action::Change(Change::Settings(json!({"traySpeed":false}))));
        tokio::task::yield_now().await;
    }
    timeout(Duration::from_secs(2), c.shutdown()).await?;
    Workspace::open(dir.path().into())?;
    Ok(())
}

struct Http {
    port: u16,
    token: String,
}
impl Http {
    async fn send(&self, method: &str, params: Value) -> Result<Value> {
        let body = json!({"jsonrpc":"2.0","id":1,"method":method,"params":params});
        let client = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(6))
            .build()?;
        let response = client
            .post(format!("http://127.0.0.1:{}/mcp", self.port))
            .bearer_auth(&self.token)
            .header("content-type", "application/json")
            .body(body.to_string())
            .send()
            .await?;
        ensure!(
            response.status().is_success(),
            "unexpected http status {}",
            response.status()
        );
        let body: Value = serde_json::from_slice(&response.bytes().await?)?;
        Ok(body["result"].clone())
    }
    async fn call(&self, name: &str, args: Value) -> Result<Value> {
        Ok(self
            .send("tools/call", json!({"name":name,"arguments":args}))
            .await?["structuredContent"]
            .clone())
    }
}

#[tokio::test]
#[ignore = "requires bundled Concord"]
async fn loopback_mcp_runtime_tools() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let http = Http {
        port: TcpListener::bind(("127.0.0.1", 0))?.local_addr()?.port(),
        token: uuid::Uuid::new_v4().simple().to_string(),
    };
    let ws = Workspace::open(dir.path().into())?;
    let catalog = Catalog::load(&ws)?;
    let mut draft = catalog.draft();
    let app = &mut draft.catalog.app;
    app["mcpEnabled"] = json!(true);
    app["mcpPort"] = json!(http.port);
    app["mcpToken"] = json!(http.token);
    app["mcpAllowWrites"] = json!(true);
    app["mcpAutoApprove"] = json!(true);
    app["enableTrafficLogger"] = json!(false);
    for key in ["mixed-port", "socks-port", "port"] {
        draft.catalog.control[key] = json!(0);
    }
    draft.add(Kind::Profile,json!({"name":"offline"}), "dns: {enable: false}\nproxy-groups: [{name: A, type: select, proxies: [DIRECT, REJECT]}]\nrules: ['MATCH,DIRECT']\n".into())?;
    draft.save_indices(&catalog)?;
    ws.stage(&draft.changes)?.commit()?;
    drop(ws);
    let (client, mut events) =
        Client::start(dir.path().into(), clash_club_native::storage::assets()?)?;
    status(&mut events).await?;
    let running = status(&mut events).await?;
    let version = http.call("get_core_version", json!({})).await?;
    assert_eq!(
        version["result"]["version"].as_str(),
        Some(running.version.context("missing version")?.as_str())
    );
    let members = http
        .call(
            "list_group_members",
            json!({"group":"A","limit":1,"offset":1}),
        )
        .await?;
    assert_eq!(members["result"]["total"], 2);
    assert_eq!(members["result"]["items"][0]["name"], "REJECT");
    assert!(members["result"]["items"][0]["alive"].is_boolean());
    let providers = http.call("list_providers", json!({"kind":"proxy"})).await?;
    assert_eq!(providers["result"]["items"][0]["name"], "default");
    assert_eq!(providers["result"]["items"][0]["type"], "Proxy");
    let selection = http
        .call("select_proxy", json!({"group":"A","proxy":"REJECT"}))
        .await?;
    assert_eq!(selection["result"]["success"], true);
    let groups = http.call("list_proxy_groups", json!({})).await?;
    assert!(
        groups["result"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|g| g["name"] == "A" && g["selected"] == "REJECT")
    );
    let rules = http.call("list_rules", json!({})).await?;
    let edit = json!({"index":0,"revision":rules["result"]["revision"],"enabled":false});
    assert_eq!(
        http.call("set_rule_enabled", edit.clone()).await?["result"]["success"],
        true
    );
    assert_eq!(
        http.call("set_rule_enabled", edit).await?["error"]["code"],
        "CONFLICT"
    );
    assert_eq!(
        http.call("list_rules", json!({})).await?["result"]["items"][0]["disabled"],
        true
    );
    client.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn local_mcp_approvals_and_conflicts() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let port = TcpListener::bind(("127.0.0.1", 0))?.local_addr()?.port();
    let token = uuid::Uuid::new_v4().simple().to_string();
    let ws = Workspace::open(dir.path().into())?;
    let catalog = Catalog::load(&ws)?;
    let mut draft = catalog.draft();
    draft.catalog.app["autoStartCore"] = json!(false);
    draft.catalog.app["mcpEnabled"] = json!(true);
    draft.catalog.app["mcpPort"] = json!(port);
    draft.catalog.app["mcpToken"] = json!(token);
    let id=draft.add(Kind::Profile,json!({"name":"offline"}),"proxies: [{name: Node, type: ss, server: offline.invalid, port: 1000, password: hidden-fixture}]\nrules: ['MATCH,DIRECT']\n".into())?;
    draft.save_indices(&catalog)?;
    ws.stage(&draft.changes)?.commit()?;
    drop(ws);
    let (client, mut events) = Client::start(dir.path().into(), dir.path().join("missing"))?;
    status(&mut events).await?;
    let http = Http { port, token };
    let init = http
        .send("initialize", json!({"protocolVersion":"2025-06-18"}))
        .await?;
    assert_eq!(init["serverInfo"]["name"], "clash-club");
    assert_eq!(init["protocolVersion"], "2025-06-18");
    assert_eq!(
        http.send("tools/list", json!({})).await?["tools"]
            .as_array()
            .unwrap()
            .len(),
        27
    );
    let purity = http.call("list_purity_scores", json!({})).await?;
    assert_eq!(
        purity["result"],
        json!({"items":[],"total":0,"nextOffset":null})
    );
    assert_eq!(
        http.call("list_purity_scores", json!({"minScore": 101}))
            .await?["error"]["code"],
        "INVALID_ARGUMENT"
    );
    let state = http.call("get_state", json!({})).await?;
    assert_eq!(state["result"]["coreRunning"], false);
    assert_eq!(state["result"]["permissions"]["allowWrites"], false);
    assert!(!state.to_string().contains(&http.token));
    let rev = &state["result"]["currentProfile"]["revision"];
    let edit = json!({"profileId":id,"revision":rev,"patch":{"name":"offline 2"}});
    let node = http
        .call("get_local_node", json!({"profileId":id,"name":"Node"}))
        .await?;
    assert_eq!(node["result"]["type"], "ss");
    assert!(!node.to_string().contains("hidden-fixture"));
    assert_eq!(
        http.call("edit_profile", edit.clone()).await?["error"]["code"],
        "READ_ONLY"
    );
    client.send(Action::Change(Change::Settings(
        json!({"mcpAllowWrites":true}),
    )))?;
    status(&mut events).await?;
    assert_eq!(
        http.call("restart_core", json!({"confirm":true})).await?["error"]["code"],
        "INVALID_ARGUMENT"
    );
    // A local confirmation belongs to the requesting connection only.
    // A closed client must lose that pending edit, even if an old UI handler fires later.
    {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let open = || tokio::net::TcpStream::connect(("127.0.0.1", port));
        let headers = |len: usize| {
            format!(
                "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAuthorization: Bearer {}\r\nContent-Type: application/json\r\nContent-Length: {len}\r\nConnection: close\r\n\r\n",
                http.token
            )
        };
        let mut too_large = open().await?;
        too_large
            .write_all(headers(1024 * 1024 + 1).as_bytes())
            .await?;
        let mut response = String::new();
        timeout(
            Duration::from_secs(3),
            too_large.read_to_string(&mut response),
        )
        .await??;
        assert!(response.starts_with("HTTP/1.1 413"));
        assert!(!response.contains(&http.token));
        let mut disconnected = open().await?;
        let body=json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"edit_profile","arguments":edit}}).to_string();
        disconnected
            .write_all(headers(body.len()).as_bytes())
            .await?;
        disconnected.write_all(body.as_bytes()).await?;
        let (seq, _) = approval(&mut events).await?;
        drop(disconnected);
        loop {
            match next(&mut events).await? {
                Event::Approval(None) => break,
                Event::Failure(e) => anyhow::bail!("{e}"),
                _ => {}
            }
        }
        client.send(Action::McpDecision(seq, true))?;
        let state = http.call("get_state", json!({})).await?;
        assert_eq!(state["result"]["currentProfile"]["name"], "offline");
    }
    let pending = http.call("edit_profile", edit.clone());
    let decision = async {
        let (seq, summary) = approval(&mut events).await?;
        assert!(summary.contains("offline 2"));
        assert_eq!(
            http.call("restart_core", json!({})).await?["error"]["code"],
            "BUSY"
        );
        client.send(Action::McpDecision(seq, false))?;
        Ok::<(), anyhow::Error>(())
    };
    let (result, _) = tokio::try_join!(pending, decision)?;
    assert_eq!(result["error"]["code"], "USER_DENIED");
    let key = "A".repeat(43) + "=";
    let wg = json!({"profileId":id,"name":"demo","fields":{"privateKey":key,"addresses":["10.0.0.2/32"],
        "peers":[{"publicKey":key,"endpoint":"test.invalid:1234","allowedIPs":["10.0.0.0/24"]}]}});
    let (result, _) =
        tokio::try_join!(http.call("import_wireguard_override", wg.clone()), async {
            let (seq, summary) = approval(&mut events).await?;
            assert!(!summary.contains(&key));
            client.send(Action::McpDecision(seq, true))?;
            Ok::<(), anyhow::Error>(())
        })?;
    assert!(!result.to_string().contains(&key));
    assert_eq!(result["result"]["profileId"], id);
    let saved = status(&mut events).await?;
    assert_eq!(saved.config.items(Kind::Override).len(), 1);
    assert_eq!(
        saved.config.items(Kind::Profile)[0]["override"][0],
        result["result"]["id"]
    );
    let (result, _) = tokio::try_join!(http.call("import_wireguard_override", wg), async {
        let _ = approval(&mut events).await?;
        client.send(Action::Change(Change::Settings(
            json!({"mcpAllowWrites":false}),
        )))?;
        Ok::<(), anyhow::Error>(())
    })?;
    assert!(result["error"].is_object());
    let current = status(&mut events).await?;
    assert_eq!(current.config.items(Kind::Override).len(), 1);
    client.send(Action::Change(Change::Settings(
        json!({"mcpAllowWrites":true,"mcpAutoApprove":true}),
    )))?;
    status(&mut events).await?;
    assert_eq!(
        http.call("edit_profile", edit).await?["error"]["code"],
        "CONFLICT"
    );
    let list = http.call("list_profiles", json!({})).await?;
    let revision = &list["result"]["items"][0]["revision"];
    let result = http
        .call(
            "edit_profile",
            json!({"profileId":id,"revision":revision,"patch":{"name":"offline updated"}}),
        )
        .await?;
    assert!(result["result"]["revision"].is_string());
    let changed = status(&mut events).await?;
    assert_eq!(
        changed.config.items(Kind::Profile)[0]["name"],
        "offline updated"
    );
    timeout(Duration::from_secs(2), client.shutdown()).await?;
    let ws = Workspace::open(dir.path().into())?;
    assert_eq!(
        Catalog::load(&ws)?.items(Kind::Profile)[0]["name"],
        "offline updated"
    );
    Ok(())
}

#[tokio::test]
async fn bundled_core_and_preferences_survive_restore_and_restart() -> Result<()> {
    use clash_club_native::config::backup;
    use std::fs;
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let assets = root.join("assets");
    let install_fixture = |dir: &std::path::Path, name: &str| -> Result<()> {
        fs::create_dir_all(dir)?;
        let path = dir.join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
        fs::write(&path, b"offline fixture - never executed")?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o700))?;
        }
        Ok(())
    };
    // Stale build resources must not make optional channels available.
    for name in ["concord", "mihomo", "mihomo-alpha"] {
        install_fixture(&assets.join("sidecar"), name)?;
    }
    fs::write(
        root.join("config.yaml"),
        "core: mihomo\nenableSmartOverride: true\ncustomValue: original\n",
    )?;
    let archive = root.join("old.zip");
    {
        let ws = Workspace::open(root.into())?;
        let mut old = Catalog::load(&ws)?;
        old.app["core"] = json!("mihomo-alpha");
        fs::write(&archive, backup::export(&ws, &old)?)?;
    }
    let (client, mut events) = Client::start(root.into(), assets.clone())?;
    let active = status(&mut events).await?;
    assert!(active.core_installed);
    assert_eq!(active.config.core(), "concord");
    assert_eq!(active.config.app["enableSmartOverride"], true);
    assert_eq!(active.config.app["customValue"], "original");
    assert!(!root.join("cores").exists());
    client.send(Action::Import(archive.clone()))?;
    assert_eq!(status(&mut events).await?.config.core(), "concord");
    client.shutdown().await;
    install_fixture(&root.join("cores"), "mihomo-alpha")?;
    let (client, mut events) = Client::start(root.into(), assets.clone())?;
    let ready = status(&mut events).await?;
    assert!(ready.core_installed);
    assert_eq!(ready.config.core(), "concord");
    client.send(Action::Import(archive))?;
    let restored = status(&mut events).await?;
    assert_eq!(restored.config.core(), "concord");
    client.shutdown().await;
    let (client, mut events) = Client::start(root.into(), assets)?;
    assert_eq!(status(&mut events).await?.config.core(), "concord");
    client.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn remove_and_undo_restores_files_order_and_links_without_overwriting() -> Result<()> {
    use clash_club_native::config::Document;

    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let ws = Workspace::open(root.into())?;
    let original = Catalog::load(&ws)?;
    let mut edit = original.draft();
    edit.catalog.app["autoStartCore"] = json!(false);
    let body = "# keep formatting\nrules: ['MATCH,DIRECT']\n";
    let one = edit.add(Kind::Profile, json!({"name":"First"}), body.into())?;
    let two = edit.add(Kind::Profile, json!({"name":"Second"}), body.into())?;
    let rules = "prepend: ['DOMAIN,test.invalid,DIRECT']\n";
    edit.edit(&Document::Rules(one.clone()), rules.into())?;
    let ov = edit.add(
        Kind::Override,
        json!({"name":"Options","ext":"yaml"}),
        "ipv6: false\n".into(),
    )?;
    edit.attach(&ov, &one, true)?;
    edit.attach(&ov, &two, true)?;
    edit.save_indices(&original)?;
    ws.stage(&edit.changes)?.commit()?;
    drop(ws);
    let (client, mut rx) = Client::start(root.into(), root.join("empty"))?;
    let before = status(&mut rx).await?;
    let catalog = &before.config;
    let ov_file = root.join(catalog.path(&Document::Override(ov.clone()))?);
    let profile_file = root.join(catalog.path(&Document::Profile(one.clone()))?);
    let rules_file = root.join(catalog.path(&Document::Rules(one.clone()))?);
    let rules_before = std::fs::read_to_string(&rules_file)?;

    client.send(Action::Change(Change::Remove(Kind::Override, ov.clone())))?;
    let after = status(&mut rx).await?;
    assert!(!ov_file.exists());
    assert!(
        after
            .config
            .items(Kind::Profile)
            .iter()
            .all(|p| !clash_club_native::config::array(p, "override").contains(&json!(ov)))
    );
    std::fs::write(&ov_file, "external: true\n")?;
    client.send(Action::UndoRemoval(after.revision))?;
    assert!(
        status(&mut rx)
            .await
            .err()
            .expect("restore must fail")
            .to_string()
            .contains("已有文件")
    );
    assert_eq!(std::fs::read_to_string(&ov_file)?, "external: true\n");
    std::fs::remove_file(&ov_file)?;
    client.send(Action::UndoRemoval(after.revision))?;
    let restored = status(&mut rx).await?;
    assert_eq!(restored.config.profiles, catalog.profiles);
    assert_eq!(restored.config.overrides, catalog.overrides);
    assert_eq!(std::fs::read_to_string(&ov_file)?, "ipv6: false\n");

    client.send(Action::Change(Change::Remove(Kind::Profile, one.clone())))?;
    let removed = status(&mut rx).await?;
    assert_eq!(removed.config.current(), two);
    assert!(!profile_file.exists() && !rules_file.exists());
    client.send(Action::UndoRemoval(removed.revision))?;
    let restored = status(&mut rx).await?;
    assert_eq!(restored.config.profiles, catalog.profiles);
    assert_eq!(std::fs::read_to_string(&profile_file)?, body);
    assert_eq!(std::fs::read_to_string(&rules_file)?, rules_before);

    client.send(Action::Change(Change::Remove(Kind::Profile, one.clone())))?;
    let removed = status(&mut rx).await?;
    client.send(Action::Change(Change::Rename(
        Kind::Profile,
        two.clone(),
        "Updated".into(),
    )))?;
    status(&mut rx).await?;
    client.send(Action::UndoRemoval(removed.revision))?;
    assert!(
        status(&mut rx)
            .await
            .err()
            .expect("restore must fail")
            .to_string()
            .contains("配置已更改")
    );
    client.shutdown().await;
    let saved = Catalog::load(&Workspace::open(root.into())?)?;
    assert_eq!(saved.current(), two);
    assert_eq!(saved.item(Kind::Profile, &two)?["name"], "Updated");
    assert!(!profile_file.exists() && !rules_file.exists());
    Ok(())
}

#[tokio::test]
async fn unreadable_theme_data_keeps_the_workspace_usable() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let themes = dir.path().join("themes.json");
    std::fs::write(&themes, "invalid")?;
    let (client, mut rx) = Client::start(dir.path().into(), dir.path().join("no-assets"))?;
    let initial = status(&mut rx).await?;
    assert!(initial.pid.is_none());
    let Event::Failure(message) = next(&mut rx).await? else {
        anyhow::bail!("missing theme error")
    };
    assert!(message.contains("themes.json"));
    client.shutdown().await;
    assert_eq!(std::fs::read_to_string(themes)?, "invalid");
    Ok(())
}

#[tokio::test]
async fn proxies_preview_follows_active_profile_and_smart_without_a_core() -> Result<()> {
    use clash_club_native::engine::{api::Proxies, events::Page};
    use std::sync::Arc;
    async fn snapshot(rx: &mut Receiver<Event>) -> Result<Arc<Proxies>> {
        loop {
            match next(rx).await? {
                Event::Proxies(p) => return Ok(p),
                Event::Ready(st) => assert!(st.pid.is_none()),
                Event::Failure(message) | Event::RefreshFailed(_, message) => {
                    anyhow::bail!(message)
                }
                _ => {}
            }
        }
    }
    let dir = tempfile::tempdir()?;
    let ws = Workspace::open(dir.path().into())?;
    let catalog = Catalog::load(&ws)?;
    let mut draft = catalog.draft();
    draft.catalog.app["autoStartCore"] = json!(false);
    draft.catalog.app["enableSmartOverride"] = json!(true);
    draft.add(
        Kind::Profile,
        json!({"name":"First"}),
        r#"
proxies:
  - {name: Local, type: ss, udp: true, history: [{delay: 1}]}
proxy-groups:
  - {name: Z, type: select, proxies: [A, DIRECT], now: A, fixed: A}
  - {name: A, type: url-test, proxies: [Local]}
  - {name: Hidden, type: select, hidden: true, proxies: [Local]}
"#
        .into(),
    )?;
    let other = draft.add(
        Kind::Profile,
        json!({"name":"Next"}),
        "proxies: [{name: Other, type: ss}]".into(),
    )?;
    draft.save_indices(&catalog)?;
    ws.stage(&draft.changes)?.commit()?;
    drop(ws);
    let (client, mut rx) = Client::start(dir.path().into(), dir.path().join("missing"))?;
    client.send(Action::View(Some(Page::Proxies)))?;
    let p = snapshot(&mut rx).await?;
    assert!(p.is_preview());
    assert_eq!(p.groups(), ["Z", "A(Smart Group)", "GLOBAL"]);
    assert_eq!(p.visible_groups(true)[2], "Hidden");
    assert_eq!(p.proxies["Z"].all, ["A(Smart Group)", "DIRECT"]);
    assert!(p.proxies["Z"].now.is_empty() && p.proxies["Z"].fixed.is_none());
    assert!(p.proxies["Local"].history.is_empty() && p.proxies["Local"].udp);
    client.send(Action::Change(Change::Settings(
        json!({"enableSmartOverride":false}),
    )))?;
    assert_eq!(snapshot(&mut rx).await?.groups(), ["Z", "A", "GLOBAL"]);
    client.send(Action::Change(Change::SelectProfile(other)))?;
    let p = snapshot(&mut rx).await?;
    assert_eq!(p.groups(), ["GLOBAL"]);
    assert_eq!(p.proxies["GLOBAL"].all, ["Other"]);
    assert!(!p.proxies.contains_key("Local"));
    assert!(!dir.path().join("work/config.yaml").exists());
    client.shutdown().await;
    Ok(())
}

#[test]
fn preview_handles_providers_without_loading_remote_data() -> Result<()> {
    use clash_club_native::engine::api::Proxies;
    let p = Proxies::preview(&json!({
        "proxies":[{"name":"Local", "type":"http"}],
        "proxy-providers":{
            "inline":{"type":"inline", "filter":"A", "override":{"additional-prefix":"Group "},
                      "payload":[{"name":"A"},{"name":"B"}]},
            "remote":{"type":"http", "url":"https://offline.invalid"}
        },
        "proxy-groups":[
            {"name":"All", "type":"select", "include-all":true, "proxies":["Local"]},
            {"name":"Pending", "type":"smart", "use":["remote"]}
        ]
    }))?;
    assert_eq!(p.groups(), ["All", "Pending", "GLOBAL"]);
    assert_eq!(p.proxies["All"].all, ["Local", "Group A"]);
    assert!(p.proxies["All"].pending_members);
    assert!(p.proxies["Pending"].pending_members && p.proxies["Pending"].all.is_empty());
    Ok(())
}

#[tokio::test]
async fn dynamic_filter_js_ctx_override_plugins_and_probe_pool_isolation() -> Result<()> {
    use clash_club_native::{
        config::{Document, OverrideScope, parse},
        engine::{
            events::{CustomServiceAction, FilterGroupAction},
            filter::{
                FilterGroupRule, FilterGroupRuntimeState, FilterGroupType, FilterStateStore,
                GroupInsertPosition,
            },
            plugins::{BUILTIN_DYNAMIC_FILTER, PluginAction},
            probe::{
                NodeProbeCache, ProbePool, Report, Risk, SLOT_COUNT, ServiceId, Support, Target,
                is_internal_probe_group, is_internal_probe_listener, starter_presets,
            },
            profiles::{ExportFormat, Request as ProfileRequest},
        },
    };
    use std::collections::BTreeMap;

    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let ws = Workspace::open(root.into())?;
    let catalog = Catalog::load(&ws)?;
    let mut draft = catalog.draft();
    draft.catalog.app["autoStartCore"] = json!(false);

    let provider_node = "JP `Pro` [1]+(v2)";
    let bad_provider_node = "CN `Bad` (0)";
    let main_profile = r#"
proxies:
  - {name: US-Clean, type: ss, server: us.example.invalid, port: 443, cipher: aes-128-gcm, password: p}
  - {name: HK-CN, type: ss, server: hk.example.invalid, port: 443, cipher: aes-128-gcm, password: p}
  - {name: JP-Slow, type: ss, server: jp.example.invalid, port: 443, cipher: aes-128-gcm, password: p}
proxy-providers:
  sub-nodes:
    type: inline
    payload:
      - {name: "JP `Pro` [1]+(v2)", type: ss, server: jp1.example.invalid, port: 443, cipher: aes-128-gcm, password: p}
      - {name: "CN `Bad` (0)", type: ss, server: cn1.example.invalid, port: 443, cipher: aes-128-gcm, password: p}
proxy-groups:
  - {name: Proxy, type: select, proxies: [US-Clean, HK-CN, DIRECT]}
rules:
  - MATCH,Proxy
"#;
    let main_id = draft.add(Kind::Profile, json!({"name": "Main"}), main_profile.into())?;
    let other_id = draft.add(
        Kind::Profile,
        json!({"name": "Other"}),
        "proxies: [{name: OtherNode, type: ss, server: o.invalid, port: 443, cipher: aes-128-gcm, password: p}]\nrules: ['MATCH,DIRECT']\n".into(),
    )?;

    // Global JS override exercising sync read-only main(config, ctx) with ctx.probe.filter + ctx.plugins.
    let js_override = r#"function main(config, ctx) {
  if (!ctx || !ctx.probe || typeof ctx.probe.filter !== 'function') {
    throw new Error('missing ctx.probe.filter');
  }
  const matched = ctx.probe.filter({
    noGoogleCn: true,
    services: ['gemini', 'chatgpt', 'claude', 'custom:cursor']
  });
  config['x-stage-order'] = Array.isArray(config['x-stage-order']) ? config['x-stage-order'] : [];
  config['x-stage-order'].push('user');
  config['x-ctx-meta'] = {
    profileName: ctx.profile.name,
    dynamicCount: ctx.plugins.dynamicGroups.length,
    hasCursorService: ctx.probe.services.some(s => s.id === 'custom:cursor')
  };
  config['proxy-groups'] = config['proxy-groups'] || [];
  config['proxy-groups'].push({
    name: 'JS-AI',
    type: 'select',
    proxies: matched
  });
  config.rules = ['DOMAIN,ai.example.test,JS-AI'].concat(config.rules || []);
  return config;
}
"#;
    draft.add(
        Kind::Override,
        json!({"name": "JsCtxOverride", "ext": "js", "global": true}),
        js_override.into(),
    )?;
    draft.save_indices(&catalog)?;
    ws.stage(&draft.changes)?.commit()?;

    // Pre-seed persistent NodeProbeCache and FilterStateStore for Main profile.
    let now_ms = chrono::Utc::now().timestamp_millis();
    let mut cache = NodeProbeCache::default();
    let ok_report = |country: &str| Report {
        support: Support::Available,
        country: Some(country.into()),
        delay_ms: Some(45),
        status_code: Some(200),
        ..Report::default()
    };
    let exit_clean = Report {
        support: Support::Available,
        country: Some("US".into()),
        ip: "198.51.100.10".parse().ok(),
        risk: Some(Risk::IpPure(10)),
        ..Report::default()
    };
    for node in ["US-Clean", provider_node] {
        cache.record_exit(&main_id, node, &exit_clean, now_ms);
        cache.record_delay(&main_id, node, 80, now_ms);
        cache.record_google_geo(&main_id, node, Some("US".into()), Some(false), now_ms);
        for sid in [
            ServiceId::Builtin(Target::Gemini),
            ServiceId::Builtin(Target::ChatGpt),
            ServiceId::Builtin(Target::Claude),
            ServiceId::Custom("cursor".into()),
        ] {
            cache.record_service(&main_id, node, sid, &ok_report("US"), now_ms);
        }
    }
    // HK-CN is Google CN ("送中") and must be excluded by noGoogleCn: true.
    cache.record_exit(&main_id, "HK-CN", &exit_clean, now_ms);
    cache.record_google_geo(&main_id, "HK-CN", Some("CN".into()), Some(true), now_ms);
    cache.record_service(
        &main_id,
        "HK-CN",
        ServiceId::Builtin(Target::Gemini),
        &Report {
            support: Support::Unsupported,
            country: Some("CN".into()),
            ..Report::default()
        },
        now_ms,
    );
    for sid in [
        ServiceId::Builtin(Target::ChatGpt),
        ServiceId::Builtin(Target::Claude),
        ServiceId::Custom("cursor".into()),
    ] {
        cache.record_service(&main_id, "HK-CN", sid, &ok_report("HK"), now_ms);
    }
    cache.save(&ws)?;

    let mut filter_states = FilterStateStore::default();
    let mut provider_nodes = BTreeMap::new();
    provider_nodes.insert("sub-nodes".into(), vec![provider_node.to_owned()]);
    filter_states.set(
        &main_id,
        "ai-clean",
        FilterGroupRuntimeState {
            matched_static: vec!["US-Clean".into()],
            matched_provider_nodes: provider_nodes,
            last_run_at: now_ms,
            last_applied_at: now_ms,
            last_candidate_count: 5,
            ..Default::default()
        },
    );
    filter_states.save(&ws)?;
    drop(ws);

    let (client, mut rx) = Client::start(root.into(), root.join("missing"))?;
    status(&mut rx).await?;

    // 1. Save custom service "cursor".
    let cursor = starter_presets()
        .into_iter()
        .find(|p| p.id == "cursor")
        .context("missing cursor preset")?;
    client.send(Action::custom_service(CustomServiceAction::Save(cursor)))?;
    loop {
        match next(&mut rx).await? {
            Event::CustomServices(list) if list.iter().any(|c| c.id == "cursor") => break,
            Event::Failure(e) => anyhow::bail!("{e}"),
            _ => {}
        }
    }

    // 2. Save dynamic filter proxy group referencing built-ins + custom:cursor and attaching to Proxy.
    let mut rule = FilterGroupRule::ai_clean_preset();
    rule.group_type = FilterGroupType::Select;
    rule.insert_position = GroupInsertPosition::Top;
    rule.attach_to_groups = vec!["Proxy".into()];
    rule.services.push(ServiceId::Custom("cursor".into()));
    client.send(Action::filter_group(FilterGroupAction::Save(rule)))?;
    loop {
        match next(&mut rx).await? {
            Event::FilterGroups(snap) if snap.rules.iter().any(|r| r.id == "ai-clean") => break,
            Event::Failure(e) => anyhow::bail!("{e}"),
            _ => {}
        }
    }

    // 3. Import Pre & Post custom JS override plugins (with profile scoping on Post).
    let pre_path = root.join("pre-stage.js");
    std::fs::write(
        &pre_path,
        r#"defineOverridePlugin({
  id: 'override.pre-stage',
  name: '前置标记',
  stage: 'pre',
  apply(config) {
    const groups = Array.isArray(config['proxy-groups']) ? config['proxy-groups'] : [];
    config['x-pre-saw-dynamic'] = groups.some(g => g && g.name === 'AI 严选');
    config['x-stage-order'] = ['pre'];
    return config;
  }
});"#,
    )?;
    client.send(Action::Plugin(PluginAction::ImportOverridePlugin(pre_path)))?;
    loop {
        match next(&mut rx).await? {
            Event::Plugins(snap)
                if snap
                    .override_plugins
                    .iter()
                    .any(|p| p.id == "override.pre-stage") =>
            {
                break;
            }
            Event::Failure(e) => anyhow::bail!("{e}"),
            _ => {}
        }
    }

    let post_path = root.join("post-stage.js");
    std::fs::write(
        &post_path,
        r#"defineOverridePlugin({
  id: 'override.post-stage',
  name: '后置标记',
  stage: 'post',
  apply(config) {
    config['x-stage-order'] = Array.isArray(config['x-stage-order']) ? config['x-stage-order'] : [];
    config['x-stage-order'].push('post');
    return config;
  }
});"#,
    )?;
    client.send(Action::Plugin(PluginAction::ImportOverridePlugin(
        post_path,
    )))?;
    loop {
        match next(&mut rx).await? {
            Event::Plugins(snap)
                if snap
                    .override_plugins
                    .iter()
                    .any(|p| p.id == "override.post-stage") =>
            {
                break;
            }
            Event::Failure(e) => anyhow::bail!("{e}"),
            _ => {}
        }
    }

    // Restrict post-stage plugin to Main profile first.
    client.send(Action::Plugin(PluginAction::SetOverridePluginScope {
        id: "override.post-stage".into(),
        profile: main_id.clone(),
        scope: OverrideScope::Subscription,
    }))?;
    loop {
        match next(&mut rx).await? {
            Event::Plugins(snap)
                if snap
                    .override_plugins
                    .iter()
                    .find(|p| p.id == "override.post-stage")
                    .is_some_and(|p| !p.global && p.profile_ids == vec![main_id.clone()]) =>
            {
                break;
            }
            Event::Failure(e) => anyhow::bail!("{e}"),
            _ => {}
        }
    }

    // 4. Preview managed dynamic filter override.
    client.send(Action::Plugin(PluginAction::PreviewManagedOverride(
        BUILTIN_DYNAMIC_FILTER.into(),
    )))?;
    let preview_text = loop {
        match next(&mut rx).await? {
            Event::Detail(_, text) => break text,
            Event::Failure(e) => anyhow::bail!("{e}"),
            _ => {}
        }
    };
    assert!(preview_text.contains("AI 严选"), "{preview_text}");
    assert!(preview_text.contains("US-Clean"), "{preview_text}");
    assert!(
        preview_text.contains("DOMAIN-SUFFIX,openai.com,AI 严选"),
        "{preview_text}"
    );
    assert!(
        preview_text.contains("DOMAIN,api2.cursor.sh,AI 严选"),
        "{preview_text}"
    );

    // 5. Read(Document::Runtime) verifies full Pre -> User(main(config, ctx)) -> Post pipeline
    //    AND confirms zero ProbePool leakage.
    async fn read_runtime(client: &Client, rx: &mut Receiver<Event>) -> Result<Value> {
        client.send(Action::Read(Document::Runtime))?;
        loop {
            match next(rx).await? {
                Event::Editor(ed) if ed.document == Document::Runtime => {
                    return parse(&ed.text);
                }
                Event::Failure(e) => anyhow::bail!("{e}"),
                _ => {}
            }
        }
    }
    let mut runtime_cfg = read_runtime(&client, &mut rx).await?;
    assert_eq!(runtime_cfg["x-pre-saw-dynamic"], json!(true));
    assert_eq!(runtime_cfg["x-stage-order"], json!(["pre", "user", "post"]));
    assert_eq!(
        runtime_cfg["x-ctx-meta"],
        json!({
            "profileName": "Main",
            "dynamicCount": 1,
            "hasCursorService": true
        })
    );
    let groups = runtime_cfg["proxy-groups"]
        .as_array()
        .context("missing proxy-groups")?;
    let ai_group = groups
        .iter()
        .find(|g| g["name"] == "AI 严选")
        .context("missing AI 严选 group")?;
    assert_eq!(ai_group["proxies"], json!(["US-Clean"]));
    assert_eq!(ai_group["use"], json!(["sub-nodes"]));
    let filter_re = ai_group["filter"]
        .as_str()
        .context("missing provider filter regex")?;
    assert!(
        filter_re.contains(r"\x60"),
        "backticks must be hex-escaped for Concord: {filter_re}"
    );
    let compiled_re = fancy_regex::Regex::new(filter_re)?;
    assert!(compiled_re.is_match(provider_node)?);
    assert!(!compiled_re.is_match(bad_provider_node)?);

    let proxy_group = groups
        .iter()
        .find(|g| g["name"] == "Proxy")
        .context("missing Proxy group")?;
    assert!(
        proxy_group["proxies"]
            .as_array()
            .unwrap()
            .contains(&json!("AI 严选")),
        "expected AI 严选 attached to Proxy: {proxy_group}"
    );

    let js_group = groups
        .iter()
        .find(|g| g["name"] == "JS-AI")
        .context("missing JS-AI group")?;
    let js_members: Vec<&str> = js_group["proxies"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(js_members.contains(&"US-Clean"), "{js_members:?}");
    assert!(js_members.contains(&provider_node), "{js_members:?}");
    assert!(!js_members.contains(&"HK-CN"), "{js_members:?}");
    assert_eq!(
        runtime_cfg["rules"][0],
        json!("DOMAIN,ai.example.test,JS-AI")
    );

    // Runtime document and CompiledYaml export must NEVER leak internal ProbePool slots/listeners.
    assert!(
        groups
            .iter()
            .all(|g| !g["name"].as_str().is_some_and(is_internal_probe_group))
    );
    assert!(
        runtime_cfg
            .get("listeners")
            .and_then(Value::as_array)
            .is_none_or(|ls| {
                ls.iter()
                    .all(|l| !l["name"].as_str().is_some_and(is_internal_probe_listener))
            })
    );

    let export_path = root.join("compiled-export.yaml");
    client.send(Action::Profile(ProfileRequest::Export {
        id: main_id.clone(),
        path: export_path.clone(),
        format: ExportFormat::CompiledYaml,
    }))?;
    loop {
        match next(&mut rx).await? {
            Event::Notice(msg) if msg.contains("导出") => break,
            Event::Failure(e) => anyhow::bail!("{e}"),
            _ => {}
        }
    }
    let exported_cfg = parse(&std::fs::read_to_string(&export_path)?)?;
    assert_eq!(
        exported_cfg["x-stage-order"],
        json!(["pre", "user", "post"])
    );
    let exported_groups = exported_cfg["proxy-groups"]
        .as_array()
        .context("missing exported proxy-groups")?;
    assert!(
        exported_groups.iter().any(|g| g["name"] == "AI 严选"),
        "compiled export should include dynamic filter group"
    );
    assert!(
        exported_groups.iter().any(|g| g["name"] == "JS-AI"),
        "compiled export should include main(config, ctx) JS override group"
    );
    assert!(
        exported_groups
            .iter()
            .all(|g| !g["name"].as_str().is_some_and(is_internal_probe_group))
    );
    assert!(
        exported_cfg
            .get("listeners")
            .and_then(Value::as_array)
            .is_none_or(|ls| {
                ls.iter()
                    .all(|l| !l["name"].as_str().is_some_and(is_internal_probe_listener))
            })
    );

    // 6. Re-scope post-stage plugin to Other only -> Main runtime omits 'post'.
    client.send(Action::Plugin(PluginAction::SetOverridePluginScope {
        id: "override.post-stage".into(),
        profile: main_id.clone(),
        scope: OverrideScope::None,
    }))?;
    client.send(Action::Plugin(PluginAction::SetOverridePluginScope {
        id: "override.post-stage".into(),
        profile: other_id.clone(),
        scope: OverrideScope::Subscription,
    }))?;
    loop {
        match next(&mut rx).await? {
            Event::Plugins(snap)
                if snap
                    .override_plugins
                    .iter()
                    .find(|p| p.id == "override.post-stage")
                    .is_some_and(|p| !p.global && p.profile_ids == vec![other_id.clone()]) =>
            {
                break;
            }
            Event::Failure(e) => anyhow::bail!("{e}"),
            _ => {}
        }
    }
    let rescoped = read_runtime(&client, &mut rx).await?;
    assert_eq!(rescoped["x-stage-order"], json!(["pre", "user"]));

    // 7. ProbePool::inject_into_runtime adds SLOT_COUNT authenticated loopback listeners + hidden select slots.
    let pool = ProbePool::new()?;
    pool.inject_into_runtime(&mut runtime_cfg);
    let injected_groups: Vec<&Value> = runtime_cfg["proxy-groups"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|g| g["name"].as_str().is_some_and(is_internal_probe_group))
        .collect();
    assert_eq!(injected_groups.len(), SLOT_COUNT);
    for g in injected_groups {
        assert_eq!(g["type"], json!("select"));
        assert_eq!(g["hidden"], json!(true));
        assert_eq!(g["include-all"], json!(true));
        assert_eq!(g["empty-fallback"], json!("DIRECT"));
    }
    let injected_listeners: Vec<&Value> = runtime_cfg["listeners"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|l| l["name"].as_str().is_some_and(is_internal_probe_listener))
        .collect();
    assert_eq!(injected_listeners.len(), SLOT_COUNT);
    for l in injected_listeners {
        assert_eq!(l["type"], json!("http"));
        assert_eq!(l["listen"], json!("127.0.0.1"));
        assert!(
            l["users"][0]["username"]
                .as_str()
                .is_some_and(|s| !s.is_empty())
        );
        assert!(
            l["users"][0]["password"]
                .as_str()
                .is_some_and(|s| !s.is_empty())
        );
    }

    client.shutdown().await;
    Ok(())
}

#[tokio::test]
#[ignore = "requires bundled Concord"]
async fn loopback_concord_probe_pool_and_dynamic_filter_group() -> Result<()> {
    use clash_club_native::engine::{
        filter::{
            FilterGroupRule, FilterGroupRuntimeState, FilterGroupStore, FilterStateStore,
            apply_dynamic_filter_groups,
        },
        probe::{NodeProbeCache, ProbePool, is_internal_probe_group},
        process::{CoreFiles, Process},
    };
    use std::collections::BTreeMap;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let dir = tempfile::tempdir()?;
    let ws = Workspace::open(dir.path().into())?;
    let catalog = Catalog::load(&ws)?;
    let files = CoreFiles::locate(&ws, &clash_club_native::storage::assets()?, &catalog)?;

    // Local loopback HTTP proxy server reached via StaticA / provider_node outbounds.
    let target_listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await?;
    let target_port = target_listener.local_addr()?.port();
    let server = tokio::spawn(async move {
        while let Ok((mut sock, _)) = target_listener.accept().await {
            tokio::spawn(async move {
                let mut buf = [0u8; 2048];
                let Ok(n) = sock.read(&mut buf).await else {
                    return;
                };
                if n == 0 {
                    return;
                }
                if buf[..n].starts_with(b"CONNECT ") {
                    if sock
                        .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
                        .await
                        .is_err()
                    {
                        return;
                    }
                    let _ = sock.read(&mut buf).await;
                }
                let _ = sock
                    .write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Length: 8\r\nConnection: close\r\n\r\nprobe-ok",
                    )
                    .await;
            });
        }
    });

    let provider_node = "Prov `One` [1]";
    let mut cfg = json!({
        "mixed-port": 0,
        "allow-lan": false,
        "dns": { "enable": false },
        "tun": { "enable": false },
        "proxies": [
            { "name": "StaticA", "type": "http", "server": "127.0.0.1", "port": target_port }
        ],
        "proxy-providers": {
            "inline-prov": {
                "type": "inline",
                "payload": [
                    { "name": provider_node, "type": "http", "server": "127.0.0.1", "port": target_port },
                    { "name": "IgnoredNode", "type": "http", "server": "127.0.0.1", "port": target_port }
                ]
            }
        },
        "proxy-groups": [
            { "name": "Proxy", "type": "select", "proxies": ["StaticA", "DIRECT"] }
        ],
        "rules": ["MATCH,DIRECT"]
    });

    let mut store = FilterGroupStore::default();
    let mut rule = FilterGroupRule::ai_clean_preset();
    rule.attach_to_groups = vec!["Proxy".into()];
    store.upsert(rule)?;

    let mut states = FilterStateStore::default();
    let mut prov_map = BTreeMap::new();
    prov_map.insert("inline-prov".into(), vec![provider_node.to_owned()]);
    states.set(
        "p1",
        "ai-clean",
        FilterGroupRuntimeState {
            matched_static: vec!["StaticA".into()],
            matched_provider_nodes: prov_map,
            ..Default::default()
        },
    );
    apply_dynamic_filter_groups(
        &mut cfg,
        "p1",
        &store,
        &states,
        &NodeProbeCache::default(),
        None,
    )?;

    let pool = ProbePool::new()?;
    pool.inject_into_runtime(&mut cfg);

    let checked = files.check(&cfg).await?;
    files.write_config(&checked)?;
    let core = Process::start(files).await?;

    // 1. Authenticated probe slot routes cleanly via BOTH a static proxy AND a
    //    proxy-provider node with backticks/regex metacharacters.
    let slot = &pool.slots()[0];
    let auth_client = reqwest::Client::builder()
        .proxy(reqwest::Proxy::all(slot.proxy_url())?)
        .timeout(Duration::from_secs(4))
        .build()?;
    for node in ["StaticA", provider_node] {
        core.api.select(&slot.group, node).await?;
        let ok_resp = auth_client.get("http://probe.invalid/").send().await?;
        assert_eq!(ok_resp.status().as_u16(), 200, "node={node}");
        assert_eq!(ok_resp.text().await?, "probe-ok", "node={node}");
    }

    // 2. Unauthenticated request against the same probe listener MUST be rejected (407/403).
    let unauth_client = reqwest::Client::builder()
        .proxy(reqwest::Proxy::all(format!(
            "http://127.0.0.1:{}",
            slot.port
        ))?)
        .timeout(Duration::from_secs(4))
        .build()?;
    let rejected = unauth_client.get("http://probe.invalid/").send().await;
    if let Ok(resp) = rejected {
        assert!(
            matches!(resp.status().as_u16(), 403 | 407),
            "expected 407/403 for unauthenticated probe listener, got {}",
            resp.status()
        );
    }

    // 3. Dynamic filter group loaded both StaticA and backtick-escaped provider node,
    //    and visible_groups hides internal probe slots.
    let proxies = core.api.proxies().await?;
    let ai_group = proxies.proxies.get("AI 严选").context("missing AI 严选")?;
    assert!(
        ai_group.all.contains(&"StaticA".to_owned()),
        "{:?}",
        ai_group.all
    );
    assert!(
        ai_group.all.contains(&provider_node.to_owned()),
        "{:?}",
        ai_group.all
    );
    assert!(!ai_group.all.contains(&"IgnoredNode".to_owned()));
    assert!(
        proxies
            .visible_groups(true)
            .iter()
            .all(|name| !is_internal_probe_group(name))
    );

    core.stop().await?;
    server.abort();
    Ok(())
}
