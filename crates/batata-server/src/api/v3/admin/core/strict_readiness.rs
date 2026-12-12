//! Strict readiness aggregation for `/v3/admin/core/state`.
//!
//! Upstream Nacos 3.3.1 keeps two separate concepts:
//! - `ServerStatusManager.serverStatus` is node-local and, by default
//!   (`dataWarmup=false`), short-circuits to `UP` without inspecting any
//!   subsystem. This is preserved verbatim in `app_builder::refresh_server_status`.
//! - `ModuleHealthCheckerHolder.checkReadiness()` is the module aggregation used
//!   by `/state/readiness`; in GA it registers naming (serverStatus==UP) and
//!   config (DB count query) checkers.
//!
//! Batata adds raft, distro, telemetry and registered-server probes on top, but
//! exposes them **additively** so Nacos clients reading `serverStatus` are not
//! affected. `ready` is the strict aggregate. Failure reasons are surfaced as
//! `readyReasons` and per-probe `probe.<name>.reason` fields for diagnosis.

use std::sync::Arc;

use batata_core::ServerRegistry;

use crate::model::common::AppState;

/// A single required subsystem probe.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Probe {
    /// Probe name, used as `probe.<name>.ready` field suffix.
    pub name: &'static str,
    /// Whether the probe contributes to the strict `ready` aggregate.
    pub ready: bool,
    /// Why the probe is not ready, if applicable.
    pub reason: Option<String>,
}

/// Strict readiness result shared by `/state` and `/state/readiness`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StrictReadiness {
    /// All required probes report ready.
    pub ready: bool,
    /// Every registered cluster member reports `UP` (true in standalone).
    pub cluster_ready: bool,
    /// Comma-joined reasons from failed probes.
    pub reasons: String,
    /// Probe details in stable order for diagnostics.
    pub probes: Vec<Probe>,
}

impl StrictReadiness {
    /// Build the aggregate from a set of probes. Pure so it is unit-testable.
    pub fn from_probes(probes: Vec<Probe>, cluster_ready: bool) -> Self {
        let reasons = probes
            .iter()
            .filter(|p| !p.ready)
            .map(|p| {
                p.reason
                    .clone()
                    .unwrap_or_else(|| format!("{} probe not ready", p.name))
            })
            .collect::<Vec<_>>()
            .join(", ");
        let ready = probes.iter().all(|p| p.ready) && cluster_ready;
        Self {
            ready,
            cluster_ready,
            reasons,
            probes,
        }
    }

    /// Additive key/value fields published in `/state`.
    pub fn state_fields(&self) -> Vec<(String, String)> {
        let mut fields = vec![
            ("ready".to_string(), self.ready.to_string()),
            ("readyReasons".to_string(), self.reasons.clone()),
            ("clusterReady".to_string(), self.cluster_ready.to_string()),
        ];
        for probe in &self.probes {
            fields.push((
                format!("probe.{}.ready", probe.name),
                probe.ready.to_string(),
            ));
            if let Some(reason) = &probe.reason {
                fields.push((format!("probe.{}.reason", probe.name), reason.clone()));
            }
        }
        fields
    }

    /// Human-readable failure message for the readiness HTTP response.
    pub fn failure_message(&self) -> String {
        if self.reasons.is_empty() {
            "not ready".to_string()
        } else {
            self.reasons.clone()
        }
    }
}

/// Evaluate every required probe from live state.
///
/// `server_registry` is optional because standalone/console deployments do not
/// register the listener registry; probes that need it are skipped there.
pub async fn evaluate(
    data: &AppState,
    server_registry: Option<&Arc<ServerRegistry>>,
) -> StrictReadiness {
    let standalone = data.configuration.is_standalone();

    // Naming module: upstream `NamingReadinessCheckService` checks serverStatus.
    let naming = data.server_status.is_up();
    let naming_probe = Probe {
        name: "naming",
        ready: naming,
        reason: (!naming).then(|| {
            format!(
                "naming module server status {}",
                data.server_status.status()
            )
        }),
    };

    // Config module: upstream `ConfigReadinessCheckService` runs a DB count.
    let config_ready = data.console_datasource.server_readiness().await;
    let config_probe = Probe {
        name: "config",
        ready: config_ready,
        reason: (!config_ready).then(|| "config module database not ready".to_string()),
    };

    // Raft module: exists only in cluster mode. `raft.is_ready()` checks leader
    // plus applied log; telemetry must have started or health anomalies cannot
    // be observed at all.
    let raft_probe = match &data.raft_node {
        Some(raft) => {
            let (raft_ready, raft_reason) = raft.is_ready();
            let telemetry_started = raft.health_telemetry_started();
            let ready = raft_ready && telemetry_started;
            let reason = if !raft_ready {
                raft_reason.or_else(|| Some("raft not ready".to_string()))
            } else if !telemetry_started {
                Some("raft health telemetry not started".to_string())
            } else {
                None
            };
            Probe {
                name: "raft",
                ready,
                reason,
            }
        }
        None => Probe {
            name: "raft",
            ready: true,
            reason: None,
        },
    };

    // Distro module: batata-specific; no distro in standalone.
    let distro_probe = if standalone {
        Probe {
            name: "distro",
            ready: true,
            reason: None,
        }
    } else {
        match &data.cluster_manager {
            Some(manager) => {
                let ready = manager.distro_ready();
                Probe {
                    name: "distro",
                    ready,
                    reason: (!ready).then(|| "distro initial data not loaded".to_string()),
                }
            }
            None => Probe {
                name: "distro",
                ready: false,
                reason: Some("cluster manager unavailable for distro probe".to_string()),
            },
        }
    };

    // Every registered server listener must be Running. Skipped when the
    // registry is not mounted (console-only/legacy wiring).
    let servers_probe = match server_registry {
        Some(registry) => {
            let health = registry.health();
            let failed = health
                .iter()
                .filter(|h| !h.healthy)
                .map(|h| format!("{}={}", h.name, h.state))
                .collect::<Vec<_>>();
            Probe {
                name: "servers",
                ready: failed.is_empty(),
                reason: (!failed.is_empty())
                    .then(|| format!("servers not running: {}", failed.join(", "))),
            }
        }
        None => Probe {
            name: "servers",
            ready: true,
            reason: None,
        },
    };

    // Cluster membership: every configured member must be UP. This is the
    // layer that makes "one of three nodes failed" a non-ready cluster.
    let (cluster_ready, cluster_probe) = if standalone {
        (
            true,
            Probe {
                name: "cluster",
                ready: true,
                reason: None,
            },
        )
    } else {
        let Some(manager) = data.cluster_manager.as_ref() else {
            return StrictReadiness::from_probes(
                vec![
                    naming_probe,
                    config_probe,
                    raft_probe,
                    distro_probe,
                    servers_probe,
                    Probe {
                        name: "cluster",
                        ready: false,
                        reason: Some("cluster manager unavailable".to_string()),
                    },
                ],
                false,
            );
        };
        let all = manager.all_members_extended();
        let down = all
            .iter()
            .filter(|m| m.state != batata_common::MemberState::Up)
            .map(|m| format!("{}={}", m.address, m.state))
            .collect::<Vec<_>>();
        let ready = !all.is_empty() && down.is_empty();
        (
            ready,
            Probe {
                name: "cluster",
                ready,
                reason: if all.is_empty() {
                    Some("no cluster members registered".to_string())
                } else if !down.is_empty() {
                    Some(format!("cluster members not UP: {}", down.join(", ")))
                } else {
                    None
                },
            },
        )
    };

    StrictReadiness::from_probes(
        vec![
            naming_probe,
            config_probe,
            raft_probe,
            distro_probe,
            servers_probe,
            cluster_probe,
        ],
        cluster_ready,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn probe(name: &'static str, ready: bool, reason: &str) -> Probe {
        Probe {
            name,
            ready,
            reason: (!ready).then(|| reason.to_string()),
        }
    }

    #[test]
    fn all_ready_probes_are_ready() {
        let r = StrictReadiness::from_probes(
            vec![probe("naming", true, ""), probe("raft", true, "")],
            true,
        );
        assert!(r.ready);
        assert!(r.cluster_ready);
        assert!(r.reasons.is_empty());
    }

    #[test]
    fn failed_probe_blocks_ready_and_reports_reason() {
        let r = StrictReadiness::from_probes(
            vec![
                probe("naming", true, ""),
                probe("raft", false, "raft leader not elected"),
            ],
            true,
        );
        assert!(!r.ready);
        assert!(r.cluster_ready);
        assert_eq!(r.reasons, "raft leader not elected");
        assert_eq!(r.failure_message(), "raft leader not elected");
    }

    #[test]
    fn failed_cluster_membership_blocks_ready() {
        let r = StrictReadiness::from_probes(vec![probe("naming", true, "")], false);
        assert!(!r.ready);
        assert!(!r.cluster_ready);
        assert_eq!(r.failure_message(), "not ready");
    }

    #[test]
    fn state_fields_include_additive_keys() {
        let r = StrictReadiness::from_probes(
            vec![probe("naming", false, "naming module server status DOWN")],
            true,
        );
        let fields = r.state_fields();
        let get = |key: &str| {
            fields
                .iter()
                .find(|(k, _)| k == key)
                .map(|(_, v)| v.as_str())
                .unwrap_or("<missing>")
        };
        assert_eq!(get("ready"), "false");
        assert_eq!(get("clusterReady"), "true");
        assert_eq!(get("probe.naming.ready"), "false");
        assert_eq!(
            get("probe.naming.reason"),
            "naming module server status DOWN"
        );
    }
}
