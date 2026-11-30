//! Parity characterization between typed plugin defaults and the raw
//! `from_config()` readers used by the plugins themselves.
//!
//! This is intentionally a *test-only* comparison: no production code reads
//! these values through a new shared abstraction. Where the two layers
//! disagree on purpose, the divergence is asserted explicitly so that a
//! future accidental "fix" is caught here instead of silently changing
//! behaviour.

use batata_plugin_apollo::model::config::ApolloPluginConfig;
use batata_plugin_consul::model::ConsulPluginConfig;
use batata_server_common::model::config::Configuration;
use batata_server_common::model::typed_config::BatataTypedConfig;
use config::Config;

fn raw_config() -> Config {
    Config::builder().build().expect("empty config must build")
}

#[test]
fn consul_typed_defaults_agree_with_raw_from_config() {
    let typed = BatataTypedConfig::default().plugin.consul;
    let raw = ConsulPluginConfig::from_config(&raw_config());

    // Agreeing keys (typed -> raw).
    assert_eq!(typed.enabled, raw.enabled);
    assert_eq!(typed.port as u16, raw.dc_config.consul_port);
    assert_eq!(typed.acl.enabled, raw.acl_enabled);
    assert_eq!(
        typed.check_reap_interval as u64,
        raw.check_reap_interval_secs
    );
    assert_eq!(
        typed.client.connect_timeout_secs as u64,
        raw.client_connect_timeout_secs
    );
    assert_eq!(
        typed.client.read_timeout_secs as u64,
        raw.client_read_timeout_secs
    );

    // Divergences, documented rather than "fixed":
    // - legacy `register_self` defaults to true in the raw plugin config;
    //   the typed struct defaults it to false. The runtime still uses raw.
    assert!(!typed.register_self);
    assert!(raw.register_self);
    // - the raw reader materializes omissions as ""/"dc1", while the typed
    //   struct keeps Option::None; neither is normalized by this test.
    assert_eq!(typed.version, None);
    assert_eq!(raw.dc_config.consul_version, "");
    assert_eq!(typed.datacenter, None);
    assert_eq!(raw.dc_config.datacenter, "dc1");
    // - HTTP workers exist only on the raw side; `from_config()` derives a
    //   CPU-bounded default because the typed side has no worker field.
    assert!((2..=4).contains(&raw.http_workers));
}

#[test]
fn apollo_typed_defaults_agree_with_raw_from_config() {
    let typed = BatataTypedConfig::default().plugin.apollo;
    let raw = ApolloPluginConfig::from_config(&raw_config());

    assert_eq!(typed.enabled, raw.enabled);
    assert_eq!(typed.port as u16, raw.port);
    assert_eq!(typed.version, raw.version);

    // Documented divergence: Apollo worker count is 0 (auto) in the typed
    // struct, while the plugin derives a CPU-bounded value (2..=4) on its own.
    assert_eq!(typed.http.workers, 0);
    assert!((2..=4).contains(&raw.http_workers));
}

#[test]
fn raw_plugin_port_helper_matches_both_defaults() {
    let cfg = Configuration {
        config: raw_config(),
        typed: BatataTypedConfig::default(),
    };
    // `plugin_port` reads the raw tree and uses the same defaults.
    assert_eq!(cfg.plugin_port("consul"), 8500);
    assert_eq!(cfg.plugin_port("apollo"), 8080);
}
