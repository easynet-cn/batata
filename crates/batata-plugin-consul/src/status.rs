//! Consul Status API HTTP handlers
//!
//! Implements Consul-compatible status endpoints for Raft information,
//! backed by a `ClusterManager`. In standalone mode `ClusterManager` reports
//! a single healthy member, so the same handlers serve both topologies.

use std::sync::Arc;

use actix_web::{HttpRequest, HttpResponse, web};
use serde::Deserialize;

use batata_common::ClusterManager;

use crate::acl::{AclService, ResourceType};
use crate::consul_meta::{ConsulResponseMeta, consul_ok};
use crate::index_provider::{ConsulIndexProvider, ConsulTable};
use crate::model::{ConsulDatacenterConfig, ConsulError, ConsulErrorBody};

/// Query parameters for status endpoints
#[derive(Debug, Clone, Deserialize, Default)]
pub struct StatusQueryParams {
    /// The `dc` field.
    pub dc: Option<String>,
}

/// Convert Batata member address to Raft address format.
fn to_raft_address(batata_address: &str, raft_port: u16) -> String {
    if let Some(pos) = batata_address.rfind(':') {
        let ip = &batata_address[..pos];
        format!("{}:{}", ip, raft_port)
    } else {
        format!("{}:{}", batata_address, raft_port)
    }
}

/// GET /v1/status/leader
/// Returns the actual Raft leader address from ClusterManager.
///
/// Mirrors Consul, which returns an `X-Consul-Index` header on this endpoint
/// so raw/blocking queries observe a non-zero `QueryMeta.LastIndex` (the
/// hashicorp/consul Go SDK reads it via `Raw().Query`).
pub async fn get_leader(
    req: HttpRequest,
    acl_service: web::Data<AclService>,
    member_manager: web::Data<Arc<dyn ClusterManager>>,
    dc_config: web::Data<ConsulDatacenterConfig>,
    index_provider: web::Data<ConsulIndexProvider>,
) -> HttpResponse {
    let authz = acl_service
        .authorize_request(&req, ResourceType::Agent, "", false)
        .await;
    if !authz.allowed {
        return HttpResponse::Forbidden().consul_error(ConsulError::new(&authz.reason));
    }

    let raft_port = dc_config.raft_port();
    let leader = member_manager
        .leader_address()
        .map(|addr| to_raft_address(&addr, raft_port))
        .unwrap_or_default();

    let meta = ConsulResponseMeta::new(index_provider.current_index(ConsulTable::Catalog));
    consul_ok(&meta).json(leader)
}

/// GET /v1/status/peers
/// Returns the actual Raft peer addresses from ClusterManager
pub async fn get_peers(
    req: HttpRequest,
    acl_service: web::Data<AclService>,
    member_manager: web::Data<Arc<dyn ClusterManager>>,
    dc_config: web::Data<ConsulDatacenterConfig>,
) -> HttpResponse {
    let authz = acl_service
        .authorize_request(&req, ResourceType::Agent, "", false)
        .await;
    if !authz.allowed {
        return HttpResponse::Forbidden().consul_error(ConsulError::new(&authz.reason));
    }

    let raft_port = dc_config.raft_port();
    let peers: Vec<String> = member_manager
        .healthy_members_extended()
        .iter()
        .map(|m| to_raft_address(&m.address, raft_port))
        .collect();

    let peers = if peers.is_empty() {
        vec![to_raft_address(member_manager.local_address(), raft_port)]
    } else {
        peers
    };

    HttpResponse::Ok().json(peers)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_status_endpoints_exist() {
        // Basic test to ensure the module compiles
    }

    #[test]
    fn test_to_raft_address() {
        assert_eq!(
            to_raft_address("192.168.1.1:8848", 7848),
            "192.168.1.1:7848"
        );
        assert_eq!(to_raft_address("10.0.0.1:9848", 8848), "10.0.0.1:8848");
        assert_eq!(to_raft_address("[::1]:8848", 7848), "[::1]:7848");
        assert_eq!(to_raft_address("10.0.0.1", 7848), "10.0.0.1:7848");
    }

    #[test]
    fn test_leader_format() {
        let leader = "192.168.1.1:7848";
        let json = serde_json::to_string(&leader).unwrap();
        assert_eq!(json, "\"192.168.1.1:7848\"");
        assert!(leader.contains(':'));
    }

    #[test]
    fn test_peers_format() {
        let peers = vec!["192.168.1.1:7848"];
        let json = serde_json::to_string(&peers).unwrap();
        assert_eq!(json, "[\"192.168.1.1:7848\"]");
    }
}
