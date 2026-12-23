//! Synchronized playback groups (`downtify/player/sync.py`).
//!
//! Several of a user's own players play the same song together, one of them
//! (the leader) giving the tempo. Groups live in memory only, one per user. A
//! group is `{id, leader, members}`: `leader` and each member are
//! `{id, player}`, and `members` includes the leader, first, then the others.
//! When the leader goes (it stops, it leaves, it isn't one of the user's
//! players any more) the first member after it takes over and the music goes
//! on: a *handover*. The group ends only when fewer than two members are left.
//!
//! A song ending or changing must never end a group, so the departures are
//! slow where a player briefly drops out: a leader that reports `stopped` is
//! given [`LEADER_GRACE`] seconds to report again before the group is handed
//! over, and a follower that stops stays a member until it leaves or has been
//! gone from [`crate::now_playing`] for the time a silent player takes to
//! expire. The device a user touches leads: [`SyncGroups::take`] gives it the
//! lead at once.
//!
//! Groups also form by themselves: a device that is present (see
//! [`crate::presence`]) with `auto_sync` is a candidate. When one of a user's
//! players starts playing while another candidate is present,
//! [`SyncGroups::auto_join`] makes a group (or lets that player lead the one
//! there is) and adds the candidates that aren't in it; a device that connects
//! later is added by [`SyncGroups::announce`]. A member needn't play: a
//! present device is a member under its presence id.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

use crate::clock::monotonic;
use crate::now_playing::{NOW_PLAYING_TIMEOUT, NowPlaying};
use crate::presence::{
    Announcement, Presence, PresenceEntry, device_key, member_id as presence_id,
};

/// A group needs at least this many distinct devices.
pub const MIN_DEVICES: usize = 2;
/// A leader silent for this long (seconds) while playing may be replaced by a
/// member that asks (`POST /api/playback/sync/lead`).
pub const LEADER_SILENCE: f64 = 4.0;
/// A leader that said `stopped` keeps the lead this long (seconds) unless it
/// reports again: changing song, or the end of one, is a stop followed by a
/// new report.
pub const LEADER_GRACE: f64 = 5.0;
/// A leader paused for this long (seconds), or gone, is a forgotten device:
/// whoever presses play elsewhere becomes the only one to sound.
pub const FORGOTTEN_AFTER: f64 = 600.0;
/// What a present device's rank says: it plays nothing, is paused, plays.
pub const RANK_PAUSED: i64 = 1;
/// What a present device's rank says: it plays.
pub const RANK_PLAYING: i64 = 2;

/// A group that can't be made or changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SyncError {
    /// An id that isn't one of the user's players (or of the group).
    UnknownPlayer(String),
    /// Fewer than two distinct devices.
    TooFewPlayers(String),
    /// A request for no device to sound at all.
    NoOutput(String),
    /// The leader is still giving the tempo: nobody may take over.
    LeaderStillThere(String),
}

impl SyncError {
    /// The `detail` the API returns.
    pub fn message(&self) -> &str {
        match self {
            SyncError::UnknownPlayer(message)
            | SyncError::TooFewPlayers(message)
            | SyncError::NoOutput(message)
            | SyncError::LeaderStillThere(message) => message,
        }
    }

    /// The status code the API returns it with.
    pub fn status(&self) -> u16 {
        match self {
            SyncError::UnknownPlayer(_) => 404,
            SyncError::LeaderStillThere(_) => 409,
            SyncError::TooFewPlayers(_) | SyncError::NoOutput(_) => 400,
        }
    }
}

/// What an access to a group found: the group now (a copy, `None` when there is
/// none), whether it just changed (*changed*: say so to the user's sockets) and,
/// after a change of leader, the *handover* `{from, queue, state, reason}`
/// (*reason*: `gone`, `leave`, `take`, `claim` or `output`).
#[derive(Debug, Clone)]
pub struct Outcome {
    /// The group now (a copy, `None` when there is none).
    pub group: Option<Value>,
    /// Whether it just changed (say so to the user's sockets).
    pub changed: bool,
    /// After a change of leader, `{from, queue, state, reason}`.
    pub handover: Option<Value>,
    /// Seconds until a pending departure is settled: look again then.
    pub retry_in: Option<f64>,
}

impl Outcome {
    /// A group that isn't there (or didn't change).
    fn none() -> Self {
        Outcome {
            group: None,
            changed: false,
            handover: None,
            retry_in: None,
        }
    }
}

/// One group member.
#[derive(Debug, Clone)]
struct Member {
    /// The member id (and the session id of `GET /api/playback/sessions`).
    id: String,
    /// The id the player reports itself as.
    player: String,
    /// Whether it sounds.
    output: bool,
    /// The device it is, kept to recognise a returning browser.
    key: Option<String>,
}

/// One user's group.
#[derive(Debug, Clone)]
struct Group {
    id: String,
    leader: Member,
    members: Vec<Member>,
    /// The leader's latest relayed `sync_state`.
    last_state: Option<Value>,
    /// When the leader last relayed anything.
    last_at: f64,
    /// The leader's queue (what a successor will load).
    queue: Option<Value>,
    /// When the queue was kept.
    queue_at: f64,
    /// When the leader said `stopped`, if it did.
    stopped_at: Option<f64>,
    /// When the leader was first seen not playing (`None` while it plays).
    quiet_since: Option<f64>,
    /// member id -> when it was first found absent.
    absent: HashMap<String, f64>,
}

/// The active group of each user. Thread-safe.
#[derive(Debug)]
pub struct SyncGroups {
    /// Which of the user's devices are connected.
    pub presence: Presence,
    now_playing: Arc<NowPlaying>,
    groups: Mutex<HashMap<i64, Group>>,
}

impl SyncGroups {
    /// A registry with a fresh presence of its own.
    pub fn new(now_playing: Arc<NowPlaying>) -> Self {
        SyncGroups {
            presence: Presence::new(),
            now_playing,
            groups: Mutex::new(HashMap::new()),
        }
    }

    // -- takeover (lock held) ----------------------------------------

    /// A member is there while it plays or its socket is present.
    fn alive(&self, user_id: i64, mid: &str) -> bool {
        self.now_playing.session(user_id, mid).is_some() || self.presence.has(user_id, mid)
    }

    /// Hand the lead of the removed group `group` to the next live member.
    /// Sorts the live members so the chosen one comes first, ends the group
    /// below [`MIN_DEVICES`] members, and returns the handover the new leader
    /// carries on from.
    fn handover(
        &self,
        user_id: i64,
        group: &mut Option<Group>,
        new_leader: Option<&str>,
        reason: &str,
    ) -> Outcome {
        let Some(current) = group.as_ref() else {
            return Outcome::none();
        };
        let old = current.leader.clone();
        let queue = current.queue.clone();
        let state = current.last_state.clone();
        let mut alive: Vec<Member> = current
            .members
            .iter()
            .filter(|member| member.id != old.id && self.alive(user_id, &member.id))
            .cloned()
            .collect();
        match new_leader {
            Some(leader) => alive.sort_by_key(|member| member.id != leader),
            // The music goes on where it sounds: a member that sounds takes
            // over before one that follows silently.
            None => alive.sort_by_key(|member| !member.output),
        }
        if alive.len() < MIN_DEVICES {
            *group = None;
            return Outcome {
                group: None,
                changed: true,
                handover: None,
                retry_in: None,
            };
        }
        alive[0].output = true;
        let leader_member = alive[0].clone();
        let handover = json!({
            "from": old.id,
            "queue": queue,
            "state": state,
            "reason": reason,
        });
        // A successor that plays nothing yet gets the grace to start.
        let stopped = self
            .now_playing
            .session(user_id, &leader_member.id)
            .is_none();
        if let Some(current) = group.as_mut() {
            current.leader = leader_member;
            current.members = alive;
            current.quiet_since = None;
            current.last_state = None;
            current.last_at = monotonic();
            current.stopped_at = if stopped { Some(monotonic()) } else { None };
            current.absent = HashMap::new();
        }
        Outcome {
            group: Some(copy(group.as_ref().expect("group"))),
            changed: true,
            handover: Some(handover),
            retry_in: None,
        }
    }

    /// The user's group, handed over or ended when its leader is gone.
    fn check_group(&self, user_id: i64, group: &mut Option<Group>) -> Outcome {
        let Some(current) = group.as_ref() else {
            return Outcome::none();
        };
        let now = monotonic();
        let leader = current.leader.id.clone();
        if self.now_playing.session(user_id, &leader).is_none() {
            if let Some(stopped_at) = current.stopped_at
                && now - stopped_at < LEADER_GRACE
            {
                return Outcome {
                    group: Some(copy(current)),
                    changed: false,
                    handover: None,
                    retry_in: Some(LEADER_GRACE - (now - stopped_at)),
                };
            }
            return self.handover(user_id, group, None, "gone");
        }
        if let Some(current) = group.as_mut() {
            current.stopped_at = None;
        }
        self.prune(user_id, group, now)
    }

    /// Drop the followers gone from `NowPlaying` for as long as a silent player
    /// takes to expire (a stop alone doesn't remove one).
    fn prune(&self, user_id: i64, group: &mut Option<Group>, now: f64) -> Outcome {
        let Some(current) = group.as_mut() else {
            return Outcome::none();
        };
        let leader = current.leader.id.clone();
        let followers: Vec<String> = current
            .members
            .iter()
            .filter(|member| member.id != leader)
            .map(|member| member.id.clone())
            .collect();
        let mut gone: Vec<String> = Vec::new();
        for id in followers {
            if self.alive(user_id, &id) {
                current.absent.remove(&id);
            } else {
                let since = *current.absent.entry(id.clone()).or_insert(now);
                if now - since >= NOW_PLAYING_TIMEOUT {
                    gone.push(id);
                }
            }
        }
        if gone.is_empty() {
            return Outcome {
                group: Some(copy(current)),
                changed: false,
                handover: None,
                retry_in: None,
            };
        }
        current.members.retain(|member| !gone.contains(&member.id));
        for id in &gone {
            current.absent.remove(id);
        }
        if current.members.len() < MIN_DEVICES {
            *group = None;
            return Outcome {
                group: None,
                changed: true,
                handover: None,
                retry_in: None,
            };
        }
        Outcome {
            group: Some(copy(current)),
            changed: true,
            handover: None,
            retry_in: None,
        }
    }

    /// Remove a member. The leader's leaving hands the group over; the group
    /// ends below [`MIN_DEVICES`] members.
    fn leave_group(&self, user_id: i64, group: &mut Option<Group>, mid: &str) -> Outcome {
        let outcome = self.check_group(user_id, group);
        let Some(current) = group.as_ref() else {
            return outcome;
        };
        if mid == current.leader.id {
            return self.handover(user_id, group, None, "leave");
        }
        let current = group.as_mut().expect("group");
        let before = current.members.len();
        current.members.retain(|member| member.id != mid);
        if current.members.len() < MIN_DEVICES {
            let handover = outcome.handover.clone();
            *group = None;
            return Outcome {
                group: None,
                changed: true,
                handover,
                retry_in: None,
            };
        }
        let changed = outcome.changed || current.members.len() != before;
        Outcome {
            group: Some(copy(current)),
            changed,
            handover: outcome.handover,
            retry_in: None,
        }
    }

    // -- reading and changing ----------------------------------------

    /// The user's group, handed over or ended when its leader is gone.
    pub fn check(&self, user_id: i64) -> Outcome {
        let mut groups = self.groups.lock().expect("sync lock");
        let mut group = groups.remove(&user_id);
        let outcome = self.check_group(user_id, &mut group);
        if let Some(group) = group {
            groups.insert(user_id, group);
        }
        outcome
    }

    /// The user's group, or `None`.
    pub fn get(&self, user_id: i64) -> Option<Value> {
        self.check(user_id).group
    }

    /// Make (or replace) the user's group. Errors with
    /// [`SyncError::UnknownPlayer`] for an id that isn't one of their players
    /// and [`SyncError::TooFewPlayers`] for fewer than two devices.
    pub fn create(
        &self,
        user_id: i64,
        leader: &str,
        members: &[String],
    ) -> Result<Value, SyncError> {
        let mut known: HashMap<String, (String, Option<String>)> = HashMap::new();
        for entry in self.presence.entries(user_id) {
            known.insert(
                entry.id.clone(),
                (entry.player.clone(), Some(device_key(&entry))),
            );
        }
        for session in self.now_playing.sessions(user_id) {
            let (Some(id), Some(player)) = (text(&session, "id"), text(&session, "player")) else {
                continue;
            };
            known.insert(id, (player, None));
        }
        let mut ids: Vec<String> = vec![leader.to_string()];
        for member in members {
            if !ids.contains(member) {
                ids.push(member.clone());
            }
        }
        if ids.iter().any(|id| !known.contains_key(id)) {
            return Err(SyncError::UnknownPlayer("No such player".into()));
        }
        if ids.len() < MIN_DEVICES {
            return Err(SyncError::TooFewPlayers(
                "A group needs at least two devices".into(),
            ));
        }
        let member = |id: &str| {
            let (player, key) = known[id].clone();
            Member {
                id: id.to_string(),
                player,
                output: true,
                key,
            }
        };
        let group = Group {
            id: crate::auth::random_token(6),
            leader: member(leader),
            members: ids.iter().map(|id| member(id)).collect(),
            last_state: None,
            last_at: monotonic(),
            queue: None,
            queue_at: 0.0,
            stopped_at: None,
            quiet_since: None,
            absent: HashMap::new(),
        };
        let copy = copy(&group);
        self.groups
            .lock()
            .expect("sync lock")
            .insert(user_id, group);
        Ok(copy)
    }

    /// Remove a member. The leader's leaving hands the group over; the group
    /// ends below two members.
    pub fn leave(&self, user_id: i64, member_id: &str) -> Outcome {
        let mut groups = self.groups.lock().expect("sync lock");
        let mut group = groups.remove(&user_id);
        let outcome = self.leave_group(user_id, &mut group, member_id);
        if let Some(group) = group {
            groups.insert(user_id, group);
        }
        outcome
    }

    /// A member asks to lead: granted when the leader has relayed nothing for
    /// [`LEADER_SILENCE`] seconds while its last state said it was playing, or
    /// isn't one of the user's players any more. Errors with
    /// [`SyncError::UnknownPlayer`] (not in the group) and
    /// [`SyncError::LeaderStillThere`].
    pub fn lead(&self, user_id: i64, member_id: &str) -> Result<Outcome, SyncError> {
        let mut groups = self.groups.lock().expect("sync lock");
        let mut group = groups.remove(&user_id);
        let outcome = self.check_group(user_id, &mut group);
        let in_group = group
            .as_ref()
            .is_some_and(|group| group.members.iter().any(|member| member.id == member_id));
        if !in_group {
            if let Some(group) = group {
                groups.insert(user_id, group);
            }
            return Err(SyncError::UnknownPlayer("Not in the group".into()));
        }
        if outcome.handover.is_some() {
            if let Some(group) = group {
                groups.insert(user_id, group);
            }
            return Ok(outcome);
        }
        if outcome.retry_in.is_some() {
            // The leader stopped and a member asks: no need to wait.
            let result = self.handover(user_id, &mut group, Some(member_id), "gone");
            if let Some(group) = group {
                groups.insert(user_id, group);
            }
            return Ok(result);
        }
        let current = group.as_ref().expect("group");
        let playing = current
            .last_state
            .as_ref()
            .and_then(|state| state.get("playing"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let silent = playing && monotonic() - current.last_at > LEADER_SILENCE;
        if member_id == current.leader.id || !silent {
            if let Some(group) = group {
                groups.insert(user_id, group);
            }
            return Err(SyncError::LeaderStillThere(
                "The leader is still there".into(),
            ));
        }
        let result = self.handover(user_id, &mut group, Some(member_id), "gone");
        if let Some(group) = group {
            groups.insert(user_id, group);
        }
        Ok(result)
    }

    /// The member the user touched leads from now on, whatever the leader does
    /// (no silence needed). The old leader stays a member, right after the new
    /// one. Errors with [`SyncError::UnknownPlayer`] for an id outside the
    /// group.
    pub fn take(&self, user_id: i64, member_id: &str) -> Result<Outcome, SyncError> {
        let mut groups = self.groups.lock().expect("sync lock");
        let mut group = groups.remove(&user_id);
        let checked = self.check_group(user_id, &mut group);
        let in_group = group
            .as_ref()
            .is_some_and(|group| group.members.iter().any(|member| member.id == member_id));
        if !in_group {
            if let Some(group) = group {
                groups.insert(user_id, group);
            }
            return Err(SyncError::UnknownPlayer("Not in the group".into()));
        }
        let current = group.as_ref().expect("group");
        if member_id == current.leader.id {
            let copy = copy(current);
            let changed = checked.changed;
            if let Some(group) = group {
                groups.insert(user_id, group);
            }
            return Ok(Outcome {
                group: Some(copy),
                changed,
                handover: None,
                retry_in: None,
            });
        }
        let handover = take(
            user_id,
            group.as_mut().expect("group"),
            &self.now_playing,
            member_id,
            false,
            "take",
        );
        let copy = copy(group.as_ref().expect("group"));
        if let Some(group) = group {
            groups.insert(user_id, group);
        }
        Ok(Outcome {
            group: Some(copy),
            changed: true,
            handover: Some(handover),
            retry_in: None,
        })
    }

    // -- groups that form by themselves ------------------------------

    /// Add the candidates the group lacks; one device is one member, so a
    /// candidate replaces a non-leading member of its own device. Whether the
    /// group changed.
    fn reconcile(&self, user_id: i64, group: &mut Group, candidates: &[PresenceEntry]) -> bool {
        let mut changed = false;
        let leader = group.leader.id.clone();
        for candidate in candidates {
            if group.members.iter().any(|member| member.id == candidate.id) {
                continue;
            }
            let key = device_key(candidate);
            let same: Vec<Member> = group
                .members
                .iter()
                .filter(|member| self.device_of(user_id, member) == key)
                .cloned()
                .collect();
            if same.iter().any(|member| member.id == leader) {
                continue;
            }
            let output = same.first().is_some_and(|member| member.output);
            let entry = Member {
                id: candidate.id.clone(),
                player: candidate.player.clone(),
                output,
                key: Some(key),
            };
            if let Some(first) = same.first() {
                let at = group
                    .members
                    .iter()
                    .position(|member| member.id == first.id)
                    .expect("member");
                group
                    .members
                    .retain(|member| !same.iter().any(|kept| kept.id == member.id));
                group.members.insert(at, entry);
            } else {
                group.members.push(entry);
            }
            changed = true;
        }
        changed
    }

    /// The device a member is: its presence device, else the key it kept, else
    /// its id's device part.
    fn device_of(&self, user_id: i64, member: &Member) -> String {
        if let Some(entry) = self.presence.get(user_id, &member.id) {
            return device_key(&entry);
        }
        if let Some(key) = &member.key {
            return key.clone();
        }
        let device = match member.id.split_once(':') {
            Some((device, _)) => device,
            None => member.id.as_str(),
        };
        if device.is_empty() {
            format!("c:{}", member.id)
        } else {
            format!("d:{device}")
        }
    }

    /// Build a fresh group with `leader` first and the candidates after it.
    fn new_group(&self, leader: &PresenceEntry, candidates: &[PresenceEntry]) -> Group {
        let mut ordered: Vec<&PresenceEntry> = vec![leader];
        for candidate in candidates {
            if candidate.id != leader.id {
                ordered.push(candidate);
            }
        }
        let members = ordered
            .iter()
            .map(|candidate| Member {
                id: candidate.id.clone(),
                player: candidate.player.clone(),
                output: candidate.id == leader.id,
                key: Some(device_key(candidate)),
            })
            .collect();
        Group {
            id: crate::auth::random_token(6),
            leader: Member {
                id: leader.id.clone(),
                player: leader.player.clone(),
                output: true,
                key: None,
            },
            members,
            last_state: None,
            last_at: monotonic(),
            queue: None,
            queue_at: 0.0,
            stopped_at: None,
            quiet_since: None,
            absent: HashMap::new(),
        }
    }

    /// The player `mid` started playing. When it is a present device with
    /// `auto_sync` and another one is present too: make a group led by it, or —
    /// a group being there — let it lead (a follower only when its leader is
    /// quiet: it may just be obeying) and add the candidates missing from it.
    pub fn auto_join(&self, user_id: i64, mid: &str) -> Outcome {
        let mut groups = self.groups.lock().expect("sync lock");
        let mut group = groups.remove(&user_id);
        let checked = self.check_group(user_id, &mut group);
        let Some(me) = self.presence.get(user_id, mid) else {
            if let Some(group) = group {
                groups.insert(user_id, group);
            }
            return checked;
        };
        if !me.auto_sync {
            if let Some(group) = group {
                groups.insert(user_id, group);
            }
            return checked;
        }
        let rank = rank_of(&self.now_playing, user_id);
        let candidates = self.presence.candidates(user_id, &rank);
        if group.is_none() {
            if candidates.len() < MIN_DEVICES
                || !candidates.iter().any(|candidate| candidate.id == me.id)
            {
                return Outcome {
                    group: None,
                    changed: checked.changed,
                    handover: checked.handover,
                    retry_in: None,
                };
            }
            let new = self.new_group(&me, &candidates);
            let copy = copy(&new);
            groups.insert(user_id, new);
            return Outcome {
                group: Some(copy),
                changed: true,
                handover: None,
                retry_in: None,
            };
        }
        let current = group.as_mut().expect("group");
        let changed = self.reconcile(user_id, current, &candidates);
        let member = current.members.iter().any(|member| member.id == mid);
        let took = if member && mid != current.leader.id {
            leader_quiet(current, &self.now_playing, user_id)
        } else {
            !member && candidates.iter().any(|candidate| candidate.id == mid)
        };
        if took {
            if !member {
                current.members.push(Member {
                    id: me.id.clone(),
                    player: me.player.clone(),
                    output: true,
                    key: Some(device_key(&me)),
                });
            }
            let sole = forgotten(current, &self.now_playing, user_id);
            take(user_id, current, &self.now_playing, mid, sole, "take");
        }
        let handover = if took { None } else { checked.handover.clone() };
        let copy = copy(current);
        let changed = changed || took || checked.changed;
        if let Some(group) = group {
            groups.insert(user_id, group);
        }
        Outcome {
            group: Some(copy),
            changed,
            handover,
            retry_in: None,
        }
    }

    /// A socket says it is there. Returns whether the present devices changed
    /// and what that did to the group: a device turned `auto_sync` off leaves
    /// it; one with it on is added to a group there is, or, if one of the
    /// present devices plays, starts one with that device leading.
    #[allow(clippy::too_many_arguments)]
    pub fn announce(
        &self,
        user_id: i64,
        client_id: &str,
        device_id: &str,
        auto_sync: bool,
        browser: &str,
        label: &str,
        volume: Option<f64>,
    ) -> (bool, Outcome) {
        let changed = self.presence.announce(Announcement {
            user_id,
            client_id,
            device_id,
            auto_sync,
            browser,
            label,
            volume,
        });
        let mid = presence_id(device_id, client_id);
        let mut groups = self.groups.lock().expect("sync lock");
        let mut group = groups.remove(&user_id);
        let outcome = self.check_group(user_id, &mut group);
        let result = if !auto_sync {
            let in_group = group
                .as_ref()
                .is_some_and(|group| group.members.iter().any(|member| member.id == mid));
            if in_group {
                self.leave_group(user_id, &mut group, &mid)
            } else {
                outcome
            }
        } else {
            let rank = rank_of(&self.now_playing, user_id);
            let candidates = self.presence.candidates(user_id, &rank);
            if let Some(current) = group.as_mut() {
                if self.reconcile(user_id, current, &candidates) {
                    let copy = copy(current);
                    Outcome {
                        group: Some(copy),
                        changed: true,
                        handover: outcome.handover.clone(),
                        retry_in: None,
                    }
                } else {
                    outcome
                }
            } else {
                let playing: Vec<&PresenceEntry> = candidates
                    .iter()
                    .filter(|candidate| rank(candidate) == RANK_PLAYING)
                    .collect();
                if !playing.is_empty() && candidates.len() >= MIN_DEVICES {
                    let new = self.new_group(playing[0], &candidates);
                    let copy = copy(&new);
                    groups.insert(user_id, new);
                    Outcome {
                        group: Some(copy),
                        changed: true,
                        handover: None,
                        retry_in: None,
                    }
                } else {
                    outcome
                }
            }
        };
        if let Some(group) = group {
            groups.insert(user_id, group);
        }
        (changed, result)
    }

    /// Only the members in `ids` (a list of member ids, or `"all"`) sound. The
    /// leader always sounds: when it isn't among them the first of them leads.
    /// Errors with [`SyncError::UnknownPlayer`] for an id outside the group and
    /// [`SyncError::NoOutput`] for none at all.
    pub fn set_output(&self, user_id: i64, ids: &Value) -> Result<Outcome, SyncError> {
        let mut groups = self.groups.lock().expect("sync lock");
        let mut group = groups.remove(&user_id);
        let checked = self.check_group(user_id, &mut group);
        let Some(current) = group.as_ref() else {
            return Err(SyncError::UnknownPlayer("No group".into()));
        };
        let known: Vec<String> = current
            .members
            .iter()
            .map(|member| member.id.clone())
            .collect();
        let leader = current.leader.id.clone();
        let wanted: Vec<String> = if ids == &Value::String("all".into()) {
            known.clone()
        } else {
            let mut seen: Vec<String> = Vec::new();
            if let Some(items) = ids.as_array() {
                for item in items {
                    let id = item.as_str().unwrap_or("").to_string();
                    if !seen.contains(&id) {
                        seen.push(id);
                    }
                }
            }
            seen
        };
        let error = if wanted.is_empty() {
            Some(SyncError::NoOutput("No device would sound".into()))
        } else if wanted.iter().any(|id| !known.contains(id)) {
            Some(SyncError::UnknownPlayer("Not in the group".into()))
        } else {
            None
        };
        if let Some(error) = error {
            if let Some(group) = group {
                groups.insert(user_id, group);
            }
            return Err(error);
        }
        let mut changed = checked.changed;
        let leader_missing = !wanted.contains(&leader);
        if let Some(current) = group.as_mut() {
            for member in current.members.iter_mut() {
                let sounds = wanted.contains(&member.id);
                if member.output != sounds {
                    member.output = sounds;
                    changed = true;
                }
            }
        }
        if leader_missing {
            let first = known
                .into_iter()
                .find(|id| wanted.contains(id))
                .expect("member");
            let handover = take(
                user_id,
                group.as_mut().expect("group"),
                &self.now_playing,
                &first,
                false,
                "output",
            );
            let copy = copy(group.as_ref().expect("group"));
            if let Some(group) = group {
                groups.insert(user_id, group);
            }
            return Ok(Outcome {
                group: Some(copy),
                changed: true,
                handover: Some(handover),
                retry_in: None,
            });
        }
        let copy = copy(group.as_ref().expect("group"));
        if let Some(group) = group {
            groups.insert(user_id, group);
        }
        Ok(Outcome {
            group: Some(copy),
            changed,
            handover: None,
            retry_in: None,
        })
    }

    /// A member the user pressed play on asks to lead and be the only one to
    /// sound. Granted only when the leader is a forgotten device (paused for
    /// over [`FORGOTTEN_AFTER`] seconds, or gone); [`SyncError::LeaderStillThere`]
    /// otherwise, [`SyncError::UnknownPlayer`] for an id outside the group.
    pub fn claim(&self, user_id: i64, member_id: &str) -> Result<Outcome, SyncError> {
        let mut groups = self.groups.lock().expect("sync lock");
        let mut group = groups.remove(&user_id);
        let _ = self.check_group(user_id, &mut group);
        let in_group = group
            .as_ref()
            .is_some_and(|group| group.members.iter().any(|member| member.id == member_id));
        if !in_group {
            if let Some(group) = group {
                groups.insert(user_id, group);
            }
            return Err(SyncError::UnknownPlayer("Not in the group".into()));
        }
        let current = group.as_ref().expect("group");
        if !forgotten(current, &self.now_playing, user_id) {
            if let Some(group) = group {
                groups.insert(user_id, group);
            }
            return Err(SyncError::LeaderStillThere(
                "The leader is still there".into(),
            ));
        }
        let handover = take(
            user_id,
            group.as_mut().expect("group"),
            &self.now_playing,
            member_id,
            true,
            "claim",
        );
        let copy = copy(group.as_ref().expect("group"));
        if let Some(group) = group {
            groups.insert(user_id, group);
        }
        Ok(Outcome {
            group: Some(copy),
            changed: true,
            handover: Some(handover),
            retry_in: None,
        })
    }

    /// A player reported: a leader's pause starts the time it is counted
    /// forgotten from, its playing ends it.
    pub fn note_report(&self, user_id: i64, member_id: &str, state: &str) {
        let mut groups = self.groups.lock().expect("sync lock");
        let Some(group) = groups.get_mut(&user_id) else {
            return;
        };
        if group.leader.id != member_id {
            return;
        }
        if state == "playing" {
            group.quiet_since = None;
        } else if group.quiet_since.is_none() {
            group.quiet_since = Some(monotonic());
        }
    }

    /// A player reported `stopped`. A leader's stop starts its grace period; a
    /// follower's changes nothing (it stays a member).
    pub fn note_stopped(&self, user_id: i64, member_id: &str) {
        let mut groups = self.groups.lock().expect("sync lock");
        if let Some(group) = groups.get_mut(&user_id)
            && group.leader.id == member_id
        {
            group.stopped_at = Some(monotonic());
        }
    }

    /// Forget the user's group.
    pub fn end(&self, user_id: i64) {
        self.groups.lock().expect("sync lock").remove(&user_id);
    }

    // -- what the leader sends ---------------------------------------

    /// Keep the leader's latest relayed state and when it came.
    pub fn note_state(&self, user_id: i64, group_id: &str, state: Value) {
        let mut groups = self.groups.lock().expect("sync lock");
        if let Some(group) = groups.get_mut(&user_id)
            && group.id == group_id
        {
            let playing = state
                .get("playing")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            group.last_state = Some(state);
            group.last_at = monotonic();
            if playing {
                group.quiet_since = None;
            } else if group.quiet_since.is_none() {
                group.quiet_since = Some(monotonic());
            }
        }
    }

    /// Keep the leader's queue (what a successor will load).
    pub fn set_queue(&self, user_id: i64, group_id: &str, queue: Option<Value>) {
        let mut groups = self.groups.lock().expect("sync lock");
        if let Some(group) = groups.get_mut(&user_id)
            && group.id == group_id
        {
            group.queue = queue;
            group.queue_at = monotonic();
        }
    }

    /// The leader's latest relayed `sync_state` (a copy), for a device that was
    /// just added and has heard none.
    pub fn last_state(&self, user_id: i64, group_id: &str) -> Option<Value> {
        let groups = self.groups.lock().expect("sync lock");
        let group = groups.get(&user_id)?;
        if group.id != group_id {
            return None;
        }
        group
            .last_state
            .clone()
            .filter(|state| state.as_object().is_some_and(|map| !map.is_empty()))
    }

    /// Seconds since the queue was kept (`inf` if never), or `None` when
    /// `group_id` isn't the user's group.
    pub fn queue_age(&self, user_id: i64, group_id: &str) -> Option<f64> {
        let groups = self.groups.lock().expect("sync lock");
        let group = groups.get(&user_id)?;
        if group.id != group_id {
            return None;
        }
        match group.queue {
            None => Some(f64::INFINITY),
            Some(_) => Some(monotonic() - group.queue_at),
        }
    }
}

/// Make member `mid` the leader. Returns the *handover* the new leader carries
/// on from: `{from, queue, state, reason}`. *sole* silences everyone else.
fn take(
    user_id: i64,
    group: &mut Group,
    now_playing: &NowPlaying,
    mid: &str,
    sole: bool,
    reason: &str,
) -> Value {
    // The leader always sounds; *sole* silences everyone else.
    if let Some(entry) = group.members.iter_mut().find(|member| member.id == mid) {
        entry.output = true;
    }
    if sole {
        for member in group.members.iter_mut() {
            member.output = member.id == mid;
        }
    }
    let old = group
        .members
        .iter()
        .find(|member| member.id == group.leader.id)
        .cloned()
        .unwrap_or_else(|| group.leader.clone());
    let handover = json!({
        "from": old.id,
        "queue": group.queue.clone(),
        "state": group.last_state.clone(),
        "reason": reason,
    });
    let new = group
        .members
        .iter()
        .find(|member| member.id == mid)
        .cloned()
        .expect("member");
    let mut members = vec![new.clone(), old.clone()];
    for member in &group.members {
        if member.id != new.id && member.id != old.id {
            members.push(member.clone());
        }
    }
    group.leader = new.clone();
    group.members = members;
    group.last_state = None;
    group.last_at = monotonic();
    group.quiet_since = None;
    group.queue = None;
    group.queue_at = 0.0;
    // A device that plays nothing yet gets the grace to start.
    group.stopped_at = if now_playing.session(user_id, mid).is_some() {
        None
    } else {
        Some(monotonic())
    };
    group.absent = HashMap::new();
    handover
}

/// The leader isn't giving the tempo: paused, silent or gone.
fn leader_quiet(group: &Group, now_playing: &NowPlaying, user_id: i64) -> bool {
    if group.stopped_at.is_some() {
        return false;
    }
    match now_playing.session(user_id, &group.leader.id) {
        None => true,
        Some(session)
            if session
                .get("paused")
                .and_then(Value::as_bool)
                .unwrap_or(false) =>
        {
            true
        }
        Some(_) => match &group.last_state {
            None => true,
            Some(state) => {
                let playing = state
                    .get("playing")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                !playing || monotonic() - group.last_at > LEADER_SILENCE
            }
        },
    }
}

/// The leader is paused for more than [`FORGOTTEN_AFTER`] seconds or is no
/// longer one of the user's players.
fn forgotten(group: &Group, now_playing: &NowPlaying, user_id: i64) -> bool {
    if now_playing.session(user_id, &group.leader.id).is_none() {
        return true;
    }
    match group.quiet_since {
        Some(since) => monotonic() - since > FORGOTTEN_AFTER,
        None => false,
    }
}

/// What a presence entry ranks: it plays nothing (0), is paused
/// ([`RANK_PAUSED`]) or plays ([`RANK_PLAYING`]).
fn rank_of(now_playing: &NowPlaying, user_id: i64) -> impl Fn(&PresenceEntry) -> i64 + '_ {
    move |entry: &PresenceEntry| match now_playing.session(user_id, &entry.id) {
        None => 0,
        Some(session) => {
            if session
                .get("paused")
                .and_then(Value::as_bool)
                .unwrap_or(false)
            {
                RANK_PAUSED
            } else {
                RANK_PLAYING
            }
        }
    }
}

/// A string field of a JSON object.
fn text(value: &Value, key: &str) -> Option<String> {
    value.get(key).and_then(Value::as_str).map(str::to_string)
}

/// The group as clients see it (without the device key).
fn copy(group: &Group) -> Value {
    let members: Vec<Value> = group.members.iter().map(public).collect();
    let leader = group
        .members
        .iter()
        .find(|member| member.id == group.leader.id)
        .map(public)
        .unwrap_or_else(|| public(&group.leader));
    json!({ "id": group.id, "leader": leader, "members": members })
}

/// A member as clients see it.
fn public(member: &Member) -> Value {
    json!({ "id": member.id, "player": member.player, "output": member.output })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::now_playing::Report;

    fn play(store: &NowPlaying, user_id: i64, player: &str, playing: bool) {
        store.report(Report {
            user_id,
            username: "sam".into(),
            player: player.into(),
            client: "Firefox on Linux".into(),
            state: if playing { "playing" } else { "paused" }.into(),
            track: json!({ "title": "Song", "file": "a.mp3", "duration": 100.0 }),
            position: 1.0,
            ip: "10.0.0.1".into(),
            queue: None,
            volume: None,
        });
    }

    #[test]
    fn a_group_is_made_from_two_players_and_the_leader_is_first() {
        let now_playing = Arc::new(NowPlaying::new());
        play(&now_playing, 1, "d:a", true);
        play(&now_playing, 1, "d:b", true);
        let sync = SyncGroups::new(now_playing);
        let group = sync.create(1, "d:a", &["d:b".to_string()]).expect("group");
        assert_eq!(group["leader"]["id"], json!("d:a"));
        assert_eq!(group["members"][0]["id"], json!("d:a"));
        assert_eq!(group["members"][1]["id"], json!("d:b"));
    }

    #[test]
    fn one_device_is_not_enough_for_a_group() {
        let now_playing = Arc::new(NowPlaying::new());
        play(&now_playing, 1, "d:a", true);
        let sync = SyncGroups::new(now_playing);
        let error = sync.create(1, "d:a", &[]).expect_err("too few");
        assert_eq!(error.status(), 400);
        let error = sync
            .create(1, "d:a", &["d:x".to_string()])
            .expect_err("unknown");
        assert_eq!(error.status(), 404);
    }

    #[test]
    fn a_gone_leader_hands_the_group_over() {
        let now_playing = Arc::new(NowPlaying::new());
        play(&now_playing, 1, "d:a", true);
        play(&now_playing, 1, "d:b", true);
        play(&now_playing, 1, "d:c", true);
        let sync = SyncGroups::new(Arc::clone(&now_playing));
        sync.create(1, "d:a", &["d:b".to_string(), "d:c".to_string()])
            .expect("group");
        // The leader stops reporting: the next member takes over.
        now_playing.report(Report {
            user_id: 1,
            username: "sam".into(),
            player: "d:a".into(),
            client: "Firefox on Linux".into(),
            state: "stopped".into(),
            track: json!({}),
            position: 0.0,
            ip: String::new(),
            queue: None,
            volume: None,
        });
        let outcome = sync.check(1);
        assert!(outcome.changed);
        assert!(outcome.handover.is_some());
        assert_eq!(outcome.handover.unwrap()["from"], json!("d:a"));
        assert_eq!(outcome.group.unwrap()["leader"]["id"], json!("d:b"));
    }

    #[test]
    fn a_two_member_group_ends_when_its_leader_goes() {
        let now_playing = Arc::new(NowPlaying::new());
        play(&now_playing, 1, "d:a", true);
        play(&now_playing, 1, "d:b", true);
        let sync = SyncGroups::new(Arc::clone(&now_playing));
        sync.create(1, "d:a", &["d:b".to_string()]).expect("group");
        now_playing.report(Report {
            user_id: 1,
            username: "sam".into(),
            player: "d:a".into(),
            client: "Firefox on Linux".into(),
            state: "stopped".into(),
            track: json!({}),
            position: 0.0,
            ip: String::new(),
            queue: None,
            volume: None,
        });
        // One member left: the group ends rather than hand over.
        let outcome = sync.check(1);
        assert!(outcome.changed);
        assert!(outcome.group.is_none());
    }

    #[test]
    fn leaving_below_two_members_ends_the_group() {
        let now_playing = Arc::new(NowPlaying::new());
        play(&now_playing, 1, "d:a", true);
        play(&now_playing, 1, "d:b", true);
        let sync = SyncGroups::new(now_playing);
        sync.create(1, "d:a", &["d:b".to_string()]).expect("group");
        let outcome = sync.leave(1, "d:b");
        assert!(outcome.changed);
        assert!(outcome.group.is_none());
        assert!(sync.get(1).is_none());
    }

    #[test]
    fn a_silent_leader_keeps_the_lead_until_a_member_asks() {
        let now_playing = Arc::new(NowPlaying::new());
        play(&now_playing, 1, "d:a", true);
        play(&now_playing, 1, "d:b", true);
        let sync = SyncGroups::new(now_playing);
        sync.create(1, "d:a", &["d:b".to_string()]).expect("group");
        // The follower may not take over while the leader is still relaying.
        let error = sync.lead(1, "d:b").expect_err("still there");
        assert_eq!(error.status(), 409);
        assert_eq!(sync.get(1).unwrap()["leader"]["id"], json!("d:a"));
    }

    #[test]
    fn a_touched_member_leads_at_once() {
        let now_playing = Arc::new(NowPlaying::new());
        play(&now_playing, 1, "d:a", true);
        play(&now_playing, 1, "d:b", true);
        let sync = SyncGroups::new(now_playing);
        sync.create(1, "d:a", &["d:b".to_string()]).expect("group");
        let outcome = sync.take(1, "d:b").expect("take");
        assert!(outcome.changed);
        assert_eq!(outcome.handover.unwrap()["reason"], json!("take"));
        let group = sync.get(1).unwrap();
        assert_eq!(group["leader"]["id"], json!("d:b"));
        assert_eq!(group["members"][0]["id"], json!("d:b"));
        assert_eq!(group["members"][1]["id"], json!("d:a"));
    }

    #[test]
    fn only_the_named_members_sound_and_the_leader_moves() {
        let now_playing = Arc::new(NowPlaying::new());
        play(&now_playing, 1, "d:a", true);
        play(&now_playing, 1, "d:b", true);
        let sync = SyncGroups::new(now_playing);
        sync.create(1, "d:a", &["d:b".to_string()]).expect("group");
        let outcome = sync.set_output(1, &json!(["d:b"])).expect("output");
        assert!(outcome.changed);
        let group = sync.get(1).unwrap();
        assert_eq!(group["leader"]["id"], json!("d:b"));
        let error = sync.set_output(1, &json!([])).expect_err("no output");
        assert_eq!(error.status(), 400);
    }

    #[test]
    fn a_present_device_that_plays_starts_a_group() {
        let now_playing = Arc::new(NowPlaying::new());
        play(&now_playing, 1, "dev:a", true);
        let sync = SyncGroups::new(Arc::clone(&now_playing));
        // Two present devices with auto_sync, one of them playing.
        sync.presence.announce(Announcement {
            user_id: 1,
            client_id: "a",
            device_id: "dev",
            auto_sync: true,
            browser: "",
            label: "",
            volume: None,
        });
        sync.presence.announce(Announcement {
            user_id: 1,
            client_id: "b",
            device_id: "other",
            auto_sync: true,
            browser: "",
            label: "",
            volume: None,
        });
        let outcome = sync.announce(1, "a", "dev", true, "", "", None).1;
        assert!(outcome.changed);
        assert!(outcome.group.is_some());
    }

    #[test]
    fn the_queue_is_kept_until_the_leader_clears_it() {
        let now_playing = Arc::new(NowPlaying::new());
        play(&now_playing, 1, "d:a", true);
        play(&now_playing, 1, "d:b", true);
        let sync = SyncGroups::new(now_playing);
        let group = sync.create(1, "d:a", &["d:b".to_string()]).expect("group");
        let id = group["id"].as_str().unwrap().to_string();
        sync.set_queue(1, &id, Some(json!({ "items": [{ "file": "a.mp3" }] })));
        assert!(sync.queue_age(1, &id).unwrap() < 1.0);
        sync.set_queue(1, &id, None);
        assert!(sync.queue_age(1, &id).unwrap().is_infinite());
        assert!(sync.queue_age(1, "other").is_none());
    }

    #[test]
    fn a_forgotten_leader_is_claimed_by_the_only_one_left() {
        let now_playing = Arc::new(NowPlaying::new());
        play(&now_playing, 1, "d:a", true);
        play(&now_playing, 1, "d:b", true);
        let sync = SyncGroups::new(Arc::clone(&now_playing));
        sync.create(1, "d:a", &["d:b".to_string()]).expect("group");
        // The leader is gone (it reported stopped); the follower may claim the
        // lead while the leader is still within its grace period.
        now_playing.report(Report {
            user_id: 1,
            username: "sam".into(),
            player: "d:a".into(),
            client: "Firefox on Linux".into(),
            state: "stopped".into(),
            track: json!({}),
            position: 0.0,
            ip: String::new(),
            queue: None,
            volume: None,
        });
        sync.note_stopped(1, "d:a");
        let outcome = sync.claim(1, "d:b").expect("claim");
        assert_eq!(outcome.handover.unwrap()["reason"], json!("claim"));
        assert_eq!(sync.get(1).unwrap()["leader"]["id"], json!("d:b"));
    }
}
