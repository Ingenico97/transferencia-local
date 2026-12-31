//! The whole way, with a relay running and nothing imitated but the assistant:
//!
//! ```powershell
//! cd relay-worker; npx.cmd wrangler dev --port 8799 --var OWNER_KEY:…
//! $env:RELAY = 'http://localhost:8799'; $env:OWNER_KEY = '…'; cargo test -p core-relay --test real_relay -- --ignored
//! ```
//!
//! It links a PC to that relay in the place of the one it had: never use it with the real one.

#[path = "../../core-sync/tests/common/mod.rs"]
mod common;

use std::io;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::*;
use core_relay::{Host, Kind, RelayClient, RelayStatus};
use core_storage::{DeletionOutcome, DeletionScope, MessageBody};

#[derive(Default)]
struct MemoryHost(Mutex<Option<Vec<u8>>>);

impl Host for MemoryHost {
    fn save(&self, credentials: Option<&[u8]>) -> io::Result<()> {
        *self.0.lock().unwrap() = credentials.map(<[u8]>::to_vec);
        Ok(())
    }
}

struct Device {
    node: TestNode,
    host: Arc<MemoryHost>,
    kind: Kind,
    client: Option<RelayClient>,
}

impl Device {
    fn new(name: &str, kind: Kind) -> Self {
        let mut device = Self { node: TestNode::new(name), host: Arc::default(), kind, client: None };
        device.turn_on();
        device
    }

    fn turn_on(&mut self) {
        let saved = self.host.0.lock().unwrap().clone();
        let host = Arc::clone(&self.host) as Arc<dyn Host>;
        let rt = tokio::runtime::Handle::current();
        let client = RelayClient::new(&rt, self.node.engine.clone(), host, self.kind, saved.as_deref());
        client.set(true);
        self.client = Some(client);
    }

    async fn turn_off(&mut self) {
        self.client.take().unwrap().close().await;
    }

    fn client(&self) -> &RelayClient {
        self.client.as_ref().unwrap()
    }

    async fn connected(&self) {
        eventually("connected", async || self.client().view().status == RelayStatus::On).await;
    }

    async fn has(&self, messages: usize) {
        wait_until_message_count(&self.node, messages, Duration::from_secs(20)).await;
    }

    async fn history(&self) -> Vec<core_storage::MessageRecord> {
        self.node.engine.list_messages(None, 200).await.unwrap().into_iter().map(|(m, _)| m).collect()
    }

    fn files(&self) -> usize {
        std::fs::read_dir(&self.node.inbox_dir).unwrap().count()
    }
}

fn assistant(args: &[&str]) -> String {
    let script = concat!(env!("CARGO_MANIFEST_DIR"), "/../../relay-worker/test/assistant.mjs");
    let out = Command::new("node").arg(script).arg(std::env::var("RELAY").unwrap()).args(args).output().unwrap();
    assert!(out.status.success(), "{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    String::from_utf8(out.stdout).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs a relay running"]
async fn an_assistant_reaches_both_without_repeating_anything() {
    let relay = std::env::var("RELAY").unwrap();
    assert!(!relay.contains("//transferencia-local."), "that is the real one");
    let mut pc = Device::new("PC de prueba", Kind::Pc);
    pc.client().link_with_key(&relay, &std::env::var("OWNER_KEY").unwrap()).unwrap();
    pc.connected().await;
    pc.client().new_code();
    eventually("a code", async || pc.client().view().code.is_some()).await;
    let phone = Device::new("Celular de prueba", Kind::Android);
    phone.client().link_with_uri(&pc.client().view().code.unwrap().uri).unwrap();
    phone.connected().await;
    eventually("the code is put away", async || pc.client().view().code.is_none()).await;

    // With the PC off, and nothing in common but the relay.
    pc.turn_off().await;
    let access = assistant(&["link", "Claude"]);
    let before = phone.history().await.len();
    let said = assistant(&[&access, "enviar_mensaje", r##"{"texto":"# Hola 👋"}"##]);
    assert!(said.contains("Celular de prueba") && said.contains("pendiente_en"), "{said}");
    let file = r#"{"modo":"contenido_nube","nombre":"notas ñ.txt","contenido_texto":"uno\ndos","comentario":"mira"}"#;
    assistant(&[&access, "enviar_archivo", file]);
    phone.has(before + 2).await;
    eventually("the file", async || phone.files() == 1).await;
    let got = phone.history().await;
    assert!(matches!(&got[before].body, MessageBody::Text { content } if content == "[Claude]\n# Hola 👋"));
    let read = std::fs::read_to_string(phone.node.inbox_dir.join("notas ñ.txt")).unwrap();
    assert_eq!(read, "uno\ndos");

    // The PC comes back.
    pc.turn_on();
    pc.has(before + 2).await;
    eventually("the file in the PC", async || pc.files() == 1).await;
    assert_eq!(pc.history().await, got);

    // And they meet at home.
    pc.node.engine.start().await.unwrap();
    phone.node.engine.start().await.unwrap();
    pair_nodes_via_qr(&pc.node, &phone.node).await;
    connect_paired_nodes(&pc.node, &phone.node).await;
    assistant(&[&access, "enviar_mensaje", r#"{"texto":"en casa"}"#]);
    pc.has(before + 3).await;
    phone.has(before + 3).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(pc.history().await, phone.history().await);
    assert_eq!((pc.history().await.len(), pc.files(), phone.files()), (before + 3, 1, 1));

    let deleted = pc.node.engine.delete_message(got[before + 1].msg_id, DeletionScope::Everywhere, true, None).await;
    assert_eq!(deleted.unwrap(), Some(DeletionOutcome::FileDeleted));
    eventually("deleted in both", async || (pc.files(), phone.files()) == (0, 0)).await;

    let id = phone.client().view().device_id.unwrap();
    pc.client().remove_device(id);
    eventually("the phone is out", async || phone.client().view().status == RelayStatus::NotLinked).await;
}
