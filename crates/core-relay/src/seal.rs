//! Opens what the relay sealed for this device. How it is done is written in
//! `relay-worker/src/seal.ts`.

use base64::prelude::{Engine as _, BASE64_STANDARD};
use ring::{aead, hkdf};
use serde::Deserialize;
use x25519_dalek::{PublicKey, StaticSecret};
use zeroize::Zeroizing;

const INFO: &[u8] = b"transferencia-local/relay/1";

/// What comes in clear in front of an item.
#[derive(Debug, Deserialize)]
pub struct ItemHead {
    pub seq: u64,
    pub msg_id: String,
    pub created_at_ms: u64,
    pub epk: String,
    pub key: String,
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ContentHead {
    Text {
        label: String,
        text: String,
    },
    File {
        label: String,
        name: String,
        comment: Option<String>,
    },
}

/// Split a JSON head, with its length before it, from what follows.
pub fn split_head<'a, T: Deserialize<'a>>(bytes: &'a [u8]) -> Option<(T, &'a [u8])> {
    let (length, rest) = bytes.split_first_chunk::<4>()?;
    let (head, rest) = rest.split_at_checked(u32::from_be_bytes(*length) as usize)?;
    Some((serde_json::from_slice(head).ok()?, rest))
}

pub fn id_from_hex(text: &str) -> Option<[u8; 16]> {
    hex::decode(text).ok()?.try_into().ok()
}

fn decrypt(key: &[u8], about: &[u8], sealed: &[u8]) -> Option<Zeroizing<Vec<u8>>> {
    let key = aead::LessSafeKey::new(aead::UnboundKey::new(&aead::AES_256_GCM, key).ok()?);
    let mut data = Zeroizing::new(sealed.to_vec());
    let nonce = aead::Nonce::assume_unique_for_key([0; aead::NONCE_LEN]);
    let length = key.open_in_place(nonce, aead::Aad::from(about), &mut data).ok()?.len();
    data.truncate(length);
    Some(data)
}

/// The content of an item, or `None` if it was not sealed for this key or was changed.
pub fn open(relay_id: &[u8; 16], secret: &StaticSecret, head: &ItemHead, sealed: &[u8]) -> Option<Zeroizing<Vec<u8>>> {
    let mut about = Vec::with_capacity(40);
    about.extend(relay_id);
    about.extend(id_from_hex(&head.msg_id)?);
    about.extend(head.created_at_ms.to_be_bytes());

    let epk: [u8; 32] = BASE64_STANDARD.decode(&head.epk).ok()?.try_into().ok()?;
    let shared = secret.diffie_hellman(&PublicKey::from(epk));
    if !shared.was_contributory() {
        return None;
    }
    let mut salt = epk.to_vec();
    salt.extend(PublicKey::from(secret).as_bytes());
    let mut wrap = Zeroizing::new([0u8; 32]);
    hkdf::Salt::new(hkdf::HKDF_SHA256, &salt)
        .extract(shared.as_bytes())
        .expand(&[INFO], hkdf::HKDF_SHA256)
        .and_then(|okm| okm.fill(&mut *wrap))
        .ok()?;
    let once = decrypt(&*wrap, &about, &BASE64_STANDARD.decode(&head.key).ok()?)?;
    decrypt(&once, &about, sealed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    #[test]
    fn opens_what_the_relay_seals_and_nothing_changed() {
        let v: Value = serde_json::from_str(include_str!("../../../testdata/relay_seal.json")).unwrap();
        let bytes = |v: &Value| BASE64_STANDARD.decode(v.as_str().unwrap()).unwrap();
        let secret = StaticSecret::from(<[u8; 32]>::try_from(bytes(&v["device"]["private_key"])).unwrap());
        assert_eq!(PublicKey::from(&secret).as_bytes().as_slice(), bytes(&v["device"]["public_key"]));
        let relay_id = id_from_hex(v["relay_id"].as_str().unwrap()).unwrap();
        let head = || serde_json::from_value::<ItemHead>(v["item"].clone()).unwrap();
        let data = bytes(&v["item"]["data"]);

        let content = open(&relay_id, &secret, &head(), &data).unwrap();
        let (what, file) = split_head::<ContentHead>(&content).unwrap();
        assert_eq!(what, serde_json::from_value(v["head"].clone()).unwrap());
        assert_eq!(file, bytes(&v["file"]));

        let mut changed = data.clone();
        changed[0] ^= 1;
        assert!(open(&relay_id, &secret, &head(), &changed).is_none());
        assert!(open(&[0; 16], &secret, &head(), &data).is_none());
        assert!(open(&relay_id, &StaticSecret::from([7; 32]), &head(), &data).is_none());
        let later = ItemHead { created_at_ms: head().created_at_ms + 1, ..head() };
        assert!(open(&relay_id, &secret, &later, &data).is_none());
        let useless = ItemHead { epk: BASE64_STANDARD.encode([0; 32]), ..head() };
        assert!(open(&relay_id, &secret, &useless, &data).is_none());
    }

    #[test]
    fn heads_cut_short_are_refused() {
        for bytes in [&b""[..], &[0, 0, 0], &[0, 0, 0, 9, b'{'], &[255; 8]] {
            assert!(split_head::<Value>(bytes).is_none());
        }
    }
}
