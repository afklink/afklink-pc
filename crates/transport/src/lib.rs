//! Transport layer for the AFKLink agent: WebSocket signaling
//! and the WebRTC answerer peer.
//!
//! Message types are no longer defined here. They live in `afklink-protocol`,
//! which is generated from and tested against the shared contract in
//! `packages/protocol`; this crate only re-exports them so call sites keep one
//! import path.

mod cursor_lane;
pub mod host_peer;
pub mod mdns;
mod paths;
pub mod peer_signal;
mod playout;
mod relay;
pub mod shaper;
pub mod signaling;
mod socket;
pub mod socket_bytes;
mod stun;
pub mod timer;
pub mod webrtc;

pub use afklink_protocol::{
    AgentSessionStats, AgentToServer, BindingInfo, GoodbyeReason, IceCandidate, SdpType,
    ServerToAgent, TurnCreds, MIN_SUPPORTED_PROTOCOL, PROTOCOL_VERSION,
};
pub use peer_signal::{
    signal_queue, PeerSignal, SignalCounts, SignalReceiver, SignalSender, SignalSent,
    SIGNAL_QUEUE_CAP,
};
pub use shaper::{LinkProfile, LinkShaper};
pub use signaling::{
    connect, connect_with, reachable, ConnectFailed, ConnectFailure, ConnectStage, EndCause,
    GoodbyeHandle, GoodbyeResult, GoodbyeTicket, HandshakeBroken, HandshakeRefused,
    HandshakeSilent, HelloInfo, LastFailed, LinkEnd, LinkHealth, Signaling, SignalingConfig,
    Signer,
};
pub use socket_bytes::SocketBytes;
/// The str0m this crate is built on, for tests in other crates that hold the agent's DTLS to it
/// (`afklink-core`'s `tests/dtls_fingerprint.rs`): the very copy and features the peers run on,
/// with no second dependency to keep in step. Product code goes through this crate's own API.
#[doc(hidden)]
pub use str0m;
pub use stun::stun_servers;
pub use webrtc::{
    spawn_peer, spawn_peer_with, CloseCause, CloseSignal, KeyframeAsk, MediaSample, Peer,
    PeerCloser, PeerControl, PeerEnd, PeerEvent, PeerPath, PeerPathCell, ViewerPlayout, WayHint,
    ICE_GRACE, QUEUE_HARD_LIMIT_MS, QUEUE_RESUME_MS,
};
