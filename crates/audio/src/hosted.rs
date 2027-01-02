//! Plugins of other makers in the render: an installed instrument plays the notes of its channel,
//! an installed effect works on its mixer track like any other. What loads them and talks to
//! their code is the host's ([`Loader`], set once with [`set_loader`]: the desktop app's plugin
//! host); this crate only plays what it is handed, so a build without a loader (the web, a test)
//! plays silence for an instrument and passes the sound through an effect.
//!
//! The loaded copies of a project's plugins are its [`Hosts`]: made off the audio thread
//! ([`Hosts::build`], which keeps the copies an earlier build already loaded) and handed to the
//! renderer with what they need staged ([`crate::Basis::stage_hosted`], [`crate::Renderer::install`]),
//! which only ever tries their locks: a copy that the interface holds (its editor saving its
//! state, say) sits out that block.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

static EDIT_SEQ: AtomicU64 = AtomicU64::new(1);

/// Monotonic sequence number shared by live MIDI edits and plugin-editor edits so a plugin that
/// buffers both can apply whichever happened last for each parameter.
pub fn next_edit_seq() -> u64 {
    EDIT_SEQ.fetch_add(1, Ordering::Relaxed)
}

use loopcraft_project::{Format, Hosted as Entry, Project};

/// A note for a hosted instrument, `at` frames into the block. A velocity of 0 ends the note.
/// Played live, it may instead be a touch on a held key or the wheel ([`Touch`]).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Note {
    pub at: u32,
    pub key: u8,
    pub vel: f32,
    /// Identifies one sounding note through its release, or -1 for a channel or key-wide touch.
    pub note_id: i32,
    pub touch: Touch,
}

/// What a [`Note`] is, and what its `vel` means.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Touch {
    /// The key goes down at `vel`, or comes up at 0.
    #[default]
    Key,
    /// How hard the held `key` is pressed, 0–1 (poly pressure).
    Pressure,
    /// How hard every held key is pressed, 0–1 (channel pressure); `key` is not used.
    ChannelPressure,
    /// The pitch wheel, -1 (down) to 1 (up); `key` is not used.
    Bend,
}

/// Where the song is as a block starts, for a hosted plugin that keeps time with it (a synced
/// delay or LFO, a ducker, an arpeggiator, a bar display): what VST3 calls the process context and
/// CLAP the transport.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Transport {
    /// Whether the song moves: playing, and past any count-in.
    pub playing: bool,
    /// Quarter notes a minute.
    pub tempo: f64,
    /// The time signature in force: `beats` beats of the note value `unit` (4, a quarter note).
    pub beats: u32,
    pub unit: u32,
    /// The playhead in quarter notes from the start of the song (of the pattern, one played on its own).
    pub quarters: f64,
    /// Where the bar the playhead is in starts, in quarter notes, and its number counted from 0.
    pub bar_start: f64,
    pub bar: u32,
    /// The playhead in seconds from the start, through every tempo change on the way.
    pub seconds: f64,
    /// The same in frames at the render's rate: whole frames, moved on by the frames played.
    pub samples: i64,
    /// The loop region playback goes round, playing or not; none when it plays on to the end.
    pub cycle: Option<Cycle>,
}

/// A loop region as a hosted plugin is told it: where it starts and ends in quarter notes from the
/// start of the song, and in seconds through every tempo change on the way.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Cycle {
    pub start: f64,
    pub end: f64,
    pub start_seconds: f64,
    pub end_seconds: f64,
}

impl Default for Transport {
    /// Standing still at the start, at 120 BPM in 4/4, with no loop.
    fn default() -> Self {
        Transport { playing: false, tempo: 120.0, beats: 4, unit: 4, quarters: 0.0, bar_start: 0.0, bar: 0, seconds: 0.0, samples: 0, cycle: None }
    }
}

/// One of a hosted plugin's parameters, as the plugin describes it.
#[derive(Clone, Debug, PartialEq)]
pub struct Param {
    /// The plugin's id for it, which stays the same across its versions (its place in the list may not).
    pub id: u32,
    pub name: String,
    /// Its range and default, in the plugin's own units.
    pub min: f64,
    pub max: f64,
    pub default: f64,
    /// The default as the 0..1 a [`Change`] carries: where the plugin's own 0..1 puts it, which
    /// need not lie as far along as `default` does from `min` to `max` (a VST3 plugin maps its
    /// 0..1 to its units as it likes).
    pub normal_default: f64,
    /// The steps it moves in from `min` to `max` (a switch has one); 0 when it takes every value between.
    pub steps: u32,
    /// The plugin lets the host automate it.
    pub automatable: bool,
}

/// A change of one of a hosted plugin's parameters, `at` frames into a block: `value` is 0..1
/// across the parameter's range.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Change {
    pub id: u32,
    pub at: u32,
    pub value: f32,
}

/// Why a loaded copy's state was not kept ([`Hosts::store_or_name`]): the project has the one it held.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unkept {
    /// It is more than a project keeps ([`loopcraft_project::hosted::MAX_STATE`]).
    TooLarge,
    /// The plugin failed to give it ([`Plugin::failed`]).
    Failed,
}

/// One loaded copy of an installed plugin, as the render plays it.
pub trait Plugin: Send {
    /// One block. An instrument plays `notes` into `l` and `r`, which come in as silence; an
    /// effect works on `l` and `r` in place and is handed no notes. `transport` is where the song
    /// is at the block's first frame.
    fn process(&mut self, notes: &[Note], transport: &Transport, l: &mut [f32], r: &mut [f32]);
    /// Every note it holds ends at once (the transport stopped).
    fn silence(&mut self) {}
    /// How many frames late what comes out is.
    fn latency(&self) -> usize {
        0
    }
    /// Its state as the plugin saves it, to be kept with the project; `None` when it would not give one.
    fn save(&mut self) -> Option<Vec<u8>> {
        None
    }
    /// Whether it last gave no state because that is more than a project keeps
    /// ([`loopcraft_project::hosted::MAX_STATE`]).
    fn too_large(&self) -> bool {
        false
    }
    /// Whether it last gave no state because the plugin's own state call failed (not because it
    /// has none to give).
    fn failed(&self) -> bool {
        false
    }
    /// What reads its state as [`Plugin::save`] does without holding the copy's lock: a plugin's
    /// own state call waits for the main thread, which takes the lock to save the project, so a
    /// worker that holds it waiting would hold that up. `None`: it is read with the lock held.
    fn saver(&self) -> Option<Saver> {
        None
    }
    /// What the host names this copy by, for the interface to show its editor; 0 for none.
    fn handle(&self) -> u64 {
        0
    }
    /// Its parameters, as it described them when it was set up; those it hides are left out.
    fn params(&self) -> Vec<Param> {
        Vec::new()
    }
    /// The parameter changes of the next [`Plugin::process`], in frame order; a change past the
    /// block's end lands on its last frame. Each is a jump to its value at its frame. Only the
    /// [`Param::automatable`] parameters of [`Plugin::params`] are changed. They are for that
    /// block only (an empty block drops them), and a later call takes the place of an earlier
    /// one's. On the audio thread: a copy has room made for 512 changes a block and leaves out
    /// what does not fit, and one that holds fewer points a parameter than it is handed keeps
    /// its last value.
    fn automate(&mut self, _changes: &[Change]) {}
    /// Like [`Plugin::automate`], with a [`next_edit_seq`] sequence number per entry (`0` for
    /// automation curves) so plugins that also queue editor edits keep the newer change per
    /// parameter.
    fn automate_ordered(&mut self, changes: &[Change], _seqs: &[u64]) {
        self.automate(changes);
    }
}

pub type Shared = Arc<Mutex<Box<dyn Plugin>>>;

/// What automation sends installed plugins in one block, kept together by plugin (its loaded
/// copy's uid), each plugin's changes in the order they were sent: a plugin takes its share
/// ([`Sent::of`]) with [`Plugin::automate`] just before the block's [`Plugin::process`], under the
/// same lock, so a plugin that does not process the block is not left holding it. Room is made
/// for it up front; past that, a change is left out, so it never allocates on the audio thread.
#[derive(Default)]
pub struct Sent {
    uids: Vec<u64>,
    changes: Vec<Change>,
}

impl Sent {
    /// Nothing sent to anyone.
    pub const NONE: Sent = Sent { uids: Vec::new(), changes: Vec::new() };

    /// Room for `n` changes.
    pub fn with_capacity(n: usize) -> Sent {
        Sent { uids: Vec::with_capacity(n), changes: Vec::with_capacity(n) }
    }

    pub fn clear(&mut self) {
        self.uids.clear();
        self.changes.clear();
    }

    /// Notes `change` for the plugin `uid`, after the ones it was sent before; `false`, and left
    /// out, when there is no room for it.
    pub fn push(&mut self, uid: u64, change: Change) -> bool {
        if self.uids.len() >= self.uids.capacity() || self.changes.len() >= self.changes.capacity() {
            return false;
        }
        let at = self.uids.partition_point(|of| *of <= uid);
        self.uids.insert(at, uid);
        self.changes.insert(at, change);
        true
    }

    /// The changes sent to the plugin `uid`, in the order they were sent.
    pub fn of(&self, uid: u64) -> &[Change] {
        let (from, to) = (self.uids.partition_point(|of| *of < uid), self.uids.partition_point(|of| *of <= uid));
        self.changes.get(from..to).unwrap_or(&[])
    }
}

/// Most live hosted-plugin parameter changes kept before the plugins take them (and most handed
/// to one plugin in a single block, matching the plugin host's buffer).
const MAX_EDITS: usize = 512;

/// One-shot live parameter changes (from MIDI controller links) waiting for each installed plugin's
/// next processed block, with a reusable buffer for merging them with [`Sent`]. Room is made up
/// front so the audio thread never allocates.
pub(crate) struct Edits {
    pending: Vec<(u64, Change, u64)>,
    batch: Vec<Change>,
    batch_seqs: Vec<u64>,
    revision: u64,
}

impl Default for Edits {
    fn default() -> Self {
        Self::new()
    }
}

impl Edits {
    pub(crate) fn new() -> Self {
        Edits { pending: Vec::with_capacity(MAX_EDITS), batch: Vec::with_capacity(MAX_EDITS), batch_seqs: Vec::with_capacity(MAX_EDITS), revision: 0 }
    }

    /// Notes the latest value (0–1) for parameter `id` of plugin `uid`; replaces an earlier
    /// undelivered change for the same parameter so sweeps never lose their final position.
    /// Returns `false` if `value` is not finite or the pending queue is full for a new parameter.
    pub(crate) fn set(&mut self, uid: u64, id: u32, value: f32) -> bool {
        if !value.is_finite() {
            return false;
        }
        let change = Change { id, at: 0, value: value.clamp(0.0, 1.0) };
        let seq = next_edit_seq();
        if let Some((_, existing, existing_seq)) = self.pending.iter_mut().find(|(u, c, _)| *u == uid && c.id == id) {
            *existing = change;
            *existing_seq = seq;
            self.revision = self.revision.wrapping_add(1);
            true
        } else if self.pending.len() < self.pending.capacity() {
            self.pending.push((uid, change, seq));
            self.revision = self.revision.wrapping_add(1);
            true
        } else {
            false
        }
    }

    /// Whether `(uid, id)` can be accepted without overflowing `pending` once `extra`
    /// `(uid, id, value)` entries (such as a running script's outbox) are counted.
    pub(crate) fn can_set_with(&self, uid: u64, id: u32, extra: &[(u64, u32, f32)]) -> bool {
        if self.pending.iter().any(|(u, c, _)| *u == uid && c.id == id) || extra.iter().any(|&(u, param, _)| u == uid && param == id) {
            return true;
        }
        let mut distinct = self.pending.len();
        for (i, &(u, param, _)) in extra.iter().enumerate() {
            let in_pending = self.pending.iter().any(|(pu, pc, _)| *pu == u && pc.id == param);
            let seen_before = extra.iter().take(i).any(|&(eu, eparam, _)| eu == u && eparam == param);
            if !in_pending && !seen_before {
                distinct += 1;
            }
        }
        distinct < self.pending.capacity()
    }

    pub(crate) fn revision(&self) -> u64 {
        self.revision
    }

    /// Returns the changes and matching sequence numbers for `uid` in this block: `sent` alone
    /// (with empty sequences) when no live edit waits for `uid`, otherwise `sent` (`seq = 0`)
    /// followed by the pending live edits (which are cleared as they are taken).
    pub(crate) fn take_for<'a>(&'a mut self, uid: u64, sent: &'a [Change]) -> (&'a [Change], &'a [u64]) {
        if !self.pending.iter().any(|(u, _, _)| *u == uid) {
            return (sent, &[]);
        }
        self.batch.clear();
        self.batch_seqs.clear();
        let cap = self.batch.capacity();
        for change in sent.iter().take(cap).copied() {
            self.batch.push(change);
            self.batch_seqs.push(0);
        }
        let before = self.pending.len();
        let mut i = 0;
        while i < self.pending.len() {
            let Some(&(u, change, seq)) = self.pending.get(i) else { break };
            if u != uid {
                i += 1;
                continue;
            }
            if self.batch.len() < cap {
                self.batch.push(change);
                self.batch_seqs.push(seq);
                self.pending.remove(i);
            } else if let Some(at) = self.batch.iter().rposition(|c| c.id == change.id) {
                if let (Some(slot), Some(slot_seq)) = (self.batch.get_mut(at), self.batch_seqs.get_mut(at)) {
                    *slot = change;
                    *slot_seq = seq;
                }
                self.pending.remove(i);
            } else if let Some(evict) = self.batch_seqs.iter().rposition(|&s| s == 0) {
                self.batch.remove(evict);
                self.batch_seqs.remove(evict);
                self.batch.push(change);
                self.batch_seqs.push(seq);
                self.pending.remove(i);
            } else {
                // Every slot holds a live edit already; keep this one pending for the next block.
                i += 1;
            }
        }
        if self.pending.len() != before {
            self.revision = self.revision.wrapping_add(1);
        }
        (&self.batch, &self.batch_seqs)
    }

    pub(crate) fn has_pending(&self) -> bool {
        !self.pending.is_empty()
    }

    pub(crate) fn has_pending_for(&self, uid: u64) -> bool {
        self.pending.iter().any(|(u, _, _)| *u == uid)
    }

    pub(crate) fn pending_uids(&self) -> Vec<u64> {
        let mut uids = Vec::new();
        for (uid, _, _) in &self.pending {
            if !uids.contains(uid) {
                uids.push(*uid);
            }
        }
        uids
    }

    pub(crate) fn pending_snapshot(&self) -> Vec<(u64, u32, f32, u64)> {
        self.pending.iter().map(|&(uid, c, seq)| (uid, c.id, c.value, seq)).collect()
    }

    pub(crate) fn restore(&mut self, uid: u64, id: u32, value: f32, seq: u64) {
        if !value.is_finite() {
            return;
        }
        if !self.pending.iter().any(|(u, c, _)| *u == uid && c.id == id) && self.pending.len() < self.pending.capacity() {
            self.pending.push((uid, Change { id, at: 0, value: value.clamp(0.0, 1.0) }, seq));
            self.revision = self.revision.wrapping_add(1);
        }
    }

    /// Drops edits for plugins that are no longer in `project` or whose loaded copy in `hosts`
    /// belongs to another plugin under the same uid.
    pub(crate) fn retain_active(&mut self, project: &Project, hosts: &Hosts) {
        let before = self.pending.len();
        self.pending.retain(|(uid, _, _)| {
            let entry = project
                .channels
                .iter()
                .filter_map(|ch| ch.plugin.hosted.as_deref())
                .chain(project.mixer.iter().flat_map(|ins| &ins.effects).filter_map(|slot| slot.plugin.hosted.as_deref()))
                .find(|h| h.uid == *uid);
            entry.is_some_and(|h| hosts.get(*uid).is_none() || hosts.plays(h))
        });
        if self.pending.len() != before {
            self.revision = self.revision.wrapping_add(1);
        }
    }

    pub(crate) fn held(&self) -> usize {
        self.pending.capacity() + self.batch.capacity() + self.batch_seqs.capacity()
    }
}

/// Automation changes and optional live MIDI edits for one block of [`crate::fx::FxChain`].
pub(crate) struct BlockChanges<'a> {
    sent: &'a Sent,
    edits: Option<&'a mut Edits>,
}

impl<'a> BlockChanges<'a> {
    pub(crate) fn sent(sent: &'a Sent) -> Self {
        Self { sent, edits: None }
    }

    pub(crate) fn with_edits(sent: &'a Sent, edits: &'a mut Edits) -> Self {
        Self { sent, edits: Some(edits) }
    }

    pub(crate) fn has_pending(&self, uid: u64) -> bool {
        self.edits.as_deref().is_some_and(|edits| edits.has_pending_for(uid))
    }

    pub(crate) fn take_for(&mut self, uid: u64) -> (&[Change], &[u64]) {
        let sent = self.sent.of(uid);
        match self.edits.as_deref_mut() {
            Some(edits) => edits.take_for(uid, sent),
            None => (sent, &[]),
        }
    }
}

/// Reads a copy's state off its lock ([`Plugin::saver`]).
pub type Saver = Box<dyn FnOnce() -> Option<Vec<u8>> + Send>;

/// What loads installed plugins: the host's.
pub trait Loader: Send + Sync {
    /// A copy of `entry`, running at `sample_rate` in blocks of at most `max_block` frames, its
    /// state set to `state` (its defaults for none).
    fn load(&self, entry: &Entry, state: &[u8], sample_rate: f32, max_block: usize) -> Result<Box<dyn Plugin>, String>;
    /// The file whose code [`Loader::load`] runs for `entry`: of a bundle (a folder), one inside it.
    fn file(&self, entry: &Entry) -> PathBuf {
        PathBuf::from(&entry.path)
    }
}

static LOADER: OnceLock<Box<dyn Loader>> = OnceLock::new();

/// The copies the real-time render plays, as it last took them over ([`set_live`]): a fresh copy
/// (an offline render's) starts in the state its live copy has now, not in the one the project
/// kept when it was last saved.
static LIVE: Mutex<Option<Arc<Hosts>>> = Mutex::new(None);

/// Names the copies the real-time render plays (`LIVE`), as it takes them over
/// ([`crate::Renderer::install`]): copies loaded and never played (for a device open that was
/// called off, say) are never named. Answers with those named before, for the caller to drop
/// after it has let go of the renderer.
pub fn set_live(hosts: &Arc<Hosts>) -> Option<Arc<Hosts>> {
    LIVE.lock().unwrap_or_else(PoisonError::into_inner).replace(hosts.clone())
}

/// Sets what loads installed plugins, once for the process; `false` when one was set before.
pub fn set_loader(loader: Box<dyn Loader>) -> bool {
    LOADER.set(loader).is_ok()
}

/// The file whose code is loaded for `entry` ([`Loader::file`]).
pub fn file_of(entry: &Entry) -> PathBuf {
    LOADER.get().map_or_else(|| PathBuf::from(&entry.path), |loader| loader.file(entry))
}

/// The longest block the render asks of a plugin: the real-time callback's blocks are cut to it.
pub const MAX_BLOCK: usize = 4096;

/// The parts a block of `frames` is handed to a plugin in, each as its first and past-last frame
/// and where the song is at its start: `transports` notes that, each where its part starts (in
/// order; a part ends where the next starts, [`MAX_BLOCK`] frames on at most). Before the first
/// one noted, or none noted at all, the song stands `still`.
pub fn parts<'a>(transports: &'a [(usize, Transport)], frames: usize, still: &'a Transport) -> impl Iterator<Item = (usize, usize, &'a Transport)> {
    let (mut start, mut next) = (0, 0);
    std::iter::from_fn(move || {
        if start >= frames {
            return None;
        }
        while transports.get(next).is_some_and(|(at, _)| *at <= start) {
            next += 1;
        }
        let transport = next.checked_sub(1).and_then(|last| transports.get(last)).map_or(still, |(_, t)| t);
        let end = transports.get(next).map_or(frames, |(at, _)| *at).min(start.saturating_add(MAX_BLOCK)).min(frames);
        let part = (start, end, transport);
        start = end;
        Some(part)
    })
}
/// The longest delay a plugin is believed to report, in frames (two seconds at 96 kHz): past it a
/// report is taken for a bug and capped.
const MAX_DELAY: usize = 192_000;

/// Which plugin a loaded copy is a copy of: one of another file or id is loaded again.
#[derive(Clone, PartialEq, Eq)]
struct Identity {
    format: Format,
    path: String,
    id: String,
}

impl Identity {
    fn of(entry: &Entry) -> Self {
        Identity { format: entry.format, path: entry.path.clone(), id: entry.id.clone() }
    }

    /// It is `entry`'s plugin; asked without making one (on the audio thread too).
    fn is(&self, entry: &Entry) -> bool {
        self.format == entry.format && self.path == entry.path && self.id == entry.id
    }
}

/// Where a project plays an installed plugin, by places in the project: the instrument of a
/// channel, or an effect slot of a mixer track. Two copies of one plugin are two places.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Place {
    Channel(usize),
    Effect { insert: usize, slot: usize },
}

/// The loaded copies of a project's hosted plugins, by [`Entry::uid`], and why those that did not
/// load did not.
#[derive(Clone, Default)]
pub struct Hosts {
    live: HashMap<u64, (Identity, Shared)>,
    failed: HashMap<u64, (Identity, String)>,
    rate: f32,
    /// The frames each loaded copy delays what passes through it, as it said when it was loaded.
    delays: Vec<(u64, usize)>,
    /// The parameters each loaded copy said it has when it was loaded ([`Plugin::params`]), read
    /// without its lock.
    params: HashMap<u64, Arc<[Param]>>,
}

impl Hosts {
    /// The copies `project` plays at `rate`: those of `old` that are copies of the same plugins at
    /// the same rate are kept as they are; the rest are loaded, in the state they had in `old` (a
    /// new rate) or else in the state the project keeps. Never call it from the audio callback.
    pub fn build(project: &Project, rate: f32, old: &Hosts) -> Hosts {
        let mut hosts = Hosts { rate, ..Hosts::default() };
        for (plugin, entry) in project.plugins().filter_map(|plugin| Some((plugin, plugin.hosted.as_deref()?))) {
            let identity = Identity::of(entry);
            if plugin.kept_out.contains(&entry.path) {
                hosts.failed.insert(entry.uid, (identity, loopcraft_project::LEFT_OUT.to_string()));
                continue;
            }
            let kept = old.live.get(&entry.uid).filter(|(was, _)| *was == identity);
            if let Some((_, shared)) = kept.filter(|_| old.rate == rate) {
                hosts.live.insert(entry.uid, (identity, shared.clone()));
                hosts.delays.push((entry.uid, old.delay(entry.uid)));
                if let Some(params) = old.params.get(&entry.uid) {
                    hosts.params.insert(entry.uid, params.clone());
                }
                continue;
            }
            // One that would not load is not tried again until it names another plugin.
            if let Some(failed) = old.failed.get(&entry.uid).filter(|(was, _)| *was == identity) {
                hosts.failed.insert(entry.uid, failed.clone());
                continue;
            }
            let live = || {
                LIVE.lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .as_ref()
                    .and_then(|live| live.live.get(&entry.uid).filter(|(was, _)| *was == identity).map(|(_, shared)| shared.clone()))
            };
            let state = kept.map(|(_, shared)| shared.clone()).or_else(live).and_then(|shared| state_of(&shared)).unwrap_or_else(|| entry.state_bytes());
            let loaded = LOADER.get().ok_or_else(|| "this build of LoopCraft does not load installed plugins".to_string());
            match loaded.and_then(|loader| loader.load(entry, &state, rate, MAX_BLOCK)) {
                Ok(plugin) => {
                    hosts.delays.push((entry.uid, plugin.latency().min(MAX_DELAY)));
                    hosts.params.insert(entry.uid, plugin.params().into());
                    hosts.live.insert(entry.uid, (identity, Arc::new(Mutex::new(plugin)))).map(drop)
                }
                Err(reason) => hosts.failed.insert(entry.uid, (identity, reason)).map(drop),
            };
        }
        hosts
    }

    /// Whether these are the copies `project` plays at `rate`: one for each of its hosted plugins
    /// (or the reason it did not load), and none for a plugin it no longer has.
    pub fn fits(&self, project: &Project, rate: f32) -> bool {
        let tried = |entry: &Entry| {
            let identity = Identity::of(entry);
            self.live.get(&entry.uid).map(|(was, _)| was).or_else(|| self.failed.get(&entry.uid).map(|(was, _)| was)) == Some(&identity)
        };
        self.rate == rate && project.hosted().all(tried) && project.hosted().count() == self.live.len() + self.failed.len()
    }

    /// The sample rate the copies were loaded at.
    pub fn rate(&self) -> f32 {
        self.rate
    }

    /// The frames the copy of the hosted plugin `uid` delays what passes through it, as it said
    /// when it was loaded (0 for none): what delay compensation makes up for on the paths beside
    /// it (`crate::pdc`, which plans with the copies it plans for, and never holds a copy's lock).
    pub fn delay(&self, uid: u64) -> usize {
        self.delays.iter().find(|(u, _)| *u == uid).map_or(0, |(_, frames)| *frames)
    }

    /// The parameters of the loaded copy of the hosted plugin `uid`, as it said when it was
    /// loaded: none for one that is not loaded.
    pub fn params(&self, uid: u64) -> &[Param] {
        self.params.get(&uid).map_or(&[][..], |params| &params[..])
    }

    /// The parameters of the loaded copy that plays `entry`, as it said when it was loaded: `None`
    /// when no copy of that very plugin is loaded (not yet, or it would not load).
    pub fn params_of(&self, entry: &Entry) -> Option<&[Param]> {
        self.plays(entry).then(|| self.params(entry.uid))
    }

    /// A copy of that very plugin is loaded under `entry`'s uid: not one of another plugin the
    /// project named by it before, which plays on until the copies of the project as it is now
    /// are loaded. Asked without allocating, on the audio thread too.
    pub fn plays(&self, entry: &Entry) -> bool {
        self.live.get(&entry.uid).is_some_and(|(was, _)| was.is(entry))
    }

    /// The loaded copy of the hosted plugin `uid`.
    pub fn get(&self, uid: u64) -> Option<&Shared> {
        self.live.get(&uid).map(|(_, shared)| shared)
    }

    /// Why the hosted plugin `uid` is not loaded, when it was tried and is not.
    pub fn failure(&self, uid: u64) -> Option<&str> {
        self.failed.get(&uid).map(|(_, reason)| reason.as_str())
    }

    /// Writes each loaded copy's state into the entry of `project` it plays, for the project to
    /// keep (before it is saved, or rendered offline by fresh copies). Answers how many changed. A
    /// copy of another plugin the entry's uid named before (still playing until the new one loads)
    /// leaves the entry as it is.
    pub fn store(&self, project: &mut Project) -> usize {
        self.store_or_name(project).0
    }

    /// [`Hosts::store`], which also answers the uids of the copies whose state it could not keep,
    /// and why ([`Unkept`]): their entries stay as they are.
    pub fn store_or_name(&self, project: &mut Project) -> (usize, Vec<(u64, Unkept)>) {
        let (mut changed, mut too_large) = (0, Vec::new());
        for entry in project.hosted_mut() {
            match self.keep(entry) {
                Ok(kept) => changed += usize::from(kept),
                Err(why) => too_large.push((entry.uid, why)),
            }
        }
        (changed, too_large)
    }

    /// Writes the state of the loaded copy that plays `entry` into it; whether that changed it. Or
    /// why it could not ([`Unkept`]): the entry keeps the one it held.
    pub fn keep(&self, entry: &mut Entry) -> Result<bool, Unkept> {
        let Some((_, shared)) = self.live.get(&entry.uid).filter(|(was, _)| was.is(entry)) else { return Ok(false) };
        let mut plugin = lock(shared);
        let Some(state) = plugin.save() else {
            return if plugin.too_large() {
                Err(Unkept::TooLarge)
            } else if plugin.failed() {
                Err(Unkept::Failed)
            } else {
                Ok(false)
            };
        };
        drop(plugin);
        let before = std::mem::take(&mut entry.state);
        if entry.set_state(&state) {
            return Ok(entry.state != before);
        }
        entry.state = before;
        Err(Unkept::TooLarge)
    }
}

fn lock(shared: &Shared) -> std::sync::MutexGuard<'_, Box<dyn Plugin>> {
    shared.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The state of `shared` as it saves it, read off its lock where it can be ([`Plugin::saver`]).
fn state_of(shared: &Shared) -> Option<Vec<u8>> {
    let saver = lock(shared).saver();
    match saver {
        Some(read) => read(),
        None => lock(shared).save(),
    }
}
