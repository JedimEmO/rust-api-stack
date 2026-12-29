//! Connections and topics limited to one tenant.
//!
//! A server keeps the connections of every tenant in one [`ConnectionManager`]. In a service with
//! `tenancy: required`, the generated code hands its handlers a [`TenantConnectionManager`]
//! instead, so that code written against the trait cannot reach another tenant.

use crate::{
    BidirectionalError, BidirectionalMessage, ConnectionId, ConnectionInfo, ConnectionManager,
    Result,
};
use async_trait::async_trait;
use ras_auth_core::{AuthenticatedUser, TenantId};
use ras_jsonrpc_types::JsonRpcResponse;
use tokio::sync::oneshot::Sender;

const TOPIC_PREFIX: &str = "tenant:";

/// The name under which the server keeps `topic` for one tenant, or for the sessions without one.
///
/// The length of the ID is part of the name, so no tenant ID or topic can be chosen that gives the
/// name of another tenant's topic.
pub fn tenant_topic(tenant: Option<&TenantId>, topic: &str) -> String {
    let id = tenant.map_or("", TenantId::as_str);
    format!("{TOPIC_PREFIX}{}:{id}:{topic}", id.len())
}

/// The topic that a name from [`tenant_topic`] stands for, when it belongs to `tenant`.
pub fn topic_in_tenant<'a>(name: &'a str, tenant: Option<&TenantId>) -> Option<&'a str> {
    let (id, topic) = split_topic(name)?;
    (id == tenant.map_or("", TenantId::as_str)).then_some(topic)
}

/// The topic as the client named it, whether or not `name` came from [`tenant_topic`].
pub fn client_topic(name: &str) -> &str {
    split_topic(name).map_or(name, |(_, topic)| topic)
}

fn split_topic(name: &str) -> Option<(&str, &str)> {
    let (length, rest) = name.strip_prefix(TOPIC_PREFIX)?.split_once(':')?;
    let (id, rest) = rest.split_at_checked(length.parse().ok()?)?;
    Some((id, rest.strip_prefix(':')?))
}

/// The connections of one tenant, as a [`ConnectionManager`].
///
/// Connections of other tenants do not exist here: a lookup does not find them, a broadcast does
/// not reach them, and sending to one fails with [`BidirectionalError::ConnectionNotFound`].
/// Topics are kept apart as well, so `room:1` of one tenant is not `room:1` of another.
///
/// Without a tenant, it holds the connections whose session has none.
///
/// Build one around the server's manager to send from outside a handler, such as from a
/// background job. A broadcast on the server's own manager reaches no topic of a service with
/// `tenancy: required`.
#[derive(Clone, Copy)]
pub struct TenantConnectionManager<'a> {
    connections: &'a dyn ConnectionManager,
    tenant: Option<&'a TenantId>,
}

impl<'a> TenantConnectionManager<'a> {
    /// The connections in `connections` that belong to `tenant`.
    pub fn new(connections: &'a dyn ConnectionManager, tenant: Option<&'a TenantId>) -> Self {
        Self {
            connections,
            tenant,
        }
    }

    fn owns(&self, user: Option<&AuthenticatedUser>) -> bool {
        user.and_then(|user| user.tenant.as_ref()) == self.tenant
    }

    /// The connection as this tenant sees it, or `None` when it belongs to another.
    fn view(&self, mut info: ConnectionInfo) -> Option<ConnectionInfo> {
        if !self.owns(info.user.as_deref()) {
            return None;
        }
        info.subscriptions = info
            .subscriptions
            .iter()
            .filter_map(|name| topic_in_tenant(name, self.tenant))
            .map(str::to_string)
            .collect();
        Some(info)
    }

    async fn require(&self, id: ConnectionId) -> Result<ConnectionInfo> {
        self.get_connection(id)
            .await?
            .ok_or(BidirectionalError::ConnectionNotFound(id))
    }

    async fn send_where(
        &self,
        message: BidirectionalMessage,
        matches: impl Fn(&ConnectionInfo) -> bool + Send,
    ) -> Result<usize> {
        let mut sent = 0;
        for info in self.get_all_connections().await? {
            if !matches(&info) {
                continue;
            }
            match self
                .connections
                .send_to_connection(info.id, message.clone())
                .await
            {
                Ok(()) => sent += 1,
                Err(error) => {
                    tracing::warn!(connection = %info.id, %error, "failed to broadcast to connection");
                }
            }
        }
        Ok(sent)
    }

    fn refuse_other_tenant(&self, user: Option<&AuthenticatedUser>) -> Result<()> {
        if self.owns(user) {
            return Ok(());
        }
        Err(BidirectionalError::PermissionDenied(
            "the user belongs to another tenant".to_string(),
        ))
    }
}

#[async_trait]
impl ConnectionManager for TenantConnectionManager<'_> {
    async fn add_connection(&self, info: ConnectionInfo) -> Result<()> {
        self.refuse_other_tenant(info.user.as_deref())?;
        self.connections.add_connection(info).await
    }

    async fn add_connection_with_sender(
        &self,
        info: ConnectionInfo,
        sender: Box<dyn std::any::Any + Send + Sync>,
    ) -> Result<()> {
        self.refuse_other_tenant(info.user.as_deref())?;
        self.connections
            .add_connection_with_sender(info, sender)
            .await
    }

    async fn remove_connection(&self, id: ConnectionId) -> Result<()> {
        self.require(id).await?;
        self.connections.remove_connection(id).await
    }

    async fn get_connection(&self, id: ConnectionId) -> Result<Option<ConnectionInfo>> {
        let info = self.connections.get_connection(id).await?;
        Ok(info.and_then(|info| self.view(info)))
    }

    async fn get_all_connections(&self) -> Result<Vec<ConnectionInfo>> {
        let all = self.connections.get_all_connections().await?;
        Ok(all.into_iter().filter_map(|info| self.view(info)).collect())
    }

    async fn total_subscription_count(&self) -> Result<usize> {
        let connections = self.get_all_connections().await?;
        Ok(connections
            .iter()
            .map(|info| info.subscriptions.len())
            .sum())
    }

    async fn get_subscribed_connections(&self, topic: &str) -> Result<Vec<ConnectionInfo>> {
        let name = tenant_topic(self.tenant, topic);
        let subscribed = self.connections.get_subscribed_connections(&name).await?;
        Ok(subscribed
            .into_iter()
            .filter_map(|info| self.view(info))
            .collect())
    }

    async fn set_connection_user(&self, id: ConnectionId, user: AuthenticatedUser) -> Result<()> {
        self.refuse_other_tenant(Some(&user))?;
        self.require(id).await?;
        self.connections.set_connection_user(id, user).await
    }

    async fn clear_connection_user(&self, id: ConnectionId) -> Result<()> {
        self.require(id).await?;
        self.connections.clear_connection_user(id).await
    }

    async fn add_subscription(&self, id: ConnectionId, topic: String) -> Result<()> {
        self.require(id).await?;
        self.connections
            .add_subscription(id, tenant_topic(self.tenant, &topic))
            .await
    }

    async fn remove_subscription(&self, id: ConnectionId, topic: &str) -> Result<()> {
        self.require(id).await?;
        self.connections
            .remove_subscription(id, &tenant_topic(self.tenant, topic))
            .await
    }

    async fn get_subscriptions(&self, id: ConnectionId) -> Result<Vec<String>> {
        Ok(self.require(id).await?.subscriptions.into_iter().collect())
    }

    async fn send_to_connection(
        &self,
        id: ConnectionId,
        message: BidirectionalMessage,
    ) -> Result<()> {
        self.require(id).await?;
        self.connections.send_to_connection(id, message).await
    }

    async fn broadcast_to_topic(
        &self,
        topic: &str,
        message: BidirectionalMessage,
    ) -> Result<usize> {
        self.connections
            .broadcast_to_topic(&tenant_topic(self.tenant, topic), message)
            .await
    }

    async fn broadcast_to_authenticated(&self, message: BidirectionalMessage) -> Result<usize> {
        self.send_where(message, ConnectionInfo::is_authenticated)
            .await
    }

    async fn broadcast_to_permission(
        &self,
        permission: &str,
        message: BidirectionalMessage,
    ) -> Result<usize> {
        self.send_where(message, |info| info.has_permission(permission))
            .await
    }

    async fn register_pending_request(
        &self,
        connection_id: ConnectionId,
        request_id: serde_json::Value,
        response_sender: Sender<JsonRpcResponse>,
    ) -> Result<()> {
        self.require(connection_id).await?;
        self.connections
            .register_pending_request(connection_id, request_id, response_sender)
            .await
    }

    async fn remove_pending_request(
        &self,
        connection_id: ConnectionId,
        request_id: &serde_json::Value,
    ) -> Result<Option<Sender<JsonRpcResponse>>> {
        self.require(connection_id).await?;
        self.connections
            .remove_pending_request(connection_id, request_id)
            .await
    }

    async fn handle_pending_response(
        &self,
        connection_id: ConnectionId,
        response: JsonRpcResponse,
    ) -> Result<bool> {
        self.require(connection_id).await?;
        self.connections
            .handle_pending_response(connection_id, response)
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tenant(id: &str) -> TenantId {
        TenantId::new(id).unwrap()
    }

    #[test]
    fn a_topic_name_belongs_to_exactly_one_tenant() {
        // Pairs that a plain `<tenant>:<topic>` name would confuse.
        let topics = [
            ("a", "b:c"),
            ("a:b", "c"),
            ("a", "1:b:c"),
            ("tenant:1:a", "x"),
            ("å", "x"),
        ];
        for (owner, topic) in topics {
            let owner = tenant(owner);
            let name = tenant_topic(Some(&owner), topic);
            assert_eq!(topic_in_tenant(&name, Some(&owner)), Some(topic));
            assert_eq!(topic_in_tenant(&name, None), None);
            assert_eq!(client_topic(&name), topic);
            for (other, _) in topics.iter().filter(|(id, _)| *id != owner.as_str()) {
                assert_eq!(topic_in_tenant(&name, Some(&tenant(other))), None);
            }
        }
        let names: std::collections::HashSet<_> = topics
            .iter()
            .map(|(id, topic)| tenant_topic(Some(&tenant(id)), topic))
            .collect();
        assert_eq!(names.len(), topics.len());
    }

    #[test]
    fn a_client_cannot_name_the_topic_of_another_tenant() {
        let (acme, globex) = (tenant("acme"), tenant("globex"));
        let target = tenant_topic(Some(&globex), "room:1");
        let sent_by_acme = tenant_topic(Some(&acme), &target);
        assert_ne!(sent_by_acme, target);
        assert_eq!(topic_in_tenant(&sent_by_acme, Some(&globex)), None);
    }

    #[test]
    fn a_malformed_name_belongs_to_no_tenant() {
        let acme = tenant("acme");
        for name in [
            "",
            "room:1",
            "tenant:",
            "tenant:4:acme",
            "tenant:4:acmeroom",
            "tenant:-4:acme:x",
            "tenant:99:acme:x",
            "tenant:1:å:x",
            "tenant:18446744073709551616:acme:x",
        ] {
            assert_eq!(topic_in_tenant(name, Some(&acme)), None, "{name}");
            assert_eq!(topic_in_tenant(name, None), None, "{name}");
        }
    }
}
