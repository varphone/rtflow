use super::*;

fn status(active: bool) -> Option<PeerStatus> {
    Some(PeerStatus {
        active,
        mounts: Vec::new(),
        digest: None,
        epoch: 0,
        node_id: None,
        rtsp_port: 0,
        sessions_active: 0,
        version: 0,
        term: 0,
        members: Vec::new(),
        mounts_digest: String::new(),
        mounts_unchanged: false,
        origins: Vec::new(),
        pulling: Vec::new(),
    })
}

#[tokio::test]
async fn watchdog_promotes_after_misses_and_demotes_on_conflict() {
    let mounts = Arc::new(MountRegistry::new(16));
    mounts.set_publish_active(false);
    let counters = Arc::new(MetricsRegistry::default());
    // Probe script: alive, 5 misses (promotes on the 4th plus a
    // confirm probe), then peer active again (demotes).
    let script: Arc<std::sync::Mutex<std::collections::VecDeque<Option<PeerStatus>>>> =
        Arc::new(std::sync::Mutex::new(
            [
                status(true),
                None,
                None,
                None,
                None,
                None,
                None,
                Some(PeerStatus {
                    active: true,
                    mounts: Vec::new(),
                    digest: None,
                    epoch: 200,
                    node_id: None,
                    rtsp_port: 0,
                    sessions_active: 0,
                    version: 0,
                    term: 2,
                    members: Vec::new(),
                    mounts_digest: String::new(),
                    mounts_unchanged: false,
                    origins: Vec::new(),
                    pulling: Vec::new(),
                }),
                Some(PeerStatus {
                    active: true,
                    mounts: Vec::new(),
                    digest: None,
                    epoch: 200,
                    node_id: None,
                    rtsp_port: 0,
                    sessions_active: 0,
                    version: 0,
                    term: 2,
                    members: Vec::new(),
                    mounts_digest: String::new(),
                    mounts_unchanged: false,
                    origins: Vec::new(),
                    pulling: Vec::new(),
                }),
            ]
            .into_iter()
            .collect(),
        ));
    let probe_mounts = mounts.clone();
    let handle = tokio::spawn(async move {
        let probe_script = script.clone();
        watch_loop(
            move || {
                let probe_script = probe_script.clone();
                async move {
                    vec![
                        probe_script
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .pop_front()
                            .unwrap_or(None),
                    ]
                }
            },
            LoopParams {
                mounts: probe_mounts,
                interval: Duration::from_millis(10),
                failover_timeout: Duration::from_millis(35),
                counters,
                own_digest: "digest-a".to_string(),
                own_epoch: 100,
                own_node_id: "node-100".to_string(),
                quorum: Some(false),
                vote: Arc::new(Mutex::new(VoteState {
                    term: 0,
                    voted_for: None,
                })),
                vote_transport: Arc::new(|_, _| Vec::new()),
                members: Arc::new(Mutex::new(Vec::new())),
                sharded: false,
                term: Arc::new(std::sync::atomic::AtomicU64::new(0)),
                state_dir: std::env::temp_dir(),
            },
        )
        .await;
    });
    // Probes 1-2 (alive, first miss): still standby.
    tokio::time::sleep(Duration::from_millis(25)).await;
    assert!(!mounts.publish_active());
    // Probes 3-7 (misses reach timeout, confirm probe): promoted.
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(mounts.publish_active());
    // Probe 9 reports the peer active again: demoted.
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(!mounts.publish_active());
    handle.abort();
}

#[tokio::test]
async fn watchdog_mesh_promotes_only_when_all_peers_inactive() {
    let mounts = Arc::new(MountRegistry::new(16));
    mounts.set_publish_active(false);
    let counters = Arc::new(MetricsRegistry::default());
    let peer = |epoch: u64, node: &str, term: u64| {
        Some(PeerStatus {
            active: true,
            mounts: Vec::new(),
            digest: None,
            epoch,
            node_id: Some(node.to_string()),
            rtsp_port: 8554,
            sessions_active: 0,
            version: 0,
            term,
            members: Vec::new(),
            mounts_digest: String::new(),
            mounts_unchanged: false,
            origins: Vec::new(),
            pulling: Vec::new(),
        })
    };
    // Each entry is one probe round over two peers (a, b):
    // alternating actives, then all silent (promotes on the 4th
    // miss plus confirm), then an older active (no demotion),
    // finally an equal-epoch higher node_id (demotes).
    let script: Arc<std::sync::Mutex<std::collections::VecDeque<Vec<Option<PeerStatus>>>>> =
        Arc::new(std::sync::Mutex::new(
            [
                vec![peer(10, "node-a", 0), None],
                vec![None, peer(10, "node-b", 0)],
                vec![None, None],
                vec![None, None],
                vec![None, None],
                vec![None, None],
                vec![None, None],
                vec![peer(10, "node-a", 0), None],
                vec![peer(10, "node-a", 0), None],
                vec![peer(10, "node-a", 0), None],
                vec![peer(10, "node-a", 0), None],
                vec![peer(10, "node-a", 0), None],
                vec![None, peer(100, "node-zzz", 2)],
            ]
            .into_iter()
            .collect(),
        ));
    let probe_mounts = mounts.clone();
    let handle = tokio::spawn(async move {
        let probe_script = script.clone();
        watch_loop(
            move || {
                let probe_script = probe_script.clone();
                async move {
                    probe_script
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .pop_front()
                        .unwrap_or_else(|| vec![None, None])
                }
            },
            LoopParams {
                mounts: probe_mounts,
                interval: Duration::from_millis(10),
                failover_timeout: Duration::from_millis(35),
                counters,
                own_digest: "digest-a".to_string(),
                own_epoch: 100,
                own_node_id: "node-100".to_string(),
                quorum: Some(false),
                vote: Arc::new(Mutex::new(VoteState {
                    term: 0,
                    voted_for: None,
                })),
                vote_transport: Arc::new(|_, _| Vec::new()),
                members: Arc::new(Mutex::new(Vec::new())),
                sharded: false,
                term: Arc::new(std::sync::atomic::AtomicU64::new(0)),
                state_dir: std::env::temp_dir(),
            },
        )
        .await;
    });
    // Rounds 1-3: some peer active or too few misses to promote.
    tokio::time::sleep(Duration::from_millis(35)).await;
    assert!(!mounts.publish_active());
    // Rounds 4-7 (misses reach timeout, confirm probe): promoted.
    for _ in 0..40 {
        if mounts.publish_active() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(mounts.publish_active());
    // Older peer stays active for several rounds: no demotion.
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert!(mounts.publish_active());
    // Equal epoch with higher node_id wins the tie-break: demoted.
    for _ in 0..40 {
        if !mounts.publish_active() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(!mounts.publish_active());
    handle.abort();
}

#[test]
fn peer_beats_uses_epoch_then_node_id_order() {
    let mk = |epoch: u64, node: Option<&str>| PeerStatus {
        active: true,
        mounts: Vec::new(),
        digest: None,
        epoch,
        node_id: node.map(str::to_string),
        rtsp_port: 0,
        sessions_active: 0,
        version: 0,
        term: 0,
        members: Vec::new(),
        mounts_digest: String::new(),
        mounts_unchanged: false,
        origins: Vec::new(),
        pulling: Vec::new(),
    };
    assert!(peer_beats(&mk(101, None), 0, 100, "node-100"));
    assert!(peer_beats(&mk(100, Some("node-zzz")), 0, 100, "node-100"));
    assert!(!peer_beats(&mk(99, Some("node-zzz")), 0, 100, "node-100"));
    assert!(!peer_beats(&mk(100, Some("node-099")), 0, 100, "node-100"));
    assert!(!peer_beats(&mk(100, Some("node-100")), 0, 100, "node-100"));
    assert!(!peer_beats(&mk(100, None), 0, 100, "node-100"));
    let mut veteran = mk(1, Some("node-aaa"));
    veteran.term = 5;
    assert!(peer_beats(&veteran, 4, 9999, "node-zzz"));
    assert!(!peer_beats(&veteran, 6, 0, "a"));
}

#[test]
fn parse_peer_body_extracts_fields() {
    let body = "{\"active\":true,\"mounts\":2,\"mount_list\":[\"/live/a\",\"/live/b\"],\"config_digest\":\"abc123\",\"epoch\":42,\"node_id\":\"node-1\",\"rtsp_port\":8554,\"sessions_active\":3,\"mounts_digest\":\"abc123\",\"version\":1,\"members\":[\"http://10.0.0.2:13080\"]}";
    let parsed = parse_peer_body(body).unwrap();
    assert!(parsed.active);
    assert_eq!(
        parsed.mounts,
        vec!["/live/a".to_string(), "/live/b".to_string()]
    );
    assert_eq!(parsed.digest.as_deref(), Some("abc123"));
    assert_eq!(parsed.epoch, 42);
    assert_eq!(parsed.node_id.as_deref(), Some("node-1"));
    assert_eq!(parsed.rtsp_port, 8554);
    assert_eq!(parsed.sessions_active, 3);
    assert_eq!(parsed.version, 1);
    assert_eq!(parsed.mounts_digest, "abc123");
    assert!(!parsed.mounts_unchanged);
    assert_eq!(parsed.term, 0);
    assert_eq!(parsed.members, vec!["http://10.0.0.2:13080".to_string()]);
    let body =
        "{\"active\":false,\"mounts\":0,\"mount_list\":[],\"config_digest\":\"\",\"epoch\":0}";
    let parsed = parse_peer_body(body).unwrap();
    assert!(!parsed.active);
    assert!(parsed.mounts.is_empty());
    assert_eq!(parsed.digest, None);
    assert_eq!(parsed.version, 0);
}

#[test]
fn cluster_table_selects_least_loaded_active_node() {
    let table = ClusterTable::default();
    let mk = |node: &str, active: bool, sessions: i64, mounts: &[&str]| PeerStatus {
        active,
        mounts: mounts.iter().map(|m| m.to_string()).collect(),
        digest: None,
        epoch: 0,
        node_id: Some(node.to_string()),
        rtsp_port: 8554,
        sessions_active: sessions,
        version: 0,
        term: 0,
        members: Vec::new(),
        mounts_digest: String::new(),
        mounts_unchanged: false,
        origins: Vec::new(),
        pulling: Vec::new(),
    };
    table.observe("http://10.0.0.1:13080", mk("n1", true, 9, &["/live/a"]));
    table.observe("http://10.0.0.2:13080", mk("n2", true, 2, &["/live/a"]));
    table.observe("http://10.0.0.3:13080", mk("n3", false, 0, &["/live/a"]));
    let ttl = Duration::from_secs(30);
    assert_eq!(
        table.select_for_mount("/live/a", ttl).unwrap().node_id,
        "n2"
    );
    assert_eq!(table.select_active(ttl).unwrap().node_id, "n2");
    assert!(table.select_for_mount("/live/missing", ttl).is_none());
    let info = table
        .alive(ttl)
        .into_iter()
        .find(|n| n.node_id == "n1")
        .unwrap();
    assert_eq!(info.host, "10.0.0.1");
    table.prune(Duration::from_millis(1));
    std::thread::sleep(Duration::from_millis(5));
    table.prune(Duration::from_millis(1));
    assert!(table.alive(Duration::from_millis(1)).is_empty());
}
#[test]
fn persisted_epoch_strictly_increases_across_calls() {
    let root = std::env::temp_dir().join(format!("rtflow-ha-epoch-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let first = persisted_boot_epoch(&root);
    let second = persisted_boot_epoch(&root);
    assert!(second > first);
    let stored = std::fs::read_to_string(root.join("ha-state.toml")).expect("state file");
    assert!(
        stored.contains(&format!("epoch = {}", second.saturating_add(1))),
        "{stored}"
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn persisted_node_id_is_stable_across_calls() {
    let root = std::env::temp_dir().join(format!("rtflow-ha-nodeid-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let first = persisted_node_id(&root);
    let second = persisted_node_id(&root);
    assert_eq!(first, second);
    assert!(first.starts_with("node-"));
    let _ = std::fs::remove_dir_all(&root);
}
#[test]
fn load_peer_bases_merges_file_entries_and_dedupes() {
    let root = std::env::temp_dir().join(format!("rtflow-ha-peerfile-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("create temp dir");
    let file = root.join("peers.txt");
    let entries = [
        "# cluster members",
        "http://10.0.0.2:13080",
        "",
        "http://10.0.0.1:13080/",
        "http://10.0.0.2:13080",
    ];
    {
        use std::io::Write as _;
        let mut handle = std::fs::File::create(&file).expect("create peer file");
        for entry in entries {
            writeln!(handle, "{entry}").expect("write peer entry");
        }
    }
    let bases = load_peer_bases(&["http://10.0.0.1:13080".to_string()], Some(&file));
    assert_eq!(
        bases,
        vec![
            "http://10.0.0.1:13080".to_string(),
            "http://10.0.0.2:13080".to_string()
        ]
    );
    let missing = load_peer_bases(&[], Some(&root.join("missing.txt")));
    assert!(missing.is_empty());
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn watchdog_quorum_blocks_minority_promotion() {
    let mounts = Arc::new(MountRegistry::new(16));
    mounts.set_publish_active(false);
    let counters = Arc::new(MetricsRegistry::default());
    let probe_mounts = mounts.clone();
    let handle = tokio::spawn(async move {
        watch_loop(
            move || async move { vec![None, None] },
            LoopParams {
                mounts: probe_mounts,
                interval: Duration::from_millis(10),
                failover_timeout: Duration::from_millis(35),
                counters,
                own_digest: "digest-a".to_string(),
                own_epoch: 100,
                own_node_id: "node-100".to_string(),
                quorum: Some(true),
                vote: Arc::new(Mutex::new(VoteState {
                    term: 0,
                    voted_for: None,
                })),
                vote_transport: Arc::new(|_, _| Vec::new()),
                members: Arc::new(Mutex::new(Vec::new())),
                sharded: false,
                term: Arc::new(std::sync::atomic::AtomicU64::new(0)),
                state_dir: std::env::temp_dir(),
            },
        )
        .await;
    });
    // Without quorum this would promote after ~4 rounds; with a
    // 1-of-3 minority it must stay standby indefinitely.
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert!(!mounts.publish_active());
    handle.abort();
}

#[tokio::test]
async fn watchdog_quorum_allows_majority_promotion() {
    let mounts = Arc::new(MountRegistry::new(16));
    mounts.set_publish_active(false);
    let counters = Arc::new(MetricsRegistry::default());
    let probe_mounts = mounts.clone();
    let handle = tokio::spawn(async move {
        watch_loop(
            move || async move { vec![None, status(false)] },
            LoopParams {
                mounts: probe_mounts,
                interval: Duration::from_millis(10),
                failover_timeout: Duration::from_millis(35),
                counters,
                own_digest: "digest-a".to_string(),
                own_epoch: 100,
                own_node_id: "node-100".to_string(),
                quorum: Some(true),
                vote: Arc::new(Mutex::new(VoteState {
                    term: 0,
                    voted_for: None,
                })),
                vote_transport: Arc::new(|_, _| {
                    vec![
                        ("node-b".to_string(), true, 1),
                        ("node-c".to_string(), true, 1),
                    ]
                }),
                members: Arc::new(Mutex::new(Vec::new())),
                sharded: false,
                term: Arc::new(std::sync::atomic::AtomicU64::new(0)),
                state_dir: std::env::temp_dir(),
            },
        )
        .await;
    });
    for _ in 0..40 {
        if mounts.publish_active() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(mounts.publish_active());
    handle.abort();
}
#[tokio::test]
async fn watchdog_learns_members_from_peer_heartbeats() {
    let mounts = Arc::new(MountRegistry::new(16));
    mounts.set_publish_active(false);
    let counters = Arc::new(MetricsRegistry::default());
    let members = Arc::new(Mutex::new(Vec::new()));
    let mut advertised = status(false).expect("status fixture");
    advertised.members = vec![
        "http://10.0.0.9:13080".to_string(),
        "http://10.0.0.10:13080".to_string(),
    ];
    let probe_mounts = mounts.clone();
    let learn_mounts = members.clone();
    let handle = tokio::spawn(async move {
        watch_loop(
            move || {
                let advertised = advertised.clone();
                async move { vec![Some(advertised)] }
            },
            LoopParams {
                mounts: probe_mounts,
                interval: Duration::from_millis(10),
                failover_timeout: Duration::from_millis(35),
                counters,
                own_digest: "digest-a".to_string(),
                own_epoch: 100,
                own_node_id: "node-100".to_string(),
                quorum: Some(false),
                vote: Arc::new(Mutex::new(VoteState {
                    term: 0,
                    voted_for: None,
                })),
                vote_transport: Arc::new(|_, _| Vec::new()),
                members: learn_mounts,
                sharded: false,
                term: Arc::new(std::sync::atomic::AtomicU64::new(0)),
                state_dir: std::env::temp_dir(),
            },
        )
        .await;
    });
    tokio::time::sleep(Duration::from_millis(60)).await;
    let known = members
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    assert!(known.contains(&"http://10.0.0.9:13080".to_string()));
    assert!(known.contains(&"http://10.0.0.10:13080".to_string()));
    handle.abort();
}

#[tokio::test]
async fn watchdog_quorum_lease_demotes_isolated_leader() {
    let mounts = Arc::new(MountRegistry::new(16));
    // Starts active (registry default), quorum on, peers
    // unreachable: the lease expires after failover_timeout and
    // the isolated leader demotes itself.
    let counters = Arc::new(MetricsRegistry::default());
    let probe_mounts = mounts.clone();
    let handle = tokio::spawn(async move {
        watch_loop(
            move || async move { vec![None, None] },
            LoopParams {
                mounts: probe_mounts,
                interval: Duration::from_millis(10),
                failover_timeout: Duration::from_millis(35),
                counters,
                own_digest: "digest-a".to_string(),
                own_epoch: 100,
                own_node_id: "node-100".to_string(),
                quorum: Some(true),
                vote: Arc::new(Mutex::new(VoteState {
                    term: 0,
                    voted_for: None,
                })),
                vote_transport: Arc::new(|_, _| Vec::new()),
                members: Arc::new(Mutex::new(Vec::new())),
                sharded: false,
                term: Arc::new(std::sync::atomic::AtomicU64::new(0)),
                state_dir: std::env::temp_dir(),
            },
        )
        .await;
    });
    for _ in 0..40 {
        if !mounts.publish_active() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(!mounts.publish_active());
    handle.abort();
}
#[test]
fn grant_vote_one_vote_per_term_and_persists() {
    let mut record = VoteState {
        term: 0,
        voted_for: None,
    };
    assert!(grant_vote(&mut record, 1, "node-a"));
    assert!(grant_vote(&mut record, 1, "node-a"));
    assert!(!grant_vote(&mut record, 1, "node-b"));
    assert!(!grant_vote(&mut record, 0, "node-b"));
    assert!(grant_vote(&mut record, 2, "node-b"));
    assert_eq!(record.term, 2);
    assert_eq!(record.voted_for.as_deref(), Some("node-b"));
    let root = std::env::temp_dir().join(format!("rtflow-vote-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    persist_vote(&root, &record);
    let loaded = persisted_vote(&root);
    assert_eq!(loaded.term, 2);
    assert_eq!(loaded.voted_for.as_deref(), Some("node-b"));
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn watchdog_quorum_vote_blocks_without_majority() {
    let mounts = Arc::new(MountRegistry::new(16));
    mounts.set_publish_active(false);
    let counters = Arc::new(MetricsRegistry::default());
    let record = Arc::new(Mutex::new(VoteState {
        term: 0,
        voted_for: None,
    }));
    let probe_mounts = mounts.clone();
    let probe_record = record.clone();
    let handle = tokio::spawn(async move {
        watch_loop(
            move || async move { vec![None, status(false)] },
            LoopParams {
                mounts: probe_mounts,
                interval: Duration::from_millis(10),
                failover_timeout: Duration::from_millis(35),
                counters,
                own_digest: "digest-a".to_string(),
                own_epoch: 100,
                own_node_id: "node-100".to_string(),
                quorum: Some(true),
                vote: probe_record,
                vote_transport: Arc::new(|_, _| vec![("node-b".to_string(), false, 1)]),
                members: Arc::new(Mutex::new(Vec::new())),
                sharded: false,
                term: Arc::new(std::sync::atomic::AtomicU64::new(0)),
                state_dir: std::env::temp_dir(),
            },
        )
        .await;
    });
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert!(!mounts.publish_active());
    {
        let record = record
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert!(record.term >= 1);
        assert_eq!(record.voted_for.as_deref(), Some("node-100"));
    }
    handle.abort();
}

#[tokio::test]
async fn watchdog_quorum_vote_adopts_higher_seen_term() {
    let mounts = Arc::new(MountRegistry::new(16));
    mounts.set_publish_active(false);
    let counters = Arc::new(MetricsRegistry::default());
    let record = Arc::new(Mutex::new(VoteState {
        term: 0,
        voted_for: None,
    }));
    let probe_mounts = mounts.clone();
    let probe_record = record.clone();
    let handle = tokio::spawn(async move {
        watch_loop(
            move || async move { vec![None, status(false)] },
            LoopParams {
                mounts: probe_mounts,
                interval: Duration::from_millis(10),
                failover_timeout: Duration::from_millis(35),
                counters,
                own_digest: "digest-a".to_string(),
                own_epoch: 100,
                own_node_id: "node-100".to_string(),
                quorum: Some(true),
                vote: probe_record,
                vote_transport: Arc::new(|_, _| vec![("node-b".to_string(), false, 41)]),
                members: Arc::new(Mutex::new(Vec::new())),
                sharded: false,
                term: Arc::new(std::sync::atomic::AtomicU64::new(0)),
                state_dir: std::env::temp_dir(),
            },
        )
        .await;
    });
    // The peer always rejects at term 41. Without adoption the
    // local vote term would creep 1, 2, 3...; with adoption the
    // next attempt jumps past 41 (and still never promotes).
    // Poll with a deadline instead of one fixed sleep: under
    // full-suite load a single vote cycle can exceed 200ms.
    let mut adopted = false;
    for _ in 0..200 {
        {
            let record = record
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            adopted = record.term >= 41;
        }
        if adopted {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(!mounts.publish_active());
    assert!(adopted, "seen ballot term not adopted within deadline");
    handle.abort();
}

#[test]
fn ha_state_concurrent_mutations_do_not_clobber() {
    let root = std::env::temp_dir().join(format!("rtflow-ha-state-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let node_id = persisted_node_id(&root);
    let mut handles = Vec::new();
    for i in 0..8u64 {
        let dir = root.clone();
        handles.push(std::thread::spawn(move || {
            persist_cluster_term(&dir, 10 + i);
        }));
        let dir = root.clone();
        handles.push(std::thread::spawn(move || {
            persist_vote(
                &dir,
                &VoteState {
                    term: 27,
                    voted_for: Some("node-7".to_string()),
                },
            );
        }));
    }
    for handle in handles {
        handle.join().unwrap();
    }
    persist_cluster_term(&root, 17);
    assert_eq!(persisted_term(&root), 17);
    let vote = persisted_vote(&root);
    assert_eq!(vote.term, 27);
    assert_eq!(vote.voted_for.as_deref(), Some("node-7"));
    assert_eq!(persisted_node_id(&root), node_id);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn rendezvous_owner_is_stable_and_deterministic() {
    let members = ["node-a", "node-b", "node-c"];
    let owner = rendezvous_owner(&members, "/live/cam").expect("owner");
    assert_eq!(owner, rendezvous_owner(&members, "/live/cam").unwrap());
    assert!(members.contains(&owner));
    // Removing a non-owner member does not change ownership.
    let non_owner = members.iter().find(|id| **id != owner).unwrap();
    let shrunk: Vec<&str> = members
        .iter()
        .copied()
        .filter(|id| id != non_owner)
        .collect();
    assert_eq!(rendezvous_owner(&shrunk, "/live/cam"), Some(owner));
    // Removing the owner reassigns to the best remaining member.
    let ownerless: Vec<&str> = members.iter().copied().filter(|id| *id != owner).collect();
    let new_owner = rendezvous_owner(&ownerless, "/live/cam").unwrap();
    assert_ne!(new_owner, owner);
    assert!(ownerless.contains(&new_owner));
    assert!(rendezvous_owner(&[], "/live/cam").is_none());
}
