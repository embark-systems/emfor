//! The peer group as this daemon sees it (spec peer-group "Peer message
//! acceptance" and "Peer heartbeats and liveness"): the acceptance checks,
//! replay state and member liveness, without I/O.

use std::collections::HashMap;
use std::hash::Hash;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use tokio::time::Instant;

use super::crypto::{Keys, encode, encode_encrypted, encode_encrypted_v3, encode_encrypted_v4};
use super::stats::{PeerStats, Reject};
use super::wire::{
    Format, HEADER_LEN, Kind, MAGIC, MAGIC_V2, MAGIC_V3, MAGIC_V4, MAX_DATAGRAM, MIN_DATAGRAM_V2,
    MIN_DATAGRAM_V3, MIN_DATAGRAM_V4, Message, parse_payload,
};
use crate::config::Cipher;
use crate::quorum::Quorum;

/// A member is live while a message from it was accepted this recently.
pub const LIVE_WINDOW: Duration = Duration::from_secs(3);
/// Largest accepted difference between a message's `ts` and our clock.
pub const MAX_SKEW_MS: u64 = 5000;

/// A member enters the state "clock offset" when its latest
/// [`CLOCK_CONSECUTIVE`] offsets are all at least this far from our clock, in
/// milliseconds, in the same direction (spec peer-group, "Clock offset of
/// members").
pub const CLOCK_WARN_MS: u64 = 2000;
/// ... and leaves it when its latest offset is closer than this.
pub const CLOCK_CLEAR_MS: u64 = 1500;
/// How many messages in a row must be at least [`CLOCK_WARN_MS`] off, so
/// that one message delayed on the network does not look like a wrong clock.
pub const CLOCK_CONSECUTIVE: usize = 3;
/// A measurement is dropped when no message that passed the checks up to the
/// site has arrived from the member for this long.
pub const CLOCK_KEEP: Duration = Duration::from_secs(10);

/// At most one warning per source address and reason in this time.
pub(super) const WARN_EVERY: Duration = Duration::from_secs(60);
/// Rate-limit entries kept before old ones are dropped.
const MAX_WARN_ENTRIES: usize = 1024;

/// How many of a sender's latest `seq` numbers are remembered, so that a
/// message overtaken on the network is still accepted once.
const REPLAY_WINDOW: u64 = 64;

/// Replay state of one sender: its latest `boot`, the highest `seq`
/// accepted with it, the highest `ts`, and which of the
/// [`REPLAY_WINDOW`] numbers up to that `seq` were accepted (bit `i`:
/// `seq - i`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Last {
    boot: u64,
    seq: u64,
    ts: u64,
    window: u64,
}

impl Last {
    /// Whether `msg` is not a replay: with the same `boot`, a `seq` above
    /// the highest, or within the window and not accepted yet; with
    /// another `boot` (the sender restarted), a later `ts`.
    fn admits(&self, msg: &Message) -> bool {
        if msg.boot != self.boot {
            return msg.ts > self.ts;
        }
        if msg.seq > self.seq {
            return true;
        }
        let back = self.seq - msg.seq;
        back < REPLAY_WINDOW && self.window & (1 << back) == 0
    }

    /// The state after accepting `msg`, which [`Last::admits`] allowed.
    fn after(last: Option<Last>, msg: &Message) -> Last {
        match last {
            Some(l) if l.boot == msg.boot => {
                if msg.seq > l.seq {
                    let shift = msg.seq - l.seq;
                    let window = if shift >= REPLAY_WINDOW {
                        0
                    } else {
                        l.window << shift
                    };
                    Last {
                        boot: l.boot,
                        seq: msg.seq,
                        ts: l.ts.max(msg.ts),
                        window: window | 1,
                    }
                } else {
                    Last {
                        ts: l.ts.max(msg.ts),
                        window: l.window | 1 << (l.seq - msg.seq),
                        ..l
                    }
                }
            }
            _ => Last {
                boot: msg.boot,
                seq: msg.seq,
                ts: msg.ts,
                window: 1,
            },
        }
    }
}

/// The clock offsets measured from one member: the timestamp of a message
/// minus our clock at its arrival, in milliseconds (positive: the member is
/// ahead of us).
#[derive(Debug, Clone, Copy)]
struct Clock {
    /// The latest offsets, the newest last; `len` of them are set.
    recent: [i64; CLOCK_CONSECUTIVE],
    len: usize,
    /// When the latest one was measured.
    at: Instant,
    /// Whether the member is in the state "clock offset"; only
    /// [`Group::update_clock`] changes it.
    flagged: bool,
}

impl Clock {
    fn latest(&self) -> i64 {
        self.recent[CLOCK_CONSECUTIVE - 1]
    }

    /// The latest [`CLOCK_CONSECUTIVE`] offsets are all at least
    /// [`CLOCK_WARN_MS`] away from our clock, in one direction.
    fn off(&self) -> bool {
        self.len == CLOCK_CONSECUTIVE
            && (self.recent.iter().all(|o| *o >= CLOCK_WARN_MS as i64)
                || self.recent.iter().all(|o| *o <= -(CLOCK_WARN_MS as i64)))
    }
}

/// What we know about one other member.
#[derive(Debug, Default)]
struct PeerState {
    /// Clock offset measurements; see [`Group::note_clock`].
    clock: Option<Clock>,
    /// Replay state, from the messages accepted so far.
    last: Option<Last>,
    seen: Option<Instant>,
    live: bool,
    /// Send it `EMP3` rather than `EMP2` when encrypting: whether the
    /// latest encrypted message accepted from it was `EMP3`, or `EMP2` with
    /// `emp3` set. In memory only, so `EMP2` after a start and for a member
    /// just added, until a message from it is accepted.
    v3: bool,
    /// Wire format of the last accepted message from this member (`EMP1`..`EMP4`).
    format: Option<&'static str>,
}

/// One datagram of a message and the members it goes to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outgoing {
    pub data: Vec<u8>,
    pub to: Vec<SocketAddr>,
}

/// The peer group as this daemon sees it: members, secrets, replay state
/// and liveness. No I/O; [`run`](super::task::run) drives it.
///
/// The live members are kept here only: whenever a member becomes live or
/// stops being live, or the members change, [`Group::publish_live`] hands
/// them to [`PeerStats`] (for `/metrics`) and to the [`Quorum`] given with
/// [`Group::share_live_with`] (for the assigned checkers).
#[derive(Debug)]
pub struct Group {
    me: SocketAddr,
    site: String,
    members: Vec<SocketAddr>,
    pub keys: Keys,
    boot: u64,
    seq: u64,
    peers: HashMap<SocketAddr, PeerState>,
    warned: HashMap<(SocketAddr, Reject), Instant>,
    /// Sources last warned about for sending `EMP1` while `encrypt` is on.
    plain_warned: HashMap<SocketAddr, Instant>,
    /// `[peers] encrypt`: send `EMP2` rather than `EMP1`.
    encrypt: bool,
    /// `[peers] accept_plaintext`: accept `EMP1` messages.
    accept_plaintext: bool,
    /// `[peers] cipher`: `EMP4` for every member, or `EMP2`/`EMP3`.
    cipher: Cipher,
    /// The counter of the last `EMP4` datagram sent since this daemon
    /// started; 0 before the first. With `boot` it makes a nonce that no
    /// key is used with twice.
    emp4_counter: u64,
    stats: Arc<PeerStats>,
    /// Where the live members go besides `stats`; see [`Group::share_live_with`].
    quorum: Option<Arc<Quorum>>,
}

/// The timestamp of a message minus our clock, in milliseconds.
fn clock_offset_ms(ts: u64, now_ms: u64) -> i64 {
    if ts >= now_ms {
        i64::try_from(ts - now_ms).unwrap_or(i64::MAX)
    } else {
        -i64::try_from(now_ms - ts).unwrap_or(i64::MAX)
    }
}

/// Whether a warning keyed by `key` is due: not logged in the last
/// [`WARN_EVERY`], and `warned` has room. Records `now` for `key` when it is.
/// Entries older than [`WARN_EVERY`] are dropped once `warned` holds
/// [`MAX_WARN_ENTRIES`], so a flood of sources cannot grow it further.
/// A `member` key (from a configured member's address, at most
/// [`crate::config::MAX_MEMBERS`] × 7 of them) always has room, so such a
/// flood cannot hide the warnings about real members.
fn should_warn<K: Hash + Eq>(
    warned: &mut HashMap<K, Instant>,
    key: K,
    member: bool,
    now: Instant,
) -> bool {
    if warned.len() >= MAX_WARN_ENTRIES {
        warned.retain(|_, at| now.duration_since(*at) < WARN_EVERY);
    }
    let recent = warned
        .get(&key)
        .is_some_and(|at| now.duration_since(*at) < WARN_EVERY);
    if recent || (!member && warned.len() >= MAX_WARN_ENTRIES) {
        return false;
    }
    warned.insert(key, now);
    true
}

impl Group {
    pub fn new(
        me: SocketAddr,
        site: String,
        members: Vec<SocketAddr>,
        keys: Keys,
        boot: u64,
        stats: Arc<PeerStats>,
    ) -> Group {
        let mut g = Group {
            me,
            site,
            members: Vec::new(),
            keys,
            boot,
            seq: 0,
            peers: HashMap::new(),
            warned: HashMap::new(),
            plain_warned: HashMap::new(),
            encrypt: true,
            accept_plaintext: true,
            cipher: Cipher::default(),
            emp4_counter: 0,
            stats,
            quorum: None,
        };
        g.set_members(members);
        g
    }

    /// Replace the member list: kept members keep their state, removed ones
    /// lose it, added ones start not live.
    pub fn set_members(&mut self, members: Vec<SocketAddr>) {
        let me = self.me;
        self.peers.retain(|a, _| members.contains(a));
        for m in members.iter().filter(|m| **m != me) {
            self.peers.entry(*m).or_default();
        }
        self.members = members;
        self.publish_live();
    }

    /// Keep the live members of `quorum` equal to this group's from now
    /// on.
    pub fn share_live_with(&mut self, quorum: Arc<Quorum>) {
        self.quorum = Some(quorum);
        self.publish_live();
    }

    pub fn set_site(&mut self, site: String) {
        self.site = site;
    }

    /// `[peers] encrypt`: the format of the next messages sent.
    pub fn set_encrypt(&mut self, encrypt: bool) {
        self.encrypt = encrypt;
    }

    /// `[peers] cipher`: with `Aes256Gcm` and `encrypt`, the next messages
    /// are `EMP4`; with `ChaCha20Poly1305`, `EMP2` or `EMP3` as chosen for
    /// each member.
    pub fn set_cipher(&mut self, cipher: Cipher) {
        self.cipher = cipher;
    }

    /// `[peers] accept_plaintext`: whether `EMP1` messages received from
    /// now on are accepted.
    pub fn set_accept_plaintext(&mut self, accept: bool) {
        self.accept_plaintext = accept;
    }

    /// Members other than this daemon, in config order.
    pub fn others(&self) -> Vec<SocketAddr> {
        self.members
            .iter()
            .copied()
            .filter(|m| *m != self.me)
            .collect()
    }

    pub fn stats(&self) -> &Arc<PeerStats> {
        &self.stats
    }

    /// The next message of `kind`, numbered and signed with the secret for
    /// `now`, as one datagram per format needed and the members it goes
    /// to: with `encrypt`, an `EMP2` one, with `emp3` set, for the members
    /// not chosen for `EMP3` and an `EMP3` one for the others; without, one
    /// `EMP1` datagram for all. Every datagram has the
    /// same `seq`, and a format no member needs is not encrypted.
    pub fn encode(&mut self, kind: Kind, now_ms: u64, now: Instant) -> Vec<Outgoing> {
        self.seq += 1;
        let msg = Message {
            from: self.me,
            site: self.site.clone(),
            boot: self.boot,
            seq: self.seq,
            ts: now_ms,
            kind,
            emp3: false,
        };
        let secret = self.keys.signing(now);
        let others = self.others();
        if !self.encrypt {
            return vec![Outgoing {
                data: encode(&msg, secret.raw()),
                to: others,
            }];
        }
        if self.cipher == Cipher::Aes256Gcm {
            // The counter is the nonce: a datagram is never sealed twice
            // under one counter, and the counter never wraps (a daemon that
            // sent 2^64 datagrams has run for longer than anything).
            let Some(counter) = self.emp4_counter.checked_add(1) else {
                tracing::warn!("the EMP4 counter is used up; sending no more EMP4 messages");
                return Vec::new();
            };
            self.emp4_counter = counter;
            return vec![Outgoing {
                data: encode_encrypted_v4(&msg, secret, counter),
                to: others,
            }];
        }
        let (v3, v2): (Vec<_>, Vec<_>) = others
            .into_iter()
            .partition(|m| self.peers.get(m).is_some_and(|p| p.v3));
        let mut out = Vec::with_capacity(2);
        if !v2.is_empty() {
            out.push(Outgoing {
                data: encode_encrypted(
                    &Message {
                        emp3: true,
                        ..msg.clone()
                    },
                    secret,
                ),
                to: v2,
            });
        }
        if !v3.is_empty() {
            out.push(Outgoing {
                data: encode_encrypted_v3(&msg, secret),
                to: v3,
            });
        }
        out
    }

    /// The datagram of the next message of `kind`, for tests where every
    /// other member is sent the same format.
    #[cfg(test)]
    pub(super) fn encode_one(&mut self, kind: Kind, now_ms: u64, now: Instant) -> Vec<u8> {
        let mut out = self.encode(kind, now_ms, now);
        assert_eq!(out.len(), 1, "one format for every member");
        out.remove(0).data
    }

    /// Check a received datagram. An accepted message marks its sender as
    /// seen (and live); a rejected one is counted and warned about.
    pub fn accept(
        &mut self,
        data: &[u8],
        src: SocketAddr,
        now_ms: u64,
        now: Instant,
    ) -> Result<Message, Reject> {
        let mut offset = None;
        let checked = self.check(data, src, now_ms, now, &mut offset);
        if let Some((from, offset_ms)) = offset {
            self.note_clock(from, offset_ms, now);
        }
        match checked {
            Ok((msg, format)) => {
                if format == Format::Plain && self.encrypt {
                    self.warn_plaintext(src, now);
                }
                if let Some(p) = self.peers.get_mut(&msg.from) {
                    p.last = Some(Last::after(p.last, &msg));
                    p.seen = Some(now);
                    let v3 = match format {
                        // Its sender may be 0.4.0 with `encrypt = false`.
                        Format::Plain => false,
                        Format::Encrypted => msg.emp3,
                        Format::EncryptedV3 => true,
                        // Not a choice between `EMP2` and `EMP3`: what the
                        // member last told us stays.
                        Format::EncryptedV4 => p.v3,
                    };
                    if v3 != p.v3 {
                        p.v3 = v3;
                        let name = if v3 { "EMP3" } else { "EMP2" };
                        tracing::info!(
                            peer = %msg.from,
                            format = name,
                            "sending {name} to peer {} from now on",
                            msg.from
                        );
                    }
                    p.format = Some(match format {
                        Format::Plain => "EMP1",
                        Format::Encrypted => "EMP2",
                        Format::EncryptedV3 => "EMP3",
                        Format::EncryptedV4 => "EMP4",
                    });
                    if matches!(msg.kind, Kind::Leave) {
                        p.seen = None;
                        if p.live {
                            p.live = false;
                            tracing::info!(peer = %msg.from, "peer {} left", msg.from);
                            self.publish_live();
                        }
                    } else if !p.live {
                        p.live = true;
                        tracing::info!(peer = %msg.from, "peer {} is live", msg.from);
                        self.publish_live();
                    }
                }
                Ok(msg)
            }
            Err(r) => {
                self.stats.rejected[r.index()].fetch_add(1, Ordering::Relaxed);
                self.warn_rejected(src, r, now);
                Err(r)
            }
        }
    }

    /// Check a datagram. `offset` is set to the sender and its clock offset
    /// once the message passed the checks of format, authentication, sender
    /// and site and is not a replay, whatever the later checks say: a message
    /// dropped as `stale` still shows how far the member's clock is from ours.
    fn check(
        &self,
        data: &[u8],
        src: SocketAddr,
        now_ms: u64,
        now: Instant,
        offset: &mut Option<(SocketAddr, i64)>,
    ) -> Result<(Message, Format), Reject> {
        let (msg, format) = match data.get(..4) {
            Some(m) if m == MAGIC => {
                if !(HEADER_LEN..=MAX_DATAGRAM).contains(&data.len()) {
                    return Err(Reject::Malformed);
                }
                // Refused before the tag is checked: nothing in an `EMP1`
                // datagram matters once plaintext is not accepted.
                if !self.accept_plaintext {
                    return Err(Reject::Plaintext);
                }
                // The tag first: unauthenticated bytes never reach the JSON
                // parser, and a forged datagram counts as `auth`.
                if !self
                    .keys
                    .verifies(&data[HEADER_LEN..], &data[MAGIC.len()..HEADER_LEN], now)
                {
                    return Err(Reject::Auth);
                }
                let msg = parse_payload(&data[HEADER_LEN..]).ok_or(Reject::Malformed)?;
                (msg, Format::Plain)
            }
            Some(m) if m == MAGIC_V2 => {
                if !(MIN_DATAGRAM_V2..=MAX_DATAGRAM).contains(&data.len()) {
                    return Err(Reject::Malformed);
                }
                let payload = self.keys.open(data, now).ok_or(Reject::Auth)?;
                let msg = parse_payload(&payload).ok_or(Reject::Malformed)?;
                (msg, Format::Encrypted)
            }
            Some(m) if m == MAGIC_V3 => {
                if !(MIN_DATAGRAM_V3..=MAX_DATAGRAM).contains(&data.len()) {
                    return Err(Reject::Malformed);
                }
                let payload = self.keys.open_v3(data, now).ok_or(Reject::Auth)?;
                let msg = parse_payload(&payload).ok_or(Reject::Malformed)?;
                (msg, Format::EncryptedV3)
            }
            Some(m) if m == MAGIC_V4 => {
                if !(MIN_DATAGRAM_V4..=MAX_DATAGRAM).contains(&data.len()) {
                    return Err(Reject::Malformed);
                }
                let payload = self.keys.open_v4(data, now).ok_or(Reject::Auth)?;
                let msg = parse_payload(&payload).ok_or(Reject::Malformed)?;
                // The header's `boot` chose the key; it must be the sender's.
                if data[MAGIC_V4.len()..MAGIC_V4.len() + 8] != msg.boot.to_be_bytes() {
                    return Err(Reject::Malformed);
                }
                (msg, Format::EncryptedV4)
            }
            _ => return Err(Reject::Malformed),
        };
        if msg.from == self.me || msg.from != src || !self.members.contains(&msg.from) {
            return Err(Reject::Sender);
        }
        if msg.site != self.site {
            return Err(Reject::Site);
        }
        // A replay is not measured: its timestamp is old by the time it is
        // sent again, and a captured datagram could otherwise make a
        // member's clock look wrong. The guard needs a message of that
        // member that was accepted before (`p.last`); for a member with
        // none since the start, or whose messages are all dropped as
        // `stale`, a captured datagram sent again with the member's source
        // address is still measured. That affects the clock offset state,
        // its log lines and the metric, never the votes.
        if self
            .peers
            .get(&msg.from)
            .and_then(|p| p.last)
            .is_none_or(|last| last.admits(&msg))
        {
            *offset = Some((msg.from, clock_offset_ms(msg.ts, now_ms)));
        }
        if now_ms.abs_diff(msg.ts) > MAX_SKEW_MS {
            return Err(Reject::Stale);
        }
        if let Some(last) = self.peers.get(&msg.from).and_then(|p| p.last)
            && !last.admits(&msg)
        {
            return Err(Reject::Replay);
        }
        Ok((msg, format))
    }

    /// Warn, at most once per [`WARN_EVERY`] for each source, that a member
    /// still sends `EMP1` while this daemon encrypts.
    fn warn_plaintext(&mut self, src: SocketAddr, now: Instant) {
        // Only accepted messages get here, so `src` is a member.
        if should_warn(&mut self.plain_warned, src, true, now) {
            tracing::warn!(
                peer = %src,
                "peer {src} sends plaintext messages (EMP1); set encrypt = true there"
            );
        }
    }

    fn warn_rejected(&mut self, src: SocketAddr, r: Reject, now: Instant) {
        let member = self.members.contains(&src);
        if should_warn(&mut self.warned, (src, r), member, now) {
            tracing::warn!(
                source = %src,
                reason = r.as_str(),
                "dropped peer message from {src} ({}); further ones from it for this reason are not logged for 60s",
                r.as_str(),
            );
        }
    }

    /// Mark members not heard from for [`LIVE_WINDOW`] as not live.
    pub fn check_liveness(&mut self, now: Instant) {
        let mut changed = false;
        for (addr, p) in self.peers.iter_mut() {
            let live = p.seen.is_some_and(|s| now.duration_since(s) <= LIVE_WINDOW);
            if p.live && !live {
                p.live = false;
                changed = true;
                tracing::info!(
                    peer = %addr,
                    "peer {addr} is not live (no valid message for {}s)",
                    LIVE_WINDOW.as_secs()
                );
            }
        }
        if changed {
            self.publish_live();
        }
    }

    /// Record the clock offset of `from` measured from a message that passed
    /// the checks up to the site (spec peer-group, "Clock offset of members").
    /// The state "clock offset" and its log lines are kept by
    /// [`Group::update_clock`].
    fn note_clock(&mut self, from: SocketAddr, offset_ms: i64, now: Instant) {
        let Some(p) = self.peers.get_mut(&from) else {
            return;
        };
        let c = p.clock.get_or_insert(Clock {
            recent: [0; CLOCK_CONSECUTIVE],
            len: 0,
            at: now,
            flagged: false,
        });
        c.recent.rotate_left(1);
        c.recent[CLOCK_CONSECUTIVE - 1] = offset_ms;
        c.len = (c.len + 1).min(CLOCK_CONSECUTIVE);
        c.at = now;
    }

    /// Once per second: drop the measurements that are older than
    /// [`CLOCK_KEEP`], and put members into or take them out of the state
    /// "clock offset" with a `warn` or an `info` line each.
    pub fn update_clock(&mut self, now: Instant) {
        for (addr, p) in self.peers.iter_mut() {
            let Some(c) = p.clock else {
                continue;
            };
            let back = c.flagged && c.latest().unsigned_abs() < CLOCK_CLEAR_MS;
            if now.duration_since(c.at) > CLOCK_KEEP || back {
                if c.flagged && back {
                    tracing::info!(
                        peer = %addr,
                        "clock of peer {addr} is within limits again"
                    );
                } else if c.flagged {
                    // Nothing was measured for CLOCK_KEEP: the clock may
                    // still be off, so the line must not say it is fine.
                    tracing::info!(
                        peer = %addr,
                        "no clock offset of peer {addr} measured for {} s; the clock offset state is cleared",
                        CLOCK_KEEP.as_secs()
                    );
                }
                p.clock = if back {
                    Some(Clock {
                        flagged: false,
                        ..c
                    })
                } else {
                    None
                };
            } else if !c.flagged && c.off() {
                let ms = c.latest();
                p.clock = Some(Clock { flagged: true, ..c });
                tracing::warn!(
                    peer = %addr,
                    offset_ms = ms,
                    "clock of peer {addr} is {:.1} s {} this host; messages more than {} s apart are dropped",
                    ms.unsigned_abs() as f64 / 1000.0,
                    if ms < 0 { "behind" } else { "ahead of" },
                    MAX_SKEW_MS / 1000
                );
            }
        }
    }

    /// The members in the state "clock offset" with their latest offset in
    /// milliseconds, ordered by the text of the address.
    pub fn clock_offsets(&self) -> Vec<(SocketAddr, i64)> {
        let mut v: Vec<_> = self
            .peers
            .iter()
            .filter_map(|(a, p)| p.clock.filter(|c| c.flagged).map(|c| (*a, c.latest())))
            .collect();
        v.sort_by_key(|(a, _)| a.to_string());
        v
    }

    /// Every member with a measurement and its latest offset in
    /// milliseconds, in the order of [`Group::members_live`].
    pub fn clock_samples(&self) -> Vec<(SocketAddr, i64)> {
        self.others()
            .into_iter()
            .filter_map(|m| {
                self.peers
                    .get(&m)
                    .and_then(|p| p.clock)
                    .map(|c| (m, c.latest()))
            })
            .collect()
    }

    pub fn is_live(&self, member: SocketAddr) -> bool {
        self.peers.get(&member).is_some_and(|p| p.live)
    }

    /// The members other than this daemon that are live.
    pub fn live_members(&self) -> Vec<SocketAddr> {
        self.peers
            .iter()
            .filter(|(_, p)| p.live)
            .map(|(a, _)| *a)
            .collect()
    }

    /// Members other than this daemon in config order, with liveness.
    pub fn members_live(&self) -> Vec<(SocketAddr, bool)> {
        self.others()
            .into_iter()
            .map(|m| (m, self.is_live(m)))
            .collect()
    }

    /// The wire format (`EMP1`..`EMP4`) last accepted from each member that
    /// has sent at least one message.
    pub fn member_formats(&self) -> Vec<(SocketAddr, &'static str)> {
        self.others()
            .into_iter()
            .filter_map(|m| self.peers.get(&m)?.format.map(|f| (m, f)))
            .collect()
    }

    /// Hand the members' liveness to everything that keeps a copy: the
    /// only place they are updated from.
    fn publish_live(&self) {
        self.stats
            .set_up(self.peers.iter().map(|(a, p)| (*a, p.live)));
        if let Some(q) = &self.quorum {
            q.set_live(self.live_members());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::peers::crypto::{Secret, seal, seal_v3, seal_v4};
    use crate::peers::test_support::*;
    use crate::peers::wire::{TAG_LEN, decode};
    use chacha20poly1305::aead::Aead;
    use chacha20poly1305::{Nonce, XNonce};

    /// Spec peer-group "Assigned checkers and check results": a `result`
    /// that lacks a field or has an invalid value is malformed.
    // spectra-scenario: peer-group / Sender restarts / acceptance checks
    #[test]
    fn malformed_result_messages() {
        let now = Instant::now();
        let t = 1_763_000_000_000u64;
        let head = format!(
            r#""from":"{B}","site":"dc1","boot":"0000000000000001","ts":{t},"kind":"result","service":"api.svc.emfor","digest":"0123456789abcdef0123456789abcdef","backend":"10.0.0.11:8080""#
        );
        let cases = [
            (r#""outcome":"pending","interval_ms":2000"#, false),
            (r#""outcome":"down","interval_ms":2000"#, false),
            (r#""outcome":"up","interval_ms":0"#, false),
            (r#""outcome":"up""#, false),
            (r#""interval_ms":2000"#, false),
            (r#""outcome":"up","interval_ms":2000"#, true),
            (
                r#""outcome":"down","reason":"timeout","interval_ms":2000"#,
                true,
            ),
        ];
        for (seq, (tail, ok)) in cases.into_iter().enumerate() {
            let mut g = group(now);
            let data = raw(&format!("{{{head},\"seq\":{},{tail}}}", seq + 1));
            let got = g.accept(&data, addr(B), t, now).map(|_| ());
            let want = if ok { Ok(()) } else { Err(Reject::Malformed) };
            assert_eq!(got, want, "{tail}");
        }
    }

    /// Spec peer-group "heartbeat `off` field" table.
    // spectra-scenario: peer-group / Kept tags follow the latest heartbeat / heartbeat `off` field
    #[test]
    fn heartbeat_off_field() {
        let now = Instant::now();
        let t = 1_763_000_000_000u64;
        let head = format!(
            r#""from":"{B}","site":"dc1","boot":"0000000000000001","seq":1,"ts":{t},"kind":"heartbeat""#
        );
        let cases: [(&str, Result<Vec<u32>, Reject>); 7] = [
            ("", Ok(vec![])),
            (r#","off":[]"#, Ok(vec![])),
            (
                r#","off":["a513a047","fa6f63b4"]"#,
                Ok(vec![0xa513_a047, 0xfa6f_63b4]),
            ),
            (r#","off":["A513A047"]"#, Err(Reject::Malformed)),
            (r#","off":["a513a04"]"#, Err(Reject::Malformed)),
            (r#","off":"a513a047""#, Err(Reject::Malformed)),
            (r#","off":[42]"#, Err(Reject::Malformed)),
        ];
        for (tail, want) in cases {
            let mut g = group(now);
            let got = g
                .accept(&raw(&format!("{{{head}{tail}}}")), addr(B), t, now)
                .map(|m| m.kind);
            assert_eq!(got, want.map(Kind::Heartbeat), "{tail}");
        }
    }

    /// Spec peer-group "acceptance checks", the `EMP2` rows.
    // spectra-scenario: peer-group / Sender restarts / acceptance checks
    #[test]
    fn encrypted_acceptance_checks() {
        let now = Instant::now();
        let t = 1_763_000_000_000u64;
        let secret = Secret::new(KEY.to_vec());
        let hb = |seq| encode_encrypted(&msg(B, 1, seq, t, Kind::Heartbeat(Vec::new())), &secret);
        let flip = |mut d: Vec<u8>, i: usize| {
            d[i] ^= 1;
            d
        };
        let sized = |n: usize| {
            let mut d = MAGIC_V2.to_vec();
            d.resize(n, 0x41);
            d
        };
        let nonce = Nonce::from([9; 12]);
        let not_json = seal(b"not json at all", &secret, &nonce);
        let no_aad = {
            let sealed = secret
                .cipher()
                .encrypt(&nonce, br#"{"from":"10.0.0.6:5302"}"#.as_ref())
                .expect("encrypting a short payload works");
            [MAGIC_V2.as_slice(), nonce.as_slice(), &sealed].concat()
        };
        let mut emp5 = hb(1);
        emp5[3] = b'5';
        let cases: Vec<(&str, Vec<u8>, Result<(), Reject>)> = vec![
            ("valid", hb(1), Ok(())),
            ("33 bytes", sized(33), Err(Reject::Malformed)),
            ("34 bytes of garbage", sized(34), Err(Reject::Auth)),
            ("1200 bytes of garbage", sized(1200), Err(Reject::Auth)),
            ("1201 bytes", sized(1201), Err(Reject::Malformed)),
            ("nonce changed", flip(hb(1), 4), Err(Reject::Auth)),
            ("ciphertext changed", flip(hb(1), 20), Err(Reject::Auth)),
            (
                "tag changed",
                {
                    let d = hb(1);
                    let last = d.len() - 1;
                    flip(d, last)
                },
                Err(Reject::Auth),
            ),
            ("sealed without the magic as AAD", no_aad, Err(Reject::Auth)),
            (
                "other secret",
                encode_encrypted(
                    &msg(B, 1, 1, t, Kind::Heartbeat(Vec::new())),
                    &Secret::new(vec![8u8; 32]),
                ),
                Err(Reject::Auth),
            ),
            ("decrypts to non-JSON", not_json, Err(Reject::Malformed)),
            ("EMP5", emp5, Err(Reject::Malformed)),
        ];
        for (name, data, want) in cases {
            let mut g = group(now);
            assert_eq!(g.accept(&data, addr(B), t, now).map(|_| ()), want, "{name}");
        }
    }

    /// Spec peer-group "acceptance checks", the `EMP4` rows.
    // spectra-scenario: peer-group / Sender restarts / acceptance checks
    #[test]
    fn emp4_acceptance_checks() {
        let now = Instant::now();
        let t = 1_763_000_000_000u64;
        let secret = Secret::new(KEY.to_vec());
        let m = msg(B, 1, 1, t, Kind::Heartbeat(Vec::new()));
        let hb = encode_encrypted_v4(&m, &secret, 1);
        let sized = |n: usize| {
            let mut d = MAGIC_V4.to_vec();
            d.resize(n, 0x41);
            d
        };
        let flip = |i: usize| {
            let mut d = hb.clone();
            d[i] ^= 1;
            d
        };
        let payload = Keys::new(KEY.to_vec())
            .open_v4(&hb, now)
            .expect("the datagram just sealed opens");
        // The header names another start than the payload does.
        let boot_mismatch = seal_v4(&payload, &secret, 2u64.to_be_bytes(), 1);
        let not_json = seal_v4(b"not json at all", &secret, 1u64.to_be_bytes(), 1);
        let mut emp5 = hb.clone();
        emp5[3] = b'5';
        let cases: Vec<(&str, Vec<u8>, Result<(), Reject>)> = vec![
            ("valid", hb.clone(), Ok(())),
            ("37 bytes", sized(37), Err(Reject::Malformed)),
            ("38 bytes that do not decrypt", sized(38), Err(Reject::Auth)),
            ("1200 bytes of garbage", sized(1200), Err(Reject::Auth)),
            ("1201 bytes", sized(1201), Err(Reject::Malformed)),
            ("boot changed", flip(5), Err(Reject::Auth)),
            ("counter changed", flip(15), Err(Reject::Auth)),
            ("ciphertext changed", flip(21), Err(Reject::Auth)),
            ("tag changed", flip(hb.len() - 1), Err(Reject::Auth)),
            (
                "other secret",
                encode_encrypted_v4(&m, &Secret::new(vec![8u8; 32]), 1),
                Err(Reject::Auth),
            ),
            ("decrypts to non-JSON", not_json, Err(Reject::Malformed)),
            (
                "header boot is not the payload boot",
                boot_mismatch,
                Err(Reject::Malformed),
            ),
            ("EMP5", emp5, Err(Reject::Malformed)),
        ];
        for (name, data, want) in cases {
            let mut g = group(now);
            assert_eq!(g.accept(&data, addr(B), t, now).map(|_| ()), want, "{name}");
        }
        // Accepted also when plaintext is refused, and it leaves the
        // EMP2/EMP3 choice for the member alone.
        let mut g = group(now);
        g.set_accept_plaintext(false);
        assert!(g.accept(&hb, addr(B), t, now).is_ok());
        assert_eq!(magic_to(&mut g, B), MAGIC_V2);
        let emp3 = encode_encrypted_v3(&msg(B, 1, 2, t, Kind::Heartbeat(Vec::new())), &secret);
        assert!(g.accept(&emp3, addr(B), t, now).is_ok());
        assert_eq!(magic_to(&mut g, B), MAGIC_V3);
        let again = encode_encrypted_v4(&msg(B, 1, 3, t, Kind::Heartbeat(Vec::new())), &secret, 2);
        assert!(g.accept(&again, addr(B), t, now).is_ok());
        assert_eq!(magic_to(&mut g, B), MAGIC_V3, "EMP4 changes no choice");
    }

    /// Spec peer-group "Members send AES-GCM", "AES-GCM key and counter
    /// after a restart" and "Cipher changed by a reload".
    // spectra-scenario: peer-group / Members send AES-GCM
    // spectra-scenario: peer-group / AES-GCM key and counter after a restart
    // spectra-scenario: peer-group / Cipher changed by a reload
    #[test]
    fn cipher_aes_gcm_is_sent_with_a_counter() {
        let now = Instant::now();
        let counter_of = |d: &[u8]| u64::from_be_bytes(d[12..20].try_into().expect("8 bytes"));
        let mut g = group(now);
        g.set_cipher(Cipher::Aes256Gcm);
        let mut seen = Vec::new();
        for _ in 0..3 {
            let out = g.encode(Kind::Heartbeat(Vec::new()), 1, now);
            assert_eq!(out.len(), 1, "one datagram for every member");
            assert_eq!(&out[0].data[..4], MAGIC_V4);
            assert_eq!(out[0].to, vec![addr(B)]);
            assert!(open_v4(&out[0].data, KEY).is_some());
            seen.push(counter_of(&out[0].data));
        }
        assert_eq!(seen, vec![1, 2, 3]);
        // A restart: new boot, counter back at 1, another key.
        let mut again = Group::new(
            addr(ME),
            "dc1".into(),
            vec![addr(ME), addr(B)],
            Keys::new(KEY.to_vec()),
            2,
            Arc::new(PeerStats::default()),
        );
        again.set_cipher(Cipher::Aes256Gcm);
        let first = again.encode_one(Kind::Heartbeat(Vec::new()), 1, now);
        assert_eq!(counter_of(&first), 1);
        assert_eq!(&first[4..12], 2u64.to_be_bytes());
        // A reload back to the default: the next datagram is EMP2 again,
        // and without `encrypt` EMP4 is not sent at all.
        g.set_cipher(Cipher::ChaCha20Poly1305);
        assert_eq!(magic_to(&mut g, B), MAGIC_V2);
        g.set_cipher(Cipher::Aes256Gcm);
        g.set_encrypt(false);
        assert_eq!(magic_to(&mut g, B), MAGIC);
    }

    /// A used-up `EMP4` counter sends nothing instead of reusing a nonce.
    #[test]
    #[tracing_test::traced_test]
    fn used_up_emp4_counter_sends_nothing() {
        let now = Instant::now();
        let mut g = group(now);
        g.set_cipher(Cipher::Aes256Gcm);
        g.emp4_counter = u64::MAX - 1;
        let last = g.encode(Kind::Heartbeat(Vec::new()), 1, now);
        assert_eq!(&last[0].data[12..20], u64::MAX.to_be_bytes());
        assert!(g.encode(Kind::Heartbeat(Vec::new()), 1, now).is_empty());
        assert!(logs_contain("the EMP4 counter is used up"));
    }

    /// Spec peer-group "acceptance checks", the `EMP3` rows.
    // spectra-scenario: peer-group / Sender restarts / acceptance checks
    #[test]
    fn emp3_acceptance_checks() {
        let now = Instant::now();
        let t = 1_763_000_000_000u64;
        let secret = Secret::new(KEY.to_vec());
        let hb =
            |seq| encode_encrypted_v3(&msg(B, 1, seq, t, Kind::Heartbeat(Vec::new())), &secret);
        let sized = |n: usize| {
            let mut d = MAGIC_V3.to_vec();
            d.resize(n, 0x41);
            d
        };
        let mut nonce_changed = hb(1);
        nonce_changed[4 + 23] ^= 1;
        let cases: Vec<(&str, Vec<u8>, Result<(), Reject>)> = vec![
            ("valid", hb(1), Ok(())),
            ("45 bytes", sized(45), Err(Reject::Malformed)),
            ("46 bytes that do not decrypt", sized(46), Err(Reject::Auth)),
            ("1200 bytes of garbage", sized(1200), Err(Reject::Auth)),
            ("1201 bytes", sized(1201), Err(Reject::Malformed)),
            ("nonce changed", nonce_changed, Err(Reject::Auth)),
            (
                "other secret",
                encode_encrypted_v3(
                    &msg(B, 1, 1, t, Kind::Heartbeat(Vec::new())),
                    &Secret::new(vec![8u8; 32]),
                ),
                Err(Reject::Auth),
            ),
            (
                "decrypts to non-JSON",
                seal_v3(b"not json at all", &secret, &XNonce::from([9; 24])),
                Err(Reject::Malformed),
            ),
        ];
        for (name, data, want) in cases {
            let mut g = group(now);
            assert_eq!(g.accept(&data, addr(B), t, now).map(|_| ()), want, "{name}");
        }
        // Replaced secret: accepted 90 seconds after, not 130.
        let mut g = group(now);
        assert!(g.keys.rotate(vec![9u8; 32], now));
        let at = |s| now + Duration::from_secs(s);
        assert!(g.accept(&hb(2), addr(B), t, at(90)).is_ok());
        assert_eq!(
            g.accept(&hb(3), addr(B), t, at(130)).map(|_| ()),
            Err(Reject::Auth)
        );
    }

    /// The first byte of each datagram sent to `member`.
    fn magic_to(g: &mut Group, member: &str) -> Vec<u8> {
        let out = g.encode(Kind::Heartbeat(Vec::new()), 1, Instant::now());
        let batch = out
            .iter()
            .find(|o| o.to.contains(&addr(member)))
            .expect("every other member is sent the message");
        batch.data[..4].to_vec()
    }

    /// Spec peer-group "Format follows the member": `EMP2` until an `EMP3`
    /// message is accepted from the member, then `EMP3`, and `EMP2` again
    /// after an `EMP2` or `EMP1` one; dropped messages change nothing; one
    /// `info` line per change.
    // spectra-scenario: peer-group / Format follows the member
    #[test]
    #[tracing_test::traced_test]
    fn format_follows_the_member() {
        let now = Instant::now();
        let t = 1_763_000_000_000u64;
        let secret = Secret::new(KEY.to_vec());
        let hb = |seq| msg(B, 1, seq, t, Kind::Heartbeat(Vec::new()));
        let mut g = group(now);
        assert_eq!(magic_to(&mut g, B), MAGIC_V2);
        // A forged EMP3 is dropped and changes nothing.
        let forged = encode_encrypted_v3(&hb(1), &Secret::new(vec![8u8; 32]));
        assert!(g.accept(&forged, addr(B), t, now).is_err());
        assert_eq!(magic_to(&mut g, B), MAGIC_V2);
        assert!(
            g.accept(&encode_encrypted_v3(&hb(2), &secret), addr(B), t, now)
                .is_ok()
        );
        assert_eq!(magic_to(&mut g, B), MAGIC_V3);
        // A replayed EMP2 message is dropped and changes nothing; an
        // accepted EMP1 goes back to EMP2.
        let old = encode_encrypted(&hb(2), &secret);
        assert_eq!(
            g.accept(&old, addr(B), t, now).map(|_| ()),
            Err(Reject::Replay)
        );
        assert_eq!(magic_to(&mut g, B), MAGIC_V3);
        assert!(g.accept(&encode(&hb(3), KEY), addr(B), t, now).is_ok());
        assert_eq!(magic_to(&mut g, B), MAGIC_V2);
        assert!(
            g.accept(&encode_encrypted_v3(&hb(4), &secret), addr(B), t, now)
                .is_ok()
        );
        assert_eq!(magic_to(&mut g, B), MAGIC_V3);
        assert!(
            g.accept(&encode_encrypted(&hb(5), &secret), addr(B), t, now)
                .is_ok()
        );
        assert_eq!(magic_to(&mut g, B), MAGIC_V2);
        // Removed and added again: EMP2.
        assert!(
            g.accept(&encode_encrypted_v3(&hb(6), &secret), addr(B), t, now)
                .is_ok()
        );
        g.set_members(vec![addr(ME)]);
        g.set_members(vec![addr(ME), addr(B)]);
        assert_eq!(magic_to(&mut g, B), MAGIC_V2);
        // encrypt = false: EMP1 whatever the member sent.
        assert!(
            g.accept(&encode_encrypted_v3(&hb(7), &secret), addr(B), t, now)
                .is_ok()
        );
        g.set_encrypt(false);
        assert_eq!(magic_to(&mut g, B), MAGIC);
        logs_assert(|lines: &[&str]| {
            let count = |s: &str| lines.iter().filter(|l| l.contains(s)).count();
            match (
                count("sending EMP3 to peer 10.0.0.6:5302 from now on"),
                count("sending EMP2 to peer 10.0.0.6:5302 from now on"),
            ) {
                (4, 2) => Ok(()),
                n => Err(format!("{n:?} info lines")),
            }
        });
    }

    /// Spec peer-group "EMP2 messages announce EMP3": an `EMP2` message
    /// with `"emp3":true` moves the member to `EMP3`, one without it (or
    /// with another value) back to `EMP2`.
    // spectra-scenario: peer-group / Sender restarts / acceptance checks
    #[test]
    fn emp2_with_emp3_field_moves_the_member_to_emp3() {
        let now = Instant::now();
        let t = 1_763_000_000_000u64;
        let secret = Secret::new(KEY.to_vec());
        let mut g = group(now);
        let hb = |seq, emp3| Message {
            emp3,
            ..msg(B, 1, seq, t, Kind::Heartbeat(Vec::new()))
        };
        let accepted = g.accept(&encode_encrypted(&hb(1, true), &secret), addr(B), t, now);
        assert!(accepted.is_ok_and(|m| m.emp3));
        assert_eq!(magic_to(&mut g, B), MAGIC_V3);
        assert!(
            g.accept(&encode_encrypted(&hb(2, false), &secret), addr(B), t, now)
                .is_ok()
        );
        assert_eq!(magic_to(&mut g, B), MAGIC_V2);
        let json = |seq, emp3: &str| {
            format!(
                r#"{{"from":"{B}","site":"dc1","boot":"0000000000000001","seq":{seq},"ts":{t},"kind":"heartbeat","emp3":{emp3}}}"#
            )
        };
        let nonce = Nonce::from([4; 12]);
        for (seq, value, want) in [
            (3, "true", MAGIC_V3),
            (4, r#""yes""#, MAGIC_V2),
            (5, "true", MAGIC_V3),
            (6, "1", MAGIC_V2),
        ] {
            let data = seal(json(seq, value).as_bytes(), &secret, &nonce);
            assert!(g.accept(&data, addr(B), t, now).is_ok(), "{value}");
            assert_eq!(magic_to(&mut g, B), want, "emp3 = {value}");
        }
        // Ignored in EMP1: a plaintext message goes back to EMP2 with it
        // too.
        let data = seal(json(7, "true").as_bytes(), &secret, &nonce);
        assert!(g.accept(&data, addr(B), t, now).is_ok());
        assert_eq!(magic_to(&mut g, B), MAGIC_V3);
        let plain = raw(&json(8, "true"));
        assert!(g.accept(&plain, addr(B), t, now).is_ok());
        assert_eq!(magic_to(&mut g, B), MAGIC_V2);
    }

    /// Spec peer-group "Member rolled back with encryption off": B is sent
    /// `EMP3`, then restarts as 0.4.0 with `encrypt = false`; after A
    /// accepts B's first `EMP1` message it sends `EMP2`, which B accepts.
    // spectra-scenario: peer-group / Member rolled back with encryption off
    #[test]
    #[tracing_test::traced_test]
    fn member_rolled_back_with_encryption_off() {
        let now = Instant::now();
        let t = 1_763_000_000_000u64;
        let secret = Secret::new(KEY.to_vec());
        let mut a = group(now);
        let from_b = encode_encrypted_v3(&msg(B, 1, 1, t, Kind::Heartbeat(Vec::new())), &secret);
        assert!(a.accept(&from_b, addr(B), t, now).is_ok());
        assert_eq!(magic_to(&mut a, B), MAGIC_V3);
        // B restarted (another boot), sending EMP1.
        let plain = encode(&msg(B, 2, 1, t + 1, Kind::Heartbeat(Vec::new())), KEY);
        assert!(a.accept(&plain, addr(B), t, now).is_ok());
        let data = a.encode_one(Kind::Heartbeat(Vec::new()), t, now);
        assert_eq!(&data[..4], MAGIC_V2);
        let mut b = Group::new(
            addr(B),
            "dc1".into(),
            vec![addr(ME), addr(B)],
            Keys::new(KEY.to_vec()),
            2,
            Arc::new(PeerStats::default()),
        );
        b.set_encrypt(false);
        assert!(b.accept(&data, addr(ME), t, now).is_ok());
        assert!(b.is_live(addr(ME)));
        assert!(logs_contain(
            "sending EMP2 to peer 10.0.0.6:5302 from now on"
        ));
    }

    /// `emp3` is written in the `EMP2` datagram only.
    // spectra-scenario: peer-group / Encrypted heartbeat
    #[test]
    fn only_emp2_carries_the_emp3_field() {
        let now = Instant::now();
        let t = 1_763_000_000_000u64;
        let secret = Secret::new(KEY.to_vec());
        let mut g = group(now);
        let data = g.encode_one(Kind::Heartbeat(Vec::new()), t, now);
        assert_eq!(&data[..4], MAGIC_V2);
        assert!(open_v2(&data, KEY).is_some_and(|m| m.emp3));
        let from_b = encode_encrypted_v3(&msg(B, 1, 1, t, Kind::Heartbeat(Vec::new())), &secret);
        assert!(g.accept(&from_b, addr(B), t, now).is_ok());
        let data = g.encode_one(Kind::Heartbeat(Vec::new()), t, now);
        assert_eq!(&data[..4], MAGIC_V3);
        let payload = Keys::new(KEY.to_vec())
            .open_v3(&data, now)
            .expect("the EMP3 datagram opens");
        assert!(!String::from_utf8_lossy(&payload).contains("emp3"));
        g.set_encrypt(false);
        let data = g.encode_one(Kind::Heartbeat(Vec::new()), t, now);
        assert_eq!(&data[..4], MAGIC);
        assert!(!String::from_utf8_lossy(&data).contains("emp3"));
    }

    /// Spec peer-group "One message for members with different formats":
    /// an `EMP2` datagram for B, an `EMP3` one for C, same `seq`; only
    /// one datagram when every member takes the same format.
    // spectra-scenario: peer-group / One message for members with different formats
    #[test]
    fn one_message_for_members_with_different_formats() {
        let now = Instant::now();
        let t = 1_763_000_000_000u64;
        const C: &str = "10.0.0.7:5302";
        let secret = Secret::new(KEY.to_vec());
        let mut g = Group::new(
            addr(ME),
            "dc1".into(),
            vec![addr(ME), addr(B), addr(C)],
            Keys::new(KEY.to_vec()),
            1,
            Arc::new(PeerStats::default()),
        );
        let out = g.encode(down("refused"), t, now);
        assert_eq!(out.len(), 1, "EMP2 for both: one datagram");
        assert_eq!(out[0].to, vec![addr(B), addr(C)]);
        let from_c = encode_encrypted_v3(&msg(C, 1, 1, t, Kind::Heartbeat(Vec::new())), &secret);
        assert!(g.accept(&from_c, addr(C), t, now).is_ok());
        let out = g.encode(down("refused"), t, now);
        assert_eq!(out.len(), 2);
        let (v2, v3) = (&out[0], &out[1]);
        assert_eq!(
            (v2.to.as_slice(), &v2.data[..4]),
            ([addr(B)].as_slice(), MAGIC_V2.as_slice())
        );
        assert_eq!(
            (v3.to.as_slice(), &v3.data[..4]),
            ([addr(C)].as_slice(), MAGIC_V3.as_slice())
        );
        let a = open_v2(&v2.data, KEY).expect("B's datagram is EMP2");
        let b = open_v3(&v3.data, KEY).expect("C's datagram is EMP3");
        assert!(a.emp3 && !b.emp3, "only the EMP2 datagram has emp3");
        assert_eq!(
            Message {
                emp3: false,
                ..a.clone()
            },
            b,
            "the same message, same seq"
        );
        assert_eq!(a.seq, 2);
        // Each member accepts its datagram.
        for (to, data) in [(B, &v2.data), (C, &v3.data)] {
            let mut r = Group::new(
                addr(to),
                "dc1".into(),
                vec![addr(ME), addr(B), addr(C)],
                Keys::new(KEY.to_vec()),
                2,
                Arc::new(PeerStats::default()),
            );
            assert!(r.accept(data, addr(ME), t, now).is_ok(), "{to}");
        }
        // All on EMP3: one EMP3 datagram.
        let from_b = encode_encrypted_v3(&msg(B, 1, 1, t, Kind::Heartbeat(Vec::new())), &secret);
        assert!(g.accept(&from_b, addr(B), t, now).is_ok());
        let out = g.encode(down("refused"), t, now);
        assert_eq!(out.len(), 1);
        assert_eq!(&out[0].data[..4], MAGIC_V3);
        assert_eq!(out[0].to, vec![addr(B), addr(C)]);
    }

    /// `encrypt` picks the format sent.
    #[test]
    fn encrypt_picks_the_format_sent() {
        let now = Instant::now();
        let mut g = group(now);
        assert_eq!(
            &g.encode_one(Kind::Heartbeat(Vec::new()), 1, now)[..4],
            MAGIC_V2
        );
        g.set_encrypt(false);
        let data = g.encode_one(Kind::Heartbeat(Vec::new()), 1, now);
        assert_eq!(&data[..4], MAGIC);
        assert!(decode(&data).is_some());
    }

    /// Spec peer-group "Mixed formats during an upgrade": `EMP1` is still
    /// accepted while encrypting, with one warning a minute per source.
    // spectra-scenario: peer-group / Mixed formats during an upgrade
    // spectra-scenario: peer-group / Sender restarts / acceptance checks
    #[test]
    #[tracing_test::traced_test]
    fn plaintext_accepted_and_warned_once_a_minute() {
        let start = Instant::now();
        let t = 1_763_000_000_000u64;
        let mut g = group(start);
        for (i, s) in [0u64, 10, 59, 61].into_iter().enumerate() {
            let data = encode(
                &msg(B, 1, i as u64 + 1, t, Kind::Heartbeat(Vec::new())),
                KEY,
            );
            assert!(
                g.accept(&data, addr(B), t, start + Duration::from_secs(s))
                    .is_ok()
            );
        }
        g.set_encrypt(false);
        let data = encode(&msg(B, 1, 9, t, Kind::Heartbeat(Vec::new())), KEY);
        assert!(
            g.accept(&data, addr(B), t, start + Duration::from_secs(200))
                .is_ok()
        );
        logs_assert(|lines: &[&str]| {
            match lines
                .iter()
                .filter(|l| l.contains("sends plaintext messages (EMP1)"))
                .count()
            {
                2 => Ok(()),
                n => Err(format!("{n} warnings")),
            }
        });
    }

    /// Spec peer-group "Plaintext refused": with `accept_plaintext =
    /// false` every `EMP1` datagram is dropped as `plaintext`, also one
    /// whose tag does not verify, before anything else is looked at;
    /// `EMP2` is accepted as before.
    // spectra-scenario: peer-group / Plaintext refused
    // spectra-scenario: peer-group / Sender restarts / acceptance checks
    #[test]
    fn plaintext_refused_when_not_accepted() {
        let now = Instant::now();
        let t = 1_763_000_000_000u64;
        let secret = Secret::new(KEY.to_vec());
        let mut g = group(now);
        g.set_accept_plaintext(false);
        let good = encode(&msg(B, 1, 1, t, Kind::Heartbeat(Vec::new())), KEY);
        assert_eq!(
            g.accept(&good, addr(B), t, now).map(|_| ()),
            Err(Reject::Plaintext)
        );
        let forged = encode(
            &msg(B, 1, 2, t, Kind::Heartbeat(Vec::new())),
            b"another key",
        );
        assert_eq!(
            g.accept(&forged, addr(B), t, now).map(|_| ()),
            Err(Reject::Plaintext)
        );
        assert_eq!(
            g.accept(&[b'E'; 20], addr(B), t, now).map(|_| ()),
            Err(Reject::Malformed),
            "too short is still malformed"
        );
        assert_eq!(g.stats().rejected(Reject::Plaintext), 2);
        let enc = encode_encrypted(&msg(B, 1, 3, t, Kind::Heartbeat(Vec::new())), &secret);
        assert!(g.accept(&enc, addr(B), t, now).is_ok());
        let enc = encode_encrypted_v3(&msg(B, 1, 5, t, Kind::Heartbeat(Vec::new())), &secret);
        assert!(g.accept(&enc, addr(B), t, now).is_ok(), "EMP3");
        // Accepted again once the option is back on (a reload).
        g.set_accept_plaintext(true);
        let again = encode(&msg(B, 1, 4, t, Kind::Heartbeat(Vec::new())), KEY);
        assert!(g.accept(&again, addr(B), t, now).is_ok());
    }

    /// Spec peer-group "acceptance checks" table.
    // spectra-scenario: peer-group / Tampered message
    // spectra-scenario: peer-group / Sender restarts / acceptance checks
    #[test]
    fn acceptance_checks() {
        let now = Instant::now();
        let t = 1_763_000_000_000u64;
        let hb = |seq| msg(B, 1, seq, t, Kind::Heartbeat(Vec::new()));
        type Case<'a> = (&'a str, Vec<u8>, &'a str, Result<(), Reject>);
        let cases: Vec<Case> = vec![
            ("valid heartbeat", encode(&hb(1), KEY), B, Ok(())),
            ("20 bytes", vec![b'E'; 20], B, Err(Reject::Malformed)),
            (
                "result with outcome pending",
                raw(&format!(
                    r#"{{"from":"{B}","site":"dc1","boot":"0000000000000001","seq":1,"ts":{t},"kind":"result","service":"s","digest":"d","backend":"b","outcome":"pending","interval_ms":2000}}"#
                )),
                B,
                Err(Reject::Malformed),
            ),
            (
                "other secret",
                encode(&hb(1), &[8u8; 32]),
                B,
                Err(Reject::Auth),
            ),
            (
                "spoofed source",
                encode(&hb(1), KEY),
                "10.0.0.8:5302",
                Err(Reject::Sender),
            ),
            (
                "not a member",
                encode(
                    &msg("10.0.0.8:5302", 1, 1, t, Kind::Heartbeat(Vec::new())),
                    KEY,
                ),
                "10.0.0.8:5302",
                Err(Reject::Sender),
            ),
            (
                "other site",
                encode(
                    &Message {
                        site: "dc2".into(),
                        ..hb(1)
                    },
                    KEY,
                ),
                B,
                Err(Reject::Site),
            ),
            (
                "6s behind",
                encode(
                    &Message {
                        ts: t - 6000,
                        ..hb(1)
                    },
                    KEY,
                ),
                B,
                Err(Reject::Stale),
            ),
            (
                "unknown kind",
                encode(&msg(B, 1, 1, t, Kind::Unknown("assign".into())), KEY),
                B,
                Ok(()),
            ),
        ];
        for (what, data, src, want) in cases {
            let mut g = group(now);
            let got = g.accept(&data, addr(src), t, now).map(|_| ());
            assert_eq!(got, want, "{what}");
            if let Err(r) = want {
                assert_eq!(g.stats.rejected(r), 1, "{what}");
            } else {
                assert!(g.is_live(addr(B)), "{what}");
            }
        }
        // Tampered payload.
        let mut g = group(now);
        let mut data = encode(&hb(1), KEY);
        let at = data
            .windows(7)
            .position(|w| w == b"\"seq\":1")
            .expect("the payload carries \"seq\":1");
        data[at + 6] = b'2';
        assert_eq!(
            g.accept(&data, addr(B), t, now).map(|_| ()),
            Err(Reject::Auth)
        );
        // Replay: same boot, seq equal to the last accepted.
        let mut g = group(now);
        assert!(g.accept(&encode(&hb(5), KEY), addr(B), t, now).is_ok());
        assert_eq!(
            g.accept(&encode(&hb(5), KEY), addr(B), t, now).map(|_| ()),
            Err(Reject::Replay)
        );
        assert!(g.accept(&encode(&hb(6), KEY), addr(B), t, now).is_ok());
        // A message from this daemon itself.
        let mut g = group(now);
        let own = encode(&msg(ME, 1, 1, t, Kind::Heartbeat(Vec::new())), KEY);
        assert_eq!(
            g.accept(&own, addr(ME), t, now).map(|_| ()),
            Err(Reject::Sender)
        );
    }

    /// Spec peer-group "Sender restarts".
    // spectra-scenario: peer-group / Sender restarts
    #[test]
    fn sender_restarts() {
        let now = Instant::now();
        let t = 1_763_000_000_000u64;
        let mut g = group(now);
        let old = msg(
            B,
            0xaaaa_aaaa_aaaa_aaaa,
            900,
            t,
            Kind::Heartbeat(Vec::new()),
        );
        assert!(g.accept(&encode(&old, KEY), addr(B), t, now).is_ok());
        let new = msg(
            B,
            0xbbbb_bbbb_bbbb_bbbb,
            1,
            t + 10,
            Kind::Heartbeat(Vec::new()),
        );
        assert!(g.accept(&encode(&new, KEY), addr(B), t + 10, now).is_ok());
        // The old boot replayed afterwards, still within 5s: rejected.
        let replayed = msg(
            B,
            0xaaaa_aaaa_aaaa_aaaa,
            901,
            t + 5,
            Kind::Heartbeat(Vec::new()),
        );
        assert_eq!(
            g.accept(&encode(&replayed, KEY), addr(B), t + 20, now)
                .map(|_| ()),
            Err(Reject::Replay)
        );
    }

    #[test]
    #[tracing_test::traced_test]
    fn rejections_are_warned_once_a_minute() {
        let start = Instant::now();
        let mut g = group(start);
        for s in [0, 10, 59, 61] {
            let _ = g.accept(b"short", addr(B), 0, start + Duration::from_secs(s));
        }
        logs_assert(|lines: &[&str]| {
            match lines
                .iter()
                .filter(|l| l.contains("dropped peer message"))
                .count()
            {
                2 => Ok(()),
                n => Err(format!("{n} warnings")),
            }
        });
        assert_eq!(g.stats.rejected(Reject::Malformed), 4);
    }

    /// Spec peer-group "acceptance checks": the `EMP1` tag is checked
    /// before the payload is parsed, so a wrong tag on a payload that is not
    /// JSON counts as `auth`, and a right tag on one counts as `malformed`.
    // spectra-scenario: peer-group / Sender restarts / acceptance checks
    #[test]
    fn emp1_tag_is_checked_before_the_payload() {
        let now = Instant::now();
        let mut bad_tag = MAGIC.to_vec();
        bad_tag.extend_from_slice(&[0u8; TAG_LEN]);
        bad_tag.extend_from_slice(b"not json at all");
        let mut g = group(now);
        assert_eq!(
            g.accept(&bad_tag, addr(B), 0, now).map(|_| ()),
            Err(Reject::Auth)
        );
        assert_eq!(g.stats.rejected(Reject::Auth), 1);
        assert_eq!(g.stats.rejected(Reject::Malformed), 0);
        let mut g = group(now);
        assert_eq!(
            g.accept(&raw("not json at all"), addr(B), 0, now)
                .map(|_| ()),
            Err(Reject::Malformed)
        );
        // Exactly the header: signed empty payload, malformed; 35 bytes:
        // too short.
        let mut g = group(now);
        assert_eq!(
            g.accept(&raw(""), addr(B), 0, now).map(|_| ()),
            Err(Reject::Malformed)
        );
        assert_eq!(
            g.accept(&raw("")[..HEADER_LEN - 1], addr(B), 0, now)
                .map(|_| ()),
            Err(Reject::Malformed)
        );
        assert_eq!(g.stats.rejected(Reject::Auth), 0);
    }

    /// Spec peer-group: dropped messages are logged once a minute per
    /// source and reason; a flood from many other source addresses does
    /// not use up the room kept for members.
    #[test]
    #[tracing_test::traced_test]
    fn flood_of_sources_does_not_hide_member_warnings() {
        let now = Instant::now();
        let mut g = group(now);
        for port in 0..MAX_WARN_ENTRIES as u16 + 10 {
            let src = SocketAddr::from(([10, 0, 0, 99], 10_000 + port));
            let _ = g.accept(b"short", src, 0, now);
        }
        assert_eq!(
            g.accept(
                &encode(&msg(B, 1, 1, 0, Kind::Heartbeat(Vec::new())), &[8u8; 32]),
                addr(B),
                0,
                now
            )
            .map(|_| ()),
            Err(Reject::Auth)
        );
        logs_assert(|lines: &[&str]| {
            let member = format!("dropped peer message from {B} (auth)");
            match lines.iter().filter(|l| l.contains(&member)).count() {
                1 => Ok(()),
                n => Err(format!("{n} warnings for the member")),
            }
        });
    }

    /// Spec peer-group "Messages arrive out of order": a message with a
    /// lower `seq` than the last accepted one of the same `boot` is
    /// accepted once while it is among the 64 latest.
    // spectra-scenario: peer-group / Messages arrive out of order
    // spectra-scenario: peer-group / Sender restarts / acceptance checks
    #[test]
    fn reordered_messages_are_accepted_once() {
        let now = Instant::now();
        let t = 1_763_000_000_000u64;
        let hb = |seq| encode(&msg(B, 1, seq, t, Kind::Heartbeat(Vec::new())), KEY);
        let mut g = group(now);
        let mut send = |seq| g.accept(&hb(seq), addr(B), t, now).map(|_| ());
        assert_eq!(send(3), Ok(()));
        assert_eq!(send(1), Ok(()), "arrives after 3");
        assert_eq!(send(1), Err(Reject::Replay));
        assert_eq!(send(3), Err(Reject::Replay));
        assert_eq!(send(2), Ok(()));
        assert_eq!(send(70), Ok(()));
        assert_eq!(send(6), Err(Reject::Replay), "64 behind");
        assert_eq!(send(7), Ok(()), "63 behind");
        assert_eq!(send(7), Err(Reject::Replay));
        assert_eq!(send(200), Ok(()));
        assert_eq!(send(70), Err(Reject::Replay));
        assert_eq!(send(199), Ok(()));
    }

    /// Spec peer-group: fields of a kind the receiver does not know are
    /// not checked, even when a known kind uses the same name.
    // spectra-scenario: peer-group / Sender restarts / acceptance checks
    #[test]
    fn unknown_kind_fields_are_not_checked() {
        let now = Instant::now();
        let t = 1_763_000_000_000u64;
        let json = format!(
            r#"{{"from":"{B}","site":"dc1","boot":"0000000000000001","seq":1,"ts":{t},"kind":"assign","service":42,"off":"x","interval_ms":"soon"}}"#
        );
        let mut g = group(now);
        assert_eq!(
            g.accept(&raw(&json), addr(B), t, now).map(|m| m.kind),
            Ok(Kind::Unknown("assign".into()))
        );
        // A known kind still checks them.
        let json = json.replace("assign", "heartbeat");
        let mut g = group(now);
        assert_eq!(
            g.accept(&raw(&json), addr(B), t, now).map(|_| ()),
            Err(Reject::Malformed)
        );
    }

    #[test]
    fn liveness_and_members() {
        let start = Instant::now();
        let t = 1_763_000_000_000u64;
        let mut g = group(start);
        assert_eq!(g.stats.up(), vec![(addr(B), false)]);
        assert!(
            g.accept(
                &encode(&msg(B, 1, 1, t, Kind::Heartbeat(Vec::new())), KEY),
                addr(B),
                t,
                start
            )
            .is_ok()
        );
        assert_eq!(g.stats.up(), vec![(addr(B), true)]);
        g.check_liveness(start + Duration::from_secs(3));
        assert!(g.is_live(addr(B)));
        g.check_liveness(start + Duration::from_millis(3001));
        assert_eq!(g.stats.up(), vec![(addr(B), false)]);
        // Reload: B removed, C added as not live.
        g.set_members(vec![addr(ME), addr("10.0.0.7:5302")]);
        assert_eq!(g.stats.up(), vec![(addr("10.0.0.7:5302"), false)]);
        assert_eq!(g.others(), vec![addr("10.0.0.7:5302")]);
    }

    /// The quorum's live members follow the group's: when one becomes
    /// live, stops being live, or is removed on reload.
    // spectra-scenario: peer-group / Too few live members
    #[test]
    fn quorum_follows_liveness() {
        let start = Instant::now();
        let t = 1_763_000_000_000u64;
        let c = "10.0.0.7:5302";
        let mut g = Group::new(
            addr(ME),
            "dc1".into(),
            vec![addr(ME), addr(B), addr(c)],
            Keys::new(KEY.to_vec()),
            1,
            Arc::new(PeerStats::default()),
        );
        let quorum = Arc::new(Quorum::new(addr(ME)));
        quorum.set_live([addr(B)]);
        g.share_live_with(quorum.clone());
        let checkers = || quorum.checkers("api.svc.emfor", "10.0.0.11:8080");
        assert!(checkers().is_empty(), "nobody live yet");
        for from in [B, c] {
            let hb = encode(&msg(from, 1, 1, t, Kind::Heartbeat(Vec::new())), KEY);
            assert!(g.accept(&hb, addr(from), t, start).is_ok());
        }
        let mut all = checkers();
        all.sort();
        assert_eq!(all, vec![addr(ME), addr(B), addr(c)]);
        g.set_members(vec![addr(ME), addr(B)]);
        assert!(checkers().is_empty(), "C removed");
        g.set_members(vec![addr(ME), addr(B), addr(c)]);
        let hb = encode(&msg(c, 1, 2, t, Kind::Heartbeat(Vec::new())), KEY);
        assert!(g.accept(&hb, addr(c), t, start).is_ok());
        assert_eq!(checkers().len(), 3);
        g.check_liveness(start + LIVE_WINDOW + Duration::from_millis(1));
        assert!(checkers().is_empty(), "neither is live");
    }
    /// A message of member B with sequence `seq` whose timestamp is
    /// `off` milliseconds from `t`, accepted or not.
    fn clock_msg(g: &mut Group, seq: u64, t: u64, off: i64, now: Instant) -> Result<(), Reject> {
        let ts = t.checked_add_signed(off).expect("the test timestamps fit");
        let m = encode(&msg(B, 1, seq, ts, Kind::Heartbeat(Vec::new())), KEY);
        g.accept(&m, addr(B), t, now).map(|_| ())
    }

    /// Spec peer-group "Clock offset of members": a member that is 3
    /// seconds behind enters the state after three messages, with one
    /// `warn` line.
    // spectra-scenario: peer-group / Member behind by 3 seconds
    #[tracing_test::traced_test]
    #[test]
    fn member_behind_by_three_seconds() {
        let start = Instant::now();
        let t = 1_763_000_000_000u64;
        let mut g = group(start);
        for seq in 1..=2 {
            clock_msg(&mut g, seq, t, -3000, start).expect("within the limit");
            g.update_clock(start);
            assert!(g.clock_offsets().is_empty(), "two messages are not enough");
        }
        clock_msg(&mut g, 3, t, -3000, start).expect("within the limit");
        g.update_clock(start);
        g.update_clock(start);
        assert_eq!(g.clock_offsets(), vec![(addr(B), -3000)]);
        assert!(logs_contain(
            "clock of peer 10.0.0.6:5302 is 3.0 s behind this host"
        ));
        logs_assert(|lines: &[&str]| {
            match lines.iter().filter(|l| l.contains("clock of peer")).count() {
                1 => Ok(()),
                n => Err(format!("{n} lines about the clock, wanted 1")),
            }
        });
    }

    /// An offset beyond the 5 second limit is still measured; the
    /// message is dropped as `stale` as before, and the member is not live.
    // spectra-scenario: peer-group / Offset beyond the limit is still measured
    // spectra-scenario: peer-group / Offsets do not change the votes
    #[test]
    fn offset_beyond_the_limit_is_still_measured() {
        let start = Instant::now();
        let t = 1_763_000_000_000u64;
        let mut g = group(start);
        for seq in 1..=3 {
            assert_eq!(clock_msg(&mut g, seq, t, -6000, start), Err(Reject::Stale));
        }
        g.update_clock(start);
        assert_eq!(g.clock_offsets(), vec![(addr(B), -6000)]);
        assert_eq!(g.stats.rejected(Reject::Stale), 3);
        assert!(!g.is_live(addr(B)), "dropped messages do not make it live");
    }

    // spectra-scenario: peer-group / One delayed message does not enter the state
    #[tracing_test::traced_test]
    #[test]
    fn one_delayed_message_does_not_enter_the_state() {
        let start = Instant::now();
        let t = 1_763_000_000_000u64;
        let mut g = group(start);
        for (seq, off) in [(1, -20), (2, -2500), (3, -20)] {
            clock_msg(&mut g, seq, t, off, start).expect("within the limit");
            g.update_clock(start);
        }
        assert!(g.clock_offsets().is_empty());
        assert!(!logs_contain("clock of peer"));
    }

    // spectra-scenario: peer-group / Hysteresis
    #[tracing_test::traced_test]
    #[test]
    fn the_state_ends_below_the_lower_limit() {
        let start = Instant::now();
        let t = 1_763_000_000_000u64;
        let mut g = group(start);
        for seq in 1..=3 {
            clock_msg(&mut g, seq, t, -2500, start).expect("within the limit");
        }
        g.update_clock(start);
        assert_eq!(g.clock_offsets().len(), 1);
        clock_msg(&mut g, 4, t, -1800, start).expect("within the limit");
        g.update_clock(start);
        assert_eq!(
            g.clock_offsets(),
            vec![(addr(B), -1800)],
            "between the limits"
        );
        clock_msg(&mut g, 5, t, -400, start).expect("within the limit");
        g.update_clock(start);
        g.update_clock(start);
        assert!(g.clock_offsets().is_empty());
        assert!(logs_contain(
            "clock of peer 10.0.0.6:5302 is within limits again"
        ));
        assert!(!logs_contain("no clock offset of peer"));
        assert_eq!(
            g.clock_samples(),
            vec![(addr(B), -400)],
            "the measurement stays after the state ends"
        );
    }

    // spectra-scenario: peer-group / Ahead of this host
    #[tracing_test::traced_test]
    #[test]
    fn member_ahead_of_this_host() {
        let start = Instant::now();
        let t = 1_763_000_000_000u64;
        let mut g = group(start);
        for seq in 1..=3 {
            clock_msg(&mut g, seq, t, 2500, start).expect("within the limit");
        }
        g.update_clock(start);
        assert_eq!(g.clock_offsets(), vec![(addr(B), 2500)]);
        assert!(logs_contain("is 2.5 s ahead of this host"));
    }

    // spectra-scenario: peer-group / The measurement expires
    #[tracing_test::traced_test]
    #[test]
    fn the_measurement_expires() {
        let start = Instant::now();
        let t = 1_763_000_000_000u64;
        let mut g = group(start);
        for seq in 1..=3 {
            clock_msg(&mut g, seq, t, -3000, start).expect("within the limit");
        }
        g.update_clock(start);
        assert_eq!(g.clock_offsets().len(), 1);
        g.update_clock(start + CLOCK_KEEP);
        assert_eq!(
            g.clock_offsets().len(),
            1,
            "exactly the keep time is not yet over"
        );
        g.update_clock(start + CLOCK_KEEP + Duration::from_millis(1));
        assert!(g.clock_offsets().is_empty());
        assert!(g.clock_samples().is_empty());
        assert!(logs_contain(
            "no clock offset of peer 10.0.0.6:5302 measured for 10 s"
        ));
        assert!(
            !logs_contain("within limits again"),
            "an expired measurement does not say the clock is fine"
        );
        // One line only: a second pass logs nothing more.
        g.update_clock(start + CLOCK_KEEP + Duration::from_millis(2));
        logs_assert(|lines: &[&str]| {
            let n = lines
                .iter()
                .filter(|l| l.contains("no clock offset of peer"))
                .count();
            if n == 1 {
                Ok(())
            } else {
                Err(format!("{n} lines"))
            }
        });
    }

    // spectra-scenario: peer-group / Clocks agree
    #[tracing_test::traced_test]
    #[test]
    fn clocks_that_agree_show_nothing() {
        let start = Instant::now();
        let t = 1_763_000_000_000u64;
        let mut g = group(start);
        for (seq, off) in [(1, 0), (2, 120), (3, -450)] {
            clock_msg(&mut g, seq, t, off, start).expect("within the limit");
            g.update_clock(start);
        }
        assert!(g.clock_offsets().is_empty());
        assert_eq!(g.clock_samples(), vec![(addr(B), -450)]);
        assert!(!logs_contain("clock of peer"));
    }

    /// A replayed message is dropped without a measurement: it must not make
    /// a member's clock look wrong.
    // spectra-scenario: peer-group / A replay is not measured
    #[test]
    fn a_replay_is_not_measured() {
        let start = Instant::now();
        let t = 1_763_000_000_000u64;
        let mut g = group(start);
        // The member's real messages are accepted, with the right clock.
        for seq in 1..=4 {
            clock_msg(&mut g, seq, t, 0, start).expect("within the limit");
        }
        // The first one, captured, is sent again 20 seconds later: dropped as
        // stale, and as a replay it is not measured.
        let captured = encode(&msg(B, 1, 1, t, Kind::Heartbeat(Vec::new())), KEY);
        for _ in 0..3 {
            assert_eq!(
                g.accept(&captured, addr(B), t + 20_000, start).map(|_| ()),
                Err(Reject::Stale)
            );
        }
        g.update_clock(start);
        assert!(g.clock_offsets().is_empty());
        assert_eq!(g.clock_samples(), vec![(addr(B), 0)]);
    }

    /// The limit of the replay guard: a member from which nothing was
    /// accepted since the start has no accepted message to tell a replay
    /// from, so a recorded datagram sent again with its source address is
    /// measured. Only the state, its log lines and the metric change.
    // spectra-scenario: peer-group / A replay for a member without an accepted message
    #[test]
    fn a_recorded_datagram_is_measured_for_a_member_without_an_accepted_message() {
        let start = Instant::now();
        let t = 1_763_000_000_000u64;
        let mut g = group(start);
        // Recorded four hours ago, sent again now.
        let recorded = encode(
            &msg(B, 1, 1, t - 14_400_000, Kind::Heartbeat(Vec::new())),
            KEY,
        );
        for _ in 0..3 {
            assert_eq!(
                g.accept(&recorded, addr(B), t, start).map(|_| ()),
                Err(Reject::Stale)
            );
        }
        g.update_clock(start);
        assert_eq!(g.clock_offsets(), vec![(addr(B), -14_400_000)]);
        assert!(!g.is_live(addr(B)), "dropped messages do not make it live");
        assert_eq!(g.stats.rejected(Reject::Stale), 3);
    }

    /// Messages from a source that is not a member, or from another site,
    /// are not measured.
    #[test]
    fn only_members_of_the_site_are_measured() {
        let start = Instant::now();
        let t = 1_763_000_000_000u64;
        let mut g = group(start);
        let other_site = Message {
            site: "dc2".into(),
            ..msg(B, 1, 1, t - 4000, Kind::Heartbeat(Vec::new()))
        };
        assert_eq!(
            g.accept(&encode(&other_site, KEY), addr(B), t, start)
                .map(|_| ()),
            Err(Reject::Site)
        );
        let stranger = msg("10.0.0.8:5302", 1, 1, t - 4000, Kind::Heartbeat(Vec::new()));
        assert_eq!(
            g.accept(&encode(&stranger, KEY), addr("10.0.0.8:5302"), t, start)
                .map(|_| ()),
            Err(Reject::Sender)
        );
        assert!(g.clock_samples().is_empty());
    }

    #[test]
    fn leave_marks_member_offline_and_records_format() {
        let start = Instant::now();
        let t = 1_763_000_000_000u64;
        let mut g = group(start);
        let hb = encode(&msg(B, 1, 1, t, Kind::Heartbeat(Vec::new())), KEY);
        g.accept(&hb, addr(B), t, start).unwrap();
        assert!(g.is_live(addr(B)));
        assert_eq!(g.member_formats(), vec![(addr(B), "EMP1")]);

        let leave = encode(&msg(B, 1, 2, t + 100, Kind::Leave), KEY);
        g.accept(&leave, addr(B), t + 100, start).unwrap();
        assert!(!g.is_live(addr(B)));
    }
}
