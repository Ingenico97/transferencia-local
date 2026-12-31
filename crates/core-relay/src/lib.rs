//! Remote access: a connection that this device opens to the relay in the person's own Cloudflare
//! account (`relay-worker/`). Through it come the messages of their assistants on the internet,
//! sealed for this device, and on the PC also what only it can do. It opens no port.
//!
//! The PC and Android share all of this, so that both write the same message in their history and
//! recognise it when they meet at home.

mod client;
mod link;
mod seal;
mod words;

pub use client::{
    Assistant, Call, Caller, Done, Host, Kind, LinkCode, LinkedDevice, Received, RelayClient, RelayStatus,
    RelayView,
};
pub use link::{link_uri, MIN_KEY_LENGTH};
pub use words::{caption, clean_label, with_label};
