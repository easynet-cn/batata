//! Symmetric latency probe for `batata-client` (Rust) vs the upstream Java SDK.
//!
//! Each operation constructs a fresh `BatataClient` and performs exactly one
//! logical operation, matching `ClientLatencyProbe.java`. Reports both total
//! wall time and the split between client initialization and the operation.
//! Run directly via `run_ab.sh`, not as part of behavior A/B.
//!
//! Output lines: `rust\t<step>\t<status>\t<total_ms>\t<init_ms>\t<op_ms>`

mod common;

use std::io::Write;
use std::time::Instant;

use batata_client::{ClientConfig, Instance};

fn client_config() -> ClientConfig {
    ClientConfig::new(common::SERVER_ADDR.as_str())
        .with_auth(common::USERNAME.as_str(), common::PASSWORD.as_str())
}

fn emit(file: &mut Option<std::fs::File>, step: &str, status: &str, total: u128, init: u128, op: u128) {
    let line = format!("rust\t{step}\t{status}\t{total}\t{init}\t{op}");
    println!("{line}");
    if let Some(f) = file.as_mut() {
        writeln!(f, "{line}").unwrap();
    }
}

#[tokio::test]
async fn latency_probe() {
    common::init_tracing();
    let suffix = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos()
        % 100_000_000;
    let text_id = format!("rust-probe-text-{suffix}");
    let json_id = format!("rust-probe-json-{suffix}");
    let service = format!("rust-probe-svc-{suffix}");
    let group = "DEFAULT_GROUP";
    let tenant = "public";

    let out_path = std::env::var("BATATA_LATENCY_PROBE_OUT").ok();
    let mut file = out_path.as_ref().map(|p| std::fs::File::create(p).unwrap());
    if let Some(f) = file.as_mut() {
        writeln!(f, "client\tstep\tstatus\telapsed_ms\tinit_ms\top_ms").unwrap();
    }

    // 1. config publish (text)
    let start = Instant::now();
    let mut client = batata_client::BatataClient::new(client_config()).await.unwrap();
    let svc = client.config_service().await.unwrap();
    let init_ms = start.elapsed().as_millis();
    let op_start = Instant::now();
    let r = svc.publish_config(&text_id, group, tenant, "storage-probe-v1").await;
    let op_ms = op_start.elapsed().as_millis();
    emit(&mut file, "config-publish-text", if r.is_ok() { "OK" } else { "ERR" }, start.elapsed().as_millis(), init_ms, op_ms);
    client.shutdown();

    // 2. config get (text)
    let start = Instant::now();
    let mut client = batata_client::BatataClient::new(client_config()).await.unwrap();
    let svc = client.config_service().await.unwrap();
    let init_ms = start.elapsed().as_millis();
    let op_start = Instant::now();
    let r = svc.get_config(&text_id, group, tenant).await;
    let op_ms = op_start.elapsed().as_millis();
    let status = match &r {
        Ok(v) if v == "storage-probe-v1" => "OK",
        _ => "ERR",
    };
    emit(&mut file, "config-get-text", status, start.elapsed().as_millis(), init_ms, op_ms);
    client.shutdown();

    // 3. config publish (json)
    let start = Instant::now();
    let mut client = batata_client::BatataClient::new(client_config()).await.unwrap();
    let svc = client.config_service().await.unwrap();
    let init_ms = start.elapsed().as_millis();
    let op_start = Instant::now();
    let r = svc.publish_config_with_type(&json_id, group, tenant, "{\"k\":\"v2\"}", "json").await;
    let op_ms = op_start.elapsed().as_millis();
    emit(&mut file, "config-publish-json", if r.is_ok() { "OK" } else { "ERR" }, start.elapsed().as_millis(), init_ms, op_ms);
    client.shutdown();

    // 4. config get (json)
    let start = Instant::now();
    let mut client = batata_client::BatataClient::new(client_config()).await.unwrap();
    let svc = client.config_service().await.unwrap();
    let init_ms = start.elapsed().as_millis();
    let op_start = Instant::now();
    let r = svc.get_config(&json_id, group, tenant).await;
    let op_ms = op_start.elapsed().as_millis();
    let status = match &r {
        Ok(v) if v == "{\"k\":\"v2\"}" => "OK",
        _ => "ERR",
    };
    emit(&mut file, "config-get-json", status, start.elapsed().as_millis(), init_ms, op_ms);
    client.shutdown();

    // 5. config remove
    let start = Instant::now();
    let mut client = batata_client::BatataClient::new(client_config()).await.unwrap();
    let svc = client.config_service().await.unwrap();
    let init_ms = start.elapsed().as_millis();
    let op_start = Instant::now();
    let r = svc.remove_config(&json_id, group, tenant).await;
    let op_ms = op_start.elapsed().as_millis();
    emit(&mut file, "config-remove", if r.is_ok() { "OK" } else { "ERR" }, start.elapsed().as_millis(), init_ms, op_ms);
    client.shutdown();

    // 6. instance register
    let start = Instant::now();
    let mut client = batata_client::BatataClient::new(client_config()).await.unwrap();
    let svc = client.naming_service().await.unwrap();
    let init_ms = start.elapsed().as_millis();
    let op_start = Instant::now();
    let inst = Instance {
        ip: "10.98.0.2".to_string(),
        port: 19012,
        cluster_name: "DEFAULT".to_string(),
        ephemeral: true,
        weight: 2.0,
        ..Default::default()
    };
    let r = svc.register_instance(tenant, group, &service, inst).await;
    let op_ms = op_start.elapsed().as_millis();
    emit(&mut file, "instance-register", if r.is_ok() { "OK" } else { "ERR" }, start.elapsed().as_millis(), init_ms, op_ms);
    client.shutdown();

    // 7. instance list
    let start = Instant::now();
    let mut client = batata_client::BatataClient::new(client_config()).await.unwrap();
    let svc = client.naming_service().await.unwrap();
    let init_ms = start.elapsed().as_millis();
    let op_start = Instant::now();
    let r = svc.get_all_instances(tenant, group, &service).await;
    let op_ms = op_start.elapsed().as_millis();
    let status = match &r {
        Ok(list) if list.len() == 1 => "OK",
        _ => "ERR",
    };
    emit(&mut file, "instance-list", status, start.elapsed().as_millis(), init_ms, op_ms);
    client.shutdown();

    // 8. instance deregister
    let start = Instant::now();
    let mut client = batata_client::BatataClient::new(client_config()).await.unwrap();
    let svc = client.naming_service().await.unwrap();
    let init_ms = start.elapsed().as_millis();
    let op_start = Instant::now();
    let inst = Instance {
        ip: "10.98.0.2".to_string(),
        port: 19012,
        cluster_name: "DEFAULT".to_string(),
        ephemeral: true,
        ..Default::default()
    };
    let r = svc.deregister_instance(tenant, group, &service, inst).await;
    let op_ms = op_start.elapsed().as_millis();
    emit(&mut file, "instance-deregister", if r.is_ok() { "OK" } else { "ERR" }, start.elapsed().as_millis(), init_ms, op_ms);
    client.shutdown();
}
