//! Deleting on one, some or all devices, over real loopback connections.
mod common;

use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use common::*;
use core_storage::{BlobState, DeletionOutcome, DeletionScope, MessageRecord};
use core_sync::EngineEvent;

const WAIT: Duration = Duration::from_secs(30);

async fn start(name: &str) -> TestNode {
    let node = TestNode::new(name);
    node.engine.start().await.unwrap();
    node
}

/// Paired with each other, and disconnected.
async fn paired<const N: usize>(names: [&str; N]) -> [TestNode; N] {
    let mut nodes = Vec::new();
    for name in names {
        nodes.push(start(name).await);
    }
    for a in 0..N {
        for b in a + 1..N {
            pair_nodes_via_qr(&nodes[a], &nodes[b]).await;
        }
    }
    let all: Vec<&TestNode> = nodes.iter().collect();
    restart_disconnected(&all).await;
    nodes.try_into().ok().unwrap()
}

async fn count(node: &TestNode) -> usize {
    node.engine.list_messages(None, 200).await.unwrap().len()
}

async fn gone(node: &TestNode) {
    eventually("message deleted", async || count(node).await == 0).await;
}

async fn delete(from: &TestNode, msg: &MessageRecord, scope: DeletionScope, files: bool) -> Option<DeletionOutcome> {
    from.engine.delete_message(msg.msg_id, scope, files, None).await.unwrap()
}

fn only(nodes: &[&TestNode]) -> DeletionScope {
    DeletionScope::Devices(nodes.iter().map(|n| n.device_id()).collect())
}

/// `from` learned how the deletion ended on `node`.
async fn answered(from: &TestNode, node: &TestNode) -> DeletionOutcome {
    let id = node.device_id();
    let find = async || {
        let status = from.engine.chat_meta().await.unwrap().deletions.remove(0);
        status.devices.iter().find(|(d, _)| *d == id).and_then(|(_, o)| *o)
    };
    eventually("deletion answered", async || find().await.is_some()).await;
    find().await.unwrap()
}

/// Send a file and wait until every node of `to` holds it.
async fn share_file(from: &TestNode, to: &[&TestNode], seed: u8) -> (MessageRecord, [u8; 32]) {
    let hash = send_file(from, &format!("archivo {seed}.bin"), &sample_data(seed, 200_000)).await;
    for node in to {
        wait_until_blob_state(node, hash, WAIT, |e| e.state == BlobState::Available).await;
    }
    let msg = from.engine.list_messages(None, 200).await.unwrap().pop().unwrap().0;
    (msg, hash)
}

fn files_in(node: &TestNode) -> usize {
    std::fs::read_dir(&node.inbox_dir).unwrap().count()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_device_that_was_off_deletes_when_it_returns_and_a_new_one_never_sees_it() {
    let [pc, phone] = paired(["PC", "Celular"]).await;
    connect_paired_nodes(&pc, &phone).await;
    let (msg, hash) = share_file(&pc, &[&phone], 1).await;
    assert_eq!(files_in(&phone), 1);
    restart_disconnected(&[&pc, &phone]).await;

    // The sender keeps its original even though it is in its inbox folder.
    let here = delete(&pc, &msg, DeletionScope::Everywhere, true).await;
    assert_eq!(here, Some(DeletionOutcome::KeptOwn));
    assert_eq!((count(&pc).await, count(&phone).await), (0, 1));
    assert!(pc.engine.chat_meta().await.unwrap().deletions[0].is_pending());

    connect_paired_nodes(&pc, &phone).await;
    gone(&phone).await;
    assert_eq!(answered(&pc, &phone).await, DeletionOutcome::FileDeleted);
    assert_eq!((files_in(&pc), files_in(&phone)), (1, 0));
    assert!(phone.engine.get_blob(hash).await.unwrap().is_none());
    assert!(phone.engine.chat_meta().await.unwrap().deletions.is_empty(), "only its author lists it");

    let tablet = start("Tablet").await;
    pair_nodes_via_qr(&phone, &tablet).await;
    connect_paired_nodes(&phone, &tablet).await;
    phone.engine.send_text("después".into()).await.unwrap();
    wait_until_message_count(&tablet, 1, WAIT).await;
    assert_eq!(count(&tablet).await, 1);
    assert_eq!(files_in(&tablet), 0);
    // It only obeys who it was paired with. Until then it knows there was a message, not which.
    let missing = || tablet.engine.storage().missing_originals().unwrap().len();
    // The new message can get there before the history, which has its own task.
    eventually("mark received", async || missing() == 1).await;
    assert_eq!(count(&tablet).await, 1);
    pair_nodes_via_qr(&pc, &tablet).await;
    connect_paired_nodes(&pc, &tablet).await;
    eventually("order accepted", async || missing() == 0).await;
    assert_eq!(count(&tablet).await, 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn another_device_relays_while_the_author_is_off() {
    let [pc, phone, tablet] = paired(["PC", "Celular", "Tablet"]).await;
    connect_paired_nodes(&pc, &phone).await;
    connect_paired_nodes(&pc, &tablet).await;
    let (msg, _) = share_file(&pc, &[&phone, &tablet], 2).await;
    phone.engine.stop().await;

    assert_eq!(delete(&pc, &msg, only(&[&phone]), true).await, None);
    eventually("order relayed", async || {
        tablet.engine.storage().deletion_log().unwrap().orders.len() == 1
    })
    .await;
    pc.engine.stop().await;

    phone.engine.start().await.unwrap();
    connect_paired_nodes(&tablet, &phone).await;
    gone(&phone).await;
    eventually("file deleted", async || files_in(&phone) == 0).await;
    assert_eq!((count(&pc).await, count(&tablet).await), (1, 1));
    assert_eq!(files_in(&tablet), 1);

    // The answer also comes back through the tablet.
    eventually("answer relayed", async || {
        tablet.engine.storage().deletion_log().unwrap().results.len() == 1
    })
    .await;
    phone.engine.stop().await;
    pc.engine.start().await.unwrap();
    connect_paired_nodes(&tablet, &pc).await;
    assert_eq!(answered(&pc, &phone).await, DeletionOutcome::FileDeleted);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn four_devices_converge() {
    let [a, b, c, d] = paired(["A", "B", "C", "D"]).await;
    let msg = a.engine.send_text("para dos".into()).await.unwrap();
    let other = a.engine.send_text("para nadie".into()).await.unwrap();
    // A chain: each one only sees its neighbour.
    connect_paired_nodes(&a, &b).await;
    connect_paired_nodes(&b, &c).await;
    connect_paired_nodes(&c, &d).await;
    wait_until_message_count(&d, 2, WAIT).await;

    delete(&d, &msg, only(&[&a, &c]), false).await;
    delete(&a, &other, DeletionScope::Everywhere, false).await;
    for (node, expected) in [(&a, 0), (&b, 1), (&c, 0), (&d, 1)] {
        eventually("converged", async || count(node).await == expected).await;
    }
    for node in [&a, &c] {
        assert_eq!(answered(&d, node).await, DeletionOutcome::Deleted);
    }
    for node in [&b, &c, &d] {
        assert_eq!(answered(&a, node).await, DeletionOutcome::Deleted);
    }
    let digest = |n: &TestNode| n.engine.storage().deletion_log().unwrap().digest();
    eventually("everyone knows the same", async || {
        [&b, &c, &d].iter().all(|n| digest(n) == digest(&a))
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn who_should_keep_a_message_gets_it_even_if_it_met_the_mark_first() {
    let [pc, phone, tablet] = paired(["PC", "Celular", "Tablet"]).await;
    connect_paired_nodes(&pc, &phone).await;
    let (msg, hash) = share_file(&pc, &[&phone], 3).await;
    delete(&phone, &msg, only(&[&phone]), true).await;
    assert_eq!(files_in(&phone), 0);

    connect_paired_nodes(&phone, &tablet).await;
    eventually("mark received", async || {
        tablet.engine.storage().missing_originals().unwrap().len() == 1
    })
    .await;
    assert_eq!(count(&tablet).await, 0);

    connect_paired_nodes(&pc, &tablet).await;
    wait_until_message_count(&tablet, 1, WAIT).await;
    wait_until_blob_state(&tablet, hash, WAIT, |e| e.state == BlobState::Available).await;
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(count(&phone).await, 0, "what was deleted on purpose stays deleted");
    assert_eq!(files_in(&phone), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_order_may_arrive_before_the_message() {
    let [pc, phone, tablet] = paired(["PC", "Celular", "Tablet"]).await;
    let msg = pc.engine.send_text("solo para la tablet".into()).await.unwrap();
    delete(&pc, &msg, only(&[&phone]), false).await;
    connect_paired_nodes(&phone, &tablet).await;
    let mut phone_rx = phone.engine.subscribe();
    connect_paired_nodes(&pc, &phone).await;
    assert_eq!(answered(&pc, &phone).await, DeletionOutcome::Deleted);
    let pc_id = pc.device_id();
    eventually("the number arrived anyway", async || {
        phone.engine.storage().version_vector().unwrap().get(&pc_id) == Some(&1)
    })
    .await;
    assert_eq!(count(&phone).await, 0);
    while let Ok(event) = phone_rx.try_recv() {
        assert!(!matches!(event, EngineEvent::MessageAdded { .. }), "it was never shown");
    }
    // Whoever only met the phone gets it from the PC.
    connect_paired_nodes(&pc, &tablet).await;
    wait_until_message_count(&tablet, 1, WAIT).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_older_version_keeps_talking_and_obeys_once_updated() {
    let pc = start("PC").await;
    let old = TestNode::with_config("Celular", |c| c.max_sync_version = 2);
    old.engine.start().await.unwrap();
    pair_nodes_via_qr(&pc, &old).await;
    connect_paired_nodes(&pc, &old).await;
    let old_id = old.device_id();
    eventually("version remembered", async || {
        pc.engine.chat_meta().await.unwrap().protocols.get(&old_id) == Some(&2)
    })
    .await;

    // Still `localchat/2` in everything else, including the notice of a received file.
    let (msg, hash) = share_file(&pc, &[&old], 4).await;
    eventually("file confirmed", async || {
        let meta = pc.engine.chat_meta().await.unwrap();
        meta.receipts.get(&hash).is_some_and(|who| who.contains(&old_id))
    })
    .await;
    delete(&pc, &msg, DeletionScope::Everywhere, true).await;
    old.engine.send_text("sigo aquí".into()).await.unwrap();
    wait_until_message_count(&pc, 1, WAIT).await;
    assert_eq!(count(&old).await, 2);
    assert!(pc.engine.chat_meta().await.unwrap().deletions[0].is_pending());

    let updated = old.reopen("Celular", |_| {}).await;
    updated.engine.start().await.unwrap();
    connect_paired_nodes(&pc, &updated).await;
    eventually("deleted after updating", async || count(&updated).await == 1).await;
    assert_eq!(answered(&pc, &updated).await, DeletionOutcome::FileDeleted);
    assert_eq!(files_in(&updated), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_file_that_must_not_or_cannot_be_deleted_is_kept_and_explained() {
    let [pc, phone] = paired(["PC", "Celular"]).await;
    connect_paired_nodes(&pc, &phone).await;
    let order = async |seed: u8, prepare: &dyn Fn(&TestNode, &std::path::Path)| {
        let (msg, hash) = share_file(&pc, &[&phone], seed).await;
        let path = phone.engine.get_blob(hash).await.unwrap().unwrap().local_locator;
        prepare(&phone, std::path::Path::new(&path));
        delete(&pc, &msg, only(&[&phone]), true).await;
        let outcome = answered(&pc, &phone).await;
        phone.sink.locked.store(false, Ordering::SeqCst);
        let id = msg.msg_id;
        assert!(phone.engine.storage().get_message(&id).unwrap().unwrap().is_deleted());
        (outcome, std::path::Path::new(&path).exists())
    };
    // Edited without changing its size.
    let edited = order(5, &|_, path| {
        let mut data = std::fs::read(path).unwrap();
        data[7] ^= 1;
        std::fs::write(path, data).unwrap();
    })
    .await;
    assert_eq!(edited, (DeletionOutcome::KeptEdited, true));
    let moved = order(6, &|_, path| std::fs::remove_file(path).unwrap()).await;
    assert_eq!(moved, (DeletionOutcome::FileMissing, false));
    let open = order(7, &|node, _| node.sink.locked.store(true, Ordering::SeqCst)).await;
    assert_eq!(open, (DeletionOutcome::FileFailed, true));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn deleting_stops_a_download_and_leaves_nothing() {
    let [pc, phone] = paired(["PC", "Celular"]).await;
    connect_paired_nodes(&pc, &phone).await;
    let mut rx = phone.engine.subscribe();
    let hash = send_file(&pc, "grande.bin", &sample_data(8, 60_000_000)).await;
    wait_for_event(&mut rx, WAIT, |e| match e {
        EngineEvent::BlobProgress { received_bytes, .. } if received_bytes > 0 => Some(()),
        _ => None,
    })
    .await;
    let msg = pc.engine.list_messages(None, 1).await.unwrap().remove(0).0;
    delete(&pc, &msg, DeletionScope::Everywhere, true).await;
    gone(&phone).await;
    assert_eq!(answered(&pc, &phone).await, DeletionOutcome::Deleted);
    eventually("no leftovers", async || {
        std::fs::read_dir(&phone.staging_dir).unwrap().count() == 0
    })
    .await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(files_in(&phone), 0);
    assert!(!phone
        .engine
        .get_blob(hash)
        .await
        .unwrap()
        .is_some_and(|b| b.state == BlobState::Available));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_file_deleted_while_it_is_being_saved_does_not_come_back() {
    for cancel in [false, true] {
        let [pc, phone] = paired(["PC", "Celular"]).await;
        connect_paired_nodes(&pc, &phone).await;
        let sink = Arc::clone(&phone.sink);
        sink.hold_publications.store(true, Ordering::SeqCst);
        let hash = send_file(&pc, "foto.png", &sample_data(9, 50_000)).await;
        eventually("being saved", async || sink.published.load(Ordering::SeqCst) == 1).await;
        if cancel {
            phone.engine.cancel_transfer(hash).await.unwrap();
        } else {
            let msg = pc.engine.list_messages(None, 1).await.unwrap().remove(0).0;
            delete(&pc, &msg, DeletionScope::Everywhere, true).await;
            gone(&phone).await;
        }
        assert_eq!(files_in(&phone), 1);
        let mut rx = phone.engine.subscribe();
        sink.hold_publications.store(false, Ordering::SeqCst);
        eventually("file removed", async || files_in(&phone) == 0).await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        while let Ok(event) = rx.try_recv() {
            assert!(!matches!(event, EngineEvent::BlobStateChanged { state: BlobState::Available, .. }));
        }
        let blob = phone.engine.get_blob(hash).await.unwrap();
        assert!(!blob.is_some_and(|b| b.state == BlobState::Available));
        assert!(phone.engine.storage().received_files().unwrap().is_empty());
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_revoked_device_cannot_delete_through_another() {
    let [pc, phone, tablet] = paired(["PC", "Celular", "Tablet"]).await;
    connect_paired_nodes(&pc, &phone).await;
    connect_paired_nodes(&phone, &tablet).await;
    let (msg, _) = share_file(&pc, &[&phone, &tablet], 3).await;
    pc.engine.revoke_peer(tablet.device_id()).await.unwrap();

    // The tablet gives its orders in the name of each of the others, and with an invented one.
    tablet.engine.stop().await;
    let real = tablet.engine.storage();
    real.issue_deletion(&msg.msg_id, DeletionScope::Everywhere, true, None).unwrap().unwrap();
    let order = real.deletion_log().unwrap().orders.remove(0);
    let forged: Vec<_> = [phone.device_id(), [9; 16]]
        .into_iter()
        .enumerate()
        .map(|(i, issuer)| core_storage::DeletionOrder { order_id: [i as u8 + 1; 16], issuer, ..order.clone() })
        .collect();
    let log = core_storage::DeletionLog { orders: forged, results: Vec::new() };
    let (applied, changed) = phone.engine.storage().receive_deletions(&log).unwrap();
    assert!(applied.is_empty() && !changed, "the phone does not even pass them on");
    let own = core_storage::DeletionOrder { order_id: [5; 16], issuer: pc.device_id(), ..order };
    let log = core_storage::DeletionLog { orders: vec![own], results: Vec::new() };
    assert!(!pc.engine.storage().receive_deletions(&log).unwrap().1);
    assert_eq!((count(&pc).await, count(&phone).await), (1, 1));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_file_left_to_delete_is_deleted_when_the_app_opens_again() {
    let [pc, phone] = paired(["PC", "Celular"]).await;
    connect_paired_nodes(&pc, &phone).await;
    let (msg, _) = share_file(&pc, &[&phone], 9).await;
    pc.engine.stop().await;
    phone.engine.stop().await;
    delete(&pc, &msg, only(&[&phone]), true).await;
    // The app closes right after the message is gone, before touching the file.
    let log = pc.engine.storage().deletion_log().unwrap();
    phone.engine.storage().receive_deletions(&log).unwrap();
    assert_eq!((count(&phone).await, files_in(&phone)), (0, 1));

    let phone = phone.reopen("Celular", |_| {}).await;
    phone.engine.start().await.unwrap();
    eventually("file deleted", async || files_in(&phone) == 0).await;
    pc.engine.start().await.unwrap();
    connect_paired_nodes(&pc, &phone).await;
    assert_eq!(answered(&pc, &phone).await, DeletionOutcome::FileDeleted);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn deleting_here_says_how_it_ended() {
    let [pc, phone] = paired(["PC", "Celular"]).await;
    connect_paired_nodes(&pc, &phone).await;
    let (first, hash) = share_file(&pc, &[&phone], 10).await;
    let path = phone.engine.get_blob(hash).await.unwrap().unwrap().local_locator;
    phone.sink.locked.store(true, Ordering::SeqCst);
    let here = only(&[&phone]);
    let done = phone.engine.delete_message(first.msg_id, here.clone(), true, Some(path)).await.unwrap();
    assert_eq!(done, Some(DeletionOutcome::FileFailed));
    phone.sink.locked.store(false, Ordering::SeqCst);

    let (second, _) = share_file(&pc, &[&phone], 11).await;
    assert_eq!(delete(&phone, &second, here, true).await, Some(DeletionOutcome::FileDeleted));
    assert_eq!((count(&phone).await, count(&pc).await), (0, 2));
}

/// Everything `rx` has seen so far, failing if the channel overflowed.
fn removals(rx: &mut tokio::sync::broadcast::Receiver<EngineEvent>) -> Vec<usize> {
    use tokio::sync::broadcast::error::TryRecvError;
    let mut sizes = Vec::new();
    loop {
        match rx.try_recv() {
            Ok(EngineEvent::MessagesRemoved { msg_ids }) => sizes.push(msg_ids.len()),
            Ok(_) => {}
            Err(TryRecvError::Lagged(n)) => panic!("{n} events lost"),
            Err(_) => return sizes,
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn deleting_more_messages_than_events_fit_loses_none() {
    let [pc, phone] = paired(["PC", "Celular"]).await;
    let mut ids = Vec::new();
    for n in 0..400 {
        ids.push(pc.engine.send_text(format!("mensaje {n}")).await.unwrap().msg_id);
    }
    connect_paired_nodes(&pc, &phone).await;
    let last = *ids.last().unwrap();
    eventually("history received", async || {
        phone.engine.storage().get_message(&last).unwrap().is_some()
    })
    .await;

    let (mut pc_rx, mut phone_rx) = (pc.engine.subscribe(), phone.engine.subscribe());
    let done = pc.engine.delete_messages(ids, DeletionScope::Everywhere, true).await.unwrap();
    assert_eq!((done.count, done.here.len()), (400, 400));
    gone(&phone).await;
    eventually("every answer back", async || {
        let meta = pc.engine.chat_meta().await.unwrap();
        meta.deletions.len() == 400 && meta.deletions.iter().all(|d| !d.is_pending())
    })
    .await;
    assert_eq!(count(&pc).await, 0);
    assert_eq!(removals(&mut pc_rx), [400]);
    assert_eq!(removals(&mut phone_rx), [400]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_batch_deletes_received_files_and_keeps_edited_ones() {
    let [pc, phone] = paired(["PC", "Celular"]).await;
    connect_paired_nodes(&pc, &phone).await;
    let (good, _) = share_file(&pc, &[&phone], 21).await;
    // The same file sent twice.
    let (twin, _) = share_file(&pc, &[&phone], 21).await;
    let (edited, hash) = share_file(&pc, &[&phone], 22).await;
    let path = phone.engine.get_blob(hash).await.unwrap().unwrap().local_locator;
    let mut data = std::fs::read(&path).unwrap();
    data[7] ^= 1;
    std::fs::write(&path, data).unwrap();
    eventually("all three there", async || count(&phone).await == 3).await;

    let ids = vec![edited.msg_id, twin.msg_id, good.msg_id];
    let done = phone.engine.delete_messages(ids, only(&[&phone]), true).await.unwrap();
    let mut here = done.here;
    here.sort_by_key(|o| o.code());
    assert_eq!(
        here,
        [DeletionOutcome::Deleted, DeletionOutcome::FileDeleted, DeletionOutcome::KeptEdited]
    );
    assert_eq!((files_in(&phone), std::path::Path::new(&path).exists()), (1, true));
    assert_eq!(count(&pc).await, 3);
}
