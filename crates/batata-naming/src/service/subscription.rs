//! Subscriber, publisher, and connection instance tracking

use std::collections::HashSet;
use std::fmt::Write as _;

use super::{NamingService, build_service_key};

/// Build the single-allocation key for `(service_key, instance_key)` tracking.
///
/// A length prefix avoids ambiguity when either component contains the `:` or
/// `@` separators already used by the service/instance keys. Removing a
/// tracked instance needs only one allocation instead of the two owned
/// `String`s a `(String, String)` tuple lookup would require.
fn connection_instance_key(service_key: &str, instance_key: &str) -> Box<str> {
    let mut key = String::with_capacity(
        service_key.len() + instance_key.len() + service_key.len().to_string().len() + 1,
    );
    write!(&mut key, "{}:", service_key.len()).expect("writing to String cannot fail");
    key.push_str(service_key);
    key.push_str(instance_key);
    key.into_boxed_str()
}

/// Split a key produced by [`connection_instance_key`] without allocating.
fn split_connection_instance_key(key: &str) -> (&str, &str) {
    let (length, rest) = key
        .split_once(':')
        .expect("malformed connection instance key");
    let length: usize = length
        .parse()
        .expect("malformed connection instance key length");
    let (service_key, instance_key) = rest.split_at(length);
    (service_key, instance_key)
}

impl NamingService {
    /// Subscribe to a service
    pub fn subscribe(
        &self,
        connection_id: &str,
        namespace: &str,
        group_name: &str,
        service_name: &str,
    ) {
        let service_key = build_service_key(namespace, group_name, service_name);

        self.subscribers
            .entry(connection_id.to_string())
            .or_default()
            .insert(service_key.clone());

        // Maintain reverse index: service_key -> connection_ids
        self.subscriber_index
            .entry(service_key)
            .or_default()
            .insert(connection_id.to_string());
    }

    /// Unsubscribe from a service
    pub fn unsubscribe(
        &self,
        connection_id: &str,
        namespace: &str,
        group_name: &str,
        service_name: &str,
    ) {
        let service_key = build_service_key(namespace, group_name, service_name);

        if let Some(mut subs) = self.subscribers.get_mut(connection_id) {
            subs.remove(&service_key);
        }

        // Maintain reverse index
        if let Some(mut connections) = self.subscriber_index.get_mut(&service_key) {
            connections.remove(connection_id);
        }
    }

    /// Get subscribers for a service (O(1) lookup via reverse index)
    pub fn get_subscribers(
        &self,
        namespace: &str,
        group_name: &str,
        service_name: &str,
    ) -> Vec<String> {
        let service_key = build_service_key(namespace, group_name, service_name);

        self.subscriber_index
            .get(&service_key)
            .map(|entry| entry.value().iter().cloned().collect())
            .unwrap_or_default()
    }

    /// Clean up subscriber when connection is closed
    pub fn remove_subscriber(&self, connection_id: &str) {
        // Remove from reverse index for all subscribed services
        if let Some((_, service_keys)) = self.subscribers.remove(connection_id) {
            for service_key in &service_keys {
                if let Some(mut connections) = self.subscriber_index.get_mut(service_key) {
                    connections.remove(connection_id);
                }
            }
        }
        self.fuzzy_watchers.remove(connection_id);
        self.publishers.remove(connection_id);
    }

    // ============== Connection Instance Tracking ==============

    /// Track that a connection registered a specific instance.
    /// Called when an ephemeral instance is registered via gRPC.
    pub fn add_connection_instance(
        &self,
        connection_id: &str,
        service_key: &str,
        instance_key: &str,
    ) {
        // Reject if connection is being deregistered (prevents orphan instances)
        if self.closing_connections.contains_key(connection_id) {
            return;
        }
        self.connection_instances
            .entry(connection_id.to_string())
            .or_default()
            .insert(connection_instance_key(service_key, instance_key));
    }

    /// Untrack a connection's instance.
    /// Called when an ephemeral instance is deregistered via gRPC.
    pub fn remove_connection_instance(
        &self,
        connection_id: &str,
        service_key: &str,
        instance_key: &str,
    ) {
        if let Some(mut instances) = self.connection_instances.get_mut(connection_id) {
            // A single `Box<str>` key borrows as `str`, so HashSet::remove
            // needs no owned tuple and no second component allocation.
            let key = connection_instance_key(service_key, instance_key);
            instances.remove(key.as_ref());
        }
    }

    /// Take (remove and return) every instance key that `connection_id`
    /// previously published for `service_key`.
    ///
    /// Upstream `EphemeralClientOperationServiceImpl#batchRegisterInstance`
    /// replaces only `client.publishers[service]` (via `AbstractClient`),
    /// never other clients' publications or Distro replicas. This helper gives
    /// batata's flat `services` map the same client-scoped replacement scope.
    pub fn take_connection_service_instance_keys(
        &self,
        connection_id: &str,
        service_key: &str,
    ) -> Vec<Box<str>> {
        let Some(mut instances) = self.connection_instances.get_mut(connection_id) else {
            return Vec::new();
        };
        let matched: Vec<Box<str>> = instances
            .iter()
            .filter(|key| split_connection_instance_key(key).0 == service_key)
            .map(|key| key.clone())
            .collect();
        for key in &matched {
            instances.remove(key);
        }
        // Return bare instance keys (ip#port#cluster), not the composite
        // connection-instance keys, so callers can index `services[service_key]`.
        matched
            .into_iter()
            .map(|key| split_connection_instance_key(&key).1.into())
            .collect()
    }

    /// Deregister all instances associated with a connection.
    /// Called when a gRPC connection disconnects to clean up orphan ephemeral instances.
    /// Returns the set of affected service keys (for subscriber notification).
    ///
    /// Uses `closing_connections` set to prevent concurrent `add_connection_instance`
    /// from inserting new instances for a connection being cleaned up.
    pub fn deregister_all_by_connection(&self, connection_id: &str) -> Vec<String> {
        // Mark as closing — prevents concurrent add_connection_instance for this connection
        self.closing_connections
            .insert(connection_id.to_string(), ());

        // Remove connection tracking (releases connection_instances lock)
        let instances_to_remove: Vec<Box<str>> =
            match self.connection_instances.remove(connection_id) {
                Some((_, instances)) => instances.into_iter().collect(),
                None => Vec::new(),
            };

        // Process removals one by one (each get() is a brief shard lock)
        let mut affected_service_keys = HashSet::new();
        for key in instances_to_remove {
            let (service_key, instance_key) = split_connection_instance_key(&key);
            if let Some(service_instances) = self.services.get(service_key)
                && service_instances.remove(instance_key).is_some()
            {
                affected_service_keys.insert(service_key.to_string());
            }
        }

        // Clean up publisher tracking
        self.publishers.remove(connection_id);

        // Unmark closing
        self.closing_connections.remove(connection_id);

        affected_service_keys.into_iter().collect()
    }

    // ============== Publisher Tracking (for V2 Client API) ==============

    /// Track that a connection published a service
    pub fn add_publisher(
        &self,
        connection_id: &str,
        namespace: &str,
        group_name: &str,
        service_name: &str,
    ) {
        let service_key = build_service_key(namespace, group_name, service_name);
        self.publishers
            .entry(connection_id.to_string())
            .or_default()
            .insert(service_key);
    }

    /// Remove publisher tracking for a service
    pub fn remove_publisher(
        &self,
        connection_id: &str,
        namespace: &str,
        group_name: &str,
        service_name: &str,
    ) {
        let service_key = build_service_key(namespace, group_name, service_name);
        if let Some(mut pubs) = self.publishers.get_mut(connection_id) {
            pubs.remove(&service_key);
        }
    }

    /// Get all services published by a connection
    pub fn get_published_services(&self, connection_id: &str) -> Vec<String> {
        self.publishers
            .get(connection_id)
            .map(|pubs| pubs.iter().cloned().collect())
            .unwrap_or_default()
    }

    /// Get all connections that published a specific service
    pub fn get_publishers(
        &self,
        namespace: &str,
        group_name: &str,
        service_name: &str,
    ) -> Vec<String> {
        let service_key = build_service_key(namespace, group_name, service_name);
        self.publishers
            .iter()
            .filter(|entry| entry.value().contains(&service_key))
            .map(|entry| entry.key().clone())
            .collect()
    }

    /// Get all services subscribed by a connection
    pub fn get_subscribed_services(&self, connection_id: &str) -> Vec<String> {
        self.subscribers
            .get(connection_id)
            .map(|subs| subs.iter().cloned().collect())
            .unwrap_or_default()
    }

    /// Get all connection IDs that are publishers
    pub fn get_all_publisher_ids(&self) -> Vec<String> {
        self.publishers.iter().map(|e| e.key().clone()).collect()
    }

    /// Get all connection IDs that are subscribers
    pub fn get_all_subscriber_ids(&self) -> Vec<String> {
        self.subscribers.iter().map(|e| e.key().clone()).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn connection_instance_key_round_trips_delimiter_like_components() {
        let service_key = "public@@DEFAULT:12@@web:8080";
        let instance_key = "10.0.0.1:8080@@ephemeral";
        let key = connection_instance_key(service_key, instance_key);
        assert_eq!(
            split_connection_instance_key(&key),
            (service_key, instance_key)
        );
    }

    #[test]
    fn remove_connection_instance_removes_only_the_exact_pair() {
        let svc = NamingService::new();
        svc.add_connection_instance("conn", "public@@G@@web", "10.0.0.1:8080");
        svc.add_connection_instance("conn", "public@@G@@web", "10.0.0.2:8080");
        svc.add_connection_instance("conn", "public@@G@@api", "10.0.0.1:8080");

        svc.remove_connection_instance("conn", "public@@G@@web", "10.0.0.1:8080");

        let tracked = svc.connection_instances.get("conn").unwrap();
        assert_eq!(tracked.value().len(), 2);
        assert!(
            !tracked
                .value()
                .contains(connection_instance_key("public@@G@@web", "10.0.0.1:8080").as_ref())
        );
        assert!(
            tracked
                .value()
                .contains(connection_instance_key("public@@G@@web", "10.0.0.2:8080").as_ref())
        );
        assert!(
            tracked
                .value()
                .contains(connection_instance_key("public@@G@@api", "10.0.0.1:8080").as_ref())
        );
    }

    #[test]
    fn batch_register_for_connection_preserves_other_clients_and_replicas() {
        use crate::Instance;
        use crate::service::{build_instance_key, build_service_key};

        let svc = NamingService::new();
        let ns = "public";
        let group = "DEFAULT_GROUP";
        let name = "web";
        let service_key = build_service_key(ns, group, name);
        let mk = |ip: &str, port: i32| Instance {
            instance_id: format!("{}#{}#DEFAULT#{}", ip, port, name),
            ip: ip.to_string(),
            port,
            weight: 1.0,
            healthy: true,
            enabled: true,
            ephemeral: true,
            cluster_name: "DEFAULT".to_string(),
            service_name: name.to_string(),
            metadata: std::collections::HashMap::new(),
        };

        // Connection A publishes [10.0.0.1, 10.0.0.2].
        let a1 = mk("10.0.0.1", 8080);
        let a2 = mk("10.0.0.2", 8080);
        assert!(svc.batch_register_instances_for_connection(
            ns,
            group,
            name,
            vec![a1.clone(), a2],
            "conn-a"
        ));
        svc.add_connection_instance("conn-a", &service_key, &build_instance_key(&a1));
        svc.add_connection_instance(
            "conn-a",
            &service_key,
            &build_instance_key(&mk("10.0.0.2", 8080)),
        );

        // Connection B publishes [10.0.0.3].
        let b1 = mk("10.0.0.3", 8080);
        assert!(svc.batch_register_instances_for_connection(
            ns,
            group,
            name,
            vec![b1.clone()],
            "conn-b"
        ));
        svc.add_connection_instance("conn-b", &service_key, &build_instance_key(&b1));

        // A Distro replica from a peer also lives in the same service.
        let mut remote = mk("10.0.0.4", 8080);
        remote.metadata.insert(
            super::super::instance::DISTRO_REMOTE_MARKER.to_string(),
            "true".to_string(),
        );
        svc.merge_remote_instances(ns, group, name, vec![remote.clone()], "10.0.0.9:8848");

        assert_eq!(svc.get_instance_count(ns, group, name), 4);

        // Connection A re-publishes only [10.0.0.5]: upstream replaces only
        // conn-a's publication, so B and the Distro replica must survive.
        let a3 = mk("10.0.0.5", 8080);
        assert!(svc.batch_register_instances_for_connection(
            ns,
            group,
            name,
            vec![a3.clone()],
            "conn-a"
        ));
        svc.add_connection_instance("conn-a", &service_key, &build_instance_key(&a3));

        let endpoints: std::collections::HashSet<String> = svc
            .get_instances_snapshot_raw(ns, group, name, "", false)
            .iter()
            .map(|i| format!("{}:{}", i.ip, i.port))
            .collect();
        assert_eq!(
            endpoints,
            ["10.0.0.3:8080", "10.0.0.4:8080", "10.0.0.5:8080"]
                .into_iter()
                .map(String::from)
                .collect()
        );
    }
}
