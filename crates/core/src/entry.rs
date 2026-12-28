//! Which way the agent reaches the server: the configured address, or the RU entry.
//!
//! Some Russian providers freeze connections to Cloudflare after 14–32 KB from the server, per
//! connection, with no reset: the client's messages still reach the server, but nothing the server
//! sends arrives any more. A PC on such a network opens its socket to `api.afklink.app`, may finish
//! the handshake, and then hears nothing (no offers, no heartbeat); the updater's download and
//! «Отправить логи» stall the same way.
//!
//! The RU entry is a box in Moscow whose own names (`api.ru.afklink.app` for agents) resolve only
//! to it. It forwards the TCP stream as it is, TLS unopened, to the same server, which answers
//! exactly as on `api.afklink.app` (`/ws/agent`, `/api/diagnostics/agent`,
//! `/api/agent/start-failure`, `/download/*`). The certificate, the signatures and everything
//! inside are the same.
//!
//! # The two ways
//!
//! - **primary**: config.json's `server_url` as it is (`wss://api.afklink.app/ws/agent` for every
//!   portable and release build), through Cloudflare.
//! - **ru**: the same address on [`RU_API_HOST`] ([`ru_alternative`]). Only for the production host
//!   [`PRIMARY_API_HOST`]: a development or hand-set server has no alternative, and everything here
//!   then always says primary.
//!
//! # Home
//!
//! Which way goes first depends on where the PC is ([`Home`]), and the server says it: a sign-in
//! that carries `agent_ready.way: "ru"` is a PC in Russia, one that carries no word is not (or the
//! server is older than the word). `entry.json` remembers it.
//!
//! - **ru**: the RU entry first, always and without a time limit. When it has failed
//!   ([`STRIKES_TO_SWITCH`] counted strikes, or a decisive failure), one try through the primary;
//!   whatever that connection ends with, the RU entry again. While the agent sits on the primary
//!   the orchestrator checks the RU entry without signing in ([`Entry::ru_to_return`]) and comes
//!   back as soon as it answers ([`Entry::ru_answers`]). After a primary that worked the RU entry
//!   starts with one strike counted already: a PC it does not reach gets the primary back after one
//!   failure, not after another [`RU_STRIKE_SPACING`] offline at every break.
//! - **unknown** (the first start, an unreadable file, one written before homes were): the same
//!   order, until the first sign-in says which home it is.
//! - **other**: the primary first, the RU entry when it fails, for [`RU_HOLD`] — the rules on
//!   [`Entry`]. A PC that signed in through the RU entry only because its home was unknown goes to
//!   the primary at its next attempt.
//!
//! # How it is used
//!
//! The reconnect loop asks [`Entry::next_attempt`] before each attempt, reports an authenticated
//! connection with [`Entry::connected`] (and the server's word) and every ending with [`Entry::record`], weighed by
//! [`classify_failure`] or [`classify_end`]. [`Weight`] holds the table of what each ending counts
//! as; [`Entry`] holds the switching rules; [`Entry::http_order`] gives HTTP callers their order.
//! The home and the choice of the RU entry survive restarts in `entry.json` ([`FILE_NAME`]).
//!
//! # When the primary's name does not resolve (home other)
//!
//! A name that does not resolve, or no route, on the primary says nothing about the path (this PC
//! may be offline), so it is no strike. But a provider's DNS may fail or poison only the
//! Cloudflare name while the RU entry's resolves. So once the primary has failed that way
//! [`PROBE_AFTER_FAILURES`] times in a row over at least [`PROBE_AFTER`], each further such failure
//! is followed at once, in the same round and without the backoff's wait, by one probe of the RU
//! entry ([`Entry::record`] returns it); the next round starts on the primary again. A probe that
//! is authenticated was made a moment after the primary's name or route failed, so this PC's
//! network was up: the agent switches to the RU entry as on any path failure
//! ([`Entry::connected`]), and it is remembered like any other switch. Anything else a probe ends
//! with is noted only. The run of failures is the one piece of state this adds; any other outcome
//! on the primary ends it.
//!
//! # Threads
//!
//! The reconnect loop calls in from an async task on the shared runtime (Tauri's, or the CLI's), so
//! nothing here touches the disk on the caller's thread except [`Entry::open`]'s one read at start.
//! The choice is made under the state's lock; a change to `entry.json` is only handed, still under
//! it (so changes reach the file in the order they were decided), to the record's own thread
//! (`afklink-entry`, started with the first change) through a one-change slot: a change not yet begun
//! is replaced by a newer one, since only the last decides what the file holds. Nobody waits for
//! that thread; its result is logged where it ends. A change handed while the thread has been
//! inside the last one for [`SLOW_WRITE`] or more says so at warn (a disk that does not answer),
//! and so does the entry's drop. A panic on that thread is logged at error and clears the slot, so
//! the next change starts a new thread.
//!
//! A change still pending or in progress when the process exits may never reach the disk: the
//! entry's drop does not wait for the thread, and Tauri's exit may not run it at all. That is the
//! same as a failed write, and either way the next start works: the file holds what it held, or
//! nothing, and the first sign-in says the home again. No exit waits for the disk on purpose.

use crate::reconnect::STABLE_AFTER;
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

use afklink_transport::signaling::{
    ConnectFailed, ConnectFailure, ConnectStage, EndCause, HandshakeBroken, HandshakeSilent,
    LinkEnd,
};
use afklink_transport::HandshakeRefused;
use serde::{Deserialize, Serialize};

/// The agents' own hostname through Cloudflare: the only host with an RU alternative.
pub const PRIMARY_API_HOST: &str = "api.afklink.app";

/// The RU entry's name for what agents call: DNS-only to the Moscow box, the same paths.
pub const RU_API_HOST: &str = "api.ru.afklink.app";

/// How long the RU entry is kept after the primary failed before the primary is tried again (home
/// other).
pub const RU_HOLD: Duration = Duration::from_secs(24 * 3600);

/// Strikes count toward a switch only within this window: long enough for two connections that each
/// lived until the slowest freeze reported (32 KB at the server's heartbeat, about an hour idle).
///
/// The freeze kills each new connection after the same few kilobytes: about every 95 s at the
/// server's heartbeat in the observed case (AS56701, a packet count). An idle connection (a ping is
/// some 40 bytes of TLS) lives 20–60 min before 14–32 KB are spent, so two such deaths fall within
/// three hours. Two unrelated drops within three hours on connections that carried little do move
/// the agent; that is the cheap mistake (signalling goes through Moscow until the primary is tried
/// again), where missing a freeze leaves the PC unreachable.
pub const STRIKE_WINDOW: Duration = Duration::from_secs(3 * 3600);

/// Strikes within [`STRIKE_WINDOW`] that move the agent to the other way (one on probation).
pub const STRIKES_TO_SWITCH: usize = 2;

/// On the RU entry a strike counts only this long after the last one that counted: a server restart
/// closes a connection and refuses the next within a fraction of a second, and that is one outage,
/// not two. Attempts keep the backoff's pace meanwhile, so an entry that is really down is left
/// after this long.
pub const RU_STRIKE_SPACING: Duration = Duration::from_secs(30);

/// A connection that carried this much from the server (WebSocket payload) was not cut by the
/// per-connection freeze, whatever ended it: twice the largest threshold reported (32 KB of TLS
/// records, which carry more than their payload). A silence after fewer bytes is only a strike,
/// since a laptop's Wi-Fi drop looks the same.
pub const PROVEN_BYTES: u64 = 64 * 1024;

/// Name or route failures on the primary, in a row, before the next attempt probes the RU entry
/// (with [`PROBE_AFTER`]): fewer is a blip of this PC's own network.
pub const PROBE_AFTER_FAILURES: u32 = 3;

/// How long such a run must have lasted, from its first failure to the latest, before that latest
/// one is followed by a probe of the RU entry (on the monotonic clock).
pub const PROBE_AFTER: Duration = Duration::from_secs(60);

/// The record's file in the data directory (`crate::paths::afklink_dir`); its format and lifetime
/// are on `Record`.
pub const FILE_NAME: &str = "entry.json";

/// The record's format.
const VERSION: u32 = 1;

/// A record dated further than this in the future is a clock that moved: taken as past the hold.
const FUTURE_SLACK: Duration = Duration::from_secs(3600);

/// A change to `entry.json` that took this long or more is said at warn: the disk is slow (34 s
/// was seen on a PC whose game ran from another drive). Only the record's thread waited.
const SLOW_WRITE: Duration = Duration::from_secs(1);

/// The record's thread's name.
const WRITER_THREAD: &str = "afklink-entry";

/// The address on the RU entry that serves what `url` (an agent's, `wss://` or `https://`) does —
/// the same scheme, path, query and fragment on [`RU_API_HOST`] — when `url` is on the production
/// host [`PRIMARY_API_HOST`] (any case, no port or 443, no credentials); `None` for anything else:
/// a development server, a hand-set one, a plain `ws://` or `http://`, another host.
pub fn ru_alternative(url: &str) -> Option<String> {
    let url = url.trim();
    let (scheme, rest) = url.split_once("://")?;
    let scheme = scheme.to_ascii_lowercase();
    if scheme != "wss" && scheme != "https" {
        return None;
    }
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, tail) = rest.split_at(end);
    if authority.contains('@') {
        return None;
    }
    let (host, port) = match authority.rsplit_once(':') {
        Some((host, port)) => (host, Some(port)),
        None => (authority, None),
    };
    if !host.eq_ignore_ascii_case(PRIMARY_API_HOST) || !matches!(port, None | Some("443")) {
        return None;
    }
    Some(format!("{scheme}://{RU_API_HOST}{tail}"))
}

/// A way to the server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Endpoint {
    /// config.json's `server_url`, as it is.
    Primary,
    /// The same on [`RU_API_HOST`].
    Ru,
}

impl Endpoint {
    /// For log lines and `entry.json`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Primary => "primary",
            Self::Ru => "ru",
        }
    }

    fn other(self) -> Self {
        match self {
            Self::Primary => Self::Ru,
            Self::Ru => Self::Primary,
        }
    }
}

/// Where this PC is, by the server's word at the last sign-in (the module's «Home»).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Home {
    /// No sign-in has said yet.
    Unknown,
    /// In Russia.
    Ru,
    /// Anywhere else, or the server is older than the word.
    Other,
}

impl Home {
    /// For log lines and `entry.json`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Unknown => "unknown",
            Self::Ru => "ru",
            Self::Other => "other",
        }
    }

    /// `entry.json`'s word; one this build does not know, or none, is no home known.
    fn from_record(home: Option<&str>) -> Self {
        match home {
            Some("ru") => Self::Ru,
            Some("other") => Self::Other,
            _ => Self::Unknown,
        }
    }
}

/// What an attempt counts as for the way it used.
///
/// | how it ended                                                   | counts as                   |
/// |----------------------------------------------------------------|-----------------------------|
/// | opened, `agent_hello` sent, then nothing at all for 10 s       | decisive (switch at once)   |
/// | the same on the RU entry while its name has another address    | a strike                    |
/// | opened, then cut by the network before `agent_ready`           | a strike                    |
/// | authenticated, then not one frame until the silence limit      | decisive                    |
/// | the same on the RU entry while its name has another address    | a strike                    |
/// | authenticated, went silent after < [`PROVEN_BYTES`] from it    | a strike                    |
/// | TCP or TLS timed out, refused or reset; the upgrade got a 5xx  | a strike                    |
/// | the name did not resolve, no route — primary                   | not counted; a run probes   |
/// |                                                                | the RU entry ([`Entry`])    |
/// | the same on the RU entry in use (its own name or box)          | a strike                    |
/// | any end of a probe of the RU entry short of authentication     | noted only                  |
/// | the upgrade got a 4xx, or opening failed in some other way     | not counted                 |
/// | (this PC's own refusal) — primary                              |                             |
/// | the same on the RU entry                                       | a strike                    |
/// | an `error` frame (refused: unbound, blocked, outdated)         | healthy: strikes cleared    |
/// | the server closed it with a close frame (a deploy)             | healthy: strikes cleared    |
/// | carried ≥ [`PROVEN_BYTES`] from the server, however it ended   | healthy, and proven         |
/// | cut by the network on the RU entry before it had been up for   | a strike                    |
/// | [`STABLE_AFTER`]                                               |                             |
/// | cut later, or on the primary; this agent's own goodbye         | not counted                 |
///
/// On the RU entry whatever keeps this PC from working is a strike, though it may be the PC's own
/// fault: with home ru nothing else would ever try the primary.
///
/// On the RU entry a strike less than [`RU_STRIKE_SPACING`] after the last counted one is noted
/// only; a decisive failure always counts.
///
/// Ten seconds of a silent handshake is `signaling::HANDSHAKE_SILENCE_LIMIT` (the server answers
/// within a round trip and pings every 5 s). The silence limit mid-life is the pump's own
/// (`signaling::BACKEND_SILENCE_LIMIT`: 20 s at the server's 5-second heartbeat, 45 s until that
/// cadence is seen).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Weight {
    /// The path delivered nothing at all: switch now.
    Decisive,
    /// A path failure: [`STRIKES_TO_SWITCH`] within [`STRIKE_WINDOW`] switch.
    Strike,
    /// Says nothing about the path: this agent's goodbye, a close before the sign-in, a break of a
    /// connection that had been up for a while; on the primary also a 4xx, this PC's own refusal
    /// to connect and any break.
    Neutral,
    /// The name did not resolve, or no route. On the primary: not counted, but a run of them
    /// probes the RU entry ([`PROBE_AFTER_FAILURES`]). On the RU entry in use: a strike. On a
    /// probe of it: noted only, as anything a probe ends with.
    Unreachable,
    /// The path carried the server's word: strikes cleared. `proven`: it carried more than a
    /// freezing path lets through ([`PROVEN_BYTES`]) — the primary's probation ends.
    Healthy { proven: bool },
}

impl Weight {
    /// For log lines.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Decisive => "decisive",
            Self::Strike => "strike",
            Self::Neutral => "neutral",
            Self::Unreachable => "unreachable",
            Self::Healthy { proven: false } => "healthy",
            Self::Healthy { proven: true } => "proven",
        }
    }
}

/// An attempt's weight and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Verdict {
    pub weight: Weight,
    pub why: String,
}

impl Verdict {
    fn new(weight: Weight, why: String) -> Self {
        Self { weight, why }
    }
}

/// What an attempt that never got to serve — opening the connection, or the handshake — counts as
/// on `endpoint` (the table on [`Weight`]).
pub fn classify_failure(endpoint: Endpoint, error: &anyhow::Error) -> Verdict {
    if let Some(failed) = error
        .chain()
        .find_map(|c| c.downcast_ref::<ConnectFailed>())
    {
        return classify_connect(endpoint, failed);
    }
    if let Some(silent) = error
        .chain()
        .find_map(|c| c.downcast_ref::<HandshakeSilent>())
    {
        let elsewhere = endpoint == Endpoint::Ru && silent.spare_address;
        return Verdict::new(
            if elsewhere {
                Weight::Strike
            } else {
                Weight::Decisive
            },
            format!(
                "connected, then nothing at all from the server for {} ms while waiting for {} \
                 ({} frame(s) since the upgrade; the name has another address: {})",
                silent.silent_for.as_millis(),
                silent.awaiting,
                silent.frames,
                silent.spare_address
            ),
        );
    }
    if let Some(broken) = error
        .chain()
        .find_map(|c| c.downcast_ref::<HandshakeBroken>())
    {
        return Verdict::new(Weight::Strike, broken.to_string());
    }
    if let Some(refused) = error
        .chain()
        .find_map(|c| c.downcast_ref::<HandshakeRefused>())
    {
        return Verdict::new(
            Weight::Healthy { proven: false },
            format!(
                "the server answered the handshake with an error ({}): the path works",
                refused.code
            ),
        );
    }
    Verdict::new(Weight::Neutral, format!("not a path failure: {error:#}"))
}

/// What a failure to open the connection counts as on `endpoint`.
pub fn classify_connect(endpoint: Endpoint, failed: &ConnectFailed) -> Verdict {
    let stage = failed.stage.as_str();
    let what = failed.failure.as_str();
    let ms = failed.elapsed.as_millis();
    match (failed.stage, failed.failure) {
        (_, ConnectFailure::Status(code)) if (500..600).contains(&code) => Verdict::new(
            Weight::Strike,
            format!("the upgrade was answered {code} (a gateway on the way failed) after {ms} ms"),
        ),
        (_, ConnectFailure::Status(code)) if endpoint == Endpoint::Primary => Verdict::new(
            Weight::Neutral,
            format!("the server answered the upgrade with {code}: the path works"),
        ),
        (ConnectStage::Dns, _) | (_, ConnectFailure::Unreachable) => match endpoint {
            Endpoint::Primary => Verdict::new(
                Weight::Unreachable,
                format!(
                    "{stage} {what} after {ms} ms: this PC's own network looks down (the name or \
                     the route), or the name's lookup on its way, not the path to the server"
                ),
            ),
            Endpoint::Ru => Verdict::new(
                Weight::Unreachable,
                format!("{stage} {what} after {ms} ms: the RU entry's name or route failed"),
            ),
        },
        (_, ConnectFailure::Other) if endpoint == Endpoint::Primary => Verdict::new(
            Weight::Neutral,
            format!(
                "{stage} failed after {ms} ms in a way that is not the path's: {}",
                failed.detail
            ),
        ),
        _ => Verdict::new(
            Weight::Strike,
            format!(
                "{stage} {what} after {ms} ms (peer {}): {}",
                failed
                    .peer
                    .map_or_else(|| "-".to_string(), |p| p.to_string()),
                failed.detail
            ),
        ),
    }
}

/// What the end of an authenticated connection through `endpoint` counts as (the table on
/// [`Weight`]).
pub fn classify_end(endpoint: Endpoint, end: &LinkEnd) -> Verdict {
    let on_ru = endpoint == Endpoint::Ru;
    let (frames, bytes, lived_s) = (end.frames, end.received_bytes, end.lived.as_secs());
    if bytes >= PROVEN_BYTES {
        return Verdict::new(
            Weight::Healthy { proven: true },
            format!(
                "it carried {bytes} bytes from the server over {lived_s} s before it ended ({}): \
                 more than a freezing path lets through",
                end.cause.as_str()
            ),
        );
    }
    match end.cause {
        EndCause::Silence if frames == 0 && !(on_ru && end.spare_address) => Verdict::new(
            Weight::Decisive,
            format!(
                "authenticated, then not a single frame from the server — not even its heartbeat — \
                 until the silence limit ({lived_s} s)"
            ),
        ),
        EndCause::Silence => Verdict::new(
            Weight::Strike,
            format!(
                "went silent after {frames} frame(s), {bytes} bytes from the server, {lived_s} s: \
                 what a path that freezes after a few kilobytes looks like (or a network drop)"
            ),
        ),
        EndCause::ClosedByBackend { code } => Verdict::new(
            Weight::Healthy { proven: false },
            format!(
                "the server closed it (code {}): the path carried its close",
                code.map_or_else(|| "-".to_string(), |c| c.to_string())
            ),
        ),
        // A write that never finished (`send_timeout`) is the way out, not the way in: the freeze
        // this weighs is of what the server sends, and a path that froze that ends in silence first.
        EndCause::StreamEnded
        | EndCause::WsError
        | EndCause::SendFailed
        | EndCause::SendTimeout => Verdict::new(
            if on_ru && end.lived < STABLE_AFTER {
                Weight::Strike
            } else {
                Weight::Neutral
            },
            format!(
                "it was cut by {} after {frames} frame(s), {bytes} bytes, {lived_s} s",
                end.cause.as_str()
            ),
        ),
        EndCause::Goodbye | EndCause::Retired | EndCause::OrchestratorGone => Verdict::new(
            Weight::Neutral,
            format!("this agent ended it ({})", end.cause.as_str()),
        ),
    }
}

/// The next attempt: which way, its address, and why (for the line that says it connects).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Attempt {
    pub endpoint: Endpoint,
    pub url: String,
    pub why: String,
}

/// `entry.json`, written whole (a temporary file, then a rename):
/// `{"v":1,"server_url":…,"home":"ru"|"other","prefer":"ru"|"primary","since_ms":…,"why":…}`, at a
/// sign-in that changes it, and with home other also when the agent leaves the RU entry because it
/// failed or the primary proves itself.
///
/// At start ([`Entry::open`]), for this `server_url` only: home ru, the RU entry; home other, the RU
/// entry when it is preferred and the record is younger than [`RU_HOLD`], the primary on probation
/// when it is older (or dated in the future: a clock that moved), else the primary. Without `home`
/// (a build before homes, which wrote `prefer: ru` alone) the home is unknown: the RU entry, and
/// `since_ms` is kept for a sign-in that says other. Such a build reads this file too: `prefer: ru`
/// starts it on the RU entry within the hold, `primary` is nothing to it. A development or hand-set
/// server never reads or writes it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Record {
    v: u32,
    /// The `server_url` the record is for: another one's is ignored.
    server_url: String,
    /// [`Home::as_str`], never `unknown`; absent from an older build's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    home: Option<String>,
    /// [`Endpoint::as_str`]: the way the next start begins on.
    prefer: String,
    /// `prefer: ru` with home other: when the primary failed and the agent took the RU entry, Unix
    /// ms. Otherwise when the record was made.
    since_ms: u64,
    /// Why, for whoever reads the file.
    why: String,
}

impl Record {
    /// Whether it says what `other` does: the date matters only where the hold counts from it.
    fn says_as(&self, other: &Self) -> bool {
        let held = |r: &Self| {
            r.prefer == Endpoint::Ru.as_str() && Home::from_record(r.home.as_deref()) != Home::Ru
        };
        (&self.home, &self.prefer) == (&other.home, &other.prefer)
            && (!held(self) || (self.since_ms, &self.why) == (other.since_ms, &other.why))
    }
}

/// The choice, behind the lock.
#[derive(Debug)]
struct State {
    home: Home,
    current: Endpoint,
    /// When the agent last moved to the RU entry because the primary failed: the hold counts from
    /// it (home other). `None`: it is there, if it is, for its home's sake.
    ru_since_ms: Option<u64>,
    /// The primary failed here and has not proved itself since: one strike moves the agent.
    primary_suspect: bool,
    /// Counted strikes on `current`, Unix ms.
    strikes: Vec<u64>,
    /// Why the RU entry was taken, for the record.
    switch_why: String,
    /// What `entry.json` holds for this server, as far as this process knows: what was last
    /// handed to the record's thread, whether or not it is on the disk yet (or ever got there: a
    /// failed write is not tried again until the record changes).
    saved: Option<Record>,
    /// Home ru: this PC is signed in through the primary, so that way works ([`Self::return_to_ru`]).
    primary_worked: bool,
    /// Failures decided a switch to `current`, and no attempt was made there since
    /// ([`Entry::switched`]).
    switched: bool,
    /// The primary's name has not resolved (or had no route) at every attempt since then: only
    /// while the primary is in use; any other outcome on it ends the run.
    primary_down: Option<DownRun>,
}

impl State {
    /// Back to the RU entry from the primary. One that worked (`worked`) leaves one strike counted
    /// there, dated so that the first failure counts too ([`RU_STRIKE_SPACING`]).
    fn return_to_ru(&mut self, worked: bool, now: u64) {
        self.current = Endpoint::Ru;
        self.strikes.clear();
        self.primary_worked = false;
        if worked {
            self.strikes.push(now.saturating_sub(ms(RU_STRIKE_SPACING)));
        }
    }
}

/// A run of name or route failures on the primary (`State::primary_down`).
#[derive(Debug, Clone, Copy)]
struct DownRun {
    /// The first failure of the run, on the monotonic clock: a wall clock that moves neither
    /// hastens nor holds back a probe.
    since: Instant,
    /// Failures in the run.
    failures: u32,
}

impl DownRun {
    fn lasted(&self, mono: Instant) -> Duration {
        mono.saturating_duration_since(self.since)
    }

    /// What was seen, for the probe's and the switch's reason.
    fn seen(&self, mono: Instant) -> String {
        format!(
            "the configured address did not resolve or had no route {} time(s) in a row over {} s",
            self.failures,
            self.lasted(mono).as_secs()
        )
    }
}

impl Record {
    /// What writing it does, for log lines.
    fn what(&self) -> &'static str {
        match (self.home.as_deref(), self.prefer.as_str()) {
            (Some("ru"), _) => "remember home ru",
            (_, "ru") => "remember home other, the RU entry first",
            _ => "remember home other, the primary first",
        }
    }
}

/// The change the record's thread is inside, and since when.
#[derive(Debug, Clone, Copy)]
struct Busy {
    what: &'static str,
    since: Instant,
}

/// The record's thread's mailbox, behind [`Writer::slot`].
#[derive(Debug)]
struct Slot {
    /// The change not yet begun: one at most, the latest.
    pending: Option<Record>,
    /// The change the thread is inside (on the disk, no lock held), and since when.
    busy: Option<Busy>,
    /// A thread is running, or being started, for this slot.
    running: bool,
    /// The [`Entry`] is gone: the thread ends once nothing is pending.
    closed: bool,
    /// A change taking this long or more is a warning ([`SLOW_WRITE`]; tests lower it).
    slow: Duration,
    /// Tests: holds the thread inside each change, as a disk that does not answer would.
    #[cfg(test)]
    gate: Option<Arc<Gate>>,
    /// Tests: the next change panics on the disk (once).
    #[cfg(test)]
    panic_next: bool,
    /// Tests: changes carried out (written, removed or failed).
    #[cfg(test)]
    done: u64,
}

/// `entry.json`'s writer: the record's own thread and its one-change slot. Lock order: the entry's
/// state, then [`Self::slot`]; the thread takes only the slot, and never across the disk.
#[derive(Debug)]
struct Writer {
    path: PathBuf,
    slot: Mutex<Slot>,
    /// Wakes the thread: a change, or the entry gone.
    work: Condvar,
    /// The thread finished a change (tests wait on it: [`Entry::flush`]).
    idle: Condvar,
}

impl Writer {
    fn new(path: PathBuf) -> Arc<Self> {
        Arc::new(Self {
            path,
            slot: Mutex::new(Slot {
                pending: None,
                busy: None,
                running: false,
                closed: false,
                slow: SLOW_WRITE,
                #[cfg(test)]
                gate: None,
                #[cfg(test)]
                panic_next: false,
                #[cfg(test)]
                done: 0,
            }),
            work: Condvar::new(),
            idle: Condvar::new(),
        })
    }

    /// Hand `record` to the record's thread, starting it the first time. A change not yet begun is
    /// replaced (latest wins); one in progress finishes first, so the file ends as the last change
    /// says. Never waits for the disk or the thread: the slot's lock is held only to swap it.
    /// A change in progress for [`Slot::slow`] or more is said at warn: the disk does not answer.
    /// Called under the entry's state lock, which orders the changes.
    fn queue(self: &Arc<Self>, record: Record) {
        let what = record.what();
        let detail = format!("since_ms {}: {}", record.since_ms, record.why);
        let mut slot = crate::lock(&self.slot);
        let superseded = slot.pending.replace(record);
        let busy = slot.busy.map(|b| (b.what, b.since.elapsed()));
        let slow = slot.slow;
        let start = !slot.running;
        slot.running = true;
        drop(slot);
        self.work.notify_one();
        let in_progress = busy.is_some();
        let in_progress_ms = busy.map(|(_, took)| ms(took));
        if let Some((busy_what, took)) = busy.filter(|&(_, took)| took >= slow) {
            tracing::warn!(
                file = %self.path.display(),
                in_progress = busy_what,
                in_progress_ms = ms(took),
                slow_ms = ms(slow),
                queued = what,
                "entry: the record's thread is still inside a change ({busy_what}) after {} ms: \
                 the disk does not answer (only the record's thread waits); this change waits its \
                 turn",
                ms(took)
            );
        }
        if let Some(old) = &superseded {
            tracing::debug!(
                file = %self.path.display(),
                superseded = old.what(),
                superseded_detail = %old.why,
                by = what,
                "entry: a change not yet begun is superseded by a newer one (only the last decides \
                 what the file holds)"
            );
        }
        tracing::debug!(
            file = %self.path.display(),
            what,
            in_progress,
            in_progress_ms,
            slow_ms = ms(slow),
            starts_thread = start,
            "entry: queued for the record's thread: {what} ({detail})"
        );
        if start {
            self.start();
        }
    }

    /// Start the record's thread, logging as this thread's subscriber (the process's, or a test's).
    fn start(self: &Arc<Self>) {
        let writer = Arc::clone(self);
        let dispatch = tracing::dispatcher::get_default(Clone::clone);
        let spawned = std::thread::Builder::new()
            .name(WRITER_THREAD.into())
            .spawn(move || tracing::dispatcher::with_default(&dispatch, || writer.run()));
        match spawned {
            Ok(_) => tracing::debug!(
                file = %self.path.display(),
                thread = WRITER_THREAD,
                "entry: the record's thread started"
            ),
            Err(e) => {
                crate::lock(&self.slot).running = false;
                tracing::warn!(
                    file = %self.path.display(),
                    "entry: no thread to write the record ({e}); the change waits, and the next \
                     one tries to start it again; until then the file holds what it held"
                );
            }
        }
    }

    /// The record's thread: each change in turn, on the disk with no lock held, until the entry is
    /// gone and nothing is pending. A panic inside a change unwinds through [`Unwind`], which
    /// clears the slot for the next change's new thread.
    fn run(&self) {
        let _unwind = Unwind(self);
        loop {
            let (record, slow, started) = {
                let mut slot = crate::lock(&self.slot);
                loop {
                    if let Some(record) = slot.pending.take() {
                        let started = Instant::now();
                        slot.busy = Some(Busy {
                            what: record.what(),
                            since: started,
                        });
                        break (record, slot.slow, started);
                    }
                    if slot.closed {
                        slot.running = false;
                        tracing::debug!(
                            file = %self.path.display(),
                            "entry: the record's thread ends: nothing left to write and the \
                             entry is gone"
                        );
                        drop(slot);
                        // Tests wait for the end ([`Self::wait_ended`]); nobody else does.
                        self.idle.notify_all();
                        return;
                    }
                    // Idle, without a timeout: nothing waits on this thread, and `queue` or the
                    // entry's drop wakes it.
                    slot = self.work.wait(slot).unwrap_or_else(PoisonError::into_inner);
                }
            };
            #[cfg(test)]
            self.test_disk();
            let result = self.write(&record);
            self.report(&record, result, started.elapsed(), slow);
            {
                let mut slot = crate::lock(&self.slot);
                slot.busy = None;
                #[cfg(test)]
                {
                    slot.done += 1;
                }
            }
            self.idle.notify_all();
        }
    }

    /// Write `record` whole: a temporary file, then a rename.
    fn write(&self, record: &Record) -> std::io::Result<()> {
        let bytes = serde_json::to_vec(record).map_err(std::io::Error::other)?;
        let tmp = self.path.with_extension("json.tmp");
        std::fs::write(&tmp, bytes)?;
        std::fs::rename(&tmp, &self.path)
    }

    /// How writing `record` ended, and how long the disk took; [`Slot::slow`] and over at warn.
    fn report(&self, record: &Record, result: std::io::Result<()>, took: Duration, slow: Duration) {
        let file = self.path.display();
        let took_ms = ms(took);
        let what = record.what();
        let (since_ms, why) = (record.since_ms, record.why.as_str());
        match result {
            Ok(()) if took >= slow => tracing::warn!(
                file = %file,
                took_ms,
                since_ms,
                why,
                "entry: written for the next start: {what}; the disk took long (only the record's \
                 thread waited)"
            ),
            Ok(()) => tracing::debug!(
                file = %file,
                took_ms,
                since_ms,
                why,
                "entry: written for the next start: {what}"
            ),
            Err(e) => tracing::warn!(
                file = %file,
                took_ms,
                "entry: the record not written ({e}); it holds for this run only: {what}"
            ),
        }
    }

    /// The entry is gone: the thread finishes what is pending, then ends. Never waits; a change
    /// in progress for [`Slot::slow`] or more is said at warn, since the process may exit first.
    fn close(&self) {
        let mut slot = crate::lock(&self.slot);
        slot.closed = true;
        let pending = slot.pending.as_ref().map(Record::what);
        let in_progress = slot.busy.map(|b| (b.what, b.since.elapsed()));
        let (running, slow) = (slot.running, slot.slow);
        drop(slot);
        self.work.notify_all();
        let busy = in_progress.is_some();
        match (pending, in_progress) {
            (Some(what), _) if !running => tracing::warn!(
                file = %self.path.display(),
                what,
                "entry: dropped with a change no thread could write; the file holds what it held"
            ),
            (_, Some((busy_what, took))) if took >= slow => tracing::warn!(
                file = %self.path.display(),
                in_progress = busy_what,
                in_progress_ms = ms(took),
                slow_ms = ms(slow),
                pending = pending.unwrap_or("-"),
                "entry: dropped while the record's thread is inside a change ({busy_what}) for {} \
                 ms: the disk is slow; the thread finishes it, and what is pending, if the disk \
                 answers before the process exits",
                ms(took)
            ),
            _ if pending.is_some() || busy => tracing::debug!(
                file = %self.path.display(),
                pending = pending.unwrap_or("-"),
                busy,
                in_progress_ms = in_progress.map(|(_, took)| ms(took)),
                "entry: dropped with a change still to write; the record's thread finishes it"
            ),
            _ => tracing::trace!(file = %self.path.display(), "entry: dropped, nothing to write"),
        }
    }

    /// Tests: what a disk does inside a change — the gate's hold, the panic asked for.
    #[cfg(test)]
    fn test_disk(&self) {
        let (gate, panic) = {
            let mut slot = crate::lock(&self.slot);
            (slot.gate.clone(), std::mem::take(&mut slot.panic_next))
        };
        if let Some(gate) = gate {
            gate.pass();
        }
        if panic {
            #[allow(clippy::panic, reason = "tests: a change that panics on the disk")]
            {
                panic!("entry (test): a change panics on the disk");
            }
        }
    }

    /// Tests: wait (bounded by `limit`) until the record's thread ended (or none runs).
    #[cfg(test)]
    fn wait_ended(&self, limit: Duration) -> bool {
        let slot = crate::lock(&self.slot);
        let (_slot, waited) = self
            .idle
            .wait_timeout_while(slot, limit, |s| s.running)
            .unwrap_or_else(PoisonError::into_inner);
        !waited.timed_out()
    }

    /// Tests: wait (bounded by `limit`) until nothing is pending or in progress.
    #[cfg(test)]
    fn flush(&self, limit: Duration) -> bool {
        let slot = crate::lock(&self.slot);
        let (_slot, waited) = self
            .idle
            .wait_timeout_while(slot, limit, |s| s.pending.is_some() || s.busy.is_some())
            .unwrap_or_else(PoisonError::into_inner);
        !waited.timed_out()
    }
}

/// Unwinding out of [`Writer::run`] (a panic inside a change): clears the slot's thread and the
/// change in progress, so the next [`Writer::queue`] starts a new thread, and says what was lost.
/// A change pending stays for that thread. On a normal end it does nothing: `run` already cleared
/// `running` under the lock. Sound with a poisoned slot ([`crate::lock`] takes it through): this
/// sets every field the thread owned.
struct Unwind<'a>(&'a Writer);

impl Drop for Unwind<'_> {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            return;
        }
        let writer = self.0;
        let mut slot = crate::lock(&writer.slot);
        let lost = slot.busy.take();
        slot.running = false;
        let pending = slot.pending.as_ref().map(Record::what);
        let closed = slot.closed;
        let in_progress = lost.map_or("-", |b| b.what);
        let in_progress_ms = lost.map(|b| ms(b.since.elapsed()));
        if closed {
            tracing::error!(
                file = %writer.path.display(),
                thread = WRITER_THREAD,
                in_progress,
                in_progress_ms,
                pending = pending.unwrap_or("-"),
                "entry: the record's thread panicked inside a change ({in_progress}); the entry is \
                 gone, so that change and any pending one are not written (as if they failed: \
                 the file holds what it held or what the change made, never half of it)"
            );
        } else {
            tracing::error!(
                file = %writer.path.display(),
                thread = WRITER_THREAD,
                in_progress,
                in_progress_ms,
                pending = pending.unwrap_or("-"),
                "entry: the record's thread panicked inside a change ({in_progress}); that change \
                 counts as failed (the file holds what it held or what the change made, never \
                 half of it); the next change starts a new thread, which also writes the pending \
                 one"
            );
        }
        // The line is said under the slot's lock (as `run`'s own end is), so whoever sees the
        // slot cleared (tests) finds it logged.
        drop(slot);
        writer.idle.notify_all();
    }
}

/// Tests: a disk that does not answer until released. The record's thread stops in [`Self::pass`]
/// inside each change (within the time it measures) while the gate is held.
#[cfg(test)]
#[derive(Debug, Default)]
struct Gate {
    state: Mutex<GateState>,
    changed: Condvar,
}

#[cfg(test)]
#[derive(Debug, Default)]
struct GateState {
    held: bool,
    /// Changes that reached the gate.
    entered: u64,
}

#[cfg(test)]
impl Gate {
    /// Longer than any bound a test asserts, so a test that waited on the writer fails rather
    /// than hangs.
    const LIMIT: Duration = Duration::from_secs(30);

    fn held() -> Arc<Self> {
        let gate = Self::default();
        crate::lock(&gate.state).held = true;
        Arc::new(gate)
    }

    fn pass(&self) {
        let mut state = crate::lock(&self.state);
        state.entered += 1;
        self.changed.notify_all();
        let (_state, waited) = self
            .changed
            .wait_timeout_while(state, Self::LIMIT, |s| s.held)
            .unwrap_or_else(PoisonError::into_inner);
        if waited.timed_out() {
            tracing::warn!("entry (test): the gate was never released; the change goes on");
        }
    }

    /// Wait (bounded) until `n` changes reached the gate.
    fn wait_entered(&self, n: u64, limit: Duration) -> bool {
        let state = crate::lock(&self.state);
        let (_state, waited) = self
            .changed
            .wait_timeout_while(state, limit, |s| s.entered < n)
            .unwrap_or_else(PoisonError::into_inner);
        !waited.timed_out()
    }

    fn release(&self) {
        crate::lock(&self.state).held = false;
        self.changed.notify_all();
    }
}

/// The way to the server, shared: the orchestrator's reconnect loop decides
/// ([`Entry::next_attempt`], [`Entry::connected`], [`Entry::record`]); the updater,
/// «Отправить логи» and the start failure beacon read it ([`Entry::http_order`]).
///
/// With home ru or unknown the order is the module's «Home». With home other, the way changes:
///
/// - A decisive failure, or [`STRIKES_TO_SWITCH`] strikes within [`STRIKE_WINDOW`], on the way in
///   use: the next attempt uses the other way, almost at once ([`Self::switched`]). The backoff itself
///   (`crate::reconnect`) goes on, and a switch that such a first try decides waits it out, so two
///   ways that both fail alternate at the backoff's pace, never in a tight loop.
/// - Once the primary has failed here, it is on probation until it proves itself (a connection that
///   carried [`PROVEN_BYTES`]): one strike sends the agent back to the RU entry.
/// - [`RU_HOLD`] (24 h) after the switch to the RU entry, the next attempt (a reconnect, never a
///   cut of a working connection) tries the primary again, on probation, so a lifted block does not
///   pin the PC to Moscow for good.
/// - [`PROBE_AFTER_FAILURES`] name or route failures in a row on the primary in use, over at least
///   [`PROBE_AFTER`]: each further one is followed at once by a probe of the RU entry
///   ([`Self::record`]). An authenticated probe switches the agent to the RU entry
///   ([`Self::connected`]); anything else it ends with is noted only.
///
/// Strikes and decisive failures on the RU entry are weighed the same in every home.
#[derive(Debug)]
pub struct Entry {
    primary: String,
    ru: Option<String>,
    file: Option<PathBuf>,
    state: Mutex<State>,
    /// `file`'s writer: its own thread, so no caller waits on the disk ([`Writer::queue`]).
    writer: Option<Arc<Writer>>,
}

impl Drop for Entry {
    fn drop(&mut self) {
        if let Some(writer) = &self.writer {
            writer.close();
        }
    }
}

/// Now, Unix ms.
fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

fn ms(d: Duration) -> u64 {
    u64::try_from(d.as_millis()).unwrap_or(u64::MAX)
}

/// Whether the hold that began at `since` is over at `now`: past [`RU_HOLD`], or dated in the
/// future (a clock that moved).
fn hold_over(since: u64, now: u64) -> bool {
    now.saturating_sub(since) >= ms(RU_HOLD) || since > now.saturating_add(ms(FUTURE_SLACK))
}

/// `entry.json` as it was left for `server_url`; `None` when there is nothing to go by, said why.
fn read_record(path: &std::path::Path, server_url: &str) -> Option<Record> {
    let file = path.display();
    let record = match std::fs::read_to_string(path) {
        Ok(text) => serde_json::from_str::<Record>(&text).map_err(|e| e.to_string()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            tracing::debug!(%file, server = server_url, "entry: nothing remembered");
            return None;
        }
        Err(e) => Err(e.to_string()),
    };
    match record {
        Ok(record) if record.server_url == server_url => Some(record),
        Ok(record) => {
            tracing::debug!(
                %file,
                recorded_for = %record.server_url,
                server = server_url,
                "entry: the record is for another server address: ignored"
            );
            None
        }
        Err(e) => {
            tracing::warn!(
                %file,
                "entry: the record is not readable ({e}); taken as nothing remembered"
            );
            None
        }
    }
}

impl Entry {
    /// For `server_url`, remembering in the data directory's `entry.json` — the app's and the
    /// CLI's. Without a data directory: in memory only, and a warning.
    pub fn open_default(server_url: &str) -> Self {
        match crate::paths::afklink_dir() {
            Ok(dir) => Self::open(Some(dir.join(FILE_NAME)), server_url, now_ms()),
            Err(e) => {
                tracing::warn!(
                    "entry: no data directory ({e:#}); the way to the server is chosen for this run \
                     only"
                );
                Self::open(None, server_url, now_ms())
            }
        }
    }

    /// For `server_url`, remembering in `path`.
    pub fn open_at(path: PathBuf, server_url: &str) -> Self {
        Self::open(Some(path), server_url, now_ms())
    }

    /// For `server_url`, remembering nothing: what an agent built without one uses (the tests').
    pub fn in_memory(server_url: &str) -> Self {
        Self::open(None, server_url, now_ms())
    }

    /// `primary` with `alternative` as its RU entry and `home` known, in memory: tests that cannot
    /// use the production hosts (a local server on two ports). Not an API.
    #[doc(hidden)]
    pub fn with_alternative(primary: &str, alternative: &str, home: Home) -> Self {
        tracing::debug!(
            primary,
            alternative,
            "entry: an alternative given by hand (tests)"
        );
        Self::build(
            primary.to_string(),
            Some(alternative.to_string()),
            None,
            home,
        )
    }

    fn build(primary: String, ru: Option<String>, file: Option<PathBuf>, home: Home) -> Self {
        let current = match (home, &ru) {
            (Home::Unknown | Home::Ru, Some(_)) => Endpoint::Ru,
            _ => Endpoint::Primary,
        };
        Self {
            primary,
            ru,
            writer: file.clone().map(Writer::new),
            file,
            state: Mutex::new(State {
                home,
                current,
                ru_since_ms: None,
                primary_suspect: false,
                strikes: Vec::new(),
                primary_worked: false,
                switched: false,
                switch_why: String::new(),
                saved: None,
                primary_down: None,
            }),
        }
    }

    fn open(file: Option<PathBuf>, server_url: &str, now: u64) -> Self {
        let ru = ru_alternative(server_url);
        let Some(alternative) = ru else {
            tracing::debug!(
                server = server_url,
                "entry: the server address has no RU alternative (a development or hand-set \
                 server): every connection uses it"
            );
            return Self::build(server_url.to_string(), None, None, Home::Unknown);
        };
        let record = file
            .as_deref()
            .and_then(|path| read_record(path, server_url));
        let home = Home::from_record(record.as_ref().and_then(|r| r.home.as_deref()));
        let entry = Self::build(server_url.to_string(), Some(alternative), file, home);
        {
            let mut s = crate::lock(&entry.state);
            // The primary failed here before: with home other the hold counts from then; with home
            // unknown it is kept for a sign-in that says other. With home ru it decides nothing.
            if let Some(record) = record
                .as_ref()
                .filter(|r| home != Home::Ru && r.prefer == Endpoint::Ru.as_str())
            {
                s.primary_suspect = true;
                s.ru_since_ms = Some(record.since_ms);
                s.switch_why = record.why.clone();
                if home == Home::Other && !hold_over(record.since_ms, now) {
                    s.current = Endpoint::Ru;
                }
            }
            tracing::info!(
                file = %entry.file.as_ref().map_or_else(|| "-".into(), |f| f.display().to_string()),
                home = home.as_str(),
                first = s.current.as_str(),
                ru_since_ms = s.ru_since_ms,
                hold_h = RU_HOLD.as_secs() / 3600,
                probation = s.primary_suspect,
                why = record.as_ref().map_or("-", |r| r.why.as_str()),
                "entry: the way the first attempt takes ({})",
                match (home, s.current) {
                    (Home::Unknown, _) => "no sign-in has said where this PC is",
                    (Home::Ru, _) => "this PC is in Russia: the RU entry always first",
                    (Home::Other, Endpoint::Ru) => {
                        "the configured address failed here; it is tried again when the hold ends"
                    }
                    (Home::Other, Endpoint::Primary) => "the configured address",
                }
            );
            s.saved = record;
        }
        entry
    }

    /// Whether the server address has an RU alternative at all.
    pub fn has_alternative(&self) -> bool {
        self.ru.is_some()
    }

    /// The way in use (the next attempt's, between attempts): what HTTP tries first.
    pub fn preferred(&self) -> Endpoint {
        if self.ru.is_none() {
            return Endpoint::Primary;
        }
        crate::lock(&self.state).current
    }

    /// Where this PC is, as far as this agent knows.
    pub fn home(&self) -> Home {
        crate::lock(&self.state).home
    }

    /// The RU entry's address, when this PC is in Russia and sits on the primary: whether it
    /// answers is to be checked now and then, without signing in, and [`Self::ru_answers`] said.
    pub fn ru_to_return(&self) -> Option<&str> {
        let ru = self.ru.as_deref()?;
        let s = crate::lock(&self.state);
        (s.home == Home::Ru && s.current == Endpoint::Primary).then_some(ru)
    }

    /// The RU entry answered that check: the next attempt, made at once by the caller, takes it.
    pub fn ru_answers(&self) {
        let mut s = crate::lock(&self.state);
        s.return_to_ru(true, now_ms());
        tracing::info!(
            from = Endpoint::Primary.as_str(),
            to = Endpoint::Ru.as_str(),
            home = s.home.as_str(),
            "entry: switching: the RU entry answers again; this PC is in Russia, so back to it"
        );
    }

    /// The address of `endpoint`'s socket: the primary itself when there is no alternative.
    pub fn url_of(&self, endpoint: Endpoint) -> &str {
        match (endpoint, &self.ru) {
            (Endpoint::Ru, Some(ru)) => ru,
            _ => &self.primary,
        }
    }

    /// The addresses to try for `url` (an agent's HTTP address), in order: the way in use first,
    /// its RU alternative or the primary second — when `url` has one ([`ru_alternative`]); else
    /// `url` alone. Whatever the signaling server is: the updater's manifest is on the production
    /// host even for a build pointed elsewhere. Before any socket, the way in use is the remembered
    /// one.
    ///
    /// Each caller keeps its own fallback (the app's `updater`, `diagnostics::upload`,
    /// `start_failure`); what HTTP sees never moves the socket.
    pub fn http_order(&self, url: &str) -> Vec<(Endpoint, String)> {
        let Some(alternative) = ru_alternative(url) else {
            return vec![(Endpoint::Primary, url.to_string())];
        };
        match self.preferred() {
            Endpoint::Primary => vec![
                (Endpoint::Primary, url.to_string()),
                (Endpoint::Ru, alternative),
            ],
            Endpoint::Ru => vec![
                (Endpoint::Ru, alternative),
                (Endpoint::Primary, url.to_string()),
            ],
        }
    }

    /// Whether the next attempt is the first since failures of the other way decided the switch to
    /// this one: it has nothing to wait for (`crate::reconnect::cap`). Not the return to the RU entry
    /// after the one try through the primary, nor a move for the home's sake or after the hold.
    pub fn switched(&self) -> bool {
        crate::lock(&self.state).switched
    }

    /// Which way the next signaling attempt takes, and why. With home other, past [`RU_HOLD`] on the
    /// RU entry, the primary again, on probation.
    pub fn next_attempt(&self) -> Attempt {
        self.next_attempt_at(now_ms())
    }

    fn next_attempt_at(&self, now: u64) -> Attempt {
        if self.ru.is_none() {
            return Attempt {
                endpoint: Endpoint::Primary,
                url: self.primary.clone(),
                why: "the configured address (it has no RU alternative)".into(),
            };
        }
        let mut s = crate::lock(&self.state);
        s.switched = false;
        if s.home == Home::Other && s.current == Endpoint::Ru {
            if let Some(since) = s.ru_since_ms {
                if hold_over(since, now) {
                    s.current = Endpoint::Primary;
                    s.primary_suspect = true;
                    s.strikes.clear();
                    tracing::info!(
                        from = Endpoint::Ru.as_str(),
                        to = Endpoint::Primary.as_str(),
                        on_ru_h = now.saturating_sub(since) / 3_600_000,
                        hold_h = RU_HOLD.as_secs() / 3600,
                        dated_in_future = since > now,
                        "entry: switching: the RU entry has been in use for the hold since the \
                         configured address failed; the configured address is tried again, on \
                         probation"
                    );
                }
            }
        }
        let endpoint = s.current;
        let why = match (endpoint, s.primary_suspect) {
            (Endpoint::Ru, _) if s.home == Home::Ru => {
                "the RU entry (this PC is in Russia)".to_string()
            }
            (Endpoint::Ru, _) if s.home == Home::Unknown => {
                "the RU entry (no sign-in has said yet where this PC is)".to_string()
            }
            (Endpoint::Primary, _) if s.home != Home::Other => {
                "the configured address, one try (the RU entry failed; it is next again)"
                    .to_string()
            }
            (Endpoint::Primary, false) => "the configured address".to_string(),
            (Endpoint::Primary, true) => {
                "the configured address, on probation (it failed here \
                                          before; one path failure sends the agent to the RU entry)"
                    .to_string()
            }
            (Endpoint::Ru, _) => format!(
                "the RU entry (the configured address failed here {} min ago; it is tried again {} \
                 h after that)",
                s.ru_since_ms.map_or(0, |since| now.saturating_sub(since) / 60_000),
                RU_HOLD.as_secs() / 3600
            ),
        };
        let strikes = s.strikes.len();
        tracing::debug!(
            endpoint = endpoint.as_str(),
            home = s.home.as_str(),
            strikes,
            %why,
            "entry: the next attempt's way"
        );
        drop(s);
        Attempt {
            endpoint,
            url: self.url_of(endpoint).to_string(),
            why,
        }
    }

    /// A connection through `endpoint` was authenticated, and the server's word on it was `ru` or
    /// none (`way_ru`): that is this PC's home from now on (the module's «Home»), remembered for the
    /// next start (`entry.json`), as the RU entry's use is. A probe of the RU entry that got here
    /// switches the agent to it ([`Self::switch`]).
    pub fn connected(&self, endpoint: Endpoint, way_ru: bool) {
        self.connected_when(endpoint, way_ru, now_ms(), Instant::now());
    }

    fn connected_when(&self, endpoint: Endpoint, way_ru: bool, now: u64, mono: Instant) {
        if self.ru.is_none() {
            return;
        }
        let mut s = crate::lock(&self.state);
        if endpoint == Endpoint::Ru && s.current == Endpoint::Primary {
            // Only a probe connects through the RU entry while the primary is in use.
            let Some(run) = s.primary_down else {
                tracing::warn!(
                    "entry: a connection through the RU entry was authenticated while the \
                     configured address is in use and no probe was due; the way is not changed \
                     and nothing is remembered"
                );
                return;
            };
            let reason = format!(
                "{}; a probe of the RU entry right after the last was authenticated",
                run.seen(mono)
            );
            self.switch(&mut s, Endpoint::Primary, &reason, now);
        }
        let home = if way_ru { Home::Ru } else { Home::Other };
        let was = std::mem::replace(&mut s.home, home);
        if was != home {
            s.strikes.clear();
            s.primary_down = None;
            tracing::info!(
                was = was.as_str(),
                home = home.as_str(),
                endpoint = endpoint.as_str(),
                "entry: this PC's home by the server's word at the sign-in (no word: other)"
            );
        }
        match (home, endpoint) {
            (Home::Ru, _) => {
                let since = s.ru_since_ms.unwrap_or(now);
                let why = "the server sees this PC in Russia".to_string();
                self.remember(&mut s, Endpoint::Ru, since, why);
                s.primary_worked = endpoint == Endpoint::Primary;
            }
            // Here for the home's sake only, and the home is another: the primary never failed.
            (_, Endpoint::Ru) if s.ru_since_ms.is_none() => {
                s.current = Endpoint::Primary;
                s.primary_suspect = false;
                tracing::info!(
                    "entry: this connection stays on the RU entry; the next attempt, and HTTP from \
                     now on, take the configured address first"
                );
                self.remember(&mut s, Endpoint::Primary, now, "no word of Russia".into());
            }
            (_, Endpoint::Ru) => {
                let since = s.ru_since_ms.unwrap_or(now);
                let why = if s.switch_why.is_empty() {
                    "the configured address failed".into()
                } else {
                    s.switch_why.clone()
                };
                self.remember(&mut s, Endpoint::Ru, since, why);
            }
            (_, Endpoint::Primary) if was != home => {
                self.remember(&mut s, Endpoint::Primary, now, "no word of Russia".into());
            }
            // The RU entry remembered from before the hold stays until the primary proves itself.
            (_, Endpoint::Primary) => {}
        }
    }

    /// How an attempt through `endpoint` ended: strikes, probation, a switch, the record — each
    /// logged with its reason. Returns the probe of the RU entry to make now, in the same round and
    /// without the backoff's wait, when this was the configured address's name or route failing
    /// once more in a run past [`PROBE_AFTER_FAILURES`] and [`PROBE_AFTER`]; else `None`.
    pub fn record(&self, endpoint: Endpoint, verdict: &Verdict) -> Option<Attempt> {
        self.record_when(endpoint, verdict, now_ms(), Instant::now())
    }

    fn record_when(
        &self,
        endpoint: Endpoint,
        verdict: &Verdict,
        now: u64,
        mono: Instant,
    ) -> Option<Attempt> {
        let weight = verdict.weight.as_str();
        let why = verdict.why.as_str();
        if self.ru.is_none() {
            match verdict.weight {
                Weight::Decisive | Weight::Strike => tracing::warn!(
                    weight,
                    "entry: path failure on the configured address ({why}); it has no RU \
                     alternative, nothing to switch to"
                ),
                _ => tracing::debug!(weight, "entry: attempt on the configured address: {why}"),
            }
            return None;
        }
        let mut s = crate::lock(&self.state);
        if endpoint == Endpoint::Ru && s.current == Endpoint::Primary {
            if let Some(run) = s.primary_down {
                // A probe that was not authenticated (that one switched the agent): noted only.
                let (failures, lasted_s) = (run.failures, run.lasted(mono).as_secs());
                if verdict.weight == Weight::Unreachable {
                    tracing::debug!(
                        failures,
                        lasted_s,
                        "entry: the probe of the RU entry failed by its name or route too, right \
                         after the configured address did: this PC's own network looks down; \
                         noted only, the configured address stays in use: {why}"
                    );
                } else {
                    tracing::debug!(
                        failures,
                        lasted_s,
                        weight,
                        "entry: the probe of the RU entry ended short of authentication; noted \
                         only, the configured address stays in use: {why}"
                    );
                }
                return None;
            }
        }
        if endpoint != s.current {
            tracing::debug!(
                endpoint = endpoint.as_str(),
                current = s.current.as_str(),
                weight,
                "entry: an attempt on a way no longer in use; noted only: {why}"
            );
            return None;
        }
        if endpoint == Endpoint::Primary && s.home != Home::Other {
            Self::back_to_ru(&mut s, verdict, now);
            return None;
        }
        if endpoint == Endpoint::Primary {
            if verdict.weight == Weight::Unreachable {
                let run = s.primary_down.get_or_insert(DownRun {
                    since: mono,
                    failures: 0,
                });
                run.failures = run.failures.saturating_add(1);
                let run = *run;
                let lasted = run.lasted(mono);
                let probe = run.failures >= PROBE_AFTER_FAILURES && lasted >= PROBE_AFTER;
                tracing::debug!(
                    failures = run.failures,
                    lasted_s = lasted.as_secs(),
                    strikes = s.strikes.len(),
                    probe_after_failures = PROBE_AFTER_FAILURES,
                    probe_after_s = PROBE_AFTER.as_secs(),
                    probe,
                    "entry: the configured address's name or route failed; not a path failure: \
                     {why}"
                );
                if !probe {
                    return None;
                }
                return Some(Attempt {
                    endpoint: Endpoint::Ru,
                    url: self.url_of(Endpoint::Ru).to_string(),
                    why: format!("a probe of the RU entry at once: {}", run.seen(mono)),
                });
            }
            if let Some(run) = s.primary_down.take() {
                tracing::debug!(
                    failures = run.failures,
                    lasted_s = run.lasted(mono).as_secs(),
                    weight,
                    "entry: the configured address ended otherwise than by its name or route: the \
                     run of those ends"
                );
            }
        }
        s.strikes
            .retain(|t| now.saturating_sub(*t) < ms(STRIKE_WINDOW));
        let decisive = match verdict.weight {
            Weight::Neutral => {
                tracing::debug!(
                    endpoint = endpoint.as_str(),
                    strikes = s.strikes.len(),
                    "entry: not a path failure: {why}"
                );
                return None;
            }
            Weight::Healthy { proven } => {
                let cleared = s.strikes.len();
                s.strikes.clear();
                tracing::debug!(
                    endpoint = endpoint.as_str(),
                    proven,
                    strikes_cleared = cleared,
                    "entry: the way works: {why}"
                );
                if proven && endpoint == Endpoint::Primary {
                    if s.primary_suspect {
                        s.primary_suspect = false;
                        tracing::info!(
                            "entry: the configured address proved itself again ({why}): no \
                             longer on probation"
                        );
                    }
                    let why = "the configured address proved itself again";
                    self.remember(&mut s, Endpoint::Primary, now, why.into());
                }
                return None;
            }
            // On the RU entry in use (the primary's returned above): its own name or box.
            Weight::Strike | Weight::Unreachable => false,
            Weight::Decisive => true,
        };
        if endpoint == Endpoint::Ru && !decisive {
            // `t <= now`: after a clock set back the next strike counts rather than waits for it.
            let since = s.strikes.last().filter(|t| **t <= now).map(|t| now - t);
            if let Some(since_ms) = since.filter(|d| *d < ms(RU_STRIKE_SPACING)) {
                tracing::debug!(
                    weight,
                    strikes = s.strikes.len(),
                    since_ms,
                    spacing_ms = ms(RU_STRIKE_SPACING),
                    "entry: a path failure on the RU entry too soon after the last counted one: the \
                     same outage, noted only: {why}"
                );
                return None;
            }
        }
        s.strikes.push(now);
        let needed = if endpoint == Endpoint::Primary && s.primary_suspect {
            1
        } else {
            STRIKES_TO_SWITCH
        };
        let strikes = s.strikes.len();
        tracing::warn!(
            endpoint = endpoint.as_str(),
            url = self.url_of(endpoint),
            weight,
            strikes,
            needed,
            window_min = STRIKE_WINDOW.as_secs() / 60,
            probation = endpoint == Endpoint::Primary && s.primary_suspect,
            "entry: path failure: {why}"
        );
        if !decisive && strikes < needed {
            return None;
        }
        let reason = if decisive {
            format!("a decisive failure on {}: {why}", endpoint.as_str())
        } else {
            format!(
                "{strikes} path failure(s) on {} within {} min (the last: {why})",
                endpoint.as_str(),
                STRIKE_WINDOW.as_secs() / 60
            )
        };
        self.switch(&mut s, endpoint, &reason, now);
        s.switched = true;
        None
    }

    /// The one switch between the ways: from `from` to the other, for `reason`, with strikes
    /// starting again. To the RU entry: the hold counts from `now` and the configured address is
    /// on probation. To the configured address with home other: it is what the next start begins on.
    /// Under the state's lock.
    fn switch(&self, s: &mut State, from: Endpoint, reason: &str, now: u64) {
        let to = from.other();
        s.current = to;
        s.strikes.clear();
        s.primary_down = None;
        match to {
            Endpoint::Ru => {
                s.ru_since_ms = Some(now);
                s.primary_suspect = true;
                s.switch_why = reason.to_string();
            }
            Endpoint::Primary => {
                if s.home == Home::Other {
                    self.remember(s, Endpoint::Primary, now, "the RU entry failed".into());
                }
            }
        }
        tracing::info!(
            from = from.as_str(),
            to = to.as_str(),
            url = self.url_of(to),
            "entry: switching: {reason}; the way in use is now {}",
            to.as_str()
        );
    }

    /// Home ru or unknown, and the one try through the configured address is over, however it
    /// ended: the RU entry again. Only a failure of the path, not a name that did not resolve or a
    /// server's close, is kept against the configured address, for a sign-in that says home other;
    /// a connection that proved itself clears it. Under the state's lock.
    fn back_to_ru(s: &mut State, verdict: &Verdict, now: u64) {
        // Signed in there, or answered with a refusal; a connection that then delivered nothing at
        // all did not work.
        let answered = matches!(verdict.weight, Weight::Healthy { .. }) || s.primary_worked;
        let worked = answered && verdict.weight != Weight::Decisive;
        s.return_to_ru(worked, now);
        match verdict.weight {
            Weight::Decisive | Weight::Strike => {
                s.ru_since_ms = Some(now);
                s.primary_suspect = true;
                s.switch_why = verdict.why.clone();
            }
            Weight::Healthy { proven: true } => {
                s.ru_since_ms = None;
                s.primary_suspect = false;
            }
            Weight::Neutral | Weight::Unreachable | Weight::Healthy { proven: false } => {}
        }
        tracing::info!(
            from = Endpoint::Primary.as_str(),
            to = Endpoint::Ru.as_str(),
            home = s.home.as_str(),
            weight = verdict.weight.as_str(),
            worked,
            "entry: switching: the one try through the configured address is over, the RU entry \
             again: {}",
            verdict.why
        );
    }

    /// Have the home, and `prefer` as the way the next start begins on, written to `entry.json` by
    /// the record's thread, unless it says so already. Called under the state lock; never waits for
    /// the disk.
    fn remember(&self, s: &mut State, prefer: Endpoint, since_ms: u64, why: String) {
        let record = Record {
            v: VERSION,
            server_url: self.primary.clone(),
            home: Some(s.home.as_str().into()),
            prefer: prefer.as_str().into(),
            since_ms,
            why,
        };
        if s.saved.as_ref().is_some_and(|saved| record.says_as(saved)) {
            tracing::trace!("entry: remembered already: {}", record.what());
            return;
        }
        match &self.writer {
            Some(writer) => writer.queue(record.clone()),
            None => tracing::debug!(
                "entry: nothing is remembered across starts; for this run: {}",
                record.what()
            ),
        }
        s.saved = Some(record);
    }

    /// Tests: [`Self::record`] at `now`, Unix ms, with the monotonic clock at the same point
    /// ([`tests::mono`]).
    #[cfg(test)]
    fn record_at(&self, endpoint: Endpoint, verdict: &Verdict, now: u64) -> Option<Attempt> {
        self.record_when(endpoint, verdict, now, tests::mono(now))
    }

    /// Tests: [`Self::connected`] at `now` with no word from the server, as [`Self::record_at`].
    #[cfg(test)]
    fn connected_at(&self, endpoint: Endpoint, now: u64) {
        self.connected_when(endpoint, false, now, tests::mono(now));
    }

    /// Tests: wait (bounded) until every change handed to the record's thread is carried out.
    #[cfg(test)]
    fn flush(&self) -> bool {
        self.writer
            .as_ref()
            .is_none_or(|w| w.flush(Duration::from_secs(10)))
    }

    /// Tests: hold the record's thread inside each change until the gate is released.
    #[cfg(test)]
    fn hold_writes(&self) -> Arc<Gate> {
        let gate = Gate::held();
        let writer = self.writer.as_ref().expect("an entry with a file");
        crate::lock(&writer.slot).gate = Some(Arc::clone(&gate));
        gate
    }

    /// Tests: every change counts as slow (the warning's branch without a slow disk).
    #[cfg(test)]
    fn every_write_slow(&self) {
        let writer = self.writer.as_ref().expect("an entry with a file");
        crate::lock(&writer.slot).slow = Duration::ZERO;
    }

    /// Tests: the next change panics on the record's thread, once.
    #[cfg(test)]
    fn panic_next_write(&self) {
        let writer = self.writer.as_ref().expect("an entry with a file");
        crate::lock(&writer.slot).panic_next = true;
    }

    /// Tests: the entry's writer, to watch it after the entry is gone.
    #[cfg(test)]
    fn writer(&self) -> Arc<Writer> {
        Arc::clone(self.writer.as_ref().expect("an entry with a file"))
    }

    /// Tests: changes the record's thread carried out.
    #[cfg(test)]
    fn writes_done(&self) -> u64 {
        self.writer
            .as_ref()
            .map_or(0, |w| crate::lock(&w.slot).done)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PROD: &str = "wss://api.afklink.app/ws/agent";
    const RU: &str = "wss://api.ru.afklink.app/ws/agent";
    const H: u64 = 3_600_000;
    const MIN: u64 = 60_000;
    /// Some Unix time to start from.
    const T0: u64 = 1_790_000_000_000;

    /// The monotonic clock when the wall clock reads `now` (`T0` and after): one fixed origin for
    /// every test, so that times in ms map to instants as they are.
    pub(super) fn mono(now: u64) -> Instant {
        static ORIGIN: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
        *ORIGIN.get_or_init(Instant::now) + Duration::from_millis(now.saturating_sub(T0))
    }

    fn strike() -> Verdict {
        Verdict::new(Weight::Strike, "test strike".into())
    }
    fn decisive() -> Verdict {
        Verdict::new(Weight::Decisive, "test decisive".into())
    }
    fn neutral() -> Verdict {
        Verdict::new(Weight::Neutral, "test neutral".into())
    }
    fn healthy(proven: bool) -> Verdict {
        Verdict::new(Weight::Healthy { proven }, "test healthy".into())
    }

    /// A file of its own under the temp dir, removed on drop.
    struct TempFile(PathBuf);

    impl TempFile {
        fn new() -> Self {
            let dir = std::env::temp_dir().join(format!("afklink-entry-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&dir).expect("create temp dir");
            Self(dir.join(FILE_NAME))
        }
        fn read(&self) -> Option<Record> {
            let text = std::fs::read_to_string(&self.0).ok()?;
            Some(serde_json::from_str(&text).expect("a record"))
        }
        /// The way and home in the file.
        fn says(&self) -> Option<(String, Option<String>)> {
            self.read().map(|r| (r.prefer, r.home))
        }
        /// The entry of a PC whose home is known to be other, from a file that says so.
        fn abroad(&self) -> Entry {
            let record = record(Some("other"), "primary", T0);
            std::fs::write(&self.0, serde_json::to_string(&record).expect("json")).expect("write");
            Entry::open(Some(self.0.clone()), PROD, T0)
        }
    }

    fn record(home: Option<&str>, prefer: &str, since_ms: u64) -> Record {
        Record {
            v: VERSION,
            server_url: PROD.into(),
            home: home.map(str::to_string),
            prefer: prefer.into(),
            since_ms,
            why: "test".into(),
        }
    }

    /// [`TempFile::says`] for home other with the primary first.
    fn primary_first() -> Option<(String, Option<String>)> {
        Some(("primary".into(), Some("other".into())))
    }

    /// The entry of a PC whose first sign-in brought no word of Russia, remembering nothing.
    fn abroad() -> Entry {
        let entry = Entry::open(None, PROD, T0);
        entry.connected_at(Endpoint::Ru, T0);
        assert_eq!(
            (entry.home(), entry.preferred()),
            (Home::Other, Endpoint::Primary)
        );
        entry
    }

    impl Drop for TempFile {
        fn drop(&mut self) {
            if let Some(dir) = self.0.parent() {
                let _ = std::fs::remove_dir_all(dir);
            }
        }
    }

    #[test]
    fn only_the_production_host_has_an_ru_alternative() {
        let ru = |url: &str| ru_alternative(url);
        assert_eq!(ru(PROD).as_deref(), Some(RU));
        assert_eq!(
            ru("https://api.afklink.app/download/latest.json").as_deref(),
            Some("https://api.ru.afklink.app/download/latest.json")
        );
        assert_eq!(
            ru("https://api.afklink.app/download/AFKLink-0.6.0.exe").as_deref(),
            Some("https://api.ru.afklink.app/download/AFKLink-0.6.0.exe")
        );
        assert_eq!(
            ru("https://api.afklink.app/api/diagnostics/agent").as_deref(),
            Some("https://api.ru.afklink.app/api/diagnostics/agent")
        );
        // Any case, spaces around, the scheme's own port, a query, no path at all.
        assert_eq!(
            ru("  WSS://API.AFKLINK.APP/ws/agent ").as_deref(),
            Some("wss://api.ru.afklink.app/ws/agent")
        );
        assert_eq!(
            ru("wss://api.afklink.app:443/ws/agent").as_deref(),
            Some(RU)
        );
        assert_eq!(
            ru("https://api.afklink.app/download/latest.json?x=1#f").as_deref(),
            Some("https://api.ru.afklink.app/download/latest.json?x=1#f")
        );
        assert_eq!(
            ru("wss://api.afklink.app").as_deref(),
            Some("wss://api.ru.afklink.app")
        );
        // Development, hand-set, another host, plain transport, another port, credentials, the RU
        // entry itself: none.
        for none in [
            "ws://localhost:8787/ws/agent",
            "ws://127.0.0.1:8787/ws/agent",
            "wss://example.test/ws/agent",
            "wss://web.example.test/ws/agent",
            "ws://api.afklink.app/ws/agent",
            "http://api.afklink.app/download/latest.json",
            "wss://api.afklink.app:8443/ws/agent",
            "wss://user:pw@api.afklink.app/ws/agent",
            "wss://api.afklink.app.evil.test/ws/agent",
            "wss://xapi.afklink.app/ws/agent",
            RU,
            "not a url",
            "",
        ] {
            assert_eq!(ru(none), None, "{none}");
        }
    }

    fn connect_failed(stage: ConnectStage, failure: ConnectFailure) -> ConnectFailed {
        ConnectFailed {
            url: PROD.into(),
            stage,
            failure,
            elapsed: Duration::from_millis(1234),
            peer: None,
            detail: "test".into(),
        }
    }

    #[test]
    fn what_a_failed_connect_counts_as() {
        use ConnectFailure::*;
        use ConnectStage::*;
        let weight = |endpoint, stage, failure| {
            let failed = connect_failed(stage, failure);
            classify_failure(
                endpoint,
                &anyhow::Error::new(failed).context("signaling connect"),
            )
            .weight
        };
        for endpoint in [Endpoint::Primary, Endpoint::Ru] {
            // The path dropped, refused or reset us, or a gateway failed: a strike.
            for (stage, failure) in [
                (Tcp, Timeout),
                (Upgrade, Timeout),
                (Tcp, Refused),
                (Upgrade, Reset),
                (Upgrade, Tls),
                (Upgrade, Status(502)),
                (Upgrade, Status(522)),
            ] {
                assert_eq!(
                    weight(endpoint, stage, failure),
                    Weight::Strike,
                    "{endpoint:?} {stage:?} {failure:?}"
                );
            }
            // The server answered, or this PC refused (a firewall): nothing of the path's on the
            // primary, but on the RU entry this PC would stay offline on it for good.
            let kept = match endpoint {
                Endpoint::Primary => Weight::Neutral,
                Endpoint::Ru => Weight::Strike,
            };
            for (stage, failure) in [
                (Upgrade, Status(404)),
                (Upgrade, Status(403)),
                (Upgrade, Status(426)),
                (Upgrade, Other),
                (Tcp, Other),
            ] {
                assert_eq!(
                    weight(endpoint, stage, failure),
                    kept,
                    "{endpoint:?} {stage:?} {failure:?}"
                );
            }
        }
        // The name or the route, on either way: what it counts as is the entry's to say (a run
        // on the primary, a strike on the RU entry in use, nothing on a probe).
        for (stage, failure) in [(Dns, NotResolved), (Dns, Timeout), (Tcp, Unreachable)] {
            for endpoint in [Endpoint::Primary, Endpoint::Ru] {
                assert_eq!(weight(endpoint, stage, failure), Weight::Unreachable);
            }
        }
    }

    #[test]
    fn what_a_failed_handshake_counts_as() {
        let silent = anyhow::Error::new(HandshakeSilent {
            awaiting: "challenge",
            silent_for: Duration::from_secs(10),
            frames: 0,
            spare_address: false,
        })
        .context("signaling connect");
        for endpoint in [Endpoint::Primary, Endpoint::Ru] {
            let v = classify_failure(endpoint, &silent);
            assert_eq!(v.weight, Weight::Decisive, "{endpoint:?}");
        }
        // Another address of the RU entry's name is to be tried before the way is left; the
        // primary's addresses all lead to one network.
        let spare = anyhow::Error::new(HandshakeSilent {
            awaiting: "challenge",
            silent_for: Duration::from_secs(10),
            frames: 0,
            spare_address: true,
        });
        assert_eq!(
            classify_failure(Endpoint::Ru, &spare).weight,
            Weight::Strike
        );
        assert_eq!(
            classify_failure(Endpoint::Primary, &spare).weight,
            Weight::Decisive
        );
        // Cut by the network before `agent_ready`: a strike on either way.
        let cut = anyhow::Error::new(HandshakeBroken("test reset".into())).context("connect");
        for endpoint in [Endpoint::Primary, Endpoint::Ru] {
            assert_eq!(classify_failure(endpoint, &cut).weight, Weight::Strike);
        }
        let v = classify_failure(Endpoint::Primary, &silent);
        assert_eq!(v.weight, Weight::Decisive);
        assert!(
            v.why.contains("10000 ms") && v.why.contains("challenge"),
            "{}",
            v.why
        );
        // Refused (unbound, blocked, outdated): the server answered.
        let refused = anyhow::Error::new(HandshakeRefused {
            code: "pubkey_mismatch".into(),
            message: None,
            awaiting: "agent_ready",
        })
        .context("signaling connect");
        assert_eq!(
            classify_failure(Endpoint::Primary, &refused).weight,
            Weight::Healthy { proven: false }
        );
        // Anything untyped (the backend closed during the handshake, a bad message): not counted.
        let other = anyhow::anyhow!("expected challenge, the backend closed the connection");
        assert_eq!(
            classify_failure(Endpoint::Ru, &other).weight,
            Weight::Neutral
        );
    }

    fn end(cause: EndCause, frames: u64, bytes: u64) -> LinkEnd {
        LinkEnd {
            cause,
            received_bytes: bytes,
            frames,
            lived: Duration::from_secs(95),
            spare_address: false,
        }
    }

    #[test]
    fn what_an_ended_connection_counts_as() {
        let w = |e: LinkEnd| {
            let on = [Endpoint::Primary, Endpoint::Ru].map(|way| classify_end(way, &e).weight);
            assert_eq!(on[0], on[1], "{e:?}");
            on[0]
        };
        // Silent with not one frame after the handshake: decisive.
        assert_eq!(w(end(EndCause::Silence, 0, 0)), Weight::Decisive);
        // Silent after a few kilobytes (the observed freeze: ~19 pings, then nothing): a strike.
        assert_eq!(w(end(EndCause::Silence, 19, 285)), Weight::Strike);
        assert_eq!(
            w(end(EndCause::Silence, 400, PROVEN_BYTES - 1)),
            Weight::Strike
        );
        // Silent after more than a freezing path lets through: proven, however it ended.
        for cause in [
            EndCause::Silence,
            EndCause::WsError,
            EndCause::ClosedByBackend { code: Some(1001) },
        ] {
            assert_eq!(
                w(end(cause, 5000, PROVEN_BYTES)),
                Weight::Healthy { proven: true },
                "{cause:?}"
            );
        }
        // The server's clean close (a deploy): healthy.
        assert_eq!(
            w(end(EndCause::ClosedByBackend { code: Some(1001) }, 3, 100)),
            Weight::Healthy { proven: false }
        );
        // A reset or a failed write, or this agent's own end: not counted.
        for cause in [
            EndCause::StreamEnded,
            EndCause::WsError,
            EndCause::SendFailed,
            EndCause::SendTimeout,
            EndCause::Goodbye,
            EndCause::Retired,
            EndCause::OrchestratorGone,
        ] {
            assert_eq!(w(end(cause, 3, 100)), Weight::Neutral, "{cause:?}");
        }
        // On the RU entry one cut before it had been up for a minute is a strike, this agent's own
        // end is not; on the primary neither.
        let early = |cause, lived_ms| LinkEnd {
            lived: Duration::from_millis(lived_ms),
            ..end(cause, 3, 100)
        };
        for (cause, on_ru) in [
            (EndCause::StreamEnded, Weight::Strike),
            (EndCause::WsError, Weight::Strike),
            (EndCause::SendFailed, Weight::Strike),
            (EndCause::SendTimeout, Weight::Strike),
            (EndCause::Goodbye, Weight::Neutral),
        ] {
            let e = early(cause, 59_999);
            assert_eq!(classify_end(Endpoint::Ru, &e).weight, on_ru, "{cause:?}");
            let primary = classify_end(Endpoint::Primary, &e).weight;
            assert_eq!(primary, Weight::Neutral, "{cause:?}");
            assert_eq!(w(early(cause, 60_000)), Weight::Neutral, "{cause:?}");
        }
        // Not a frame, while the RU entry's name has another address to try.
        let spare = LinkEnd {
            spare_address: true,
            ..end(EndCause::Silence, 0, 0)
        };
        let on = [Endpoint::Primary, Endpoint::Ru].map(|way| classify_end(way, &spare).weight);
        assert_eq!(on, [Weight::Decisive, Weight::Strike]);
    }

    /* ── Home ───────────────────────────────────────────────────────────────────────────────── */

    impl Entry {
        /// [`Self::connected`] at `now` with the server's word `ru`.
        fn connected_ru_at(&self, endpoint: Endpoint, now: u64) {
            self.connected_when(endpoint, true, now, mono(now));
        }
    }

    const S: u64 = 1_000;

    #[test]
    fn a_first_start_takes_the_ru_entry_and_the_sign_in_says_the_home() {
        // With the word: home ru, and no hold ever ends it.
        let file = TempFile::new();
        let entry = Entry::open(Some(file.0.clone()), PROD, T0);
        let first = entry.next_attempt_at(T0);
        assert_eq!(
            (entry.home(), first.endpoint),
            (Home::Unknown, Endpoint::Ru)
        );
        entry.connected_ru_at(Endpoint::Ru, T0 + S);
        entry.record_at(Endpoint::Ru, &healthy(false), T0 + H);
        assert_eq!(entry.next_attempt_at(T0 + 1000 * H).endpoint, Endpoint::Ru);
        assert!(entry.flush());
        assert_eq!(file.says(), Some(("ru".into(), Some("ru".into()))));
        // The same word again writes nothing.
        entry.connected_ru_at(Endpoint::Ru, T0 + 1000 * H);
        assert!(entry.flush());
        assert_eq!(entry.writes_done(), 1);
        drop(entry);
        let next = Entry::open(Some(file.0.clone()), PROD, T0 + 2000 * H);
        assert_eq!((next.home(), next.preferred()), (Home::Ru, Endpoint::Ru));

        // Without it (abroad, or an older server): home other, the primary from the next attempt
        // on, not on probation, and the connection that said so moves nothing when it ends.
        let file = TempFile::new();
        let entry = Entry::open(Some(file.0.clone()), PROD, T0);
        entry.connected_at(Endpoint::Ru, T0 + S);
        entry.record_at(Endpoint::Ru, &decisive(), T0 + H);
        let next = entry.next_attempt_at(T0 + H);
        assert_eq!(
            (entry.home(), next.endpoint),
            (Home::Other, Endpoint::Primary)
        );
        assert!(!next.why.contains("probation"), "{}", next.why);
        entry.record_at(Endpoint::Primary, &strike(), T0 + H);
        assert_eq!(entry.preferred(), Endpoint::Primary, "two strikes, as ever");
        assert!(entry.flush());
        assert_eq!(file.says(), primary_first());
    }

    #[test]
    fn an_older_builds_choice_of_the_ru_entry_holds_with_an_older_server() {
        let file = TempFile::new();
        let old = record(None, "ru", T0);
        std::fs::write(&file.0, serde_json::to_string(&old).expect("json")).expect("write");
        let entry = Entry::open(Some(file.0.clone()), PROD, T0 + H);
        assert_eq!(entry.next_attempt_at(T0 + H).endpoint, Endpoint::Ru);
        entry.connected_at(Endpoint::Ru, T0 + H);
        assert_eq!(entry.home(), Home::Other);
        assert_eq!(
            entry.next_attempt_at(T0 + 23 * H).endpoint,
            Endpoint::Ru,
            "the hold"
        );
        let after = entry.next_attempt_at(T0 + 24 * H);
        assert_eq!(after.endpoint, Endpoint::Primary);
        assert!(after.why.contains("probation"), "{}", after.why);
        assert!(entry.flush());
        assert_eq!(file.read().map(|r| r.since_ms), Some(T0), "dated as it was");
    }

    #[test]
    fn at_home_ru_two_counted_strikes_give_the_primary_one_try() {
        for home in [Home::Ru, Home::Unknown] {
            for outcome in [
                strike(),
                decisive(),
                neutral(),
                unreachable(),
                healthy(false),
                healthy(true),
            ] {
                let entry = Entry::with_alternative(PROD, RU, home);
                entry.record_at(Endpoint::Ru, &strike(), T0);
                assert_eq!(entry.next_attempt_at(T0 + 40 * S).endpoint, Endpoint::Ru);
                entry.record_at(Endpoint::Ru, &unreachable(), T0 + 40 * S);
                let one = entry.next_attempt_at(T0 + 41 * S);
                assert_eq!((one.endpoint, one.url.as_str()), (Endpoint::Primary, PROD));
                assert!(one.why.contains("one try"), "{}", one.why);
                // However it ends, no probe and the RU entry again, with a clean count unless the
                // server answered on the primary.
                let none = entry.record_at(Endpoint::Primary, &outcome, T0 + 42 * S);
                assert_eq!(none, None);
                assert_eq!(entry.preferred(), Endpoint::Ru, "{home:?} {outcome:?}");
                entry.record_at(Endpoint::Ru, &strike(), T0 + 43 * S);
                let answered = matches!(outcome.weight, Weight::Healthy { .. });
                let next = if answered {
                    Endpoint::Primary
                } else {
                    Endpoint::Ru
                };
                assert_eq!(entry.preferred(), next, "{home:?} {outcome:?}");
            }
        }
    }

    /// A PC to which the RU entry alone is closed: whatever closes it, the primary has its try.
    #[test]
    fn a_pc_the_ru_entry_alone_is_closed_to_gets_the_primary() {
        use ConnectFailure::{Other, Status};
        for home in [Home::Unknown, Home::Ru] {
            // A firewall's refusal, a 4xx on the way.
            for (stage, failure) in [
                (ConnectStage::Tcp, Other),
                (ConnectStage::Upgrade, Status(403)),
            ] {
                let entry = Entry::with_alternative(PROD, RU, home);
                let v = classify_connect(Endpoint::Ru, &connect_failed(stage, failure));
                entry.record_at(Endpoint::Ru, &v, T0);
                assert_eq!(entry.preferred(), Endpoint::Ru);
                entry.record_at(Endpoint::Ru, &v, T0 + 30 * S);
                assert_eq!(entry.preferred(), Endpoint::Primary, "{home:?} {failure:?}");
            }
            // It signs in, and is reset each time.
            let reset = LinkEnd {
                lived: Duration::from_secs(1),
                ..end(EndCause::WsError, 1, 20)
            };
            let reset = classify_end(Endpoint::Ru, &reset);
            let closed = end(EndCause::ClosedByBackend { code: Some(1001) }, 1, 20);
            let closed = classify_end(Endpoint::Ru, &closed);
            for (first, next) in [(&reset, Endpoint::Primary), (&closed, Endpoint::Ru)] {
                let entry = Entry::with_alternative(PROD, RU, home);
                entry.connected_ru_at(Endpoint::Ru, T0);
                entry.record_at(Endpoint::Ru, &reset, T0);
                entry.connected_ru_at(Endpoint::Ru, T0 + 15 * S);
                if first == &closed {
                    // The server's close frame in between: the strike is cleared.
                    entry.record_at(Endpoint::Ru, first, T0 + 16 * S);
                }
                entry.connected_ru_at(Endpoint::Ru, T0 + 29 * S);
                entry.record_at(Endpoint::Ru, &reset, T0 + 30 * S);
                assert_eq!(entry.preferred(), next, "{home:?}");
            }
        }
        // Back from a primary that worked, signed in and cut at once.
        let entry = Entry::with_alternative(PROD, RU, Home::Ru);
        entry.record_at(Endpoint::Ru, &decisive(), T0);
        entry.connected_ru_at(Endpoint::Primary, T0 + S);
        entry.record_at(Endpoint::Primary, &neutral(), T0 + H);
        entry.connected_ru_at(Endpoint::Ru, T0 + H + S);
        entry.record_at(Endpoint::Ru, &strike(), T0 + H + 2 * S);
        assert_eq!(entry.preferred(), Endpoint::Primary);
    }

    /// A PC the RU entry does not reach, on a primary that works: every break costs it one failed
    /// try of the RU entry, whatever the break looks like and however long the connection lived.
    #[test]
    fn after_a_primary_that_worked_one_failure_of_the_ru_entry_gives_it_back() {
        for lived in [2 * S, 5 * H] {
            for (how_it_ended, given_back) in [
                (neutral(), true),
                (strike(), true),
                (healthy(false), true),
                (healthy(true), true),
                (decisive(), false),
            ] {
                let entry = Entry::with_alternative(PROD, RU, Home::Ru);
                entry.record_at(Endpoint::Ru, &decisive(), T0);
                entry.connected_ru_at(Endpoint::Primary, T0 + S);
                let t = T0 + S + lived;
                entry.record_at(Endpoint::Primary, &how_it_ended, t);
                assert_eq!(entry.preferred(), Endpoint::Ru);
                entry.record_at(Endpoint::Ru, &strike(), t + 100);
                let back = entry.preferred() == Endpoint::Primary;
                assert_eq!(back, given_back, "{how_it_ended:?} after {lived} ms");
            }
        }
        // The check found it reachable, and the sign-in then failed.
        let entry = Entry::with_alternative(PROD, RU, Home::Ru);
        entry.record_at(Endpoint::Ru, &decisive(), now_ms());
        entry.connected_ru_at(Endpoint::Primary, now_ms());
        entry.ru_answers();
        assert_eq!(entry.preferred(), Endpoint::Ru);
        entry.record(Endpoint::Ru, &strike());
        assert_eq!(entry.preferred(), Endpoint::Primary);
    }

    #[test]
    fn at_home_ru_a_connection_on_the_primary_is_left_for_the_ru_entry() {
        let file = TempFile::new();
        let known = record(Some("ru"), "ru", T0);
        std::fs::write(&file.0, serde_json::to_string(&known).expect("json")).expect("write");
        let entry = Entry::open(Some(file.0.clone()), PROD, T0);
        assert_eq!(entry.ru_to_return(), None, "it is the way in use");
        entry.record_at(Endpoint::Ru, &decisive(), T0);
        entry.connected_ru_at(Endpoint::Primary, T0 + S);
        assert_eq!(entry.ru_to_return(), Some(RU));
        let manifest = "https://api.afklink.app/download/latest.json";
        assert_eq!(
            entry.http_order(manifest)[0].0,
            Endpoint::Primary,
            "what works"
        );
        entry.ru_answers();
        assert_eq!(entry.ru_to_return(), None);
        assert_eq!(entry.next_attempt_at(T0 + 2 * S).endpoint, Endpoint::Ru);
        // The end of the connection left behind moves nothing.
        entry.record_at(Endpoint::Primary, &decisive(), T0 + 2 * S);
        assert_eq!(entry.preferred(), Endpoint::Ru);
        assert!(entry.flush());
        assert_eq!(
            file.read(),
            Some(known),
            "the next start begins on the RU entry"
        );
    }

    #[test]
    fn a_sign_in_without_the_word_ends_home_ru_and_one_with_it_begins_it() {
        // Through the RU entry: the primary never failed here, so it is next.
        let entry = Entry::with_alternative(PROD, RU, Home::Ru);
        entry.connected_at(Endpoint::Ru, T0);
        assert_eq!(
            (entry.home(), entry.preferred()),
            (Home::Other, Endpoint::Primary)
        );
        // Through the primary, after the RU entry failed: it stays.
        let entry = Entry::with_alternative(PROD, RU, Home::Ru);
        entry.record_at(Endpoint::Ru, &decisive(), T0);
        entry.connected_at(Endpoint::Primary, T0 + S);
        entry.record_at(Endpoint::Primary, &healthy(false), T0 + H);
        assert_eq!(
            (entry.home(), entry.preferred()),
            (Home::Other, Endpoint::Primary)
        );
        // The primary failed a moment ago: the RU entry is kept for the hold, as with home other.
        let entry = Entry::with_alternative(PROD, RU, Home::Ru);
        entry.record_at(Endpoint::Ru, &decisive(), T0);
        entry.record_at(Endpoint::Primary, &strike(), T0 + S);
        entry.connected_at(Endpoint::Ru, T0 + 2 * S);
        assert_eq!(
            (entry.home(), entry.preferred()),
            (Home::Other, Endpoint::Ru)
        );
        assert_eq!(
            entry.next_attempt_at(T0 + 25 * H).endpoint,
            Endpoint::Primary
        );

        // Back in Russia, on the primary: the RU entry once this connection ends.
        let entry = abroad();
        entry.connected_ru_at(Endpoint::Primary, T0 + S);
        assert_eq!(
            (entry.home(), entry.preferred()),
            (Home::Ru, Endpoint::Primary)
        );
        assert_eq!(entry.ru_to_return(), Some(RU));
        entry.record_at(Endpoint::Primary, &healthy(true), T0 + H);
        assert_eq!(entry.preferred(), Endpoint::Ru);
    }

    /// Only failures that decided a switch make the next attempt a first try, and only the next one.
    #[test]
    fn a_first_try_follows_a_switch_that_failures_decided_and_nothing_else() {
        for home in [Home::Ru, Home::Unknown] {
            let entry = Entry::with_alternative(PROD, RU, home);
            entry.record_at(Endpoint::Ru, &strike(), T0);
            assert!(!entry.switched(), "one strike");
            entry.record_at(Endpoint::Ru, &strike(), T0 + 29 * S);
            assert!(!entry.switched(), "the same outage");
            entry.record_at(Endpoint::Ru, &strike(), T0 + 30 * S);
            assert!(entry.switched(), "{home:?}");
            assert_eq!(
                entry.next_attempt_at(T0 + 31 * S).endpoint,
                Endpoint::Primary
            );
            assert!(!entry.switched(), "it is being made");
            // The return after the one try is no such switch.
            entry.record_at(Endpoint::Primary, &strike(), T0 + 32 * S);
            assert_eq!(entry.preferred(), Endpoint::Ru);
            assert!(!entry.switched(), "{home:?}");
        }
        // Nor a move for the home's sake, nor the end of the hold.
        let entry = Entry::with_alternative(PROD, RU, Home::Unknown);
        entry.connected_at(Endpoint::Ru, T0);
        entry.record_at(Endpoint::Ru, &strike(), T0 + S);
        assert_eq!(entry.preferred(), Endpoint::Primary);
        assert!(!entry.switched());
        let entry = abroad();
        entry.record_at(Endpoint::Primary, &decisive(), T0);
        assert!(entry.switched(), "abroad as well");
        entry.next_attempt_at(T0 + S);
        let after = entry.next_attempt_at(T0 + 25 * H);
        assert_eq!(after.endpoint, Endpoint::Primary);
        assert!(!entry.switched());
    }

    #[test]
    fn on_the_ru_entry_strikes_of_one_outage_count_once() {
        assert_eq!(RU_STRIKE_SPACING, Duration::from_secs(30));
        for home in [Home::Ru, Home::Unknown, Home::Other] {
            let on_ru = || {
                let entry = Entry::with_alternative(PROD, RU, home);
                if home == Home::Other {
                    entry.record_at(Endpoint::Primary, &decisive(), T0);
                }
                assert_eq!(entry.preferred(), Endpoint::Ru);
                entry
            };
            // A server restart: the connection ends, the next is refused 0.16 s later.
            let entry = on_ru();
            entry.record_at(Endpoint::Ru, &strike(), T0);
            entry.record_at(Endpoint::Ru, &strike(), T0 + 160);
            entry.record_at(Endpoint::Ru, &unreachable(), T0 + 29_999);
            assert_eq!(entry.preferred(), Endpoint::Ru, "{home:?}");
            // An entry that is down refuses at the backoff's pace, never 30 s apart: the count is
            // from the last strike that counted, so it is left all the same.
            let entry = on_ru();
            let mut left_after = None;
            let mut t = 0;
            for gap in [0, 1, 2, 4, 8, 20, 5, 13, 7] {
                t += gap;
                entry.record_at(Endpoint::Ru, &strike(), T0 + t * S);
                if entry.preferred() == Endpoint::Primary {
                    left_after = Some(t);
                    break;
                }
            }
            assert_eq!(
                left_after,
                Some(35),
                "{home:?}: the first refusal 30 s after the first"
            );
            // A decisive failure does not wait.
            let entry = on_ru();
            entry.record_at(Endpoint::Ru, &strike(), T0);
            entry.record_at(Endpoint::Ru, &decisive(), T0 + 160);
            assert_eq!(entry.preferred(), Endpoint::Primary, "{home:?}");
            // A clock set back between two strikes does not hold the second one.
            let entry = on_ru();
            entry.record_at(Endpoint::Ru, &strike(), T0 + H);
            entry.record_at(Endpoint::Ru, &strike(), T0 + MIN);
            assert_eq!(entry.preferred(), Endpoint::Primary, "{home:?}");
        }
    }

    #[test]
    fn two_strikes_within_the_window_switch_and_one_does_not() {
        let entry = abroad();
        assert_eq!(entry.next_attempt_at(T0).endpoint, Endpoint::Primary);
        entry.record_at(Endpoint::Primary, &strike(), T0);
        assert_eq!(
            entry.preferred(),
            Endpoint::Primary,
            "one strike is not enough"
        );
        // A neutral attempt changes nothing; a second strike within the window switches — here an
        // hour later, as two idle connections cut at the slowest freeze reported are.
        entry.record_at(Endpoint::Primary, &neutral(), T0 + MIN);
        assert_eq!(entry.preferred(), Endpoint::Primary);
        entry.record_at(Endpoint::Primary, &strike(), T0 + H + 5 * MIN);
        let next = entry.next_attempt_at(T0 + H + 6 * MIN);
        assert_eq!((next.endpoint, next.url.as_str()), (Endpoint::Ru, RU));
        assert!(next.why.contains("RU entry"), "{}", next.why);
    }

    #[test]
    fn strikes_further_apart_than_the_window_do_not_add_up() {
        assert_eq!(STRIKE_WINDOW, Duration::from_secs(3 * 3600));
        let entry = abroad();
        entry.record_at(Endpoint::Primary, &strike(), T0);
        entry.record_at(Endpoint::Primary, &strike(), T0 + 3 * H + MIN);
        assert_eq!(entry.preferred(), Endpoint::Primary);
        entry.record_at(Endpoint::Primary, &strike(), T0 + 3 * H + 2 * MIN);
        assert_eq!(
            entry.preferred(),
            Endpoint::Ru,
            "the last two were within the window"
        );
    }

    #[test]
    fn a_healthy_attempt_clears_the_strikes() {
        let entry = abroad();
        entry.record_at(Endpoint::Primary, &strike(), T0);
        entry.record_at(Endpoint::Primary, &healthy(false), T0 + MIN);
        entry.record_at(Endpoint::Primary, &strike(), T0 + 2 * MIN);
        assert_eq!(entry.preferred(), Endpoint::Primary, "cleared in between");
    }

    #[test]
    fn a_decisive_failure_switches_at_once_both_ways() {
        let entry = abroad();
        entry.record_at(Endpoint::Primary, &decisive(), T0);
        assert_eq!(entry.next_attempt_at(T0 + 1000).endpoint, Endpoint::Ru);
        entry.record_at(Endpoint::Ru, &decisive(), T0 + 2000);
        let back = entry.next_attempt_at(T0 + 3000);
        assert_eq!(
            (back.endpoint, back.url.as_str()),
            (Endpoint::Primary, PROD)
        );
        assert!(back.why.contains("probation"), "{}", back.why);
    }

    #[test]
    fn on_probation_one_strike_sends_the_primary_back_and_proof_ends_it() {
        let entry = abroad();
        entry.record_at(Endpoint::Primary, &decisive(), T0);
        // The RU entry fails twice: back to the primary, on probation.
        entry.record_at(Endpoint::Ru, &strike(), T0 + MIN);
        entry.record_at(Endpoint::Ru, &strike(), T0 + 2 * MIN);
        assert_eq!(entry.preferred(), Endpoint::Primary);
        entry.record_at(Endpoint::Primary, &strike(), T0 + 3 * MIN);
        assert_eq!(entry.preferred(), Endpoint::Ru, "one strike on probation");
        // Back once more; this time the primary proves itself: two strikes are needed again.
        entry.record_at(Endpoint::Ru, &decisive(), T0 + 4 * MIN);
        entry.record_at(Endpoint::Primary, &healthy(false), T0 + 5 * MIN);
        entry.record_at(Endpoint::Primary, &strike(), T0 + 6 * MIN);
        assert_eq!(
            entry.preferred(),
            Endpoint::Ru,
            "a clean close is not proof: still on probation"
        );
        entry.record_at(Endpoint::Ru, &decisive(), T0 + 7 * MIN);
        entry.record_at(Endpoint::Primary, &healthy(true), T0 + 8 * MIN);
        entry.record_at(Endpoint::Primary, &strike(), T0 + 9 * MIN);
        assert_eq!(
            entry.preferred(),
            Endpoint::Primary,
            "proven: off probation"
        );
    }

    #[test]
    fn the_primary_is_tried_again_after_the_hold_at_the_next_attempt() {
        let entry = abroad();
        entry.record_at(Endpoint::Primary, &decisive(), T0);
        assert_eq!(
            entry.next_attempt_at(T0 + 23 * H).endpoint,
            Endpoint::Ru,
            "within the hold"
        );
        let again = entry.next_attempt_at(T0 + 24 * H);
        assert_eq!(again.endpoint, Endpoint::Primary);
        assert!(again.why.contains("probation"), "{}", again.why);
        // It fails once: straight back, with a new hold.
        entry.record_at(Endpoint::Primary, &strike(), T0 + 24 * H + MIN);
        assert_eq!(
            entry.next_attempt_at(T0 + 47 * H).endpoint,
            Endpoint::Ru,
            "the hold counts from the new failure"
        );
        assert_eq!(
            entry.next_attempt_at(T0 + 48 * H + 2 * MIN).endpoint,
            Endpoint::Primary
        );
    }

    #[test]
    fn an_attempt_on_a_way_no_longer_in_use_moves_nothing() {
        let entry = abroad();
        entry.record_at(Endpoint::Primary, &decisive(), T0);
        entry.record_at(Endpoint::Primary, &decisive(), T0 + 1);
        assert_eq!(entry.preferred(), Endpoint::Ru);
    }

    #[test]
    fn a_server_without_an_alternative_never_switches() {
        for server in [
            "ws://localhost:8787/ws/agent",
            "wss://example.test/ws/agent",
        ] {
            let entry = Entry::open(None, server, T0);
            assert!(!entry.has_alternative());
            for t in 0..5 {
                entry.record_at(Endpoint::Primary, &decisive(), T0 + t);
            }
            let next = entry.next_attempt_at(T0 + 10);
            assert_eq!(
                (next.endpoint, next.url.as_str()),
                (Endpoint::Primary, server)
            );
            assert_eq!(entry.preferred(), Endpoint::Primary);
            // Nothing remembered for it either.
            entry.connected_at(Endpoint::Ru, T0 + 11);
        }
    }

    fn unreachable() -> Verdict {
        Verdict::new(Weight::Unreachable, "test dns not_resolved".into())
    }

    /// The spacing of the rounds below: about the backoff's top.
    const ROUND: u64 = 25_000;

    /// `n` rounds from `T0`, `ROUND` apart, in which the primary's name fails: each asks for the
    /// primary, and its failure asks for no probe while the run is short. The time of the last.
    fn primary_down(entry: &Entry, n: u64) -> u64 {
        let mut t = T0;
        for i in 0..n {
            t = T0 + i * ROUND;
            assert_eq!(entry.next_attempt_at(t).endpoint, Endpoint::Primary, "{i}");
            assert_eq!(
                entry.record_at(Endpoint::Primary, &unreachable(), t),
                None,
                "{i}"
            );
        }
        t
    }

    /// The rounds of [`primary_down`] until the run is past both thresholds: the next failure
    /// asks for a probe. The time of the last.
    fn primary_down_long(entry: &Entry) -> u64 {
        primary_down(entry, 3)
    }

    /// The primary's name fails at `t`, past both thresholds: the probe it asks for.
    fn fails_and_probes(entry: &Entry, t: u64) -> Attempt {
        assert_eq!(entry.next_attempt_at(t).endpoint, Endpoint::Primary);
        entry
            .record_at(Endpoint::Primary, &unreachable(), t)
            .expect("a probe at once")
    }

    #[test]
    fn a_run_of_name_failures_on_the_primary_asks_for_a_probe_only_past_both_thresholds() {
        assert_eq!(
            (PROBE_AFTER_FAILURES, PROBE_AFTER),
            (3, Duration::from_secs(60))
        );
        // Two failures, however far apart: no probe.
        let entry = abroad();
        assert_eq!(entry.record_at(Endpoint::Primary, &unreachable(), T0), None);
        assert_eq!(
            entry.record_at(Endpoint::Primary, &unreachable(), T0 + 10 * MIN),
            None
        );
        // Three within a minute (0, 25 and 50 s): none; the fourth, a minute after the first: one.
        let entry = abroad();
        assert_eq!(primary_down_long(&entry), T0 + 2 * ROUND);
        let probe = fails_and_probes(&entry, T0 + 3 * ROUND);
        assert_eq!((probe.endpoint, probe.url.as_str()), (Endpoint::Ru, RU));
        assert!(
            probe.why.contains("4 time(s) in a row over 75 s"),
            "{}",
            probe.why
        );
        // A probe moves nothing by itself.
        assert_eq!(entry.preferred(), Endpoint::Primary);
    }

    /// The network of the PC itself comes back during the backoff's wait after a failed probe:
    /// the next round is the primary's, never the RU entry's, so an ordinary outage never moves
    /// the agent.
    #[test]
    fn a_round_never_starts_with_a_probe_so_a_network_that_returns_stays_on_the_primary() {
        let entry = abroad();
        let mut t = primary_down_long(&entry);
        for round in 0..3 {
            t += ROUND;
            let probe = fails_and_probes(&entry, t);
            // The PC is offline: the probe right after fails by its name too.
            assert_eq!(
                entry.record_at(probe.endpoint, &unreachable(), t + 50),
                None,
                "no second probe in a round ({round})"
            );
        }
        // The network is back by the next round: it is the primary's, and it works.
        let next = entry.next_attempt_at(t + ROUND);
        assert_eq!(
            (next.endpoint, next.url.as_str()),
            (Endpoint::Primary, PROD)
        );
        assert_eq!(
            entry.record_at(Endpoint::Primary, &healthy(false), t + ROUND + 100),
            None
        );
        assert_eq!(entry.preferred(), Endpoint::Primary);
        assert!(crate::lock(&entry.state).primary_down.is_none());
        assert_eq!(
            entry.next_attempt_at(t + 2 * ROUND).endpoint,
            Endpoint::Primary
        );
    }

    #[test]
    fn whatever_a_probe_ends_with_short_of_authentication_is_noted_only() {
        // A strike already on the primary stays as it was.
        let entry = abroad();
        assert_eq!(entry.record_at(Endpoint::Primary, &strike(), T0 - 1), None);
        let mut t = primary_down_long(&entry);
        for outcome in [
            unreachable(),
            strike(),
            decisive(),
            neutral(),
            healthy(false),
        ] {
            t += ROUND;
            let probe = fails_and_probes(&entry, t);
            assert_eq!(entry.record_at(probe.endpoint, &outcome, t + 50), None);
            assert_eq!(entry.preferred(), Endpoint::Primary, "{outcome:?}");
            let s = crate::lock(&entry.state);
            assert_eq!(s.strikes, vec![T0 - 1], "{outcome:?}");
            assert!(!s.primary_suspect, "{outcome:?}");
        }
        // The RU entry remembered from before the hold (the primary on probation): the record and
        // the probation stay as they were too.
        let file = TempFile::new();
        let old = record(Some("other"), "ru", T0 - ms(RU_HOLD) - H);
        std::fs::write(&file.0, serde_json::to_string(&old).expect("json")).expect("write");
        let entry = Entry::open(Some(file.0.clone()), PROD, T0);
        assert_eq!(entry.preferred(), Endpoint::Primary, "past the hold");
        let mut t = primary_down_long(&entry);
        for outcome in [unreachable(), decisive(), healthy(false)] {
            t += ROUND;
            let probe = fails_and_probes(&entry, t);
            assert_eq!(entry.record_at(probe.endpoint, &outcome, t + 50), None);
            let s = crate::lock(&entry.state);
            assert_eq!(s.saved.as_ref(), Some(&old), "{outcome:?}");
            assert!(s.primary_suspect && s.strikes.is_empty(), "{outcome:?}");
        }
        assert!(entry.flush());
        assert_eq!(file.read(), Some(old), "the file untouched");
    }

    #[test]
    fn an_authenticated_probe_switches_as_any_switch_and_the_ru_rules_follow() {
        let file = TempFile::new();
        let entry = file.abroad();
        let t = primary_down_long(&entry) + ROUND;
        let probe = fails_and_probes(&entry, t);
        let at = t + 500;
        entry.connected_at(probe.endpoint, at);
        assert!(entry.flush());
        let saved = file.read().expect("remembered");
        assert_eq!((saved.prefer.as_str(), saved.since_ms), ("ru", at));
        assert!(
            saved.why.contains("4 time(s) in a row")
                && saved
                    .why
                    .contains("a probe of the RU entry right after the last was authenticated"),
            "{}",
            saved.why
        );
        {
            let s = crate::lock(&entry.state);
            assert_eq!(s.current, Endpoint::Ru);
            assert!(s.primary_suspect && s.strikes.is_empty() && s.primary_down.is_none());
        }
        // The hold counts from the switch: the RU entry just before it, the primary at it, on
        // probation.
        let hold = ms(RU_HOLD);
        assert_eq!(entry.next_attempt_at(at + hold - 1).endpoint, Endpoint::Ru);
        let back = entry.next_attempt_at(at + hold);
        assert_eq!(back.endpoint, Endpoint::Primary);
        assert!(back.why.contains("probation"), "{}", back.why);
    }

    #[test]
    fn an_authenticated_probe_that_then_ends_counts_by_the_ru_entrys_rules() {
        let file = TempFile::new();
        let entry = file.abroad();
        let t = primary_down_long(&entry) + ROUND;
        let probe = fails_and_probes(&entry, t);
        entry.connected_at(probe.endpoint, t + 500);
        // The connection the probe opened goes silent after a few kilobytes: a strike on the RU
        // entry in use; its name failing at the next attempt: the second, back to the primary.
        let silent = Verdict::new(Weight::Strike, "went silent".into());
        assert_eq!(entry.record_at(Endpoint::Ru, &silent, t + MIN), None);
        assert_eq!(entry.next_attempt_at(t + 2 * MIN).endpoint, Endpoint::Ru);
        assert_eq!(
            entry.record_at(Endpoint::Ru, &unreachable(), t + 2 * MIN),
            None
        );
        let back = entry.next_attempt_at(t + 3 * MIN);
        assert_eq!(back.endpoint, Endpoint::Primary);
        assert!(back.why.contains("probation"), "{}", back.why);
        assert!(entry.flush());
        assert_eq!(file.says(), primary_first(), "as the RU entry failed");
    }

    #[test]
    fn a_connection_through_the_ru_entry_without_a_probe_switches_nothing() {
        let file = TempFile::new();
        let entry = file.abroad();
        let log = logged(|| entry.connected_at(Endpoint::Ru, T0));
        assert!(
            log.contains("WARN") && log.contains("no probe was due"),
            "{log}"
        );
        assert_eq!(entry.preferred(), Endpoint::Primary);
        assert!(entry.flush());
        assert_eq!(file.says(), primary_first());
    }

    #[test]
    fn any_other_outcome_on_the_primary_ends_the_run() {
        for other in [neutral(), healthy(false), strike()] {
            let entry = abroad();
            let last = primary_down_long(&entry);
            assert_eq!(
                entry.record_at(Endpoint::Primary, &other, last + 1000),
                None
            );
            assert!(
                crate::lock(&entry.state).primary_down.is_none(),
                "{other:?}"
            );
            // A new run starts from one: two failures ask for nothing, however late.
            assert_eq!(
                entry.record_at(Endpoint::Primary, &unreachable(), last + 2000),
                None
            );
            assert_eq!(
                entry.record_at(Endpoint::Primary, &unreachable(), last + 10 * MIN),
                None,
                "two since {other:?}"
            );
        }
        // A switch by a decisive failure ends it as well; the RU entry is then simply in use.
        let entry = abroad();
        let last = primary_down_long(&entry);
        assert_eq!(
            entry.record_at(Endpoint::Primary, &decisive(), last + 1000),
            None
        );
        assert!(crate::lock(&entry.state).primary_down.is_none());
        assert_eq!(entry.next_attempt_at(last + 2000).endpoint, Endpoint::Ru);
    }

    #[test]
    fn a_server_without_an_alternative_never_probes() {
        for server in [
            "ws://localhost:8787/ws/agent",
            "wss://example.test/ws/agent",
        ] {
            let entry = Entry::open(None, server, T0);
            for i in 0..10 {
                let t = T0 + i * MIN;
                let next = entry.next_attempt_at(t);
                assert_eq!(
                    (next.endpoint, next.url.as_str()),
                    (Endpoint::Primary, server)
                );
                assert_eq!(
                    entry.record_at(Endpoint::Primary, &unreachable(), t + 100),
                    None
                );
            }
            assert!(crate::lock(&entry.state).primary_down.is_none());
        }
    }

    #[test]
    fn each_decision_of_the_run_is_logged_with_its_counts() {
        let entry = abroad();
        let log = logged(|| {
            let t = primary_down_long(&entry) + ROUND;
            let probe = fails_and_probes(&entry, t);
            entry.record_at(probe.endpoint, &unreachable(), t + 100);
            fails_and_probes(&entry, t + ROUND);
            entry.record_at(Endpoint::Ru, &neutral(), t + ROUND + 100);
            entry.record_at(Endpoint::Primary, &neutral(), t + 2 * ROUND);
        });
        let lines =
            |what: &str| -> Vec<&str> { log.lines().filter(|l| l.contains(what)).collect() };
        let failed = lines("the configured address's name or route failed");
        let expected = [
            "failures=1 lasted_s=0 strikes=0 probe_after_failures=3 probe_after_s=60 probe=false",
            "failures=2 lasted_s=25",
            "failures=3 lasted_s=50 strikes=0 probe_after_failures=3 probe_after_s=60 probe=false",
            "failures=4 lasted_s=75 strikes=0 probe_after_failures=3 probe_after_s=60 probe=true",
            "failures=5 lasted_s=100",
        ];
        assert_eq!(failed.len(), expected.len(), "{log}");
        for (line, fields) in failed.iter().zip(expected) {
            assert!(
                line.contains("DEBUG") && line.contains(fields),
                "{fields}: {line}"
            );
        }
        for (what, fields) in [
            (
                "this PC's own network looks down; noted only",
                "failures=4 lasted_s=75",
            ),
            (
                "ended short of authentication; noted only",
                "failures=5 lasted_s=100 weight=\"neutral\"",
            ),
            (
                "the run of those ends",
                "failures=5 lasted_s=125 weight=\"neutral\"",
            ),
        ] {
            assert!(
                lines(what).iter().any(|l| l.contains(fields)),
                "{what} / {fields}:\n{log}"
            );
        }
    }

    #[test]
    fn the_ru_entry_is_remembered_once_it_works_and_read_at_the_next_start() {
        let file = TempFile::new();
        let entry = file.abroad();
        assert_eq!(entry.writes_done(), 0, "nothing written at start");
        entry.record_at(Endpoint::Primary, &decisive(), T0);
        assert!(entry.flush());
        assert_eq!(
            file.says(),
            primary_first(),
            "not before the RU entry works"
        );
        entry.connected_at(Endpoint::Ru, T0 + 5000);
        assert!(entry.flush(), "the record's thread wrote it");
        let saved = file.read().expect("remembered");
        assert_eq!(saved.server_url, PROD);
        assert_eq!(saved.prefer, "ru");
        assert_eq!(
            saved.since_ms, T0,
            "dated by the primary's failure, not the connect"
        );
        assert!(saved.why.contains("decisive"), "{}", saved.why);

        // The next start, within the hold: on the RU entry, the primary on probation.
        let next_start = Entry::open(Some(file.0.clone()), PROD, T0 + 3 * H);
        let first = next_start.next_attempt_at(T0 + 3 * H);
        assert_eq!((first.endpoint, first.url.as_str()), (Endpoint::Ru, RU));
        assert_eq!(next_start.preferred(), Endpoint::Ru);
        // ... and the hold still counts from the failure.
        assert_eq!(
            next_start.next_attempt_at(T0 + 24 * H).endpoint,
            Endpoint::Primary
        );

        // A start after the hold: the primary first, on probation — one strike, back.
        let late = Entry::open(Some(file.0.clone()), PROD, T0 + 30 * H);
        let first = late.next_attempt_at(T0 + 30 * H);
        assert_eq!(first.endpoint, Endpoint::Primary);
        assert!(first.why.contains("probation"), "{}", first.why);
        late.record_at(Endpoint::Primary, &strike(), T0 + 30 * H + MIN);
        assert_eq!(late.preferred(), Endpoint::Ru);
        late.connected_at(Endpoint::Ru, T0 + 30 * H + 2 * MIN);
        assert!(late.flush());
        assert_eq!(
            file.read().map(|r| r.since_ms),
            Some(T0 + 30 * H + MIN),
            "the new failure's time"
        );
    }

    #[test]
    fn the_record_says_primary_when_it_proves_itself_or_the_ru_entry_fails() {
        let file = TempFile::new();
        // Proof: the primary, past the hold, carries more than a freezing path lets through.
        let entry = file.abroad();
        entry.record_at(Endpoint::Primary, &decisive(), T0);
        entry.connected_at(Endpoint::Ru, T0 + 1);
        assert!(entry.flush());
        assert_eq!(file.read().map(|r| r.prefer).as_deref(), Some("ru"));
        assert_eq!(
            entry.next_attempt_at(T0 + 25 * H).endpoint,
            Endpoint::Primary
        );
        entry.record_at(Endpoint::Primary, &healthy(false), T0 + 25 * H);
        assert!(entry.flush());
        assert_eq!(
            file.read().map(|r| r.prefer).as_deref(),
            Some("ru"),
            "a clean close is not proof"
        );
        entry.record_at(Endpoint::Primary, &healthy(true), T0 + 26 * H);
        assert!(entry.flush());
        assert_eq!(file.says(), primary_first());
        let fresh = Entry::open(Some(file.0.clone()), PROD, T0 + 26 * H);
        let first = fresh.next_attempt_at(T0 + 26 * H);
        assert_eq!(first.endpoint, Endpoint::Primary);
        assert!(!first.why.contains("probation"), "{}", first.why);

        // The RU entry fails while remembered: the primary is, as the agent leaves it.
        let entry = file.abroad();
        entry.record_at(Endpoint::Primary, &decisive(), T0);
        entry.connected_at(Endpoint::Ru, T0 + 1);
        assert!(entry.flush());
        assert_eq!(file.read().map(|r| r.prefer).as_deref(), Some("ru"));
        entry.record_at(Endpoint::Ru, &strike(), T0 + 2);
        assert!(entry.flush());
        assert_eq!(
            file.read().map(|r| r.prefer).as_deref(),
            Some("ru"),
            "one strike"
        );
        entry.record_at(Endpoint::Ru, &strike(), T0 + 2 + ms(RU_STRIKE_SPACING));
        assert!(entry.flush());
        assert_eq!(file.says(), primary_first());
        assert_eq!(entry.preferred(), Endpoint::Primary);
    }

    #[test]
    fn what_each_record_starts_on() {
        use Endpoint::{Primary, Ru};
        let file = TempFile::new();
        let starts = |text: &str, now: u64| {
            std::fs::write(&file.0, text).expect("write");
            let entry = Entry::open(Some(file.0.clone()), PROD, now);
            (entry.home(), entry.next_attempt_at(now).endpoint)
        };
        let of = |r: Record| serde_json::to_string(&r).expect("json");
        // Nothing to go by: the RU entry, until a sign-in says where this PC is.
        let mut elsewhere = record(Some("other"), "primary", T0);
        elsewhere.server_url = "wss://example.test/ws/agent".into();
        for (what, text) in [
            ("not readable", "{ not json".to_string()),
            ("another server's", of(elsewhere)),
            (
                "a home this build does not know",
                of(record(Some("mars"), "primary", T0)),
            ),
            ("an older build's", of(record(None, "ru", T0))),
            (
                "an older build's, past its hold",
                of(record(None, "ru", T0 - 30 * H)),
            ),
            (
                "an older build's, from the future",
                of(record(None, "ru", T0 + 100 * H)),
            ),
        ] {
            assert_eq!(starts(&text, T0 + H), (Home::Unknown, Ru), "{what}");
        }
        // The older build's file, as it wrote it.
        let old =
            format!(r#"{{"v":1,"server_url":"{PROD}","prefer":"ru","since_ms":{T0},"why":"x"}}"#);
        assert_eq!(starts(&old, T0 + H), (Home::Unknown, Ru));
        // Home ru: the RU entry whatever the date.
        for since in [T0, T0 - 1000 * H, T0 + 1000 * H] {
            assert_eq!(
                starts(&of(record(Some("ru"), "ru", since)), T0),
                (Home::Ru, Ru)
            );
        }
        // Home other: the hold, as before homes.
        for (prefer, since, first) in [
            ("primary", T0, Primary),
            ("ru", T0 - 23 * H, Ru),
            ("ru", T0 - 24 * H, Primary),
            ("ru", T0 + 100 * H, Primary),
        ] {
            assert_eq!(
                starts(&of(record(Some("other"), prefer, since)), T0),
                (Home::Other, first),
                "{prefer} since {since}"
            );
        }
        // A development or hand-set server never reads it and has no second way.
        for server in ["ws://localhost:8787/ws/agent", "wss://my.example/ws/agent"] {
            let dev = Entry::open(Some(file.0.clone()), server, T0);
            let next = dev.next_attempt_at(T0);
            assert_eq!((next.endpoint, next.url.as_str()), (Primary, server));
        }
    }

    #[test]
    fn http_goes_the_way_in_use_first_and_the_other_second() {
        let entry = abroad();
        let manifest = "https://api.afklink.app/download/latest.json";
        let ru_manifest = "https://api.ru.afklink.app/download/latest.json";
        assert_eq!(
            entry.http_order(manifest),
            vec![
                (Endpoint::Primary, manifest.to_string()),
                (Endpoint::Ru, ru_manifest.to_string())
            ]
        );
        entry.record_at(Endpoint::Primary, &decisive(), T0);
        assert_eq!(
            entry.http_order(manifest),
            vec![
                (Endpoint::Ru, ru_manifest.to_string()),
                (Endpoint::Primary, manifest.to_string())
            ]
        );
        // An address with no alternative: alone.
        assert_eq!(
            entry.http_order("https://example.test/latest.json"),
            vec![(
                Endpoint::Primary,
                "https://example.test/latest.json".to_string()
            )]
        );
        // A development build still falls back for the production host's files.
        let dev = Entry::open(None, "ws://localhost:8787/ws/agent", T0);
        assert_eq!(dev.http_order(manifest).len(), 2);
        assert_eq!(dev.http_order(manifest)[0].0, Endpoint::Primary);
    }

    /// What `f` logs at debug and above — on this thread and on the record's thread it starts,
    /// which logs as the thread that started it ([`Writer::start`]).
    fn logged(f: impl FnOnce()) -> String {
        #[derive(Clone, Default)]
        struct Capture(Arc<Mutex<Vec<u8>>>);
        impl std::io::Write for Capture {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                crate::lock(&self.0).extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let capture = Capture::default();
        let writer = capture.clone();
        let ours = tracing::Dispatch::new(
            tracing_subscriber::fmt()
                .with_max_level(tracing::Level::DEBUG)
                .with_ansi(false)
                .without_time()
                .with_thread_names(true)
                .with_writer(move || writer.clone())
                .finish(),
        );
        // A second live dispatcher makes tracing ask every one of them rather than cache "off" for
        // a call site another test's subscriber saw first.
        let _second = tracing::Dispatch::new(tracing_subscriber::registry());
        tracing::dispatcher::with_default(&ours, f);
        let log = String::from_utf8(crate::lock(&capture.0).clone()).expect("utf-8 log");
        log
    }

    /// Longer than anything here takes unless it waited on the held writer ([`Gate::LIMIT`]).
    const QUICK: Duration = Duration::from_secs(5);

    /// The field report's case (a 34 s write under the lock): the disk does not answer while the
    /// agent connects through the RU entry; nothing that decides or reads the way waits for it,
    /// on this thread or another.
    #[test]
    fn a_write_the_disk_holds_delays_neither_the_connect_nor_the_readers() {
        let file = TempFile::new();
        let entry = file.abroad();
        let gate = entry.hold_writes();
        entry.record_at(Endpoint::Primary, &decisive(), T0);

        let connect = Instant::now();
        entry.connected_at(Endpoint::Ru, T0 + 1);
        let connect = connect.elapsed();
        assert!(
            gate.wait_entered(1, QUICK),
            "the record's thread took the write"
        );
        // From here the write is held inside the disk until the gate is released.
        let manifest = "https://api.afklink.app/download/latest.json";
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            scope.spawn(|| {
                let started = Instant::now();
                let read = (
                    entry.preferred(),
                    entry.http_order(manifest)[0].0,
                    entry.next_attempt_at(T0 + 2).endpoint,
                );
                let _ = tx.send((read, started.elapsed()));
            });
            let got = rx.recv_timeout(QUICK);
            // On this thread too, while the other one may still be inside its calls.
            let here = Instant::now();
            entry.connected_at(Endpoint::Ru, T0 + 3);
            entry.record_at(Endpoint::Ru, &neutral(), T0 + 4);
            let here_preferred = entry.preferred();
            let here = here.elapsed();
            let written_while_held = file.says();
            // Released before asserting, so a failure ends the test rather than the scope's join
            // hanging on a reader that waited.
            gate.release();
            let ((preferred, http_first, next), readers) =
                got.expect("the readers returned while the write was held");
            assert_eq!(
                (preferred, http_first, next, here_preferred),
                (Endpoint::Ru, Endpoint::Ru, Endpoint::Ru, Endpoint::Ru)
            );
            assert!(connect < QUICK, "the connect took {connect:?}");
            assert!(readers < QUICK, "the readers took {readers:?}");
            assert!(here < QUICK, "this thread's calls took {here:?}");
            assert_eq!(
                written_while_held,
                primary_first(),
                "everything above returned before the held write was done"
            );
        });
        assert!(entry.flush(), "the write ends once the disk answers");
        assert_eq!(file.read().map(|r| r.since_ms), Some(T0));
        assert_eq!(
            entry.writes_done(),
            1,
            "the second connect wrote nothing new"
        );
    }

    /// A change in progress finishes before the next; a change not yet begun is replaced by the
    /// newer one. Either way the file ends as the last decision says.
    #[test]
    fn the_file_ends_as_the_last_change_says_whatever_the_disk_takes() {
        // Remember, then forget while the write is still on the disk: no file.
        let file = TempFile::new();
        let entry = file.abroad();
        let gate = entry.hold_writes();
        entry.record_at(Endpoint::Primary, &decisive(), T0);
        entry.connected_at(Endpoint::Ru, T0 + 1);
        assert!(gate.wait_entered(1, QUICK));
        entry.record_at(Endpoint::Ru, &decisive(), T0 + 2);
        assert_eq!(entry.preferred(), Endpoint::Primary);
        gate.release();
        assert!(entry.flush());
        assert_eq!(file.says(), primary_first(), "the last change");
        assert_eq!(entry.writes_done(), 2);
        drop(entry);

        // Remembered from before; forgotten, then remembered anew (twice over, while the forget
        // is held): the file holds the last record, and the change in between never ran.
        let old = record(Some("other"), "ru", T0);
        std::fs::write(&file.0, serde_json::to_string(&old).expect("json")).expect("write");
        let entry = Entry::open(Some(file.0.clone()), PROD, T0 + H);
        assert_eq!(entry.preferred(), Endpoint::Ru);
        let gate = entry.hold_writes();
        entry.record_at(Endpoint::Ru, &decisive(), T0 + H);
        assert!(gate.wait_entered(1, QUICK), "the forget is on the disk");
        entry.record_at(Endpoint::Primary, &decisive(), T0 + H + 1);
        entry.connected_at(Endpoint::Ru, T0 + H + 2);
        entry.record_at(Endpoint::Ru, &decisive(), T0 + H + 3);
        entry.record_at(Endpoint::Primary, &decisive(), T0 + H + 4);
        entry.connected_at(Endpoint::Ru, T0 + H + 5);
        gate.release();
        assert!(entry.flush());
        assert_eq!(
            file.read().map(|r| r.since_ms),
            Some(T0 + H + 4),
            "the last record, written after the forget"
        );
        assert_eq!(
            entry.writes_done(),
            2,
            "the held forget and the last save; the two between were superseded"
        );
        // And the next start follows it.
        drop(entry);
        assert_eq!(
            Entry::open(Some(file.0.clone()), PROD, T0 + 2 * H).preferred(),
            Endpoint::Ru
        );
    }

    /// A write that fails is a warning with its time; the choice in memory holds, the thread
    /// goes on to the next change, and nothing panics.
    #[test]
    fn a_failed_write_is_logged_and_the_choice_holds() {
        let dir = TempFile::new();
        // A directory that is not there: the temporary file cannot be created.
        let missing = dir
            .0
            .parent()
            .expect("a temp dir")
            .join("not-there")
            .join(FILE_NAME);
        let log = logged(|| {
            let entry = Entry::open(Some(missing.clone()), PROD, T0);
            // The home, learned; its write fails like the next.
            entry.connected_at(Endpoint::Ru, T0);
            assert!(entry.flush());
            entry.record_at(Endpoint::Primary, &decisive(), T0);
            entry.connected_at(Endpoint::Ru, T0 + 1);
            assert!(entry.flush());
            assert_eq!(
                entry.preferred(),
                Endpoint::Ru,
                "the choice holds for this run"
            );
            assert_eq!(entry.next_attempt_at(T0 + 2).endpoint, Endpoint::Ru);
            // Not tried again for the same record: as far as this process knows, it is handed.
            entry.connected_at(Endpoint::Ru, T0 + 3);
            assert!(entry.flush());
            assert_eq!(entry.writes_done(), 2);
            // The thread survived the failure: the next change is carried out.
            entry.record_at(Endpoint::Ru, &decisive(), T0 + 4);
            assert!(entry.flush());
            assert_eq!(entry.writes_done(), 3);
            assert_eq!(entry.preferred(), Endpoint::Primary);
        });
        assert!(!missing.exists());
        let failed = log
            .lines()
            .find(|l| l.contains("entry: the record not written"))
            .unwrap_or_else(|| panic!("the failure is logged:\n{log}"));
        assert!(
            failed.contains("WARN")
                && failed.contains("took_ms=")
                && failed.contains(WRITER_THREAD),
            "{failed}"
        );
        assert!(
            log.contains(
                "entry: queued for the record's thread: remember home other, the RU entry"
            ),
            "{log}"
        );
    }

    /// Each change is said when queued, when superseded and when done, with its time; a slow one
    /// at warn.
    #[test]
    fn each_change_is_logged_queued_superseded_and_done_and_a_slow_one_warns() {
        let file = TempFile::new();
        let log = logged(|| {
            let entry = file.abroad();
            entry.every_write_slow();
            let gate = entry.hold_writes();
            entry.record_at(Endpoint::Primary, &decisive(), T0);
            entry.connected_at(Endpoint::Ru, T0 + 1);
            assert!(gate.wait_entered(1, QUICK));
            entry.record_at(Endpoint::Ru, &decisive(), T0 + 2);
            entry.record_at(Endpoint::Primary, &decisive(), T0 + 3);
            entry.connected_at(Endpoint::Ru, T0 + 4);
            gate.release();
            assert!(entry.flush());
            assert_eq!(file.read().map(|r| r.since_ms), Some(T0 + 3));
        });
        assert!(
            log.contains("entry: a change not yet begun is superseded by a newer one"),
            "{log}"
        );
        let done = log
            .lines()
            .filter(|l| {
                l.contains(
                    "entry: written for the next start: remember home other, the RU entry first",
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(done.len(), 2, "{log}");
        assert!(
            done.iter().all(|l| l.contains("WARN")
                && l.contains("took_ms=")
                && l.contains("the disk took long")),
            "{done:?}"
        );
        assert!(
            !log.contains(
                "entry: written for the next start: remember home other, the primary first"
            ),
            "the change between never ran: {log}"
        );
        assert!(log.contains("entry: the record's thread started"), "{log}");
    }

    /// Dropped while one change is held on the disk and another waits: the drop returns at once
    /// and says how long the disk has taken; the record's thread still carries out both in order
    /// (the file as the last change says), then ends.
    #[test]
    fn a_change_held_or_pending_when_the_entry_is_dropped_is_written_and_the_thread_ends() {
        let file = TempFile::new();
        let log = logged(|| {
            let entry = file.abroad();
            let writer = entry.writer();
            entry.every_write_slow();
            let gate = entry.hold_writes();
            entry.record_at(Endpoint::Primary, &decisive(), T0);
            entry.connected_at(Endpoint::Ru, T0 + 1);
            assert!(gate.wait_entered(1, QUICK), "the first save is on the disk");
            // A forget, superseded by a newer save before the thread is free.
            entry.record_at(Endpoint::Ru, &decisive(), T0 + 2);
            entry.record_at(Endpoint::Primary, &decisive(), T0 + 3);
            entry.connected_at(Endpoint::Ru, T0 + 4);
            let dropped = Instant::now();
            drop(entry);
            let dropped = dropped.elapsed();
            gate.release();
            assert!(dropped < QUICK, "the drop took {dropped:?}");
            assert!(
                writer.flush(QUICK),
                "both changes carried out after the drop"
            );
            assert!(writer.wait_ended(QUICK), "the record's thread ended");
            let slot = crate::lock(&writer.slot);
            assert!(
                !slot.running && slot.busy.is_none() && slot.pending.is_none() && slot.closed,
                "{slot:?}"
            );
            assert_eq!(
                slot.done, 2,
                "the held save and the last; the forget superseded"
            );
        });
        assert_eq!(file.read().map(|r| r.since_ms), Some(T0 + 3), "{log}");
        let dropped = log
            .lines()
            .find(|l| l.contains("entry: dropped while the record's thread is inside a change"))
            .unwrap_or_else(|| panic!("the drop says the change in progress:\n{log}"));
        assert!(
            dropped.contains("WARN")
                && dropped.contains("in_progress_ms=")
                && dropped.contains("remember home other, the RU entry first"),
            "{dropped}"
        );
        assert!(
            log.contains("entry: the record's thread ends: nothing left to write"),
            "{log}"
        );
    }

    /// A panic inside a change: logged at error with what was lost, the slot cleared, the choice
    /// in memory kept; the next change starts a new thread and is written.
    #[test]
    fn a_panic_on_the_records_thread_is_logged_and_the_next_change_starts_a_new_one() {
        let file = TempFile::new();
        let log = logged(|| {
            let entry = file.abroad();
            let writer = entry.writer();
            entry.panic_next_write();
            entry.record_at(Endpoint::Primary, &decisive(), T0);
            entry.connected_at(Endpoint::Ru, T0 + 1);
            assert!(
                writer.wait_ended(QUICK),
                "the panicked thread's slot is cleared"
            );
            {
                let slot = crate::lock(&writer.slot);
                assert!(
                    !slot.running && slot.busy.is_none() && slot.pending.is_none(),
                    "{slot:?}"
                );
                assert_eq!(slot.done, 0, "the panicked save was not carried out");
            }
            assert_eq!(
                file.says(),
                primary_first(),
                "the panicked save never reached the disk"
            );
            assert_eq!(entry.preferred(), Endpoint::Ru, "the choice holds");
            // The next changes: a new thread carries them out.
            entry.record_at(Endpoint::Ru, &decisive(), T0 + 2);
            entry.record_at(Endpoint::Primary, &decisive(), T0 + 3);
            entry.connected_at(Endpoint::Ru, T0 + 4);
            assert!(entry.flush());
            assert_eq!(file.read().map(|r| r.since_ms), Some(T0 + 3));
        });
        let panicked = log
            .lines()
            .find(|l| l.contains("entry: the record's thread panicked inside a change"))
            .unwrap_or_else(|| panic!("the panic is logged:\n{log}"));
        assert!(
            panicked.contains("ERROR")
                && panicked.contains("remember home other, the RU entry first")
                && panicked.contains("in_progress_ms=")
                && panicked.contains("the next change starts a new thread"),
            "{panicked}"
        );
        assert_eq!(
            log.matches("entry: the record's thread started").count(),
            2,
            "{log}"
        );
    }

    /// A change handed while the disk has held the last one past the threshold says so at warn,
    /// with how long; below it only the queued line carries the time.
    #[test]
    fn a_change_queued_while_the_disk_holds_the_last_one_warns_how_long() {
        let run = |slow: bool| {
            let file = TempFile::new();
            logged(|| {
                let entry = file.abroad();
                if slow {
                    entry.every_write_slow();
                }
                let gate = entry.hold_writes();
                entry.record_at(Endpoint::Primary, &decisive(), T0);
                entry.connected_at(Endpoint::Ru, T0 + 1);
                assert!(gate.wait_entered(1, QUICK));
                entry.record_at(Endpoint::Ru, &decisive(), T0 + 2);
                gate.release();
                assert!(entry.flush());
                assert_eq!(file.says(), primary_first(), "the last change");
            })
        };
        const HUNG: &str = "entry: the record's thread is still inside a change";
        let log = run(true);
        let hung = log
            .lines()
            .find(|l| l.contains(HUNG))
            .unwrap_or_else(|| panic!("the hung write is said:\n{log}"));
        assert!(
            hung.contains("WARN")
                && hung.contains("in_progress_ms=")
                && hung.contains("remember home other, the RU entry first")
                && hung.contains("remember home other, the primary first"),
            "{hung}"
        );
        // At the real threshold (1 s) the same queue, a moment after the write began, is quiet.
        let log = run(false);
        assert!(!log.contains(HUNG), "{log}");
        let queued = log
            .lines()
            .find(|l| l.contains("the record's thread: remember home other, the primary"))
            .unwrap_or_else(|| panic!("the forget is queued:\n{log}"));
        assert!(
            queued.contains("in_progress=true") && queued.contains("in_progress_ms="),
            "{queued}"
        );
    }
}
