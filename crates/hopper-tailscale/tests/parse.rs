//! Parsing real-shaped LocalAPI responses and the pure device/auth logic.

use hopper_tailscale::types::{Node, UserProfile};
use hopper_tailscale::{
    Denied, OsKind, Owner, Path, Policy, Status, WhoIs, decide, devices, host_candidates, self_ipv4,
};

fn status() -> Status {
    serde_json::from_str(include_str!("fixtures/status.json")).unwrap()
}

fn whois_pc() -> WhoIs {
    serde_json::from_str(include_str!("fixtures/whois_pc.json")).unwrap()
}

#[test]
fn parses_status() {
    let s = status();
    assert_eq!(s.backend_state, "Running");
    assert_eq!(s.self_.as_ref().unwrap().user_id, 1001);
    assert_eq!(s.peer.as_ref().unwrap().len(), 5);
    assert_eq!(
        s.user_profile(1001).unwrap().login_name,
        "muhammed@example.com"
    );
    assert_eq!(
        s.current_tailnet.as_ref().unwrap().magic_dns_suffix,
        "tail1234.ts.net"
    );
}

#[test]
fn tolerates_minimal_and_logged_out_status() {
    let s: Status = serde_json::from_str(
        r#"{"BackendState":"NeedsLogin","Self":null,"Peer":null,"User":null}"#,
    )
    .unwrap();
    assert!(devices(&s).is_empty());
    assert_eq!(self_ipv4(&s), None);
    let s: Status = serde_json::from_str("{}").unwrap();
    assert!(devices(&s).is_empty());
}

#[test]
fn device_list_is_sorted_and_described() {
    let list = devices(&status());
    let names: Vec<&str> = list.iter().map(|d| d.name.as_str()).collect();
    // Self first, then online devices by name, then offline.
    assert_eq!(
        names,
        [
            "mac-mini",
            "friends-pc",
            "gaming-pc",
            "macbook-air",
            "pi",
            "iphone-17"
        ]
    );

    let me = &list[0];
    assert!(me.is_self && me.owned_by_me && me.online);
    assert_eq!(me.os, OsKind::MacOs);

    let pc = list.iter().find(|d| d.name == "gaming-pc").unwrap();
    assert_eq!(pc.os, OsKind::Windows);
    assert_eq!(pc.dns_name, "gaming-pc.tail1234.ts.net");
    assert_eq!(pc.path, Path::Direct("192.168.1.30:41641".into()));
    assert_eq!(pc.connect_ip(), Some("100.101.1.11".parse().unwrap()));
    assert_eq!(pc.owner_login.as_deref(), Some("muhammed@example.com"));
    assert_eq!(pc.stable_id, "nPCwindows");

    let air = list.iter().find(|d| d.name == "macbook-air").unwrap();
    assert_eq!(air.path, Path::Derp("fra".into()));

    let phone = list.iter().find(|d| d.name == "iphone-17").unwrap();
    assert!(!phone.online);
    assert_eq!(phone.path, Path::Idle);
    assert_eq!(phone.os, OsKind::Ios);

    let pi = list.iter().find(|d| d.name == "pi").unwrap();
    assert!(!pi.owned_by_me, "tagged nodes are not the user's");

    let friend = list.iter().find(|d| d.name == "friends-pc").unwrap();
    assert!(!friend.owned_by_me, "shared-in nodes are not the user's");
}

#[test]
fn host_candidates_are_own_windows_and_mac_peers() {
    let names: Vec<String> = host_candidates(&status())
        .into_iter()
        .map(|d| d.name)
        .collect();
    assert_eq!(names, ["gaming-pc", "macbook-air"]);
}

#[test]
fn host_listens_on_its_tailscale_ipv4() {
    assert_eq!(self_ipv4(&status()), Some("100.101.1.10".parse().unwrap()));
}

#[test]
fn same_user_is_accepted() {
    let peer = decide(&Policy::default(), Some(&status()), &whois_pc()).unwrap();
    assert_eq!(peer.login_name, "muhammed@example.com");
    assert_eq!(peer.node_name, "gaming-pc");
    assert_eq!(peer.node_stable_id, "nPCwindows");
    assert_eq!(peer.os, "windows");
}

#[test]
fn other_user_is_rejected() {
    let mut w = whois_pc();
    w.node.as_mut().unwrap().user = 2002;
    w.user_profile = Some(UserProfile {
        id: 2002,
        login_name: "friend@example.com".into(),
        display_name: "Friend".into(),
    });
    assert!(matches!(
        decide(&Policy::default(), Some(&status()), &w),
        Err(Denied::OtherUser { login, .. }) if login == "friend@example.com"
    ));
}

#[test]
fn mismatched_node_and_profile_is_rejected() {
    // Node says user 2002 but the profile claims 1001: never trust the mix.
    let mut w = whois_pc();
    w.node.as_mut().unwrap().user = 2002;
    assert!(matches!(
        decide(&Policy::default(), Some(&status()), &w),
        Err(Denied::OtherUser { .. })
    ));
}

#[test]
fn tagged_and_shared_nodes_are_rejected() {
    let mut w = whois_pc();
    w.node.as_mut().unwrap().tags = Some(vec!["tag:server".into()]);
    assert!(matches!(
        decide(&Policy::default(), Some(&status()), &w),
        Err(Denied::Tagged { .. })
    ));

    let mut w = whois_pc();
    w.node.as_mut().unwrap().sharer = 2002;
    assert!(matches!(
        decide(&Policy::default(), Some(&status()), &w),
        Err(Denied::Shared { .. })
    ));
}

#[test]
fn incomplete_whois_is_rejected() {
    let w = WhoIs {
        node: Some(Node::default()),
        user_profile: None,
    };
    assert_eq!(
        decide(&Policy::default(), Some(&status()), &w),
        Err(Denied::Incomplete)
    );
}

#[test]
fn tagged_host_needs_an_explicit_owner() {
    let mut s = status();
    s.self_.as_mut().unwrap().tags = Some(vec!["tag:hopper".into()]);
    assert_eq!(
        decide(&Policy::default(), Some(&s), &whois_pc()),
        Err(Denied::HostHasNoOwner)
    );
    assert_eq!(
        decide(&Policy::default(), None, &whois_pc()),
        Err(Denied::HostHasNoOwner)
    );

    let policy = Policy {
        owner: Owner::Login("Muhammed@Example.com".into()),
    };
    assert!(decide(&policy, None, &whois_pc()).is_ok());
    let policy = Policy {
        owner: Owner::Login("someone@else.com".into()),
    };
    assert!(decide(&policy, None, &whois_pc()).is_err());
}
