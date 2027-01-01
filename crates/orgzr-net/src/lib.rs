//! Transport for orgzr sync: pairing by invite, then sessions over iroh (QUIC), where each side
//! is known by its public key (docs/specs/release-0.1.md, IF-1 to IF-3, as amended by
//! docs/specs/receive-sync.md, IF-13).

mod call;
mod error;
mod identity;
mod invite;
mod node;
mod serve;
mod wire;

pub use error::NetError;
pub use identity::{Identity, key_path};
pub use invite::Invite;
pub use iroh::EndpointAddr;
pub use node::{Event, Node, Options, Reach, SessionReport, SharedCore};
