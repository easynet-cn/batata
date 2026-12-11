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
}
