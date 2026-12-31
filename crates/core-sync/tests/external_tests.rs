//! The same message through the relay and through the home network, in any order.
mod common;

use std::sync::atomic::Ordering;
use std::time::Duration;

use common::*;
use core_storage::{BlobState, DeletionOutcome, DeletionScope, DeviceId};
use core_sync::{ExternalContent, ExternalMessage};

const WAIT: Duration = Duration::from_secs(30);
const RELAY: DeviceId = [9; 16];

fn message(seq: u64, content: ExternalContent) -> ExternalMessage {
    let created_at_ms = 1_798_740_000_000 + seq;
    let mut msg_id = [7u8; 16];
    msg_id[..6].copy_from_slice(&created_at_ms.to_be_bytes()[2..]);
    msg_id[6] = 0x70;
    msg_id[8] = 0x80;
    ExternalMessage { origin: RELAY, seq, msg_id, created_at_ms, content }
}

fn text(seq: u64) -> ExternalMessage {
    message(seq, ExternalContent::Text(format!("[Claude] {seq}")))
}

fn file(seq: u64, seed: u8) -> ExternalMessage {
    let bytes = sample_data(seed, 200_000);
    let name = format!("informe {seed}.pdf");
    message(seq, ExternalContent::File { name, caption: Some("[Claude]".into()), bytes })
}

fn hash_of(message: &ExternalMessage) -> [u8; 32] {
    match &message.content {
        ExternalContent::File { bytes, .. } => *blake3::hash(bytes).as_bytes(),
        _ => panic!("not a file"),
    }
}

async fn paired() -> (TestNode, TestNode) {
    let (pc, phone) = (TestNode::new("PC"), TestNode::new("Celular"));
    pc.engine.start().await.unwrap();
    phone.engine.start().await.unwrap();
    pair_nodes_via_qr(&pc, &phone).await;
    restart_disconnected(&[&pc, &phone]).await;
    (pc, phone)
}

async fn count(node: &TestNode) -> usize {
    node.engine.list_messages(None, 200).await.unwrap().len()
}

fn files_in(node: &TestNode) -> usize {
    std::fs::read_dir(&node.inbox_dir).unwrap().count()
}

fn parts_in(node: &TestNode) -> usize {
    let all = std::fs::read_dir(&node.staging_dir).unwrap();
    all.filter(|f| f.as_ref().unwrap().path().extension().is_some_and(|e| e == "part")).count()
}

/// Everything that either of them has, once they have met.
async fn same_history(a: &TestNode, b: &TestNode, messages: usize) {
    eventually("same history", async || {
        let of = async |n: &TestNode| -> Vec<_> {
            n.engine.list_messages(None, 200).await.unwrap().into_iter().map(|(m, _)| m).collect()
        };
        let (a, b) = (of(a).await, of(b).await);
        a.len() == messages && a == b
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn both_got_it_from_the_relay_before_meeting() {
    let (pc, phone) = paired().await;
    for node in [&pc, &phone] {
        for m in [text(1), file(2, 1), text(3)] {
            node.engine.ingest_external(m).await.unwrap();
        }
        assert_eq!((count(node).await, files_in(node), parts_in(node)), (3, 1, 0));
    }
    connect_paired_nodes(&pc, &phone).await;
    phone.engine.send_text("hola".into()).await.unwrap();
    same_history(&pc, &phone, 4).await;
    assert_eq!((files_in(&pc), files_in(&phone)), (1, 1));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn one_gets_it_at_home_and_then_from_the_relay() {
    let (pc, phone) = paired().await;
    let sent = file(2, 2);
    phone.engine.ingest_external(text(1)).await.unwrap();
    phone.engine.ingest_external(sent.clone()).await.unwrap();
    connect_paired_nodes(&pc, &phone).await;
    wait_until_blob_state(&pc, hash_of(&sent), WAIT, |e| e.state == BlobState::Available).await;

    let progress = pc.engine.external_progress(RELAY).await.unwrap();
    assert_eq!((progress.have, progress.without_file), (2, vec![]));
    for m in [text(1), sent] {
        pc.engine.ingest_external(m).await.unwrap();
    }
    pc.engine.ingest_external(text(3)).await.unwrap();
    same_history(&pc, &phone, 3).await;
    assert_eq!((files_in(&pc), pc.sink.published.load(Ordering::SeqCst)), (1, 1));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn both_ways_at_once_save_a_single_file() {
    let (pc, phone) = paired().await;
    connect_paired_nodes(&pc, &phone).await;
    for seq in 1..=6 {
        let sent = file(seq, seq as u8);
        let (a, b) = tokio::join!(pc.engine.ingest_external(sent.clone()), phone.engine.ingest_external(sent));
        a.unwrap();
        b.unwrap();
    }
    same_history(&pc, &phone, 6).await;
    // Whatever was going to be downloaded in vain has had time to be.
    tokio::time::sleep(Duration::from_millis(500)).await;
    for node in [&pc, &phone] {
        assert_eq!((files_in(node), node.sink.published.load(Ordering::SeqCst), parts_in(node)), (6, 6, 0));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_file_that_could_not_be_saved_is_still_missing() {
    let node = TestNode::new("Celular");
    node.engine.start().await.unwrap();
    node.sink.fail_publications.store(1, Ordering::SeqCst);
    let sent = file(1, 3);
    assert!(node.engine.ingest_external(sent.clone()).await.is_err());
    let progress = node.engine.external_progress(RELAY).await.unwrap();
    assert_eq!((progress.have, progress.without_file), (1, vec![1]));

    node.engine.ingest_external(sent).await.unwrap();
    let progress = node.engine.external_progress(RELAY).await.unwrap();
    assert_eq!((progress.have, progress.without_file), (1, vec![]));
    assert_eq!((count(&node).await, files_in(&node), parts_in(&node)), (1, 1, 0));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_empty_mark_is_filled_at_home() {
    let (pc, phone) = paired().await;
    phone.engine.ingest_external(text(1)).await.unwrap();
    phone.engine.ingest_external(text(2)).await.unwrap();
    // The PC was off for more than a week.
    pc.engine.ingest_external(message(1, ExternalContent::Mark)).await.unwrap();
    assert_eq!(count(&pc).await, 0);
    assert!(pc.engine.ingest_external(text(3)).await.is_err(), "it never leaves a gap");
    connect_paired_nodes(&pc, &phone).await;
    same_history(&pc, &phone, 2).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn deleting_everywhere_deletes_its_files() {
    let (pc, phone) = paired().await;
    let sent = file(1, 4);
    for node in [&pc, &phone] {
        node.engine.ingest_external(sent.clone()).await.unwrap();
    }
    connect_paired_nodes(&pc, &phone).await;
    let here = pc.engine.delete_message(sent.msg_id, DeletionScope::Everywhere, true, None).await.unwrap();
    assert_eq!(here, Some(DeletionOutcome::FileDeleted));
    eventually("deleted there", async || files_in(&phone) == 0 && count(&phone).await == 0).await;

    // The relay did not know: it stays deleted.
    phone.engine.ingest_external(sent.clone()).await.unwrap();
    assert_eq!((count(&phone).await, files_in(&phone)), (0, 0));
    assert_eq!(phone.engine.external_progress(RELAY).await.unwrap().without_file, [] as [u64; 0]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nobody_speaks_for_a_device_of_the_network() {
    let (pc, phone) = paired().await;
    for origin in [pc.device_id(), phone.device_id()] {
        let forged = ExternalMessage { origin, ..text(1) };
        assert!(pc.engine.ingest_external(forged).await.is_err());
    }
    assert_eq!(count(&pc).await, 0);
}
