//! Consul Coordinate API
//!
//! Provides network coordinate endpoints for measuring node distances.

use actix_web::{HttpRequest, HttpResponse, web};
use dashmap::DashMap;
use rocksdb::DB;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use tracing::{error, info, warn};

use crate::constants::CF_CONSUL_COORDINATES;
use crate::raft::{ConsulRaftRequest, ConsulRaftWriter};

use crate::acl::{AclService, ResourceType};
use crate::consul_meta::{ConsulResponseMeta, consul_ok};
use crate::index_provider::{ConsulIndexProvider, ConsulTable};
use crate::model::ConsulError;
use crate::model::ConsulErrorBody;

// ============================================================================
// Models
// ============================================================================

/// Network coordinate (8-dimensional Vivaldi coordinate)
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Coordinate {
    /// Adjustment value
    pub adjustment: f64,
    /// Error estimate
    pub error: f64,
    /// Height component
    pub height: f64,
    /// 8-dimensional vector
    pub vec: Vec<f64>,
}

impl Default for Coordinate {
    fn default() -> Self {
        Self {
            adjustment: 0.0,
            error: 1.5,
            height: 1.0e-05,
            vec: vec![0.0; 8],
        }
    }
}

impl Coordinate {
    /// Build a fresh Vivaldi-initial coordinate for a new node.
    ///
    /// Returns the origin coordinate with maximum initial error estimate,
    /// matching Consul's initial state. Coordinates converge toward real
    /// positions through RTT measurements (see [`crate::vivaldi`]).
    pub fn from_node_identifier(_node: &str) -> Self {
        let v = crate::vivaldi::VivaldiCoord::default();
        Self::from_vivaldi(&v)
    }

    /// Convert from Vivaldi algorithm coordinate to API coordinate.
    pub fn from_vivaldi(v: &crate::vivaldi::VivaldiCoord) -> Self {
        Self {
            adjustment: v.adjustment,
            error: v.error,
            height: v.height,
            vec: v.vec.clone(),
        }
    }

    /// Convert API coordinate to Vivaldi algorithm coordinate.
    pub fn to_vivaldi(&self) -> crate::vivaldi::VivaldiCoord {
        crate::vivaldi::VivaldiCoord {
            adjustment: self.adjustment,
            error: self.error,
            height: self.height,
            vec: self.vec.clone(),
        }
    }
}

/// A node's coordinate entry
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct CoordinateEntry {
    /// Node name
    pub node: String,
    /// Network segment
    pub segment: String,
    /// The coordinate
    pub coord: Coordinate,
}

/// Datacenter coordinate map (for WAN coordinates)
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct DatacenterMap {
    /// Datacenter name
    pub datacenter: String,
    /// Area ID
    #[serde(rename = "AreaID")]
    pub area_id: String,
    /// Coordinates for nodes in this datacenter
    pub coordinates: Vec<CoordinateEntry>,
}

/// Request body for coordinate update
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct CoordinateUpdateRequest {
    /// Node name
    pub node: String,
    /// Network segment
    #[serde(default)]
    pub segment: String,
    /// The coordinate to set
    pub coord: Coordinate,
}

/// Query parameters for coordinate endpoints
#[derive(Debug, Deserialize)]
pub struct CoordinateQueryParams {
    /// Datacenter
    pub dc: Option<String>,
    /// Network segment
    pub segment: Option<String>,
}

// ============================================================================
// Service (In-Memory)
// ============================================================================

/// In-memory coordinate service
#[derive(Clone)]
pub struct ConsulCoordinateService {
    /// Node coordinates: key = "node:segment"
    coordinates: Arc<DashMap<String, CoordinateEntry>>,
    /// Datacenter name
    datacenter: String,
    /// Optional RocksDB persistence
    rocks_db: Option<Arc<DB>>,
    /// Optional Raft writer for cluster mode
    raft_node: Option<Arc<ConsulRaftWriter>>,
    /// Vivaldi adjustment-sample buffer (last N residuals for this node)
    adjustment_samples: Arc<std::sync::Mutex<Vec<f64>>>,
}

impl ConsulCoordinateService {
    /// The `new` associated function.
    pub fn new() -> Self {
        Self::with_datacenter("dc1".to_string())
    }

    /// The `with_datacenter` associated function.
    pub fn with_datacenter(datacenter: String) -> Self {
        let node_name = hostname::get()
            .ok()
            .and_then(|h| h.into_string().ok())
            .unwrap_or_else(|| "batata-node".to_string());

        let service = Self {
            coordinates: Arc::new(DashMap::new()),
            datacenter,
            rocks_db: None,
            raft_node: None,
            adjustment_samples: Arc::new(std::sync::Mutex::new(Vec::new())),
        };

        // Add self with a stable coordinate derived from node name
        let entry = CoordinateEntry {
            node: node_name.clone(),
            segment: String::new(),
            coord: Coordinate::from_node_identifier(&node_name),
        };
        service.coordinates.insert(format!("{}:", node_name), entry);

        service
    }

    /// Override the node name used for the self coordinate entry.
    pub fn with_node_name(self, node_name: String) -> Self {
        // Remove the old self-entry (keyed by hostname) and insert one keyed by node_name
        let old_keys: Vec<String> = self
            .coordinates
            .iter()
            .filter(|r| {
                let entry = r.value();
                entry.segment.is_empty()
            })
            .map(|r| r.key().clone())
            .collect();
        for key in old_keys {
            self.coordinates.remove(&key);
        }

        let entry = CoordinateEntry {
            node: node_name.clone(),
            segment: String::new(),
            coord: Coordinate::from_node_identifier(&node_name),
        };
        self.coordinates.insert(format!("{}:", node_name), entry);
        self
    }

    /// The `with_rocks` associated function.
    pub fn with_rocks(db: Arc<DB>, datacenter: String) -> Self {
        let coordinates = Arc::new(DashMap::new());

        // Load from RocksDB
        if let Some(cf) = db.cf_handle(CF_CONSUL_COORDINATES) {
            let iter = db.iterator_cf(cf, rocksdb::IteratorMode::Start);
            let mut count = 0u64;

            for item in iter.flatten() {
                let (key_bytes, value_bytes) = item;
                if let Ok(_key) = String::from_utf8(key_bytes.to_vec()) {
                    if let Ok(entry) = serde_json::from_slice::<CoordinateEntry>(&value_bytes) {
                        let map_key = format!("{}:{}", entry.node, entry.segment);
                        coordinates.insert(map_key, entry);
                        count += 1;
                    } else {
                        warn!(
                            "Failed to deserialize coordinate entry: {}",
                            String::from_utf8_lossy(&key_bytes)
                        );
                    }
                }
            }
            info!("Loaded {} coordinate entries from RocksDB", count);
        }

        // Add self with default coordinate if not already loaded
        let node_name = hostname::get()
            .ok()
            .and_then(|h| h.into_string().ok())
            .unwrap_or_else(|| "batata-node".to_string());
        let self_key = format!("{}:", node_name);
        if !coordinates.contains_key(&self_key) {
            let entry = CoordinateEntry {
                node: node_name,
                segment: String::new(),
                coord: Coordinate::default(),
            };
            coordinates.insert(self_key, entry);
        }

        Self {
            coordinates,
            datacenter,
            rocks_db: Some(db),
            raft_node: None,
            adjustment_samples: Arc::new(std::sync::Mutex::new(Vec::new())),
        }
    }

    /// Create a coordinate service with Raft-replicated storage (cluster mode).
    pub fn with_raft(db: Arc<DB>, raft_node: Arc<ConsulRaftWriter>, datacenter: String) -> Self {
        let mut svc = Self::with_rocks(db, datacenter);
        svc.raft_node = Some(raft_node);
        svc
    }

    /// Apply one Vivaldi update step from a measured RTT to a remote node.
    ///
    /// This is the core online learning path: each time we measure the real
    /// RTT to a remote node (via periodic ping), we call this with
    /// `self_node` (the local node name), `remote_node` (the peer), and
    /// `rtt` (duration of the ping). The local coordinate is updated
    /// according to the Vivaldi update rule.
    pub fn apply_rtt_measurement(
        &self,
        self_node: &str,
        remote_node: &str,
        remote_coord: &Coordinate,
        rtt: std::time::Duration,
    ) {
        let self_key = format!("{}:", self_node);
        let remote_key = format!("{}:", remote_node);

        // Persist the remote coordinate so subsequent updates and queries see it.
        let remote_entry = CoordinateEntry {
            node: remote_node.to_string(),
            segment: String::new(),
            coord: remote_coord.clone(),
        };
        self.coordinates.insert(remote_key, remote_entry);

        // Fetch or initialize self's coordinate
        let current = self
            .coordinates
            .get(&self_key)
            .map(|r| r.value().coord.clone())
            .unwrap_or_default();

        // Run Vivaldi update
        let own_v = current.to_vivaldi();
        let other_v = remote_coord.to_vivaldi();
        let mut samples = self.adjustment_samples.lock().unwrap().clone();
        let new_v = crate::vivaldi::update(&own_v, &other_v, rtt.as_secs_f64(), &mut samples);
        *self.adjustment_samples.lock().unwrap() = samples;

        // Write back
        let new_coord = Coordinate::from_vivaldi(&new_v);
        let entry = CoordinateEntry {
            node: self_node.to_string(),
            segment: String::new(),
            coord: new_coord,
        };
        self.coordinates.insert(self_key, entry);
    }

    /// Get the local node's current coordinate (for ping-response payload).
    pub fn get_local_coord(&self, self_node: &str) -> Coordinate {
        self.coordinates
            .get(&format!("{}:", self_node))
            .map(|r| r.value().coord.clone())
            .unwrap_or_default()
    }

    /// Get the shared coordinates DashMap for the plugin handler.
    pub fn coordinates_arc(&self) -> Arc<DashMap<String, CoordinateEntry>> {
        self.coordinates.clone()
    }

    /// The `get_datacenters` method.
    pub fn get_datacenters(&self) -> Vec<DatacenterMap> {
        let coordinates: Vec<CoordinateEntry> =
            self.coordinates.iter().map(|r| r.value().clone()).collect();

        vec![DatacenterMap {
            datacenter: self.datacenter.clone(),
            area_id: "WAN".to_string(),
            coordinates,
        }]
    }

    /// The `get_nodes` method.
    pub fn get_nodes(&self, segment: Option<&str>) -> Vec<CoordinateEntry> {
        let mut entries: Vec<CoordinateEntry> = self
            .coordinates
            .iter()
            .filter(|r| segment.map(|s| r.value().segment == s).unwrap_or(true))
            .map(|r| r.value().clone())
            .collect();
        entries.sort_by(|a, b| a.node.cmp(&b.node));
        entries
    }

    /// The `get_node` method.
    pub fn get_node(&self, node: &str) -> Option<Vec<CoordinateEntry>> {
        let entries: Vec<CoordinateEntry> = self
            .coordinates
            .iter()
            .filter(|r| r.value().node == node)
            .map(|r| r.value().clone())
            .collect();

        if entries.is_empty() {
            None
        } else {
            Some(entries)
        }
    }

    /// Estimate the RTT (in seconds) between two nodes using their Vivaldi
    /// network coordinates.
    ///
    /// Returns `None` if either node has no coordinate stored. Nodes without
    /// coordinates are treated as "infinitely far" for sorting purposes.
    pub fn estimate_rtt(&self, from_node: &str, to_node: &str) -> Option<f64> {
        if from_node == to_node {
            return Some(0.0);
        }
        let from_entries = self.get_node(from_node)?;
        let to_entries = self.get_node(to_node)?;
        let from_coord = from_entries.first()?.coord.to_vivaldi();
        let to_coord = to_entries.first()?.coord.to_vivaldi();
        Some(from_coord.distance_to(&to_coord))
    }

    /// The `update_coordinate` method.
    pub async fn update_coordinate(&self, req: CoordinateUpdateRequest) -> Result<(), String> {
        // Validate coordinate dimensions
        if req.coord.vec.len() != 8 {
            return Err("Coordinate must have exactly 8 dimensions".to_string());
        }

        // Check for NaN or Inf
        for v in &req.coord.vec {
            if v.is_nan() || v.is_infinite() {
                return Err("Coordinate contains invalid values".to_string());
            }
        }
        if req.coord.error.is_nan()
            || req.coord.error.is_infinite()
            || req.coord.adjustment.is_nan()
            || req.coord.adjustment.is_infinite()
            || req.coord.height.is_nan()
            || req.coord.height.is_infinite()
        {
            return Err("Coordinate contains invalid values".to_string());
        }

        let key = format!("{}:{}", req.node, req.segment);
        let entry = CoordinateEntry {
            node: req.node,
            segment: req.segment,
            coord: req.coord,
        };

        if let Some(ref raft) = self.raft_node {
            let entry_json =
                serde_json::to_string(&entry).map_err(|e| format!("serialize error: {}", e))?;
            match raft
                .write(ConsulRaftRequest::CoordinateBatchUpdate {
                    key: key.clone(),
                    entry_json,
                })
                .await
            {
                Ok(r) if r.success => {
                    // Apply locally for read path (Raft apply also does this on all nodes)
                    self.coordinates.insert(key, entry);
                }
                Ok(r) => return Err(r.message.unwrap_or_else(|| "Raft write rejected".into())),
                Err(e) => return Err(format!("Raft write error: {}", e)),
            }
        } else {
            self.coordinates.insert(key.clone(), entry.clone());
            self.persist_to_rocks(&key, &entry);
        }
        Ok(())
    }

    /// Persist a coordinate entry to RocksDB
    fn persist_to_rocks(&self, key: &str, entry: &CoordinateEntry) {
        if let Some(ref db) = self.rocks_db
            && let Some(cf) = db.cf_handle(CF_CONSUL_COORDINATES)
        {
            match serde_json::to_vec(entry) {
                Ok(bytes) => {
                    if let Err(e) = db.put_cf(cf, key.as_bytes(), &bytes) {
                        error!("Failed to persist coordinate '{}': {}", key, e);
                    }
                }
                Err(e) => {
                    error!("Failed to serialize coordinate '{}': {}", key, e);
                }
            }
        }
    }

    /// Delete a coordinate entry from RocksDB
    #[allow(dead_code)]
    fn delete_from_rocks(&self, key: &str) {
        if let Some(ref db) = self.rocks_db
            && let Some(cf) = db.cf_handle(CF_CONSUL_COORDINATES)
            && let Err(e) = db.delete_cf(cf, key.as_bytes())
        {
            error!("Failed to delete coordinate '{}': {}", key, e);
        }
    }
}

impl Default for ConsulCoordinateService {
    fn default() -> Self {
        Self::new()
    }
}

// ============================================================================
// Service (Persistent) - uses ClusterManager for real cluster info
// ============================================================================

/// Persistent coordinate service backed by cluster member data
pub struct ConsulCoordinateServicePersistent {
    /// Node coordinates stored in memory (coordinates are ephemeral)
    coordinates: Arc<DashMap<String, CoordinateEntry>>,
    /// Datacenter name
    datacenter: String,
    /// Optional RocksDB persistence
    rocks_db: Option<Arc<DB>>,
}

impl ConsulCoordinateServicePersistent {
    /// The `new` associated function.
    pub fn new(datacenter: &str) -> Self {
        Self {
            coordinates: Arc::new(DashMap::new()),
            datacenter: datacenter.to_string(),
            rocks_db: None,
        }
    }

    /// The `with_rocks` associated function.
    pub fn with_rocks(db: Arc<DB>, datacenter: String) -> Self {
        let coordinates = Arc::new(DashMap::new());

        // Load from RocksDB
        if let Some(cf) = db.cf_handle(CF_CONSUL_COORDINATES) {
            let iter = db.iterator_cf(cf, rocksdb::IteratorMode::Start);
            let mut count = 0u64;

            for item in iter.flatten() {
                let (key_bytes, value_bytes) = item;
                if let Ok(_key) = String::from_utf8(key_bytes.to_vec()) {
                    if let Ok(entry) = serde_json::from_slice::<CoordinateEntry>(&value_bytes) {
                        let map_key = format!("{}:{}", entry.node, entry.segment);
                        coordinates.insert(map_key, entry);
                        count += 1;
                    } else {
                        warn!(
                            "Failed to deserialize persistent coordinate entry: {}",
                            String::from_utf8_lossy(&key_bytes)
                        );
                    }
                }
            }
            info!(
                "Loaded {} persistent coordinate entries from RocksDB",
                count
            );
        }

        Self {
            coordinates,
            datacenter,
            rocks_db: Some(db),
        }
    }

    /// The `get_datacenters` method.
    pub fn get_datacenters(&self) -> Vec<DatacenterMap> {
        let coordinates: Vec<CoordinateEntry> =
            self.coordinates.iter().map(|r| r.value().clone()).collect();

        vec![DatacenterMap {
            datacenter: self.datacenter.clone(),
            area_id: "WAN".to_string(),
            coordinates,
        }]
    }

    /// The `get_nodes` method.
    pub fn get_nodes(&self, segment: Option<&str>) -> Vec<CoordinateEntry> {
        let mut entries: Vec<CoordinateEntry> = self
            .coordinates
            .iter()
            .filter(|r| segment.map(|s| r.value().segment == s).unwrap_or(true))
            .map(|r| r.value().clone())
            .collect();
        entries.sort_by(|a, b| a.node.cmp(&b.node));
        entries
    }

    /// The `get_node` method.
    pub fn get_node(&self, node: &str) -> Option<Vec<CoordinateEntry>> {
        let entries: Vec<CoordinateEntry> = self
            .coordinates
            .iter()
            .filter(|r| r.value().node == node)
            .map(|r| r.value().clone())
            .collect();

        if entries.is_empty() {
            None
        } else {
            Some(entries)
        }
    }

    /// Estimate the RTT (in seconds) between two nodes using their Vivaldi
    /// network coordinates.
    ///
    /// Returns `None` if either node has no coordinate stored.
    pub fn estimate_rtt(&self, from_node: &str, to_node: &str) -> Option<f64> {
        if from_node == to_node {
            return Some(0.0);
        }
        let from_entries = self.get_node(from_node)?;
        let to_entries = self.get_node(to_node)?;
        let from_coord = from_entries.first()?.coord.to_vivaldi();
        let to_coord = to_entries.first()?.coord.to_vivaldi();
        Some(from_coord.distance_to(&to_coord))
    }

    /// The `update_coordinate` method.
    pub fn update_coordinate(&self, req: CoordinateUpdateRequest) -> Result<(), String> {
        if req.coord.vec.len() != 8 {
            return Err("Coordinate must have exactly 8 dimensions".to_string());
        }

        for v in &req.coord.vec {
            if v.is_nan() || v.is_infinite() {
                return Err("Coordinate contains invalid values".to_string());
            }
        }
        if req.coord.error.is_nan()
            || req.coord.error.is_infinite()
            || req.coord.adjustment.is_nan()
            || req.coord.adjustment.is_infinite()
            || req.coord.height.is_nan()
            || req.coord.height.is_infinite()
        {
            return Err("Coordinate contains invalid values".to_string());
        }

        let key = format!("{}:{}", req.node, req.segment);
        let entry = CoordinateEntry {
            node: req.node,
            segment: req.segment,
            coord: req.coord,
        };
        self.coordinates.insert(key.clone(), entry.clone());
        self.persist_to_rocks(&key, &entry);
        Ok(())
    }

    /// Persist a coordinate entry to RocksDB
    fn persist_to_rocks(&self, key: &str, entry: &CoordinateEntry) {
        if let Some(ref db) = self.rocks_db
            && let Some(cf) = db.cf_handle(CF_CONSUL_COORDINATES)
        {
            match serde_json::to_vec(entry) {
                Ok(bytes) => {
                    if let Err(e) = db.put_cf(cf, key.as_bytes(), &bytes) {
                        error!("Failed to persist persistent coordinate '{}': {}", key, e);
                    }
                }
                Err(e) => {
                    error!("Failed to serialize persistent coordinate '{}': {}", key, e);
                }
            }
        }
    }

    /// Delete a coordinate entry from RocksDB
    #[allow(dead_code)]
    fn delete_from_rocks(&self, key: &str) {
        if let Some(ref db) = self.rocks_db
            && let Some(cf) = db.cf_handle(CF_CONSUL_COORDINATES)
            && let Err(e) = db.delete_cf(cf, key.as_bytes())
        {
            error!("Failed to delete persistent coordinate '{}': {}", key, e);
        }
    }
}

// ============================================================================
// HTTP Handlers (In-Memory)
// ============================================================================

/// GET /v1/coordinate/datacenters - List WAN coordinates
pub async fn get_coordinate_datacenters(
    coord_service: web::Data<ConsulCoordinateService>,
    peering_service: web::Data<crate::peering::ConsulPeeringService>,
    index_provider: web::Data<ConsulIndexProvider>,
) -> HttpResponse {
    let mut dc_maps = coord_service.get_datacenters();

    // Add coordinate maps for datacenters known through peering
    for peering in peering_service.list_peerings() {
        let remote_dc = &peering.remote.datacenter;
        if !remote_dc.is_empty() && !dc_maps.iter().any(|m| m.datacenter == *remote_dc) {
            dc_maps.push(DatacenterMap {
                datacenter: remote_dc.clone(),
                area_id: "WAN".to_string(),
                coordinates: Vec::new(),
            });
        }
    }

    let meta = ConsulResponseMeta::new(index_provider.current_index(ConsulTable::Coordinates));
    consul_ok(&meta).json(dc_maps)
}

/// GET /v1/coordinate/nodes - List LAN coordinates for nodes
pub async fn get_coordinate_nodes(
    req: HttpRequest,
    acl_service: web::Data<AclService>,
    coord_service: web::Data<ConsulCoordinateService>,
    query: web::Query<CoordinateQueryParams>,
    index_provider: web::Data<ConsulIndexProvider>,
) -> HttpResponse {
    let authz = acl_service
        .authorize_request(&req, ResourceType::Node, "", false)
        .await;
    if !authz.allowed {
        return HttpResponse::Forbidden().consul_error(ConsulError::new(authz.reason));
    }

    let entries = coord_service.get_nodes(query.segment.as_deref());
    let meta = ConsulResponseMeta::new(index_provider.current_index(ConsulTable::Coordinates));
    consul_ok(&meta).json(entries)
}

/// GET /v1/coordinate/node/{node} - Read a node's coordinates
pub async fn get_coordinate_node(
    req: HttpRequest,
    acl_service: web::Data<AclService>,
    coord_service: web::Data<ConsulCoordinateService>,
    path: web::Path<String>,
    _query: web::Query<CoordinateQueryParams>,
    index_provider: web::Data<ConsulIndexProvider>,
) -> HttpResponse {
    let authz = acl_service
        .authorize_request(&req, ResourceType::Node, "", false)
        .await;
    if !authz.allowed {
        return HttpResponse::Forbidden().consul_error(ConsulError::new(authz.reason));
    }

    let node = path.into_inner();
    match coord_service.get_node(&node) {
        Some(entries) => {
            let meta =
                ConsulResponseMeta::new(index_provider.current_index(ConsulTable::Coordinates));
            consul_ok(&meta).json(entries)
        }
        None => HttpResponse::NotFound()
            .consul_error(ConsulError::new(format!("Node '{}' not found", node))),
    }
}

/// PUT /v1/coordinate/update - Update node coordinates
pub async fn update_coordinate(
    req: HttpRequest,
    acl_service: web::Data<AclService>,
    coord_service: web::Data<ConsulCoordinateService>,
    body: web::Json<CoordinateUpdateRequest>,
) -> HttpResponse {
    let authz = acl_service
        .authorize_request(&req, ResourceType::Node, "", true)
        .await;
    if !authz.allowed {
        return HttpResponse::Forbidden().consul_error(ConsulError::new(authz.reason));
    }

    match coord_service.update_coordinate(body.into_inner()).await {
        Ok(()) => HttpResponse::Ok().finish(),
        Err(e) => HttpResponse::BadRequest().consul_error(ConsulError::new(e)),
    }
}

// ============================================================================
// HTTP Handlers (Persistent)
// ============================================================================

/// GET /v1/coordinate/datacenters (persistent)
pub async fn get_coordinate_datacenters_persistent(
    coord_service: web::Data<ConsulCoordinateServicePersistent>,
    peering_service: web::Data<crate::peering::ConsulPeeringService>,
    index_provider: web::Data<ConsulIndexProvider>,
) -> HttpResponse {
    let mut dc_maps = coord_service.get_datacenters();

    // Add coordinate maps for datacenters known through peering
    for peering in peering_service.list_peerings() {
        let remote_dc = &peering.remote.datacenter;
        if !remote_dc.is_empty() && !dc_maps.iter().any(|m| m.datacenter == *remote_dc) {
            dc_maps.push(DatacenterMap {
                datacenter: remote_dc.clone(),
                area_id: "WAN".to_string(),
                coordinates: Vec::new(),
            });
        }
    }

    let meta = ConsulResponseMeta::new(index_provider.current_index(ConsulTable::Coordinates));
    consul_ok(&meta).json(dc_maps)
}

/// GET /v1/coordinate/nodes (persistent)
pub async fn get_coordinate_nodes_persistent(
    req: HttpRequest,
    acl_service: web::Data<AclService>,
    coord_service: web::Data<ConsulCoordinateServicePersistent>,
    query: web::Query<CoordinateQueryParams>,
    index_provider: web::Data<ConsulIndexProvider>,
) -> HttpResponse {
    let authz = acl_service
        .authorize_request(&req, ResourceType::Node, "", false)
        .await;
    if !authz.allowed {
        return HttpResponse::Forbidden().consul_error(ConsulError::new(authz.reason));
    }

    let entries = coord_service.get_nodes(query.segment.as_deref());
    let meta = ConsulResponseMeta::new(index_provider.current_index(ConsulTable::Coordinates));
    consul_ok(&meta).json(entries)
}

/// GET /v1/coordinate/node/{node} (persistent)
pub async fn get_coordinate_node_persistent(
    req: HttpRequest,
    acl_service: web::Data<AclService>,
    coord_service: web::Data<ConsulCoordinateServicePersistent>,
    path: web::Path<String>,
    _query: web::Query<CoordinateQueryParams>,
    index_provider: web::Data<ConsulIndexProvider>,
) -> HttpResponse {
    let authz = acl_service
        .authorize_request(&req, ResourceType::Node, "", false)
        .await;
    if !authz.allowed {
        return HttpResponse::Forbidden().consul_error(ConsulError::new(authz.reason));
    }

    let node = path.into_inner();
    match coord_service.get_node(&node) {
        Some(entries) => {
            let meta =
                ConsulResponseMeta::new(index_provider.current_index(ConsulTable::Coordinates));
            consul_ok(&meta).json(entries)
        }
        None => HttpResponse::NotFound()
            .consul_error(ConsulError::new(format!("Node '{}' not found", node))),
    }
}

/// PUT /v1/coordinate/update (persistent)
pub async fn update_coordinate_persistent(
    req: HttpRequest,
    acl_service: web::Data<AclService>,
    coord_service: web::Data<ConsulCoordinateServicePersistent>,
    body: web::Json<CoordinateUpdateRequest>,
) -> HttpResponse {
    let authz = acl_service
        .authorize_request(&req, ResourceType::Node, "", true)
        .await;
    if !authz.allowed {
        return HttpResponse::Forbidden().consul_error(ConsulError::new(authz.reason));
    }

    match coord_service.update_coordinate(body.into_inner()) {
        Ok(()) => HttpResponse::Ok().finish(),
        Err(e) => HttpResponse::BadRequest().consul_error(ConsulError::new(e)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_default_coordinate() {
        let coord = Coordinate::default();
        assert_eq!(coord.vec.len(), 8);
        assert_eq!(coord.error, 1.5);
        assert_eq!(coord.adjustment, 0.0);
    }

    #[test]
    fn test_coordinate_service_new() {
        let service = ConsulCoordinateService::new();
        let nodes = service.get_nodes(None);
        assert_eq!(nodes.len(), 1);
        assert_eq!(nodes[0].coord.vec.len(), 8);
    }

    #[test]
    fn test_get_datacenters() {
        let service = ConsulCoordinateService::new();
        let dcs = service.get_datacenters();
        assert_eq!(dcs.len(), 1);
        assert_eq!(dcs[0].datacenter, "dc1");
        assert_eq!(dcs[0].area_id, "WAN");
    }

    #[tokio::test]
    async fn test_update_coordinate() {
        let service = ConsulCoordinateService::new();
        let result = service
            .update_coordinate(CoordinateUpdateRequest {
                node: "test-node".to_string(),
                segment: String::new(),
                coord: Coordinate {
                    adjustment: 0.1,
                    error: 0.5,
                    height: 0.001,
                    vec: vec![1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0],
                },
            })
            .await;
        assert!(result.is_ok());

        let entries = service.get_node("test-node");
        assert!(entries.is_some());
        assert_eq!(entries.unwrap()[0].coord.vec[0], 1.0);
    }

    #[tokio::test]
    async fn test_invalid_coordinate_dimensions() {
        let service = ConsulCoordinateService::new();
        let result = service
            .update_coordinate(CoordinateUpdateRequest {
                node: "test-node".to_string(),
                segment: String::new(),
                coord: Coordinate {
                    adjustment: 0.0,
                    error: 1.0,
                    height: 0.0,
                    vec: vec![1.0, 2.0], // Wrong dimensions
                },
            })
            .await;
        assert!(result.is_err());
        assert_eq!(
            result.unwrap_err(),
            "Coordinate must have exactly 8 dimensions"
        );
    }

    #[tokio::test]
    async fn test_invalid_coordinate_nan() {
        let service = ConsulCoordinateService::new();
        let result = service
            .update_coordinate(CoordinateUpdateRequest {
                node: "test-node".to_string(),
                segment: String::new(),
                coord: Coordinate {
                    adjustment: 0.0,
                    error: f64::NAN,
                    height: 0.0,
                    vec: vec![0.0; 8],
                },
            })
            .await;
        assert!(result.is_err());
        assert_eq!(result.unwrap_err(), "Coordinate contains invalid values");
    }

    #[test]
    fn test_get_node_not_found() {
        let service = ConsulCoordinateService::new();
        assert!(service.get_node("nonexistent").is_none());
    }

    #[tokio::test]
    async fn test_node_segment_filter() {
        let service = ConsulCoordinateService::new();
        service
            .update_coordinate(CoordinateUpdateRequest {
                node: "node-a".to_string(),
                segment: "alpha".to_string(),
                coord: Coordinate::default(),
            })
            .await
            .unwrap();
        service
            .update_coordinate(CoordinateUpdateRequest {
                node: "node-b".to_string(),
                segment: "beta".to_string(),
                coord: Coordinate::default(),
            })
            .await
            .unwrap();

        let alpha = service.get_nodes(Some("alpha"));
        assert_eq!(alpha.len(), 1);
        assert_eq!(alpha[0].node, "node-a");

        let all = service.get_nodes(None);
        assert!(all.len() >= 3); // self + node-a + node-b
    }

    #[tokio::test]
    async fn test_update_coordinate_replaces_existing() {
        let service = ConsulCoordinateService::new();

        service
            .update_coordinate(CoordinateUpdateRequest {
                node: "node-x".to_string(),
                segment: String::new(),
                coord: Coordinate {
                    adjustment: 0.1,
                    error: 0.5,
                    height: 0.001,
                    vec: vec![1.0; 8],
                },
            })
            .await
            .unwrap();

        // Update same node
        service
            .update_coordinate(CoordinateUpdateRequest {
                node: "node-x".to_string(),
                segment: String::new(),
                coord: Coordinate {
                    adjustment: 0.2,
                    error: 0.3,
                    height: 0.002,
                    vec: vec![2.0; 8],
                },
            })
            .await
            .unwrap();

        let entries = service.get_node("node-x").unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].coord.vec[0], 2.0);
        assert_eq!(entries[0].coord.adjustment, 0.2);
    }

    #[tokio::test]
    async fn test_invalid_coordinate_infinity() {
        let service = ConsulCoordinateService::new();
        let result = service
            .update_coordinate(CoordinateUpdateRequest {
                node: "bad-node".to_string(),
                segment: String::new(),
                coord: Coordinate {
                    adjustment: f64::INFINITY,
                    error: 1.0,
                    height: 0.0,
                    vec: vec![0.0; 8],
                },
            })
            .await;
        assert!(result.is_err());
        assert_eq!(result.unwrap_err(), "Coordinate contains invalid values");
    }

    #[tokio::test]
    async fn test_invalid_coordinate_vec_infinity() {
        let service = ConsulCoordinateService::new();
        let result = service
            .update_coordinate(CoordinateUpdateRequest {
                node: "inf-vec".to_string(),
                segment: String::new(),
                coord: Coordinate {
                    adjustment: 0.0,
                    error: 1.0,
                    height: 0.0,
                    vec: vec![0.0, 0.0, f64::INFINITY, 0.0, 0.0, 0.0, 0.0, 0.0],
                },
            })
            .await;
        assert!(result.is_err());
        assert_eq!(result.unwrap_err(), "Coordinate contains invalid values");
    }

    #[tokio::test]
    async fn test_get_nodes_sorted() {
        let service = ConsulCoordinateService::new();

        service
            .update_coordinate(CoordinateUpdateRequest {
                node: "zzz-node".to_string(),
                segment: String::new(),
                coord: Coordinate::default(),
            })
            .await
            .unwrap();
        service
            .update_coordinate(CoordinateUpdateRequest {
                node: "aaa-node".to_string(),
                segment: String::new(),
                coord: Coordinate::default(),
            })
            .await
            .unwrap();

        let nodes = service.get_nodes(None);
        // Should be sorted by node name
        for i in 1..nodes.len() {
            assert!(nodes[i].node >= nodes[i - 1].node);
        }
    }

    #[test]
    fn test_persistent_service_basic() {
        let persistent = ConsulCoordinateServicePersistent::new("dc1");
        assert!(persistent.get_nodes(None).is_empty());

        persistent
            .update_coordinate(CoordinateUpdateRequest {
                node: "persistent-node".to_string(),
                segment: String::new(),
                coord: Coordinate::default(),
            })
            .unwrap();

        let nodes = persistent.get_nodes(None);
        assert_eq!(nodes.len(), 1);
        assert_eq!(nodes[0].node, "persistent-node");

        let dcs = persistent.get_datacenters();
        assert_eq!(dcs.len(), 1);
        assert_eq!(dcs[0].datacenter, "dc1");
    }

    #[tokio::test]
    async fn test_node_multiple_segments() {
        let service = ConsulCoordinateService::new();

        service
            .update_coordinate(CoordinateUpdateRequest {
                node: "multi-seg".to_string(),
                segment: "lan".to_string(),
                coord: Coordinate::default(),
            })
            .await
            .unwrap();
        service
            .update_coordinate(CoordinateUpdateRequest {
                node: "multi-seg".to_string(),
                segment: "wan".to_string(),
                coord: Coordinate::default(),
            })
            .await
            .unwrap();

        let entries = service.get_node("multi-seg").unwrap();
        assert_eq!(entries.len(), 2);

        // Verify both segments are present
        let segments: Vec<&str> = entries.iter().map(|e| e.segment.as_str()).collect();
        assert!(segments.contains(&"lan"));
        assert!(segments.contains(&"wan"));

        // Verify node name on all entries
        for entry in &entries {
            assert_eq!(entry.node, "multi-seg");
        }
    }

    #[tokio::test]
    async fn test_estimate_rtt_between_nodes() {
        let service = ConsulCoordinateService::new();

        // Update two nodes with coordinates far apart
        service
            .update_coordinate(CoordinateUpdateRequest {
                node: "node-a".to_string(),
                segment: String::new(),
                coord: Coordinate {
                    adjustment: 0.0,
                    error: 0.5,
                    height: 0.001,
                    vec: vec![0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0],
                },
            })
            .await
            .unwrap();
        service
            .update_coordinate(CoordinateUpdateRequest {
                node: "node-b".to_string(),
                segment: String::new(),
                coord: Coordinate {
                    adjustment: 0.0,
                    error: 0.5,
                    height: 0.001,
                    vec: vec![10.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0],
                },
            })
            .await
            .unwrap();

        // Same node → RTT should be 0
        let rtt_same = service.estimate_rtt("node-a", "node-a");
        assert_eq!(rtt_same, Some(0.0));

        // Different nodes → RTT should be positive
        let rtt = service.estimate_rtt("node-a", "node-b");
        assert!(rtt.is_some());
        assert!(rtt.unwrap() > 0.0);

        // RTT should be symmetric
        let rtt_rev = service.estimate_rtt("node-b", "node-a");
        assert!((rtt.unwrap() - rtt_rev.unwrap()).abs() < 1e-9);

        // Non-existent node → None
        assert!(service.estimate_rtt("node-a", "nonexistent").is_none());
        assert!(service.estimate_rtt("nonexistent", "node-a").is_none());
    }
}
