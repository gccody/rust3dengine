//! Host and clients in one process: joining, peer lists, channels, relays,
//! leaving, refusals, time-outs, limits and bad networks.

use std::time::Duration;

use ember_net::{
    Channel, ConditionedLink, HOST_ID, Link, LinkAddr, LinkConditions, MemoryHub, NetConfig,
    NetEvent, NetSession, SessionState,
};

const DT: Duration = Duration::from_millis(16);

fn config() -> NetConfig {
    NetConfig {
        game_id: 42,
        game_version: "1.0".into(),
        ..NetConfig::default()
    }
}

/// Steps every session `frames` times; returns each one's events.
fn pump(sessions: &mut [&mut NetSession], frames: usize) -> Vec<Vec<NetEvent>> {
    let mut out = vec![Vec::new(); sessions.len()];
    for _ in 0..frames {
        for (i, s) in sessions.iter_mut().enumerate() {
            out[i].extend(s.update(DT));
        }
    }
    out
}

fn messages(events: &[NetEvent]) -> Vec<(u32, Channel, Vec<u8>)> {
    events
        .iter()
        .filter_map(|e| match e {
            NetEvent::Message {
                from,
                channel,
                data,
            } => Some((*from, *channel, data.clone())),
            _ => None,
        })
        .collect()
}

fn memory_game(hub: &MemoryHub) -> (NetSession, LinkAddr) {
    let link = hub.open(None);
    let addr = link.local_addr().unwrap();
    (NetSession::host(Box::new(link), config()), addr)
}

#[test]
fn host_and_two_clients_join_talk_and_leave() {
    let hub = MemoryHub::new();
    let (mut host, at) = memory_game(&hub);
    let mut a = NetSession::join(Box::new(hub.open(None)), at, config());
    assert_eq!(a.state(), SessionState::Connecting);
    let ev = pump(&mut [&mut host, &mut a], 10);
    assert_eq!(a.state(), SessionState::Connected);
    assert_eq!(a.local_id(), Some(2));
    assert!(ev[0].contains(&NetEvent::PeerJoined(2)));
    assert!(ev[1].contains(&NetEvent::Connected { id: 2 }));
    assert!(ev[1].contains(&NetEvent::PeerJoined(HOST_ID)));

    let mut b = NetSession::join(Box::new(hub.open(None)), at, config());
    let ev = pump(&mut [&mut host, &mut a, &mut b], 10);
    assert_eq!(b.local_id(), Some(3));
    assert!(ev[1].contains(&NetEvent::PeerJoined(3)), "a hears b joined");
    assert!(
        ev[2].contains(&NetEvent::PeerJoined(2)),
        "b learns a was there"
    );
    assert_eq!(host.peers(), [2, 3]);
    assert_eq!(a.peers(), [1, 3]);
    assert_eq!(b.peers(), [1, 2]);

    // Host to one client, client to host, client to client (relayed with
    // the true sender), broadcasts both ways, unreliable too.
    host.send(2, Channel::Reliable, b"to a").unwrap();
    a.send(HOST_ID, Channel::Reliable, b"to host").unwrap();
    a.send(3, Channel::Reliable, b"a to b").unwrap();
    b.broadcast(Channel::Unreliable, b"b to all").unwrap();
    host.broadcast(Channel::Reliable, b"host to all").unwrap();
    host.send(HOST_ID, Channel::Reliable, b"to myself").unwrap();
    let ev = pump(&mut [&mut host, &mut a, &mut b], 10);
    let (h, ma, mb) = (messages(&ev[0]), messages(&ev[1]), messages(&ev[2]));
    assert!(h.contains(&(2, Channel::Reliable, b"to host".to_vec())));
    assert!(h.contains(&(3, Channel::Unreliable, b"b to all".to_vec())));
    assert!(h.contains(&(1, Channel::Reliable, b"to myself".to_vec())));
    assert!(
        !h.iter().any(|m| m.2 == b"a to b"),
        "the host relays but does not read"
    );
    assert!(ma.contains(&(1, Channel::Reliable, b"to a".to_vec())));
    assert!(ma.contains(&(3, Channel::Unreliable, b"b to all".to_vec())));
    assert!(ma.contains(&(1, Channel::Reliable, b"host to all".to_vec())));
    assert!(mb.contains(&(2, Channel::Reliable, b"a to b".to_vec())));
    assert!(mb.contains(&(1, Channel::Reliable, b"host to all".to_vec())));
    assert!(
        !mb.iter().any(|m| m.2 == b"b to all"),
        "a broadcast skips its sender"
    );
    assert!(host.rtt(2) >= 0.0);

    // a leaves: the host and b hear it.
    a.close();
    assert!(matches!(a.state(), SessionState::Closed(_)));
    let ev = pump(&mut [&mut host, &mut b], 10);
    assert!(
        ev[0]
            .iter()
            .any(|e| matches!(e, NetEvent::PeerLeft { peer: 2, .. }))
    );
    assert!(
        ev[1]
            .iter()
            .any(|e| matches!(e, NetEvent::PeerLeft { peer: 2, .. }))
    );
    assert_eq!(b.peers(), [1]);

    // A client joining later gets a new id (never reused).
    let mut c = NetSession::join(Box::new(hub.open(None)), at, config());
    pump(&mut [&mut host, &mut b, &mut c], 10);
    assert_eq!(c.local_id(), Some(4));

    // The host ends the game.
    host.close();
    let ev = pump(&mut [&mut b, &mut c], 5);
    for e in &ev {
        assert!(
            e.iter().any(|e| matches!(e, NetEvent::Closed { .. })),
            "{e:?}"
        );
    }
    assert!(b.send(HOST_ID, Channel::Reliable, b"x").is_err());
}

#[test]
fn udp_over_loopback_on_port_zero() {
    let mut host = NetSession::host_udp(0, config(), None).unwrap();
    let Some(LinkAddr::Udp(bound)) = host.local_addr() else {
        panic!("a UDP host has a socket address");
    };
    assert_ne!(bound.port(), 0);
    let address = format!("127.0.0.1:{}", bound.port());
    let mut a = NetSession::join_udp(&address, config(), None).unwrap();
    let mut b = NetSession::join_udp(&address, config(), None).unwrap();
    // Loopback delivery takes a moment: step until everyone is in (no sleeps).
    for _ in 0..100_000 {
        pump(&mut [&mut host, &mut a, &mut b], 1);
        if host.peers().len() == 2 && b.peers().len() == 2 && a.peers().len() == 2 {
            break;
        }
    }
    assert_eq!(host.peers().len(), 2);
    a.send(HOST_ID, Channel::Reliable, b"hello over udp")
        .unwrap();
    let mut got = Vec::new();
    for _ in 0..100_000 {
        let ev = pump(&mut [&mut host, &mut a, &mut b], 1);
        got.extend(messages(&ev[0]));
        if !got.is_empty() {
            break;
        }
    }
    assert_eq!(got[0].2, b"hello over udp");
}

#[test]
fn reliable_messages_survive_loss_duplication_and_reordering() {
    let hub = MemoryHub::new();
    let bad = |seed| LinkConditions {
        loss: 0.2,
        duplicate: 0.05,
        reorder: 0.2,
        latency: Duration::from_millis(20),
        jitter: Duration::from_millis(15),
        seed,
    };
    let host_link = ConditionedLink::new(hub.open(None), bad(1));
    let at = host_link.local_addr().unwrap();
    let mut host = NetSession::host(Box::new(host_link), config());
    let mut a = NetSession::join(
        Box::new(ConditionedLink::new(hub.open(None), bad(2))),
        at,
        config(),
    );
    let mut b = NetSession::join(
        Box::new(ConditionedLink::new(hub.open(None), bad(3))),
        at,
        config(),
    );
    pump(&mut [&mut host, &mut a, &mut b], 60);
    assert_eq!(host.peers(), [2, 3], "both join despite the loss");
    // One of each per frame, so they travel in separate packets.
    let mut got = Vec::new();
    for i in 0..300u16 {
        host.send(2, Channel::Reliable, &i.to_le_bytes()).unwrap();
        b.send(2, Channel::Reliable, &i.to_le_bytes()).unwrap();
        b.send(2, Channel::Unreliable, &i.to_le_bytes()).unwrap();
        got.extend(messages(&pump(&mut [&mut host, &mut a, &mut b], 1)[1]));
    }
    got.extend(messages(&pump(&mut [&mut host, &mut a, &mut b], 300)[1]));
    for from in [1, 3] {
        let reliable: Vec<u16> = got
            .iter()
            .filter(|m| m.0 == from && m.1 == Channel::Reliable)
            .map(|m| u16::from_le_bytes([m.2[0], m.2[1]]))
            .collect();
        assert_eq!(
            reliable,
            (0..300).collect::<Vec<_>>(),
            "from {from}: once each, in order"
        );
    }
    // Unreliable messages may be lost or, with the packet, duplicated.
    let unreliable: std::collections::BTreeSet<&[u8]> = got
        .iter()
        .filter(|m| m.1 == Channel::Unreliable)
        .map(|m| m.2.as_slice())
        .collect();
    assert!(
        unreliable.len() < 300,
        "some unreliable messages are lost ({})",
        unreliable.len()
    );
    assert!(!unreliable.is_empty());
}

#[test]
fn hosts_refuse_other_games_versions_and_full_houses() {
    let hub = MemoryHub::new();
    let (mut host, at) = memory_game(&hub);
    let other_game = NetConfig {
        game_id: 7,
        ..config()
    };
    let old = NetConfig {
        game_version: "0.9".into(),
        ..config()
    };
    let mut x = NetSession::join(Box::new(hub.open(None)), at, other_game);
    let mut y = NetSession::join(Box::new(hub.open(None)), at, old);
    pump(&mut [&mut host, &mut x, &mut y], 10);
    assert!(matches!(x.state(), SessionState::Closed(r) if r.contains("different game")));
    assert!(
        matches!(y.state(), SessionState::Closed(r) if r.contains("\"1.0\"") && r.contains("\"0.9\""))
    );
    assert!(host.peers().is_empty());

    let small = NetConfig {
        max_peers: 2,
        ..config()
    };
    let link = hub.open(None);
    let at = link.local_addr().unwrap();
    let mut host = NetSession::host(Box::new(link), small.clone());
    let mut a = NetSession::join(Box::new(hub.open(None)), at, small.clone());
    let mut b = NetSession::join(Box::new(hub.open(None)), at, small);
    pump(&mut [&mut host, &mut a], 10);
    pump(&mut [&mut host, &mut a, &mut b], 10);
    assert_eq!(a.state(), SessionState::Connected);
    assert!(matches!(b.state(), SessionState::Closed(r) if r.contains("full")));
}

#[test]
fn nobody_there_and_silent_peers_time_out() {
    let hub = MemoryHub::new();
    let quick = NetConfig {
        timeout: Duration::from_secs(1),
        connect_timeout: Duration::from_secs(1),
        ..config()
    };
    let mut lonely = NetSession::join(
        Box::new(hub.open(None)),
        LinkAddr::Memory(999),
        quick.clone(),
    );
    let ev = pump(&mut [&mut lonely], 80);
    assert!(
        ev[0]
            .iter()
            .any(|e| matches!(e, NetEvent::Closed { reason } if reason.contains("no answer")))
    );

    let link = hub.open(None);
    let at = link.local_addr().unwrap();
    let mut host = NetSession::host(Box::new(link), quick.clone());
    let mut a = NetSession::join(Box::new(hub.open(None)), at, quick);
    pump(&mut [&mut host, &mut a], 10);
    assert_eq!(host.peers(), [2]);
    // `a` freezes (crashed, unplugged): the host drops it after the timeout.
    let ev = pump(&mut [&mut host], 80);
    assert!(
        ev[0]
            .iter()
            .any(|e| matches!(e, NetEvent::PeerLeft { peer: 2, reason } if reason == "timed out"))
    );
    // And `a`, waking up, finds the host gone silent towards it.
    let ev = pump(&mut [&mut a], 80);
    assert!(ev[0].iter().any(|e| matches!(e, NetEvent::Closed { .. })));
}

#[test]
fn floods_are_throttled_then_removed_and_sizes_are_capped() {
    let hub = MemoryHub::new();
    let strict = NetConfig {
        messages_per_second: 50.0,
        max_message_bytes: 1000,
        ..config()
    };
    let link = hub.open(None);
    let at = link.local_addr().unwrap();
    let mut host = NetSession::host(Box::new(link), strict.clone());
    let mut a = NetSession::join(Box::new(hub.open(None)), at, strict.clone());
    let mut b = NetSession::join(Box::new(hub.open(None)), at, strict);
    pump(&mut [&mut host, &mut a, &mut b], 10);

    assert!(matches!(
        a.send(HOST_ID, Channel::Reliable, &[0; 2000]),
        Err(ember_net::NetError::TooLarge {
            size: 2000,
            max: 1000
        })
    ));

    // A burst a bit over the allowance: throttled with a warning, kept.
    for _ in 0..120 {
        b.send(HOST_ID, Channel::Unreliable, b"x").unwrap();
    }
    let ev = pump(&mut [&mut host, &mut a, &mut b], 3);
    let got = messages(&ev[0]).iter().filter(|m| m.0 == 3).count();
    assert!(
        (95..=105).contains(&got),
        "about the burst of 100 gets through: {got}"
    );
    assert!(
        ev[0]
            .iter()
            .any(|e| matches!(e, NetEvent::Warning(w) if w.contains("peer 3")))
    );
    assert_eq!(host.peers(), [2, 3]);
    assert!(host.stats().limited > 0);

    // A real flood: removed.
    for _ in 0..2000 {
        a.send(HOST_ID, Channel::Unreliable, b"y").unwrap();
    }
    let ev = pump(&mut [&mut host, &mut a, &mut b], 10);
    assert!(
        ev[0]
            .iter()
            .any(|e| matches!(e, NetEvent::PeerLeft { peer: 2, .. }))
    );
    assert!(ev[1].iter().any(|e| matches!(e, NetEvent::Closed { .. })));
    assert_eq!(host.peers(), [3]);
}

#[test]
fn spoofed_and_garbage_packets_are_ignored() {
    let hub = MemoryHub::new();
    let (mut host, at) = memory_game(&hub);
    let mut a = NetSession::join(Box::new(hub.open(None)), at, config());
    pump(&mut [&mut host, &mut a], 10);

    let mut attacker = hub.open(None);
    // Garbage, other protocols, and a hello that never answers the
    // challenge (a spoofed address) do not make a peer.
    attacker.send(&at, b"\xff\xfe garbage").unwrap();
    attacker.send(&at, &[0; 3000]).unwrap();
    let mut bad_kind = ember_net::protocol::Packet::KeepAlive { token: 1 }.encode();
    bad_kind[6] = 200;
    attacker.send(&at, &bad_kind).unwrap();
    let hello = ember_net::protocol::Packet::Hello {
        game: 42,
        version: "1.0",
        nonce: 5,
        cookie: 12345,
    };
    attacker.send(&at, &hello.encode()).unwrap();
    // Data and goodbyes with a guessed token.
    for token in 0..50 {
        attacker
            .send(
                &at,
                &ember_net::protocol::Packet::Goodbye { token }.encode(),
            )
            .unwrap();
    }
    pump(&mut [&mut host, &mut a], 10);
    assert_eq!(host.peers(), [2], "nobody new, and a is still in");
    assert!(host.stats().malformed >= 1);

    // Kicking.
    host.kick(2, "cheating").unwrap();
    let ev = pump(&mut [&mut host, &mut a], 5);
    assert!(
        ev[0]
            .iter()
            .any(|e| matches!(e, NetEvent::PeerLeft { peer: 2, reason } if reason == "cheating"))
    );
    assert!(ev[1].iter().any(|e| matches!(e, NetEvent::Closed { .. })));
    assert!(a.kick(1, "x").is_err());
}
