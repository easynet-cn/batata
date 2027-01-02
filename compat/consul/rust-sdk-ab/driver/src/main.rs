//! Deterministic scenario driver for `batata-consul-client` A/B.
//!
//! Mirrors the 9 curated scenarios in `compat/consul/sdk-diff/scenarios/main.go`
//! using the Rust SDK exclusively, so wire captures, persisted terminal state,
//! behaviour and symmetric client latency can be compared between the official
//! Go SDK and `batata-consul-client` on both upstream Consul 2.1.1 and batata.
//!
//! Output lines:
//!   TIMING|client-init|<ms>
//!   SCENARIO|<name>|<PASS|FAIL>|<detail>
//!   TIMING|<name>|<ms>
//!   SUMMARY|passed=<n>|failed=<n>

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::time::Instant;

use base64::Engine;
use batata_consul_client::{
    ACLPolicy, ACLToken, ACLTokenPolicyLink, AgentCheckRegistration, AgentServiceRegistration,
    ConsulClient, ConsulClientConfig, Intention, KVPair, QueryOptions, SessionEntry, WriteOptions,
};

const KV_KEY: &str = "sdkdiff/kv/curated";
const KV_DELETED: &str = "sdkdiff/kv/deleted";
const SESSION_NAME: &str = "sdkdiff-session";
const SERVICE_NAME: &str = "sdkdiff-service";
const SERVICE_GONE: &str = "sdkdiff-service-gone";
const CHECK_ID: &str = "sdkdiff-check";
const POLICY_NAME: &str = "sdkdiff-policy";
const TOKEN_NAME: &str = "sdkdiff-token";

fn q() -> QueryOptions {
    QueryOptions::default()
}

fn w() -> WriteOptions {
    WriteOptions::default()
}

fn b64(s: &str) -> String {
    base64::engine::general_purpose::STANDARD.encode(s.as_bytes())
}

fn kv_pair(key: &str, value: &str, flags: u64) -> KVPair {
    KVPair {
        key: key.to_string(),
        value: Some(b64(value)),
        flags,
        ..Default::default()
    }
}

async fn kv_put(c: &ConsulClient) -> Result<(), String> {
    let want = "sdkdiff-value-v1";
    c.kv_put(&kv_pair(KV_KEY, want, 7), &w())
        .await
        .map_err(|e| format!("kv_put: {e}"))?;
    let (got, _) = c.kv_get(KV_KEY, &q()).await.map_err(|e| format!("kv_get: {e}"))?;
    match got {
        Some(pair) if pair.value_str().as_deref() == Some(want) && pair.flags == 7 => Ok(()),
        other => Err(format!("kv readback mismatch: {other:?}")),
    }
}

async fn kv_update(c: &ConsulClient) -> Result<(), String> {
    let want = "sdkdiff-value-v2";
    c.kv_put(&kv_pair(KV_KEY, want, 9), &w())
        .await
        .map_err(|e| format!("kv_put: {e}"))?;
    let (got, _) = c.kv_get(KV_KEY, &q()).await.map_err(|e| format!("kv_get: {e}"))?;
    match got {
        Some(pair) if pair.value_str().as_deref() == Some(want) && pair.flags == 9 => Ok(()),
        other => Err(format!("kv update readback mismatch: {other:?}")),
    }
}

async fn kv_delete(c: &ConsulClient) -> Result<(), String> {
    c.kv_put(&kv_pair(KV_DELETED, "sdkdiff-to-delete", 3), &w())
        .await
        .map_err(|e| format!("kv_put: {e}"))?;
    c.kv_delete(KV_DELETED, &w())
        .await
        .map_err(|e| format!("kv_delete: {e}"))?;
    let (got, _) = c
        .kv_get(KV_DELETED, &q())
        .await
        .map_err(|e| format!("kv_get: {e}"))?;
    match got {
        None => Ok(()),
        other => Err(format!("deleted kv still present: {other:?}")),
    }
}

async fn session_create(c: &ConsulClient) -> Result<(), String> {
    let entry = SessionEntry {
        name: Some(SESSION_NAME.to_string()),
        ttl: Some("30s".to_string()),
        behavior: Some("delete".to_string()),
        ..Default::default()
    };
    let (id, _) = c
        .session_create(&entry, &w())
        .await
        .map_err(|e| format!("session_create: {e}"))?;
    let (entries, _) = c
        .session_info(&id, &q())
        .await
        .map_err(|e| format!("session_info: {e}"))?;
    match entries.first() {
        Some(got)
            if got.name.as_deref() == Some(SESSION_NAME)
                && got.ttl.as_deref() == Some("30s")
                && got.behavior.as_deref() == Some("delete") =>
        {
            Ok(())
        }
        other => Err(format!("session readback mismatch: {other:?}")),
    }
}

async fn agent_service_register(c: &ConsulClient) -> Result<(), String> {
    let mut meta = HashMap::new();
    meta.insert("owner".to_string(), "sdkdiff".to_string());
    let reg = AgentServiceRegistration {
        id: Some(SERVICE_NAME.to_string()),
        name: SERVICE_NAME.to_string(),
        address: Some("127.0.0.1".to_string()),
        port: Some(18080),
        tags: Some(vec!["sdkdiff".to_string(), "v1".to_string()]),
        meta: Some(meta),
        ..Default::default()
    };
    c.agent_service_register(&reg, &w())
        .await
        .map_err(|e| format!("agent_service_register: {e}"))?;
    let gone = AgentServiceRegistration {
        id: Some(SERVICE_GONE.to_string()),
        name: SERVICE_GONE.to_string(),
        address: Some("127.0.0.1".to_string()),
        port: Some(18081),
        ..Default::default()
    };
    c.agent_service_register(&gone, &w())
        .await
        .map_err(|e| format!("agent_service_register(gone): {e}"))?;
    c.agent_service_deregister(SERVICE_GONE, &w())
        .await
        .map_err(|e| format!("agent_service_deregister: {e}"))?;
    let (services, _) = c
        .agent_services(&q())
        .await
        .map_err(|e| format!("agent_services: {e}"))?;
    match services.get(SERVICE_NAME) {
        Some(got)
            if got.port == 18080
                && got.address == "127.0.0.1"
                && got.meta.as_ref().and_then(|m| m.get("owner")).map(String::as_str)
                    == Some("sdkdiff") => {}
        other => return Err(format!("agent service readback mismatch: {other:?}")),
    }
    if services.contains_key(SERVICE_GONE) {
        return Err("deregistered agent service still present".to_string());
    }
    Ok(())
}

async fn agent_check_register(c: &ConsulClient) -> Result<(), String> {
    let reg = AgentCheckRegistration {
        id: Some(CHECK_ID.to_string()),
        name: CHECK_ID.to_string(),
        service_id: Some(SERVICE_NAME.to_string()),
        http: Some("http://127.0.0.1:18080/health".to_string()),
        interval: Some("30s".to_string()),
        status: Some("passing".to_string()),
        ..Default::default()
    };
    c.agent_check_register(&reg, &w())
        .await
        .map_err(|e| format!("agent_check_register: {e}"))?;
    let (checks, _) = c
        .agent_checks(&q())
        .await
        .map_err(|e| format!("agent_checks: {e}"))?;
    match checks.get(CHECK_ID) {
        Some(got) if got.service_id == SERVICE_NAME && got.status == "passing" => Ok(()),
        other => Err(format!("agent check readback mismatch: {other:?}")),
    }
}

async fn config_entry(c: &ConsulClient) -> Result<(), String> {
    let entry = serde_json::json!({
        "Kind": "service-defaults",
        "Name": SERVICE_NAME,
        "Protocol": "http",
        "Meta": { "owner": "sdkdiff" },
    });
    c.config_entry_set(&entry, &w())
        .await
        .map_err(|e| format!("config_entry_set: {e}"))?;
    let (got, _) = c
        .config_entry_get("service-defaults", SERVICE_NAME, &q())
        .await
        .map_err(|e| format!("config_entry_get: {e}"))?;
    if got.get("Protocol").and_then(|v| v.as_str()) != Some("http")
        || got
            .get("Meta")
            .and_then(|v| v.get("owner"))
            .and_then(|v| v.as_str())
            != Some("sdkdiff")
    {
        return Err(format!("config entry readback mismatch: {got}"));
    }
    Ok(())
}

async fn connect_intention(c: &ConsulClient) -> Result<(), String> {
    let want = Intention {
        source_name: "sdkdiff-client".to_string(),
        destination_name: SERVICE_NAME.to_string(),
        action: "allow".to_string(),
        ..Default::default()
    };
    c.connect_intention_upsert(
        &want,
        "sdkdiff-client",
        SERVICE_NAME,
        &w(),
    )
    .await
    .map_err(|e| format!("connect_intention_upsert: {e}"))?;
    let (list, _) = c
        .connect_intentions(&q())
        .await
        .map_err(|e| format!("connect_intentions: {e}"))?;
    match list.iter().find(|got| {
        got.source_name == want.source_name && got.destination_name == want.destination_name
    }) {
        Some(got) if got.action == "allow" => Ok(()),
        Some(got) => Err(format!("intention action mismatch: {}", got.action)),
        None => Err(format!(
            "intention not found for {} -> {}",
            want.source_name, want.destination_name
        )),
    }
}

async fn acl_policy_token(c: &ConsulClient) -> Result<(), String> {
    let rules = r#"key "sdkdiff/" { policy = "read" }"#;
    let (policy, _) = c
        .acl_policy_create(
            &ACLPolicy {
                name: POLICY_NAME.to_string(),
                rules: rules.to_string(),
                ..Default::default()
            },
            &w(),
        )
        .await
        .map_err(|e| format!("acl_policy_create: {e}"))?;
    let token = ACLToken {
        name: Some(TOKEN_NAME.to_string()),
        description: TOKEN_NAME.to_string(),
        policies: Some(vec![ACLTokenPolicyLink {
            name: policy.name.clone(),
            ..Default::default()
        }]),
        ..Default::default()
    };
    let (created, _) = c
        .acl_token_create(&token, &w())
        .await
        .map_err(|e| format!("acl_token_create: {e}"))?;
    let (read_back, _) = c
        .acl_token_read(&created.accessor_id, &q())
        .await
        .map_err(|e| format!("acl_token_read: {e}"))?;
    let has_policy = read_back
        .policies
        .as_ref()
        .map(|links| links.iter().any(|p| p.name == POLICY_NAME))
        .unwrap_or(false);
    if created.name.as_deref() != Some(TOKEN_NAME)
        || read_back.name.as_deref() != Some(TOKEN_NAME)
        || read_back.description != TOKEN_NAME
        || !has_policy
    {
        return Err(format!(
            "acl token readback mismatch: created_name={:?} name={:?} description={:?} policy={has_policy}",
            created.name, read_back.name, read_back.description
        ));
    }
    Ok(())
}

#[tokio::main]
async fn main() {
    let addr = std::env::var("BATATA_CONSUL_CLIENT_ADDR")
        .unwrap_or_else(|_| "http://compat-proxy:8500".to_string());
    let token = std::env::var("BATATA_CONSUL_CLIENT_TOKEN").ok().filter(|s| !s.is_empty());
    let init_start = Instant::now();
    let mut config = ConsulClientConfig::new(&addr);
    if let Some(ref token) = token {
        config = config.with_token(token);
    }
    let client = match ConsulClient::new(config) {
        Ok(client) => client,
        Err(e) => {
            println!("SCENARIO|client-init|FAIL|{e}");
            println!("SUMMARY|passed=0|failed=1");
            std::process::exit(1);
        }
    };
    println!("TIMING|client-init|{}", init_start.elapsed().as_millis());

    type ScenarioFn<'a> = fn(&'a ConsulClient) -> Pin<Box<dyn Future<Output = Result<(), String>> + 'a>>;
    let mut scenarios: Vec<(&str, ScenarioFn<'_>)> = vec![
        ("kv-put", |c| Box::pin(kv_put(c))),
        ("kv-update", |c| Box::pin(kv_update(c))),
        ("kv-delete", |c| Box::pin(kv_delete(c))),
        ("session-create", |c| Box::pin(session_create(c))),
        ("agent-service-register", |c| Box::pin(agent_service_register(c))),
        ("agent-check-register", |c| Box::pin(agent_check_register(c))),
        ("config-entry", |c| Box::pin(config_entry(c))),
        ("connect-intention", |c| Box::pin(connect_intention(c))),
    ];
    if std::env::var("SDKDIFF_ACL").as_deref() == Ok("acl-on") {
        scenarios.push(("acl-policy-token", |c| Box::pin(acl_policy_token(c))));
    }

    let mut passed = 0;
    let mut failed = 0;
    for (name, run) in scenarios {
        let start = Instant::now();
        match run(&client).await {
            Ok(()) => {
                passed += 1;
                println!("SCENARIO|{name}|PASS|ok");
            }
            Err(detail) => {
                failed += 1;
                println!("SCENARIO|{name}|FAIL|{detail}");
            }
        }
        println!("TIMING|{name}|{}", start.elapsed().as_millis());
    }
    println!("SUMMARY|passed={passed}|failed={failed}");
    if failed > 0 {
        std::process::exit(1);
    }
}
