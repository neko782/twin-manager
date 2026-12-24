//! Everything both ends share: encryption, pairing, consent and session state.
pub mod host;
pub mod proto;
pub mod rate;
pub mod secure;
pub mod store;
pub mod tunnel;
pub mod update;
pub mod viewer;

pub use iroh::{EndpointAddr, EndpointId};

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
