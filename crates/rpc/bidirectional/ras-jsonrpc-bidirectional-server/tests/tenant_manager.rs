//! `TenantConnectionManager` over the default manager: nothing done through it reaches another
//! tenant, and the server's own manager does not reach into a tenant by accident.

use ras_auth_core::{AuthenticatedUser, TenantId};
use ras_jsonrpc_bidirectional_server::{
    ChannelMessageSender, DefaultConnectionManager, OutboundMessage, SubscriptionLimits,
};
use ras_jsonrpc_bidirectional_types::{
    BidirectionalError, BidirectionalMessage, ConnectionId, ConnectionInfo, ConnectionManager,
    TenantConnectionManager, tenant::tenant_topic,
};
use ras_jsonrpc_types::JsonRpcResponse;
use serde_json::json;
use tokio::sync::{mpsc, oneshot};

fn tenant(id: &str) -> TenantId {
    TenantId::new(id).unwrap()
}

fn user(user_id: &str, tenant: Option<&TenantId>) -> AuthenticatedUser {
    AuthenticatedUser {
        user_id: user_id.to_string(),
        permissions: ["admin".to_string()].into(),
        tenant: tenant.cloned(),
        metadata: None,
    }
}

struct Peer {
    id: ConnectionId,
    inbox: mpsc::Receiver<OutboundMessage>,
}

impl Peer {
    fn received(&mut self) -> usize {
        let mut count = 0;
        while self.inbox.try_recv().is_ok() {
            count += 1;
        }
        count
    }
}

/// Admins of acme and globex, an admin without a tenant, and an anonymous connection.
struct World {
    server: DefaultConnectionManager,
    acme: TenantId,
    globex: TenantId,
    peers: [Peer; 4],
}

const ACME: usize = 0;
const GLOBEX: usize = 1;
const PLATFORM: usize = 2;
const ANONYMOUS: usize = 3;

impl World {
    async fn new() -> Self {
        let server = DefaultConnectionManager::new();
        let (acme, globex) = (tenant("acme"), tenant("globex"));
        let mut peers = Vec::new();
        for user in [
            Some(user("a", Some(&acme))),
            Some(user("g", Some(&globex))),
            Some(user("p", None)),
            None,
        ] {
            let mut info = ConnectionInfo::new(ConnectionId::new());
            if let Some(user) = user {
                info.set_user(user);
            }
            let (sender, inbox) = mpsc::channel(16);
            let id = info.id;
            server
                .add_connection_with_sender(info, Box::new(ChannelMessageSender::new(id, sender)))
                .await
                .unwrap();
            peers.push(Peer { id, inbox });
        }
        Self {
            server,
            acme,
            globex,
            peers: peers.try_into().ok().unwrap(),
        }
    }

    fn acme(&self) -> TenantConnectionManager<'_> {
        TenantConnectionManager::new(&self.server, Some(&self.acme))
    }

    fn globex(&self) -> TenantConnectionManager<'_> {
        TenantConnectionManager::new(&self.server, Some(&self.globex))
    }

    fn platform(&self) -> TenantConnectionManager<'_> {
        TenantConnectionManager::new(&self.server, None)
    }

    fn id(&self, peer: usize) -> ConnectionId {
        self.peers[peer].id
    }

    fn received(&mut self) -> [usize; 4] {
        [0, 1, 2, 3].map(|peer| self.peers[peer].received())
    }
}

const PING: BidirectionalMessage = BidirectionalMessage::Ping;

#[tokio::test]
async fn a_tenant_sees_only_its_own_connections() {
    let world = World::new().await;
    for (manager, visible) in [
        (world.acme(), vec![ACME]),
        (world.globex(), vec![GLOBEX]),
        (world.platform(), vec![PLATFORM, ANONYMOUS]),
    ] {
        assert_eq!(
            manager.active_connection_count().await.unwrap(),
            visible.len()
        );
        assert_eq!(manager.connection_count().await.unwrap(), visible.len());
        let all = manager.get_all_connections().await.unwrap();
        for peer in 0..4 {
            let id = world.id(peer);
            let expected = visible.contains(&peer);
            assert_eq!(all.iter().any(|info| info.id == id), expected);
            assert_eq!(manager.connection_exists(id).await.unwrap(), expected);
        }
    }
}

#[tokio::test]
async fn nothing_can_be_done_to_a_connection_of_another_tenant() {
    let mut world = World::new().await;
    for peer in [GLOBEX, PLATFORM, ANONYMOUS] {
        let id = world.id(peer);
        // A subscription and a pending call that acme must not be able to take away.
        let owner = if peer == GLOBEX {
            world.globex()
        } else {
            world.platform()
        };
        owner.add_subscription(id, "room".into()).await.unwrap();
        let (sender, mut pending) = oneshot::channel();
        owner
            .register_pending_request(id, json!(1), sender)
            .await
            .unwrap();
        let before = world.server.get_connection(id).await.unwrap().unwrap();

        let acme = world.acme();
        let answer = || JsonRpcResponse::success(json!("forged"), Some(json!(1)));
        let results = [
            acme.send_to_connection(id, PING).await,
            acme.remove_connection(id).await,
            acme.set_connection_user(id, user("x", Some(&world.acme)))
                .await,
            acme.clear_connection_user(id).await,
            acme.add_subscription(id, "room".into()).await,
            acme.remove_subscription(id, "room").await,
            acme.get_subscriptions(id).await.map(drop),
            acme.register_pending_request(id, json!(1), oneshot::channel().0)
                .await,
            acme.remove_pending_request(id, &json!(1)).await.map(drop),
            acme.handle_pending_response(id, answer()).await.map(drop),
        ];
        for (index, result) in results.into_iter().enumerate() {
            assert!(
                matches!(result, Err(BidirectionalError::ConnectionNotFound(missing)) if missing == id),
                "operation {index} on peer {peer}: {result:?}"
            );
        }

        let after = world.server.get_connection(id).await.unwrap().unwrap();
        assert_eq!(after.subscriptions, before.subscriptions);
        assert_eq!(
            after.user.map(|user| user.user_id.clone()),
            before.user.map(|user| user.user_id.clone())
        );
        assert!(pending.try_recv().is_err());
    }
    assert_eq!(world.received(), [0; 4]);
}

#[tokio::test]
async fn a_connection_cannot_be_moved_into_or_out_of_a_tenant() {
    let world = World::new().await;
    let (acme, id) = (world.acme(), world.id(ACME));
    for other in [Some(&world.globex), None] {
        assert!(
            acme.set_connection_user(id, user("x", other))
                .await
                .is_err()
        );

        let mut info = ConnectionInfo::new(ConnectionId::new());
        info.set_user(user("x", other));
        assert!(acme.add_connection(info.clone()).await.is_err());
        assert!(
            acme.add_connection_with_sender(info, Box::new(()))
                .await
                .is_err()
        );
    }
    assert_eq!(world.server.connection_count(), 4);
    acme.set_connection_user(id, user("renamed", Some(&world.acme)))
        .await
        .unwrap();
}

#[tokio::test]
async fn a_topic_reaches_the_subscribers_of_one_tenant() {
    let mut world = World::new().await;
    for (manager, peer) in [
        (world.acme(), ACME),
        (world.globex(), GLOBEX),
        (world.platform(), PLATFORM),
    ] {
        let id = world.id(peer);
        manager.add_subscription(id, "room".into()).await.unwrap();
        assert_eq!(manager.get_subscriptions(id).await.unwrap(), ["room"]);
        let subscribed = manager.get_subscribed_connections("room").await.unwrap();
        assert_eq!(subscribed.len(), 1);
        assert_eq!(subscribed[0].id, id);
        assert!(subscribed[0].is_subscribed_to("room"));
        assert_eq!(manager.total_subscription_count().await.unwrap(), 1);
    }
    assert_eq!(world.server.total_subscription_count().await.unwrap(), 3);

    assert_eq!(
        world.acme().broadcast_to_topic("room", PING).await.unwrap(),
        1
    );
    assert_eq!(world.received(), [1, 0, 0, 0]);
    world
        .globex()
        .broadcast_to_topic("room", PING)
        .await
        .unwrap();
    assert_eq!(world.received(), [0, 1, 0, 0]);

    // Naming the other tenant's topic from inside a tenant reaches nobody.
    let foreign = tenant_topic(Some(&world.globex), "room");
    assert_eq!(
        world
            .acme()
            .broadcast_to_topic(&foreign, PING)
            .await
            .unwrap(),
        0
    );
    // So does the plain name on the server's own manager.
    assert_eq!(
        world.server.broadcast_to_topic("room", PING).await.unwrap(),
        0
    );
    assert_eq!(world.received(), [0; 4]);

    let id = world.id(ACME);
    world.acme().remove_subscription(id, "room").await.unwrap();
    assert_eq!(
        world.acme().broadcast_to_topic("room", PING).await.unwrap(),
        0
    );
}

#[tokio::test]
async fn a_broadcast_stays_in_the_tenant() {
    let mut world = World::new().await;
    assert_eq!(
        world.acme().broadcast_to_authenticated(PING).await.unwrap(),
        1
    );
    assert_eq!(world.received(), [1, 0, 0, 0]);
    assert_eq!(
        world
            .globex()
            .broadcast_to_permission("admin", PING)
            .await
            .unwrap(),
        1
    );
    assert_eq!(world.received(), [0, 1, 0, 0]);
    assert_eq!(
        world
            .acme()
            .broadcast_to_permission("other", PING)
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        world
            .platform()
            .broadcast_to_authenticated(PING)
            .await
            .unwrap(),
        1
    );
    assert_eq!(world.received(), [0, 0, 1, 0]);
}

#[tokio::test]
async fn an_admin_of_a_tenant_is_not_an_admin_of_the_server() {
    let mut world = World::new().await;
    assert_eq!(
        world
            .server
            .broadcast_to_permission("admin", PING)
            .await
            .unwrap(),
        1
    );
    assert_eq!(world.received(), [0, 0, 1, 0]);
}

#[tokio::test]
async fn the_topic_length_limit_does_not_count_the_tenant() {
    let limits = SubscriptionLimits {
        max_topic_length: 4,
        ..Default::default()
    };
    let server = DefaultConnectionManager::with_subscription_limits(limits);
    let acme = tenant("a-tenant-with-a-long-id");
    let mut info = ConnectionInfo::new(ConnectionId::new());
    info.set_user(user("a", Some(&acme)));
    let id = info.id;
    server.add_connection(info).await.unwrap();
    let manager = TenantConnectionManager::new(&server, Some(&acme));
    manager.add_subscription(id, "room".into()).await.unwrap();
    for topic in ["", "rooms"] {
        let refused = manager.add_subscription(id, topic.into()).await;
        assert!(matches!(refused, Err(BidirectionalError::InvalidTopic(_))));
    }
}
