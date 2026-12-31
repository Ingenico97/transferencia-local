//! What the message of an assistant looks like in the chat. A change here must reach every device
//! at once: two that wrote it differently would not recognise it as the same.

use core_storage::MAX_CAPTION_BYTES;

const MAX_LABEL_CHARS: usize = 24;

/// The person chose it when linking. Checked again, since it goes in front of every message.
pub fn clean_label(given: &str) -> String {
    let label: String = given
        .chars()
        .filter(|c| c.is_alphanumeric() || matches!(c, ' ' | '.' | '_' | '-'))
        .take(MAX_LABEL_CHARS)
        .collect();
    match label.trim() {
        "" => "Asistente".into(),
        label => label.into(),
    }
}

/// On a line of its own when the text starts with a heading, a list or similar, which only count
/// at the start of a line.
pub fn with_label(label: &str, text: &str) -> String {
    let text = text.trim_start_matches(['\r', '\n']);
    let start = text.trim_start();
    let digits = start.trim_start_matches(|c: char| c.is_ascii_digit());
    let is_block = ["#", ">", "|", "```", "~~~", "- ", "* ", "+ ", "---", "***"]
        .iter()
        .any(|mark| start.starts_with(mark))
        || (digits.len() < start.len() && (digits.starts_with(". ") || digits.starts_with(") ")));
    format!("[{label}]{}{text}", if is_block { "\n" } else { " " })
}

/// Of a file, with what the assistant says of it.
pub fn caption(label: &str, comment: Option<&str>) -> Result<String, String> {
    let caption = match comment.map(str::trim) {
        None | Some("") => format!("[{label}]"),
        Some(comment) => with_label(label, comment),
    };
    if caption.len() > MAX_CAPTION_BYTES {
        return Err("El comentario es demasiado largo.".into());
    }
    Ok(caption)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_do_not_break_the_message() {
        assert_eq!(with_label("Claude", "hola"), "[Claude] hola");
        assert_eq!(with_label("Claude", "\n\n# Título"), "[Claude]\n# Título");
        assert_eq!(with_label("Claude", "- uno\n- dos"), "[Claude]\n- uno\n- dos");
        assert_eq!(with_label("Claude", "1. uno"), "[Claude]\n1. uno");
        assert_eq!(with_label("Claude", "**Listo**, 3.5"), "[Claude] **Listo**, 3.5");
        assert_eq!(with_label("Claude", "3.5 puntos"), "[Claude] 3.5 puntos");
        assert_eq!(clean_label("[Cla]ude\n"), "Claude");
        assert_eq!(clean_label("[]"), "Asistente");
    }
}
