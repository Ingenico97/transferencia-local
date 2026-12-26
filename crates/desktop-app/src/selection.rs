//! Several messages chosen at once. `android/.../ChatSelection.kt` follows the same rules.

use std::collections::BTreeSet;

use core_storage::{MessageBody, MessageRecord};

type MsgId = [u8; 16];

#[derive(Debug, Default)]
pub struct Selection {
    ids: BTreeSet<MsgId>,
    /// Last message touched, where a range starts.
    anchor: Option<MsgId>,
}

impl Selection {
    pub fn is_active(&self) -> bool {
        !self.ids.is_empty()
    }

    pub fn len(&self) -> usize {
        self.ids.len()
    }

    pub fn contains(&self, id: &MsgId) -> bool {
        self.ids.contains(id)
    }

    pub fn clear(&mut self) {
        *self = Self::default();
    }

    pub fn toggle(&mut self, id: MsgId) {
        if !self.ids.remove(&id) {
            self.ids.insert(id);
        }
        self.anchor = Some(id);
    }

    /// Adds everything between the last message touched and `id`, in the order of `shown`.
    pub fn extend_to(&mut self, id: MsgId, shown: &[MsgId]) {
        let place = |wanted: MsgId| shown.iter().position(|x| *x == wanted);
        let Some(to) = place(id) else { return };
        let from = self.anchor.and_then(place).unwrap_or(to);
        self.ids.extend(&shown[from.min(to)..=from.max(to)]);
        // The anchor stays, so another Shift+Click measures from the same place.
        self.anchor = Some(shown[from]);
    }

    /// Forgets what is no longer on the list: deleted, or hidden by a filter.
    pub fn keep_only(&mut self, shown: &[MsgId]) {
        if !self.is_active() {
            return;
        }
        let shown: BTreeSet<&MsgId> = shown.iter().collect();
        self.ids.retain(|id| shown.contains(id));
        if self.anchor.is_some_and(|id| !shown.contains(&id)) {
            self.anchor = None;
        }
    }
}

/// Text of the messages, which must come in the order of the chat: a blank line between them and
/// nothing about who or when. A file is its name, and its caption below.
pub fn copy_text<'a>(messages: impl Iterator<Item = (&'a MessageRecord, Option<&'a str>)>) -> String {
    let parts: Vec<String> = messages
        .map(|(record, file_name)| match &record.body {
            MessageBody::Text { content } => content.trim_end().to_owned(),
            MessageBody::Attachment(meta) => {
                let name = file_name.unwrap_or(&meta.sanitized_name);
                match meta.caption.as_deref().map(str::trim).filter(|c| !c.is_empty()) {
                    Some(caption) => format!("{name}\n{caption}"),
                    None => name.to_owned(),
                }
            }
        })
        .filter(|part| !part.is_empty())
        .collect();
    parts.join("\n\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use core_storage::AttachmentMeta;

    fn id(n: u8) -> MsgId {
        [n; 16]
    }

    fn chosen(s: &Selection) -> Vec<u8> {
        s.ids.iter().map(|i| i[0]).collect()
    }

    #[test]
    fn leaves_when_the_last_one_is_taken_off() {
        let mut s = Selection::default();
        s.toggle(id(2));
        s.toggle(id(5));
        assert_eq!((s.len(), s.contains(&id(5))), (2, true));
        s.toggle(id(2));
        s.toggle(id(5));
        assert!(!s.is_active());
    }

    #[test]
    fn a_range_covers_only_what_is_shown() {
        // 3 is hidden by a filter.
        let shown = [id(1), id(2), id(4), id(5), id(6)];
        let mut s = Selection::default();
        s.toggle(id(5));
        s.extend_to(id(2), &shown);
        assert_eq!(chosen(&s), [2, 4, 5]);
        // From the same place, the other way.
        s.extend_to(id(6), &shown);
        assert_eq!(chosen(&s), [2, 4, 5, 6]);
        s.extend_to(id(3), &shown);
        assert_eq!(chosen(&s), [2, 4, 5, 6], "a hidden one is not chosen");

        let mut alone = Selection::default();
        alone.extend_to(id(4), &shown);
        assert_eq!(chosen(&alone), [4]);
    }

    #[test]
    fn never_keeps_what_is_hidden_or_deleted() {
        let mut s = Selection::default();
        s.toggle(id(1));
        s.toggle(id(2));
        s.toggle(id(3));
        s.keep_only(&[id(1), id(2), id(9)]);
        assert_eq!(chosen(&s), [1, 2]);
        // The place where the range started is gone too.
        s.extend_to(id(9), &[id(1), id(2), id(9)]);
        assert_eq!(chosen(&s), [1, 2, 9]);
        s.keep_only(&[]);
        assert!(!s.is_active());
    }

    #[test]
    fn copies_text_captions_and_names() {
        let record = |body| MessageRecord {
            msg_id: id(1),
            origin_device: id(1),
            origin_seq: 1,
            created_at_ms: 1,
            body,
        };
        let file = |caption: Option<&str>| {
            record(MessageBody::Attachment(AttachmentMeta {
                original_name: "../foto.png".into(),
                sanitized_name: "foto.png".into(),
                size_bytes: 1,
                mime_type: String::new(),
                blake3: [0; 32],
                caption: caption.map(str::to_owned),
            }))
        };
        let all = [
            record(MessageBody::Text { content: "hola\nqué tal\n".into() }),
            file(Some(" en la playa ")),
            file(None),
            record(MessageBody::Text { content: "https://ejemplo.cl".into() }),
        ];
        let text = copy_text(all.iter().map(|r| (r, None)));
        assert_eq!(text, "hola\nqué tal\n\nfoto.png\nen la playa\n\nfoto.png\n\nhttps://ejemplo.cl");
    }
}
