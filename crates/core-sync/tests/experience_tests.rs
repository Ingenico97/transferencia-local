//! Deliveries, cancelling, deleting and names, over real loopback connections.
mod common;

use std::time::Duration;

use common::*;
use core_storage::BlobState;
use core_sync::EngineEvent;

const WAIT: Duration = Duration::from_secs(10);

async fn pair() -> (TestNode, TestNode) {
    let (a, b) = (TestNode::new("PC"), TestNode::new("Celular"));
    a.engine.start().await.unwrap();
    b.engine.start().await.unwrap();
    pair_nodes_via_qr(&a, &b).await;
    connect_paired_nodes(&a, &b).await;
    (a, b)
}

async fn eventually(what: &str, mut check: impl AsyncFnMut() -> bool) {
    let deadline = tokio::time::Instant::now() + WAIT;
    while !check().await {
        assert!(tokio::time::Instant::now() < deadline, "timed out: {what}");
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn messages_and_files_are_confirmed() {
    let (a, b) = pair().await;
    let sent = a.engine.send_text("hola".into()).await.unwrap();
    let b_id = b.device_id();
    eventually("text confirmed", async || {
        a.engine.chat_meta().await.unwrap().acks.get(&b_id) == Some(&sent.origin_seq)
    })
    .await;

    let hash = send_file(&a, "químico.bin", &sample_data(1, 300_000)).await;
    eventually("file confirmed", async || {
        a.engine
            .chat_meta()
            .await
            .unwrap()
            .receipts
            .get(&hash)
            .is_some_and(|who| who.contains(&b_id))
    })
    .await;
    assert!(b.inbox_dir.join("químico.bin").exists());

    // Written while disconnected: confirmed after reconnecting.
    restart_disconnected(&[&a, &b]).await;
    let late = a.engine.send_text("sin conexión".into()).await.unwrap();
    let acked = a.engine.chat_meta().await.unwrap().acks[&b_id];
    assert!(acked < late.origin_seq);
    connect_paired_nodes(&a, &b).await;
    eventually("late text confirmed", async || {
        a.engine.chat_meta().await.unwrap().acks[&b_id] == late.origin_seq
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_file_the_other_could_not_save_is_not_delivered() {
    let (a, b) = pair().await;
    b.sink.fail_publications.store(1, std::sync::atomic::Ordering::SeqCst);
    let mut b_rx = b.engine.subscribe();
    let hash = send_file(&a, "foto.bin", &sample_data(9, 200_000)).await;
    wait_for_event(&mut b_rx, WAIT, |e| match e {
        EngineEvent::BlobDownloadFailed { .. } => Some(()),
        _ => None,
    })
    .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(a.engine.chat_meta().await.unwrap().receipts.is_empty());

    b.engine.retry_blob_download(hash).await.unwrap();
    eventually("delivered after retrying", async || {
        a.engine.chat_meta().await.unwrap().receipts.contains_key(&hash)
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_long_history_is_not_sent_over_and_over() {
    let (a, b) = pair().await;
    restart_disconnected(&[&a, &b]).await;
    for i in 0..500 {
        a.engine.send_text(format!("mensaje {i}")).await.unwrap();
    }
    connect_paired_nodes(&a, &b).await;
    wait_until_message_count(&b, 200, WAIT).await;
    let b_id = b.device_id();
    eventually("history confirmed", async || {
        a.engine.chat_meta().await.unwrap().acks.get(&b_id) == Some(&500)
    })
    .await;
    assert_eq!(b.engine.storage().version_vector().unwrap()[&a.device_id()], 500);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancelled_send_stops_and_can_be_retried() {
    let (a, b) = pair().await;
    let mut a_rx = a.engine.subscribe();
    let hash = send_file(&a, "grande.bin", &sample_data(2, 60_000_000)).await;
    wait_for_event(&mut a_rx, WAIT, |e| match e {
        EngineEvent::UploadProgress { sent_bytes, .. } if sent_bytes > 0 => Some(()),
        _ => None,
    })
    .await;
    a.engine.cancel_transfer(hash).await.unwrap();
    let completed = wait_for_event(&mut a_rx, WAIT, |e| match e {
        EngineEvent::UploadEnded { completed, .. } => Some(completed),
        _ => None,
    })
    .await;
    assert!(!completed);
    wait_until_blob_state(&b, hash, WAIT, |e| e.state == BlobState::UnavailableAtSource).await;
    assert!(a.engine.chat_meta().await.unwrap().cancelled.contains(&hash));

    a.engine.retry_blob_download(hash).await.unwrap();
    wait_until_blob_state(&b, hash, WAIT, |e| e.state == BlobState::Available).await;
    assert!(a.engine.chat_meta().await.unwrap().cancelled.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancelled_download_stays_cancelled_until_retried() {
    let (a, b) = pair().await;
    let mut b_rx = b.engine.subscribe();
    let hash = send_file(&a, "grande.bin", &sample_data(3, 60_000_000)).await;
    wait_for_event(&mut b_rx, WAIT, |e| match e {
        EngineEvent::BlobProgress { received_bytes, .. } if received_bytes > 0 => Some(()),
        _ => None,
    })
    .await;
    b.engine.cancel_transfer(hash).await.unwrap();
    tokio::time::sleep(Duration::from_millis(500)).await;

    // Neither reconnecting nor restarting brings it back by itself.
    restart_disconnected(&[&a, &b]).await;
    connect_paired_nodes(&a, &b).await;
    tokio::time::sleep(Duration::from_millis(700)).await;
    let entry = b.engine.get_blob(hash).await.unwrap().unwrap();
    assert!(matches!(entry.state, BlobState::Partial { .. }), "{:?}", entry.state);

    b.engine.retry_blob_download(hash).await.unwrap();
    wait_until_blob_state(&b, hash, WAIT, |e| e.state == BlobState::Available).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn deleted_everywhere_never_reaches_a_new_device() {
    let (a, b) = pair().await;
    let secret = a.engine.send_text("secreto".into()).await.unwrap();
    let hash = send_file(&a, "secreto.bin", &sample_data(4, 50_000)).await;
    a.engine.send_text("esto se queda".into()).await.unwrap();
    wait_until_message_count(&b, 3, WAIT).await;
    wait_until_blob_state(&b, hash, WAIT, |e| e.state == BlobState::Available).await;

    let file_msg = a.engine.list_messages(None, 10).await.unwrap()[1].0.msg_id;
    for node in [&a, &b] {
        assert!(node.engine.delete_message(secret.msg_id).await.unwrap().is_none());
        let path = node.engine.delete_message(file_msg).await.unwrap();
        assert!(path.unwrap().ends_with("secreto.bin"));
        assert_eq!(node.engine.list_messages(None, 10).await.unwrap().len(), 1);
    }

    let c = TestNode::new("Tablet");
    c.engine.start().await.unwrap();
    pair_nodes_via_qr(&a, &c).await;
    connect_paired_nodes(&a, &c).await;
    wait_until_message_count(&c, 1, WAIT).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(c.engine.list_messages(None, 10).await.unwrap().len(), 1);
    assert!(c.engine.get_blob(hash).await.unwrap().is_none());
    assert_eq!(std::fs::read_dir(&c.inbox_dir).unwrap().count(), 0);

    // Sending the same file again after deleting it works.
    let again = send_file(&a, "secreto.bin", &sample_data(4, 50_000)).await;
    assert_eq!(again, hash);
    for node in [&b, &c] {
        wait_until_blob_state(node, hash, WAIT, |e| e.state == BlobState::Available).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn names_and_nicknames() {
    let (a, b) = pair().await;
    b.engine.set_display_name("Galaxy de Nico".into()).await.unwrap();
    assert_eq!(b.engine.local_info().display_name, "Galaxy de Nico");
    connect_paired_nodes(&a, &b).await;
    eventually("announced name", async || {
        a.engine.list_peers().await.unwrap()[0].display_name == "Galaxy de Nico"
    })
    .await;

    a.engine.set_nickname(b.device_id(), "Mi celu".into()).await.unwrap();
    let peer = a.engine.list_peers().await.unwrap().remove(0);
    assert_eq!((peer.display_name.as_str(), peer.device_name.as_str()), ("Mi celu", "Galaxy de Nico"));
    a.engine.set_nickname(b.device_id(), String::new()).await.unwrap();
    assert_eq!(a.engine.list_peers().await.unwrap()[0].display_name, "Galaxy de Nico");
}
