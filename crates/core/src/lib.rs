//! Everything both ends share: encryption, pairing, consent and session state.
pub mod host;
pub mod proto;
pub mod rate;
pub mod secure;
pub mod shell;
pub mod sound;
pub mod store;
pub mod tunnel;
pub mod update;
pub mod viewer;

pub use iroh::{EndpointAddr, EndpointId};

/// Longest request message, in characters. The prompt on Windows has room for this much.
pub const MESSAGE_LIMIT: usize = 160;

/// A message someone typed for a consent prompt: one line, without characters that hide or reorder text.
pub fn clean_message(s: &str) -> String {
    let s = s.split_whitespace().collect::<Vec<_>>().join(" ");
    s.chars()
        .filter(|c| !c.is_control() && !matches!(c, '\u{ad}' | '\u{61c}' | '\u{180e}' | '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}' | '\u{e0000}'..='\u{e007f}'))
        .take(MESSAGE_LIMIT)
        .collect::<String>()
        .trim()
        .into()
}

/// Peer-supplied text ends up inside consent prompts, so it must not be able to fake their layout.
pub fn clean_name(s: &str) -> String {
    let s: String = s
        .chars()
        .filter(|c| c.is_alphanumeric() || matches!(c, ' ' | '-' | '_' | '.' | '\''))
        .take(32)
        .collect();
    let s = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if s.is_empty() { "Unnamed device".into() } else { s }
}
