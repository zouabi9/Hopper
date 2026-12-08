//! Deciding whether an incoming connection may control this host.
//!
//! Tailscale ACLs already decide who can reach the host's port at all. On top
//! of that the host asks the LocalAPI `WhoIs` who owns the remote address and
//! accepts only nodes owned by the same Tailscale user as this machine.
//! Tagged nodes (owned by the tailnet, not a person) and nodes shared in from
//! another tailnet are rejected.

use std::net::SocketAddr;

use crate::types::{Status, UserId, WhoIs};
use crate::{Error, LocalClient};

/// Who is allowed to connect.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Owner {
    /// The Tailscale user that owns this machine (the default).
    #[default]
    SameAsSelf,
    /// A specific login, e.g. `you@gmail.com`. Needed when this host is a
    /// tagged node, since then it has no owning user.
    Login(String),
}

/// Authorization rules for incoming connections.
#[derive(Debug, Clone, Default)]
pub struct Policy {
    pub owner: Owner,
}

/// An accepted connection's identity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Peer {
    pub user_id: UserId,
    pub login_name: String,
    pub display_name: String,
    /// Stable node ID of the connecting machine.
    pub node_stable_id: String,
    /// Short machine name, e.g. `macbook-air`.
    pub node_name: String,
    pub os: String,
}

/// Why a connection was rejected.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Denied {
    #[error("{0} is not a node on this tailnet")]
    NotInTailnet(SocketAddr),
    #[error("node {node} belongs to {login}, not to this machine's owner")]
    OtherUser { node: String, login: String },
    #[error("node {node} is a tagged device, not a user's device")]
    Tagged { node: String },
    #[error("node {node} is shared in from another tailnet")]
    Shared { node: String },
    #[error("WhoIs returned no node or user")]
    Incomplete,
    #[error("this host is a tagged node; set Policy::owner to the allowed login")]
    HostHasNoOwner,
}

/// Checks a connection against the policy.
#[derive(Debug, Clone)]
pub struct Authorizer {
    client: LocalClient,
    policy: Policy,
}

impl Authorizer {
    pub fn new(client: LocalClient, policy: Policy) -> Self {
        Self { client, policy }
    }

    /// Looks up `remote` (the connection's peer address) with `WhoIs` and
    /// decides. `Err` means the check itself failed (e.g. Tailscale is down);
    /// treat that as a rejection too.
    pub async fn authorize(&self, remote: SocketAddr) -> Result<Result<Peer, Denied>, Error> {
        let whois = match self.client.whois(remote).await {
            Ok(w) => w,
            Err(Error::UnknownPeer(addr)) => return Ok(Err(Denied::NotInTailnet(addr))),
            Err(e) => return Err(e),
        };
        // Status is fetched per connection so that a re-login to a different
        // account takes effect immediately. Connections are rare, so it's cheap.
        let status = match self.policy.owner {
            Owner::SameAsSelf => Some(self.client.status().await?),
            Owner::Login(_) => None,
        };
        Ok(decide(&self.policy, status.as_ref(), &whois))
    }
}

/// The pure decision, given the host's status (needed for
/// [`Owner::SameAsSelf`]) and the `WhoIs` answer for the remote address.
pub fn decide(policy: &Policy, status: Option<&Status>, whois: &WhoIs) -> Result<Peer, Denied> {
    let (Some(node), Some(user)) = (&whois.node, &whois.user_profile) else {
        return Err(Denied::Incomplete);
    };
    let node_name = if node.computed_name.is_empty() {
        node.name.split('.').next().unwrap_or_default().to_string()
    } else {
        node.computed_name.clone()
    };

    if node.tags.as_ref().is_some_and(|t| !t.is_empty()) {
        return Err(Denied::Tagged { node: node_name });
    }
    if node.sharer != 0 {
        return Err(Denied::Shared { node: node_name });
    }

    let allowed = match &policy.owner {
        Owner::Login(login) => user.login_name.eq_ignore_ascii_case(login),
        Owner::SameAsSelf => {
            let me = status
                .and_then(|s| s.self_.as_ref())
                .ok_or(Denied::HostHasNoOwner)?;
            if me.tags.as_ref().is_some_and(|t| !t.is_empty()) {
                return Err(Denied::HostHasNoOwner);
            }
            me.user_id != 0 && me.user_id == node.user && node.user == user.id
        }
    };
    if !allowed {
        return Err(Denied::OtherUser {
            node: node_name,
            login: user.login_name.clone(),
        });
    }

    Ok(Peer {
        user_id: user.id,
        login_name: user.login_name.clone(),
        display_name: user.display_name.clone(),
        node_stable_id: node.stable_id.clone(),
        node_name,
        os: node
            .hostinfo
            .as_ref()
            .map(|h| h.os.clone())
            .unwrap_or_default(),
    })
}
