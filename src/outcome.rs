//! The outcome of an accepted action (docs/adr/0029-incident-end-report.md, point 2): whether the
//! typed change that a `rollout-undo`, a `raise-memory-limit` or a `set-image-pull-policy` makes
//! was seen on the Pods of the Incident's owner within a window after kausa accepted its record.
//!
//! Pure: the caller hands each tick the Pods kausa holds, with their resolved top-level owner, and
//! what the owner cache holds of each ReplicaSet, and runs the reads this module lists. Nothing
//! here sends a request, and nothing reads a field of the Remediation but its action.
//!
//! - **Baseline `B`**, at `t_a`: for `rollout-undo`, the revisions of the controller ReplicaSets of
//!   the non-terminal Pods, from reads ended after the acceptance, at most 4 ReplicaSets; for
//!   `raise-memory-limit`, the keyed hash of the memory limit of the fact's container, equal in
//!   every non-terminal Pod that has it; for `set-image-pull-policy`, that container's policy
//!   `Never` in every such Pod. No single baseline is `not-checkable`, decided at once.
//! - **Condition `C`**, at each tick of the window `[t_a, t_a + W]`: at least one qualifying Pod,
//!   and every one shows the change. The first tick where it holds ends the check `observed`.
//! - **The end of the window:** `no-pods` with no non-terminal Pod held; otherwise `not-observed`,
//!   which for `rollout-undo` also needs `C` decided at a tick of the window's last 600 seconds,
//!   and `not-checkable` without one. A Pods watch dropped on a `403` after `t_a` is `source-lost`.

use std::collections::{BTreeSet, HashMap};
use std::hash::{BuildHasher, RandomState};
use std::ops::RangeInclusive;
use std::time::{Duration, Instant};

use crate::detect::Detection;
use crate::owner::{is_dns_label, is_dns_subdomain};
use crate::record::{ContainerRecord, OwnerRef, PodRecord, Uid};
use crate::remediation::Action;

/// The minutes `W` may take, `incidents.outcomeWindowMinutes`.
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "the window's flag comes with 0029's flags")
)]
pub(crate) const WINDOW_MINUTES: RangeInclusive<u64> = 20..=360;
/// `W` by default, in minutes.
pub(crate) const DEFAULT_WINDOW_MINUTES: u64 = 60;
/// `W` by default.
pub(crate) const DEFAULT_WINDOW: Duration = Duration::from_secs(DEFAULT_WINDOW_MINUTES * 60);
/// A `rollout-undo` check whose forced reads have not all ended this long after its acceptance is
/// `not-checkable`.
pub(crate) const BASELINE_DEADLINE: Duration = Duration::from_secs(900);
/// At the window's end, `not-observed` of a `rollout-undo` needs `C` decided at a tick of this last
/// part of it: the age an owner cache entry may have anyway.
pub(crate) const DECIDED_WITHIN: Duration = Duration::from_secs(600);
/// The most ReplicaSets, and so revisions, a `rollout-undo` baseline holds.
pub(crate) const MAX_REPLICASETS: usize = 4;
/// The most ReplicaSet names a tick lists for the read slot, the one in flight included.
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "the read slot is not yet in the run loop")
)]
pub(crate) const MAX_NAMES: usize = 16;

/// The window `W` of `minutes`, if `minutes` is within `WINDOW_MINUTES`.
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "the window's flag comes with 0029's flags")
)]
pub(crate) fn window(minutes: u64) -> Option<Duration> {
    WINDOW_MINUTES
        .contains(&minutes)
        .then(|| Duration::from_secs(minutes * 60))
}

/// An action that changes a workload, for the detection it is allowed on: the rows of point 2's
/// table. Every other pair has no outcome.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Acting {
    RolloutUndo,
    RaiseMemoryLimit,
    SetImagePullPolicy,
}

impl Acting {
    /// The row of `action` on an Incident of `detection`, if it has one.
    pub(crate) fn of(action: Action, detection: Detection) -> Option<Acting> {
        use Detection::*;
        match (action, detection) {
            (
                Action::RolloutUndo,
                CrashLoop | ImagePull | OutOfMemory | ContainerCreate | Unschedulable
                | RolloutStalled,
            ) => Some(Acting::RolloutUndo),
            (Action::RaiseMemoryLimit, OutOfMemory) => Some(Acting::RaiseMemoryLimit),
            (Action::SetImagePullPolicy, ImagePull) => Some(Acting::SetImagePullPolicy),
            _ => None,
        }
    }

    #[cfg(test)]
    pub(crate) const ALL: [Acting; 3] = [
        Acting::RolloutUndo,
        Acting::RaiseMemoryLimit,
        Acting::SetImagePullPolicy,
    ];

    /// kurita's action id.
    pub(crate) fn action(self) -> Action {
        match self {
            Acting::RolloutUndo => Action::RolloutUndo,
            Acting::RaiseMemoryLimit => Action::RaiseMemoryLimit,
            Acting::SetImagePullPolicy => Action::SetImagePullPolicy,
        }
    }

    /// `outcome.condition`: the change `C` looks for, fixed by the action.
    pub(crate) fn condition(self) -> &'static str {
        match self {
            Acting::RolloutUndo => "revision-changed",
            Acting::RaiseMemoryLimit => "memory-limit-changed",
            Acting::SetImagePullPolicy => "pull-policy-not-never",
        }
    }
}

/// The results, a closed vocabulary that only kausa writes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Verdict {
    Observed,
    NotObserved,
    NoPods,
    NotCheckable,
    SourceLost,
}

impl Verdict {
    pub(crate) const ALL: [Verdict; 5] = [
        Verdict::Observed,
        Verdict::NotObserved,
        Verdict::NoPods,
        Verdict::NotCheckable,
        Verdict::SourceLost,
    ];

    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Verdict::Observed => "observed",
            Verdict::NotObserved => "not-observed",
            Verdict::NoPods => "no-pods",
            Verdict::NotCheckable => "not-checkable",
            Verdict::SourceLost => "source-lost",
        }
    }
}

/// A keyed SipHash with a random key per process: of container names and memory limits, so that
/// the table and a check keep neither.
#[derive(Debug, Default)]
pub(crate) struct Keyed(RandomState);

impl Keyed {
    pub(crate) fn hash(&self, text: &str) -> u64 {
        self.0.hash_one(text)
    }
}

/// What the owner cache holds of one ReplicaSet: when its entry was filled, whether it is fresh
/// (an answer younger than the cache's time to live, a failure younger than its own), and what
/// the `get` said: `Err` for a failure, `Ok(None)` for an answer whose UID or revision did not
/// parse.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Read {
    pub(crate) filled_at: Instant,
    pub(crate) fresh: bool,
    pub(crate) answer: Result<Option<(Uid, u64)>, ()>,
}

/// The owner cache's entries of ReplicaSets, by namespace and name.
pub(crate) trait Reads {
    fn read(&self, namespace: &str, name: &str) -> Option<Read>;
}

/// One Pod kausa holds, with its resolved top-level owner.
pub(crate) type Held<'a> = (&'a PodRecord, &'a OwnerRef);

/// The Pods kausa holds, grouped by the UID of their resolved top-level owner, built once a tick
/// with one map lookup per Pod: each check then looks only at its owner's Pods.
#[derive(Default)]
pub(crate) struct ByOwner<'a>(HashMap<&'a str, Vec<Held<'a>>>);

impl<'a> ByOwner<'a> {
    pub(crate) fn new(pods: impl IntoIterator<Item = Held<'a>>) -> Self {
        let mut by: HashMap<&'a str, Vec<Held<'a>>> = HashMap::new();
        for (pod, top) in pods {
            by.entry(top.uid.as_str()).or_default().push((pod, top));
        }
        ByOwner(by)
    }

    /// The Pods whose top-level owner is `owner`'s: none for an owner with no UID.
    pub(crate) fn of(&self, owner: Owner<'_>) -> &[Held<'a>] {
        owner
            .uid
            .and_then(|uid| self.0.get(uid))
            .map_or(&[], Vec::as_slice)
    }
}

/// What kausa holds at a tick: its Pods, the owner cache's reads, and the process's keyed hash.
pub(crate) struct Seen<'a, R> {
    pub(crate) pods: &'a [Held<'a>],
    pub(crate) reads: &'a R,
    pub(crate) keyed: &'a Keyed,
}

/// The Pods of the owner: those in the Incident's `namespace` whose resolved top-level owner has
/// the UID `owner`, and of them the non-terminal ones, whose phase is neither `Failed` nor
/// `Succeeded`.
fn live<'a, 'p, 's>(
    pods: &'p [Held<'a>],
    namespace: &'s str,
    owner: &'s str,
) -> impl Iterator<Item = &'a PodRecord> + use<'a, 'p, 's> {
    pods.iter()
        .filter(move |(pod, top)| pod.namespace == namespace && top.uid == owner)
        .map(|(pod, _)| *pod)
        .filter(|pod| !matches!(pod.phase.as_deref(), Some("Failed" | "Succeeded")))
}

/// The controller ReplicaSet of `pod`, if its controller reference is one.
fn replicaset(pod: &PodRecord) -> Option<&OwnerRef> {
    pod.controller
        .as_ref()
        .filter(|c| c.api_version == "apps/v1" && c.kind == "ReplicaSet")
}

/// Whether the owner lookup refuses to read the ReplicaSet `name` in `namespace`: such a read
/// fails, with no request.
fn refused(namespace: &str, name: &str) -> bool {
    !is_dns_label(namespace) || !is_dns_subdomain(name)
}

/// The revision of `replicaset` that the cache knows: its entry fresh, answered with a
/// whole-number revision and the UID of the Pod's reference.
fn known(reads: &impl Reads, namespace: &str, replicaset: &OwnerRef) -> Option<u64> {
    let read = reads.read(namespace, &replicaset.name)?;
    match read.answer {
        Ok(Some((uid, revision))) if read.fresh && Uid::parse(&replicaset.uid) == Some(uid) => {
            Some(revision)
        }
        _ => None,
    }
}

/// `B`, as the Costs of 0029 size it: four places and a length, or a hash, or nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Baseline {
    /// The revisions of a `rollout-undo`, taken into their places as each forced read is found
    /// done; complete once `TAKEN` is set.
    Revisions {
        len: u8,
        places: [u64; MAX_REPLICASETS],
    },
    /// The keyed hash of the memory limit of a `raise-memory-limit`.
    Limit(u64),
    /// The policy `Never` of a `set-image-pull-policy`.
    Never,
}

/// `t_a` was taken: the baseline is complete and the window runs.
const TAKEN: u8 = 1;
/// `C` was decided at a tick of the window's last `DECIDED_WITHIN`.
const DECIDED_LATE: u8 = 1 << 1;

/// A pending outcome check: at most one per Incident, boxed beside 0028's table.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Check {
    /// The acceptance until `t_a` is taken, then `t_a`.
    t_a: Instant,
    baseline: Baseline,
    acting: Acting,
    flags: u8,
}

/// Where a check's Incident is, and what its fact statement named.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Owner<'a> {
    pub(crate) namespace: &'a str,
    /// The UID of the Incident's object, `None` when it has none.
    pub(crate) uid: Option<&'a str>,
    /// The keyed hash of the fact statement's container, when it names one.
    pub(crate) container: Option<u64>,
}

/// The ReplicaSets a `rollout-undo` check reads: those named by the controller reference of a
/// non-terminal Pod of the owner, each once, in the order of their names.
fn names<'a>(pods: &[Held<'a>], namespace: &str, owner: &str) -> BTreeSet<&'a OwnerRef> {
    live(pods, namespace, owner)
        .filter_map(replicaset)
        .collect()
}

impl Check {
    /// The check of `acting`, accepted at `now` for the Incident of `owner`, or its result at once:
    /// `not-checkable` when there is no single baseline. A `rollout-undo` check awaits its forced
    /// reads, which `Check::tick` takes.
    pub(crate) fn accept(
        acting: Acting,
        owner: Owner<'_>,
        pods: &[Held<'_>],
        keyed: &Keyed,
        now: Instant,
    ) -> Result<Check, Verdict> {
        let uid = owner.uid.ok_or(Verdict::NotCheckable)?;
        let check = |baseline, flags| Check {
            t_a: now,
            baseline,
            acting,
            flags,
        };
        match acting {
            Acting::RolloutUndo => {
                let names = names(pods, owner.namespace, uid);
                if names.is_empty() || names.len() > MAX_REPLICASETS {
                    return Err(Verdict::NotCheckable);
                }
                Ok(check(
                    Baseline::Revisions {
                        len: 0,
                        places: [0; MAX_REPLICASETS],
                    },
                    0,
                ))
            }
            Acting::RaiseMemoryLimit => {
                let found = with_container(pods, owner, uid, keyed)?;
                let mut limits = found
                    .iter()
                    .map(|c| c.memory_limit.as_deref().map(|l| keyed.hash(l)));
                let first = limits.next().flatten().ok_or(Verdict::NotCheckable)?;
                if limits.all(|l| l == Some(first)) {
                    Ok(check(Baseline::Limit(first), TAKEN))
                } else {
                    Err(Verdict::NotCheckable)
                }
            }
            Acting::SetImagePullPolicy => {
                let found = with_container(pods, owner, uid, keyed)?;
                if found.iter().all(|c| c.image_pull_policy == Some("Never")) {
                    Ok(check(Baseline::Never, TAKEN))
                } else {
                    Err(Verdict::NotCheckable)
                }
            }
        }
    }

    /// What the read slot must read for the check in table slot `slot`: for a `rollout-undo`
    /// awaiting its baseline, each of its names whose entry was not filled after its acceptance;
    /// for another, each whose entry is not fresh. `None` when it needs no read, and for the other
    /// actions, which read nothing.
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "the read slot is not yet in the run loop")
    )]
    pub(crate) fn need<'a>(
        &self,
        slot: usize,
        owner: Owner<'a>,
        pods: &[Held<'a>],
        reads: &impl Reads,
    ) -> Option<Need<'a>> {
        if self.acting != Acting::RolloutUndo {
            return None;
        }
        let uid = owner.uid?;
        let awaiting = self.awaits_baseline();
        let names: Vec<&'a str> = names(pods, owner.namespace, uid)
            .into_iter()
            .map(|replicaset| replicaset.name.as_str())
            .filter(|name| match reads.read(owner.namespace, name) {
                None => true,
                Some(read) if awaiting => read.filled_at <= self.t_a,
                Some(read) => !read.fresh,
            })
            .collect();
        (!names.is_empty()).then_some(Need {
            slot,
            namespace: owner.namespace,
            awaiting,
            names,
        })
    }

    /// `t_a`, once taken.
    #[cfg(test)]
    pub(crate) fn t_a(&self) -> Option<Instant> {
        (self.flags & TAKEN != 0).then_some(self.t_a)
    }

    /// Whether the check awaits its baseline: a `rollout-undo` whose forced reads have not all
    /// ended.
    pub(crate) fn awaits_baseline(&self) -> bool {
        self.flags & TAKEN == 0
    }

    /// The check at the tick `now`, with the window `window`, what kausa holds, and `dropped`,
    /// when the Pods watch of the Incident's namespace last dropped its records on a `403`: its
    /// result, once there is one.
    pub(crate) fn tick(
        &mut self,
        owner: Owner<'_>,
        seen: &Seen<'_, impl Reads>,
        dropped: Option<Instant>,
        window: Duration,
        now: Instant,
    ) -> Option<Verdict> {
        let Seen { pods, reads, keyed } = *seen;
        let Some(uid) = owner.uid else {
            return Some(Verdict::NotCheckable);
        };
        if self.awaits_baseline() {
            return self.take_baseline(owner.namespace, uid, pods, reads, now);
        }
        if dropped.is_some_and(|at| at > self.t_a) {
            return Some(Verdict::SourceLost);
        }
        let end = self.t_a + window;
        if now <= end {
            match self.condition(owner, uid, pods, reads, keyed) {
                Some(true) => return Some(Verdict::Observed),
                Some(false) if now + DECIDED_WITHIN >= end => self.flags |= DECIDED_LATE,
                _ => {}
            }
        }
        if now < end {
            return None;
        }
        Some(if live(pods, owner.namespace, uid).next().is_none() {
            Verdict::NoPods
        } else if self.acting == Acting::RolloutUndo && self.flags & DECIDED_LATE == 0 {
            Verdict::NotCheckable
        } else {
            Verdict::NotObserved
        })
    }

    /// The forced reads of a `rollout-undo` at `now`: each name's revision is taken into `B` at the
    /// first tick that finds its entry filled after the acceptance, and `t_a` is the tick that
    /// finds the last of them.
    fn take_baseline(
        &mut self,
        namespace: &str,
        owner: &str,
        pods: &[Held<'_>],
        reads: &impl Reads,
        now: Instant,
    ) -> Option<Verdict> {
        let accepted = self.t_a;
        if now.saturating_duration_since(accepted) >= BASELINE_DEADLINE {
            return Some(Verdict::NotCheckable);
        }
        let names = names(pods, namespace, owner);
        if names.is_empty() || names.len() > MAX_REPLICASETS {
            return Some(Verdict::NotCheckable);
        }
        let Baseline::Revisions { len, places } = &mut self.baseline else {
            return Some(Verdict::NotCheckable);
        };
        let mut done = true;
        for replicaset in names {
            if refused(namespace, &replicaset.name) {
                return Some(Verdict::NotCheckable);
            }
            let read = reads
                .read(namespace, &replicaset.name)
                .filter(|r| r.filled_at > accepted);
            let Some(read) = read else {
                done = false;
                continue;
            };
            let revision = match read.answer {
                Ok(Some((uid, revision))) if Uid::parse(&replicaset.uid) == Some(uid) => revision,
                _ => return Some(Verdict::NotCheckable),
            };
            let taken = &places[..usize::from(*len)];
            if !taken.contains(&revision) {
                let Some(place) = places.get_mut(usize::from(*len)) else {
                    return Some(Verdict::NotCheckable);
                };
                *place = revision;
                *len += 1;
            }
        }
        if done {
            self.t_a = now;
            self.flags |= TAKEN;
        }
        None
    }

    /// `C` at a tick: `Some(true)` holds, `Some(false)` decided false, `None` not decided (a
    /// `rollout-undo` with a Pod whose revision is not known, and none decided false).
    fn condition(
        &self,
        owner: Owner<'_>,
        uid: &str,
        pods: &[Held<'_>],
        reads: &impl Reads,
        keyed: &Keyed,
    ) -> Option<bool> {
        match self.baseline {
            Baseline::Revisions { len, places } => {
                let b = &places[..usize::from(len)];
                let mut any = false;
                let mut unknown = false;
                for pod in live(pods, owner.namespace, uid) {
                    any = true;
                    let Some(rs) = replicaset(pod) else {
                        return Some(false);
                    };
                    match known(reads, owner.namespace, rs) {
                        Some(revision) if b.contains(&revision) => return Some(false),
                        Some(_) => {}
                        None => unknown = true,
                    }
                }
                if !any {
                    Some(false)
                } else if unknown {
                    None
                } else {
                    Some(true)
                }
            }
            Baseline::Limit(hash) => Some(every(pods, owner, uid, keyed, |c| {
                c.memory_limit
                    .as_deref()
                    .is_some_and(|l| keyed.hash(l) != hash)
            })),
            Baseline::Never => Some(every(pods, owner, uid, keyed, |c| {
                matches!(c.image_pull_policy, Some("Always" | "IfNotPresent"))
            })),
        }
    }
}

/// The fact's container in each non-terminal Pod of the owner that has it, at least one;
/// `not-checkable` when the fact names none or no such Pod has it.
fn with_container<'a>(
    pods: &[Held<'a>],
    owner: Owner<'_>,
    uid: &str,
    keyed: &Keyed,
) -> Result<Vec<&'a ContainerRecord>, Verdict> {
    let container = owner.container.ok_or(Verdict::NotCheckable)?;
    let found: Vec<_> = live(pods, owner.namespace, uid)
        .filter_map(|pod| {
            pod.containers
                .iter()
                .find(|c| !c.init && keyed.hash(&c.name) == container)
        })
        .collect();
    if found.is_empty() {
        Err(Verdict::NotCheckable)
    } else {
        Ok(found)
    }
}

/// Whether at least one non-terminal Pod of the owner has the fact's container, and `changed`
/// holds of it in every one.
fn every(
    pods: &[Held<'_>],
    owner: Owner<'_>,
    uid: &str,
    keyed: &Keyed,
    changed: impl Fn(&ContainerRecord) -> bool,
) -> bool {
    with_container(pods, owner, uid, keyed).is_ok_and(|found| found.into_iter().all(changed))
}

/// One pending `rollout-undo` check as the read slot sees it: its table slot, its namespace,
/// whether it awaits its baseline, and the names it needs read, in its order. A check awaiting its
/// baseline needs each of its names not yet filled after its acceptance; another, each whose entry
/// is not fresh.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "the read slot is not yet in the run loop")
)]
pub(crate) struct Need<'a> {
    pub(crate) slot: usize,
    pub(crate) namespace: &'a str,
    pub(crate) awaiting: bool,
    pub(crate) names: Vec<&'a str>,
}

/// The names a tick lists for the read slot, at most `MAX_NAMES`, each with the table slot of its
/// check: the name in flight first, then one name per check, or up to `MAX_REPLICASETS` of a check
/// that awaits its baseline, the checks in the order of the table's slots from where the slot
/// stopped. `last` is the slot of the check whose read ended last: the list starts at it if it
/// awaits its baseline, at the one after it otherwise. A name the owner lookup refuses is never
/// listed, and a name already listed, in flight or for another check, is not listed again, so
/// each is read once per round.
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "the read slot is not yet in the run loop")
)]
pub(crate) fn list<'a>(
    needs: &[Need<'a>],
    last: Option<usize>,
    in_flight: Option<(usize, &'a str, &'a str)>,
) -> Vec<(usize, &'a str, &'a str)> {
    let mut listed: Vec<(usize, &'a str, &'a str)> = in_flight.into_iter().collect();
    let start = match last {
        Some(slot) if needs.iter().any(|n| n.slot == slot && n.awaiting) => slot,
        Some(slot) => slot + 1,
        None => 0,
    };
    let mut order: Vec<&Need<'a>> = needs.iter().collect();
    order.sort_by_key(|n| (n.slot < start, n.slot));
    for need in order {
        let take = if need.awaiting { MAX_REPLICASETS } else { 1 };
        // A name already listed, in flight or for another check, is read once for all.
        let names: Vec<&'a str> = need
            .names
            .iter()
            .filter(|name| !refused(need.namespace, name))
            .filter(|name| {
                !listed
                    .iter()
                    .any(|(_, namespace, listed)| *namespace == need.namespace && listed == *name)
            })
            .take(take)
            .copied()
            .collect();
        for name in names {
            if listed.len() == MAX_NAMES {
                return listed;
            }
            listed.push((need.slot, need.namespace, name));
        }
    }
    listed
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::incident_resource::table::tests::full_of_longest;
    use crate::incident_resource::table::{CAPACITY, End};

    const NS: &str = "shop";
    const OWNER: &str = "00000000-0000-4000-8000-000000000003";
    const RS_OLD: &str = "00000000-0000-4000-8000-000000000006";
    const RS_NEW: &str = "00000000-0000-4000-8000-000000000007";
    const MINUTE: Duration = Duration::from_secs(60);
    const SECOND: Duration = Duration::from_secs(1);

    fn deployment() -> OwnerRef {
        OwnerRef {
            api_version: "apps/v1".into(),
            kind: "Deployment".into(),
            name: "web".into(),
            uid: OWNER.into(),
        }
    }

    fn replicaset(name: &str, uid: &str) -> OwnerRef {
        OwnerRef {
            api_version: "apps/v1".into(),
            kind: "ReplicaSet".into(),
            name: name.into(),
            uid: uid.into(),
        }
    }

    fn old() -> OwnerRef {
        replicaset("web-6c9f8d7b5", RS_OLD)
    }

    fn new() -> OwnerRef {
        replicaset("web-7d4b9c6f5", RS_NEW)
    }

    fn container(limit: Option<&str>, policy: Option<&'static str>) -> ContainerRecord {
        ContainerRecord {
            name: "app".into(),
            memory_limit: limit.map(Into::into),
            image_pull_policy: policy,
            ..ContainerRecord::default()
        }
    }

    fn pod(namespace: &str, controller: Option<OwnerRef>, phase: &str) -> PodRecord {
        PodRecord {
            namespace: namespace.into(),
            name: "web-pod".into(),
            controller,
            phase: Some(phase.into()),
            containers: vec![container(Some("256Mi"), Some("Never"))],
            ..PodRecord::default()
        }
    }

    fn running(controller: OwnerRef) -> PodRecord {
        pod(NS, Some(controller), "Running")
    }

    fn with(mut pod: PodRecord, limit: Option<&str>, policy: Option<&'static str>) -> PodRecord {
        pod.containers = vec![container(limit, policy)];
        pod
    }

    fn held<'a>(pods: &'a [PodRecord], top: &'a OwnerRef) -> Vec<Held<'a>> {
        pods.iter().map(|pod| (pod, top)).collect()
    }

    fn owner(keyed: &Keyed) -> Owner<'static> {
        Owner {
            namespace: NS,
            uid: Some(OWNER),
            container: Some(keyed.hash("app")),
        }
    }

    /// The owner cache: each ReplicaSet's read, by namespace and name.
    #[derive(Default)]
    struct Cache(HashMap<(String, String), Read>);

    impl Cache {
        fn fill(&mut self, rs: &OwnerRef, at: Instant, revision: u64) {
            let uid = Uid::parse(&rs.uid).expect("a UID");
            self.set(rs, at, Ok(Some((uid, revision))));
        }

        fn set(&mut self, rs: &OwnerRef, at: Instant, answer: Result<Option<(Uid, u64)>, ()>) {
            let read = Read {
                filled_at: at,
                fresh: true,
                answer,
            };
            self.0.insert((NS.into(), rs.name.clone()), read);
        }

        /// Every entry past its time to live.
        fn expire(&mut self) {
            for read in self.0.values_mut() {
                read.fresh = false;
            }
        }
    }

    impl Reads for Cache {
        fn read(&self, namespace: &str, name: &str) -> Option<Read> {
            self.0.get(&(namespace.into(), name.into())).copied()
        }
    }

    const W: Duration = Duration::from_secs(20 * 60);

    /// The check of `acting`, accepted at `t0` for the Pods `pods`, then ticked every 5 seconds
    /// until `until` with the cache `cache`: its result, and when.
    fn run(
        check: &mut Check,
        pods: &[Held<'_>],
        cache: &Cache,
        keyed: &Keyed,
        from: Instant,
        until: Instant,
    ) -> Option<(Verdict, Instant)> {
        let seen = Seen {
            pods,
            reads: cache,
            keyed,
        };
        let mut now = from;
        while now <= until {
            if let Some(verdict) = check.tick(owner(keyed), &seen, None, W, now) {
                return Some((verdict, now));
            }
            now += 5 * SECOND;
        }
        None
    }

    fn accept(acting: Acting, pods: &[Held<'_>], keyed: &Keyed, now: Instant) -> Check {
        Check::accept(acting, owner(keyed), pods, keyed, now).expect("a check")
    }

    #[test]
    fn the_window_is_20_to_360_minutes_60_by_default() {
        assert_eq!(window(19), None);
        assert_eq!(window(20), Some(20 * MINUTE));
        assert_eq!(window(DEFAULT_WINDOW_MINUTES), Some(60 * MINUTE));
        assert_eq!(Some(DEFAULT_WINDOW), window(DEFAULT_WINDOW_MINUTES));
        assert_eq!(window(360), Some(360 * MINUTE));
        assert_eq!(window(361), None);
        assert_eq!(
            (BASELINE_DEADLINE, DECIDED_WITHIN),
            (900 * SECOND, 600 * SECOND)
        );
        assert_eq!((MAX_REPLICASETS, MAX_NAMES), (4, 16));
    }

    #[test]
    fn each_acting_row_has_its_detections_and_no_other_pair_has_an_outcome() {
        use Detection::*;
        let undo = [
            CrashLoop,
            ImagePull,
            OutOfMemory,
            ContainerCreate,
            Unschedulable,
        ];
        for detection in undo.into_iter().chain([RolloutStalled]) {
            let row = Acting::of(Action::RolloutUndo, detection);
            assert_eq!(row, Some(Acting::RolloutUndo), "{detection:?}");
        }
        for detection in [
            ProbeFailure,
            VolumeFailure,
            JobFailed,
            PodEvicted,
            SandboxCreate,
        ] {
            assert_eq!(Acting::of(Action::RolloutUndo, detection), None);
        }
        assert_eq!(
            Acting::of(Action::RaiseMemoryLimit, OutOfMemory),
            Some(Acting::RaiseMemoryLimit)
        );
        assert_eq!(Acting::of(Action::RaiseMemoryLimit, CrashLoop), None);
        assert_eq!(
            Acting::of(Action::SetImagePullPolicy, ImagePull),
            Some(Acting::SetImagePullPolicy)
        );
        assert_eq!(Acting::of(Action::SetImagePullPolicy, CrashLoop), None);
        for action in [
            Action::None,
            Action::NeedsHuman,
            Action::Inspect,
            Action::DeleteEvictedPods,
        ] {
            assert_eq!(Acting::of(action, PodEvicted), None, "{action:?}");
            assert_eq!(Acting::of(action, CrashLoop), None, "{action:?}");
        }
    }

    #[test]
    fn the_results_are_a_closed_set_of_five() {
        let words: Vec<&str> = Verdict::ALL.iter().map(|v| v.as_str()).collect();
        assert_eq!(
            words,
            [
                "observed",
                "not-observed",
                "no-pods",
                "not-checkable",
                "source-lost"
            ]
        );
    }

    #[test]
    fn rollout_undo_takes_its_baseline_from_reads_after_acceptance_and_observes_a_new_revision() {
        let keyed = Keyed::default();
        let t0 = Instant::now();
        let top = deployment();
        let pods = [running(new()), running(new())];
        let mut cache = Cache::default();
        // A fresh entry from before the acceptance does not count as a forced read.
        cache.fill(&new(), t0 - SECOND, 7);
        let mut check = accept(Acting::RolloutUndo, &held(&pods, &top), &keyed, t0);
        assert!(check.awaits_baseline());
        assert_eq!(
            run(
                &mut check,
                &held(&pods, &top),
                &cache,
                &keyed,
                t0,
                t0 + MINUTE
            ),
            None
        );
        assert!(
            check.awaits_baseline(),
            "no read ended after the acceptance"
        );
        cache.fill(&new(), t0 + 2 * MINUTE, 7);
        let t1 = t0 + 2 * MINUTE + 5 * SECOND;
        let same = run(&mut check, &held(&pods, &top), &cache, &keyed, t1, t1);
        assert_eq!(same, None);
        assert_eq!(
            check.t_a(),
            Some(t1),
            "the first tick after the last forced read"
        );
        // The Pods move to a ReplicaSet with a revision not in `B`.
        let undone = [running(old()), running(old())];
        cache.fill(&old(), t1 + MINUTE, 8);
        let ended = run(
            &mut check,
            &held(&undone, &top),
            &cache,
            &keyed,
            t1 + MINUTE,
            t1 + W,
        );
        assert_eq!(ended, Some((Verdict::Observed, t1 + MINUTE)));
    }

    #[test]
    fn rollout_undo_rolled_back_more_than_5_seconds_before_acceptance_is_not_observed() {
        // Bar 7: the rollback gave the old ReplicaSet revision 8 before kausa accepted the
        // record, while the cache still held its revision 6, fresh. The forced read takes 8 into
        // `B`, so the Pods already on it are not a change seen after `t_a`.
        let keyed = Keyed::default();
        let t0 = Instant::now();
        let top = deployment();
        let pods = [running(old())];
        let mut cache = Cache::default();
        cache.fill(&old(), t0 - 10 * SECOND, 6);
        let mut check = accept(Acting::RolloutUndo, &held(&pods, &top), &keyed, t0);
        cache.fill(&old(), t0 + 3 * SECOND, 8);
        let t1 = t0 + 5 * SECOND;
        let ended = run(
            &mut check,
            &held(&pods, &top),
            &cache,
            &keyed,
            t1,
            t1 + 2 * W,
        );
        assert_eq!(check.t_a(), Some(t1));
        assert_eq!(ended, Some((Verdict::NotObserved, t1 + W)));
    }

    #[test]
    fn rollout_undo_with_c_not_decided_in_the_last_600_seconds_is_not_checkable() {
        let keyed = Keyed::default();
        let t0 = Instant::now();
        let top = deployment();
        let pods = [running(new())];
        let mut cache = Cache::default();
        let mut check = accept(Acting::RolloutUndo, &held(&pods, &top), &keyed, t0);
        cache.fill(&new(), t0 + SECOND, 7);
        let t1 = t0 + 5 * SECOND;
        assert_eq!(
            run(&mut check, &held(&pods, &top), &cache, &keyed, t1, t1),
            None
        );
        assert_eq!(check.t_a(), Some(t1));
        // Decided false until the last 600 seconds begin, then never read again.
        let last = t1 + W - DECIDED_WITHIN;
        let early = run(
            &mut check,
            &held(&pods, &top),
            &cache,
            &keyed,
            t1,
            last - SECOND,
        );
        assert_eq!(early, None);
        cache.expire();
        let ended = run(
            &mut check,
            &held(&pods, &top),
            &cache,
            &keyed,
            last,
            t1 + 2 * W,
        );
        assert_eq!(ended, Some((Verdict::NotCheckable, t1 + W)));
        // One tick decided in the last 600 seconds makes it `not-observed`.
        let mut check = accept(Acting::RolloutUndo, &held(&pods, &top), &keyed, t0);
        cache.fill(&new(), t0 + SECOND, 7);
        assert_eq!(
            run(&mut check, &held(&pods, &top), &cache, &keyed, t1, t1),
            None
        );
        assert_eq!(
            run(&mut check, &held(&pods, &top), &cache, &keyed, last, last),
            None
        );
        cache.expire();
        let ended = run(
            &mut check,
            &held(&pods, &top),
            &cache,
            &keyed,
            last + 5 * SECOND,
            t1 + W,
        );
        assert_eq!(ended, Some((Verdict::NotObserved, t1 + W)));
    }

    #[test]
    fn rollout_undo_without_a_single_baseline_is_not_checkable() {
        let keyed = Keyed::default();
        let t0 = Instant::now();
        let top = deployment();
        let at_once = |pods: &[PodRecord]| {
            Check::accept(
                Acting::RolloutUndo,
                owner(&keyed),
                &held(pods, &top),
                &keyed,
                t0,
            )
        };
        // More than 4 ReplicaSets, and no Pod.
        let five: Vec<PodRecord> = (0..5)
            .map(|i| running(replicaset(&format!("web-{i}"), RS_NEW)))
            .collect();
        assert_eq!(at_once(&five), Err(Verdict::NotCheckable));
        assert_eq!(at_once(&[]), Err(Verdict::NotCheckable));
        let four = &five[..4];
        assert!(at_once(four).is_ok());
        // A forced read that fails, answers another UID, no revision, or a refused name.
        let other_uid = Uid::parse(RS_OLD).expect("a UID");
        let answers: [Result<Option<(Uid, u64)>, ()>; 3] =
            [Err(()), Ok(Some((other_uid, 7))), Ok(None)];
        let pods = [running(new())];
        for answer in answers {
            let mut check = accept(Acting::RolloutUndo, &held(&pods, &top), &keyed, t0);
            let mut cache = Cache::default();
            cache.set(&new(), t0 + SECOND, answer);
            let ended = run(
                &mut check,
                &held(&pods, &top),
                &cache,
                &keyed,
                t0 + SECOND,
                t0 + W,
            );
            assert_eq!(
                ended,
                Some((Verdict::NotCheckable, t0 + SECOND)),
                "{answer:?}"
            );
        }
        let refused = [running(replicaset("Web_Bad", RS_NEW))];
        let mut check = accept(Acting::RolloutUndo, &held(&refused, &top), &keyed, t0);
        let ended = run(
            &mut check,
            &held(&refused, &top),
            &Cache::default(),
            &keyed,
            t0,
            t0,
        );
        assert_eq!(ended, Some((Verdict::NotCheckable, t0)));
        // Forced reads not all ended 900 seconds after acceptance.
        let mut check = accept(Acting::RolloutUndo, &held(&pods, &top), &keyed, t0);
        let waited = run(
            &mut check,
            &held(&pods, &top),
            &Cache::default(),
            &keyed,
            t0,
            t0 + 2 * BASELINE_DEADLINE,
        );
        assert_eq!(
            waited,
            Some((Verdict::NotCheckable, t0 + BASELINE_DEADLINE))
        );
        // An owner with no UID.
        let no_uid = Owner {
            uid: None,
            ..owner(&keyed)
        };
        let accepted = Check::accept(Acting::RolloutUndo, no_uid, &held(&pods, &top), &keyed, t0);
        assert_eq!(accepted, Err(Verdict::NotCheckable));
    }

    #[test]
    fn rollout_undo_c_is_decided_false_by_a_pod_of_another_controller_or_a_revision_in_b() {
        let keyed = Keyed::default();
        let t0 = Instant::now();
        let top = deployment();
        let pods = [running(new())];
        let mut cache = Cache::default();
        let mut check = accept(Acting::RolloutUndo, &held(&pods, &top), &keyed, t0);
        cache.fill(&new(), t0 + SECOND, 7);
        assert_eq!(
            run(
                &mut check,
                &held(&pods, &top),
                &cache,
                &keyed,
                t0 + SECOND,
                t0 + SECOND
            ),
            None
        );
        let c = |pods: &[PodRecord]| {
            check.condition(owner(&keyed), OWNER, &held(pods, &top), &cache, &keyed)
        };
        assert_eq!(c(&[running(old())]), None, "a revision not known yet");
        assert_eq!(c(&[running(old()), running(new())]), Some(false));
        let other = pod(
            NS,
            Some(OwnerRef {
                kind: "StatefulSet".into(),
                ..new()
            }),
            "Running",
        );
        assert_eq!(c(&[running(old()), other]), Some(false));
        assert_eq!(
            c(&[pod(NS, Some(new()), "Succeeded")]),
            Some(false),
            "no non-terminal Pod"
        );
    }

    #[test]
    fn raise_memory_limit_observes_a_limit_that_differs_as_written_in_every_pod() {
        let keyed = Keyed::default();
        let t0 = Instant::now();
        let top = deployment();
        let cache = Cache::default();
        let pods = [running(new()), running(new())];
        let mut check = accept(Acting::RaiseMemoryLimit, &held(&pods, &top), &keyed, t0);
        assert_eq!(check.t_a(), Some(t0), "taken at acceptance");
        // One Pod raised is not enough; a Pod with no limit has none that differs.
        let one = [running(new()), with(running(new()), Some("512Mi"), None)];
        assert_eq!(
            run(
                &mut check,
                &held(&one, &top),
                &cache,
                &keyed,
                t0,
                t0 + MINUTE
            ),
            None
        );
        let removed = [with(running(new()), None, None)];
        assert_eq!(
            run(
                &mut check,
                &held(&removed, &top),
                &cache,
                &keyed,
                t0,
                t0 + MINUTE
            ),
            None
        );
        let raised = [
            with(running(old()), Some("512Mi"), None),
            with(running(old()), Some("0.5Gi"), None),
        ];
        let ended = run(
            &mut check,
            &held(&raised, &top),
            &cache,
            &keyed,
            t0 + MINUTE,
            t0 + W,
        );
        assert_eq!(ended, Some((Verdict::Observed, t0 + MINUTE)));
        // Left alone, it is not observed.
        let mut check = accept(Acting::RaiseMemoryLimit, &held(&pods, &top), &keyed, t0);
        let ended = run(
            &mut check,
            &held(&pods, &top),
            &cache,
            &keyed,
            t0,
            t0 + 2 * W,
        );
        assert_eq!(ended, Some((Verdict::NotObserved, t0 + W)));
    }

    #[test]
    fn raise_memory_limit_without_a_single_baseline_is_not_checkable() {
        let keyed = Keyed::default();
        let t0 = Instant::now();
        let top = deployment();
        let at_once = |pods: &[PodRecord], owner: Owner<'_>| {
            Check::accept(
                Acting::RaiseMemoryLimit,
                owner,
                &held(pods, &top),
                &keyed,
                t0,
            )
        };
        let differ = [running(new()), with(running(new()), Some("512Mi"), None)];
        let unset = [running(new()), with(running(new()), None, None)];
        let mut sidecar = running(new());
        sidecar.containers[0].name = "proxy".into();
        for pods in [&differ[..], &unset[..], &[sidecar][..], &[][..]] {
            assert_eq!(
                at_once(pods, owner(&keyed)),
                Err(Verdict::NotCheckable),
                "{pods:?}"
            );
        }
        let unnamed = Owner {
            container: None,
            ..owner(&keyed)
        };
        assert_eq!(
            at_once(&[running(new())], unnamed),
            Err(Verdict::NotCheckable)
        );
        // An init container of that name is not the fact's container.
        let mut init = running(new());
        init.containers[0].init = true;
        assert_eq!(at_once(&[init], owner(&keyed)), Err(Verdict::NotCheckable));
    }

    #[test]
    fn set_image_pull_policy_observes_never_changed_in_every_pod() {
        let keyed = Keyed::default();
        let t0 = Instant::now();
        let top = deployment();
        let cache = Cache::default();
        let pods = [running(new())];
        let mut check = accept(Acting::SetImagePullPolicy, &held(&pods, &top), &keyed, t0);
        let changed = [
            with(running(old()), Some("256Mi"), Some("IfNotPresent")),
            with(running(old()), Some("256Mi"), Some("Always")),
        ];
        let ended = run(
            &mut check,
            &held(&changed, &top),
            &cache,
            &keyed,
            t0,
            t0 + W,
        );
        assert_eq!(ended, Some((Verdict::Observed, t0)));
        // A policy other than `Never` at acceptance has no baseline.
        let always = [with(running(new()), None, Some("Always"))];
        let accepted = Check::accept(
            Acting::SetImagePullPolicy,
            owner(&keyed),
            &held(&always, &top),
            &keyed,
            t0,
        );
        assert_eq!(accepted, Err(Verdict::NotCheckable));
    }

    #[test]
    fn no_pods_at_the_end_and_a_drop_after_t_a_is_source_lost() {
        let keyed = Keyed::default();
        let t0 = Instant::now();
        let top = deployment();
        let cache = Cache::default();
        let pods = [running(new())];
        let gone = [
            pod(NS, Some(new()), "Failed"),
            pod(NS, Some(new()), "Succeeded"),
        ];
        let mut check = accept(Acting::SetImagePullPolicy, &held(&pods, &top), &keyed, t0);
        let ended = run(
            &mut check,
            &held(&gone, &top),
            &cache,
            &keyed,
            t0,
            t0 + 2 * W,
        );
        assert_eq!(ended, Some((Verdict::NoPods, t0 + W)));
        let seen = Seen {
            pods: &held(&pods, &top),
            reads: &cache,
            keyed: &keyed,
        };
        let mut check = accept(Acting::SetImagePullPolicy, &held(&pods, &top), &keyed, t0);
        let before = check.tick(owner(&keyed), &seen, Some(t0), W, t0 + MINUTE);
        assert_eq!(before, None, "a drop at `t_a` is not after it");
        let after = check.tick(owner(&keyed), &seen, Some(t0 + SECOND), W, t0 + MINUTE);
        assert_eq!(after, Some(Verdict::SourceLost));
    }

    #[test]
    fn a_pod_of_another_namespace_naming_the_owner_changes_nothing() {
        // Bar 12: a Pod in `other` whose controller names the Deployment of the Incident in
        // `shop`, with its UID, is not one of its Pods: not in the baseline, `C` or the end.
        let keyed = Keyed::default();
        let t0 = Instant::now();
        let top = deployment();
        let cache = Cache::default();
        let stranger = || {
            with(
                pod("other", Some(new()), "Running"),
                Some("1Gi"),
                Some("Always"),
            )
        };
        let pods = [running(new()), stranger()];
        let accepted =
            |acting| Check::accept(acting, owner(&keyed), &held(&pods, &top), &keyed, t0);
        assert_eq!(
            accepted(Acting::SetImagePullPolicy).map(|c| c.t_a()),
            Ok(Some(t0))
        );
        assert_eq!(
            accepted(Acting::RaiseMemoryLimit).map(|c| c.t_a()),
            Ok(Some(t0))
        );
        // `C` holds in `shop` while the stranger keeps the old values.
        let mut check = accepted(Acting::SetImagePullPolicy).expect("a check");
        let changed = [
            with(running(new()), None, Some("IfNotPresent")),
            with(stranger(), None, Some("Never")),
        ];
        let ended = run(
            &mut check,
            &held(&changed, &top),
            &cache,
            &keyed,
            t0,
            t0 + W,
        );
        assert_eq!(ended, Some((Verdict::Observed, t0)));
        // With no Pod left in `shop`, the stranger does not keep it from `no-pods`.
        let mut check = accepted(Acting::RaiseMemoryLimit).expect("a check");
        let left = [stranger()];
        let ended = run(
            &mut check,
            &held(&left, &top),
            &cache,
            &keyed,
            t0,
            t0 + 2 * W,
        );
        assert_eq!(ended, Some((Verdict::NoPods, t0 + W)));
        // A `rollout-undo` reads only the ReplicaSets of `shop`'s Pods.
        let five: Vec<PodRecord> = (0..5)
            .map(|i| {
                pod(
                    "other",
                    Some(replicaset(&format!("web-{i}"), RS_NEW)),
                    "Running",
                )
            })
            .chain([running(new())])
            .collect();
        assert!(
            Check::accept(
                Acting::RolloutUndo,
                owner(&keyed),
                &held(&five, &top),
                &keyed,
                t0
            )
            .is_ok()
        );
    }

    #[test]
    fn the_list_takes_one_name_per_check_or_four_of_one_awaiting_from_where_the_slot_stopped() {
        let names = |i: usize, n: usize| -> Vec<&'static str> {
            let all: &[&'static str] = &["rs-a", "rs-b", "rs-c", "rs-d", "rs-e"];
            all.iter().copied().skip(i).take(n).collect()
        };
        // Each check in a namespace of its own, so that no two share a name.
        let spaces: Vec<String> = (0..20).map(|slot| format!("ns-{slot}")).collect();
        let need = |slot: usize, awaiting, names| Need {
            slot,
            namespace: &spaces[slot],
            awaiting,
            names,
        };
        let needs = [
            need(2, false, names(0, 3)),
            need(5, true, names(0, 5)),
            need(9, false, vec!["rs-a", "Bad_Name", "rs-c"]),
        ];
        let slots = |list: &[(usize, &str, &str)]| -> Vec<(usize, String)> {
            list.iter().map(|(s, _, n)| (*s, (*n).to_owned())).collect()
        };
        let pairs = |v: &[(usize, &str)]| -> Vec<(usize, String)> {
            v.iter().map(|(s, n)| (*s, (*n).to_owned())).collect()
        };
        // From the start: one of slot 2, four of slot 5, one of slot 9.
        assert_eq!(
            slots(&list(&needs, None, None)),
            pairs(&[
                (2, "rs-a"),
                (5, "rs-a"),
                (5, "rs-b"),
                (5, "rs-c"),
                (5, "rs-d"),
                (9, "rs-a")
            ])
        );
        // The last read ended for slot 5, which awaits: the list starts at it. For slot 2, which
        // does not: at the one after it.
        assert_eq!(list(&needs, Some(5), None)[0].0, 5);
        assert_eq!(list(&needs, Some(2), None)[0].0, 5);
        assert_eq!(
            slots(&list(&needs, Some(9), None)),
            pairs(&[
                (2, "rs-a"),
                (5, "rs-a"),
                (5, "rs-b"),
                (5, "rs-c"),
                (5, "rs-d"),
                (9, "rs-a")
            ])
        );
        // The name in flight is first, counted, and not listed again; a refused name never is.
        let flying = list(&needs, Some(2), Some((5, &spaces[5], "rs-a")));
        assert_eq!(
            slots(&flying),
            pairs(&[
                (5, "rs-a"),
                (5, "rs-b"),
                (5, "rs-c"),
                (5, "rs-d"),
                (5, "rs-e"),
                (9, "rs-a"),
                (2, "rs-a")
            ])
        );
        let refused = [need(9, false, vec!["Bad_Name", "rs-c"])];
        assert_eq!(slots(&list(&refused, None, None)), pairs(&[(9, "rs-c")]));
        // At most 16, with 20 checks that need a read.
        let many: Vec<Need<'_>> = (0..20).map(|slot| need(slot, false, names(0, 2))).collect();
        let listed = list(&many, Some(9), None);
        assert_eq!(listed.len(), MAX_NAMES);
        assert_eq!((listed[0].0, listed[15].0), (10, 5));
        // Two checks that need the same ReplicaSet: it is listed once, for the first in the
        // order, and the other takes its next name; in flight, neither lists it again.
        let shared = |slot| Need {
            slot,
            namespace: NS,
            awaiting: false,
            names: vec!["rs-a", "rs-b"],
        };
        let two = [shared(1), shared(3)];
        assert_eq!(
            slots(&list(&two, None, None)),
            pairs(&[(1, "rs-a"), (3, "rs-b")])
        );
        assert_eq!(
            slots(&list(&two, Some(1), Some((1, NS, "rs-a")))),
            pairs(&[(1, "rs-a"), (3, "rs-b")])
        );
    }

    #[test]
    fn a_check_needs_its_names_not_filled_since_acceptance_then_those_not_fresh() {
        let keyed = Keyed::default();
        let top = deployment();
        let pods = [
            running(old()),
            running(new()),
            pod(NS, Some(old()), "Failed"),
        ];
        let pods = held(&pods, &top);
        let t0 = Instant::now();
        let check = accept(Acting::RolloutUndo, &pods, &keyed, t0);
        let names = |cache: &Cache, check: &Check| {
            check
                .need(7, owner(&keyed), &pods, cache)
                .map(|need| (need.slot, need.namespace, need.awaiting, need.names))
        };
        // Awaiting: a fresh entry filled at or before the acceptance is read again.
        let mut cache = Cache::default();
        cache.fill(&old(), t0, 3);
        assert_eq!(
            names(&cache, &check),
            Some((7, NS, true, vec!["web-6c9f8d7b5", "web-7d4b9c6f5"]))
        );
        cache.fill(&old(), t0 + SECOND, 3);
        assert_eq!(
            names(&cache, &check),
            Some((7, NS, true, vec!["web-7d4b9c6f5"]))
        );
        cache.set(&new(), t0 + SECOND, Err(()));
        assert_eq!(names(&cache, &check), None, "a failure is read once");
        // Its baseline taken: only what is not fresh.
        let mut check = check;
        cache.fill(&new(), t0 + SECOND, 4);
        let seen = Seen {
            pods: &pods,
            reads: &cache,
            keyed: &keyed,
        };
        let later = t0 + 5 * SECOND;
        assert_eq!(check.tick(owner(&keyed), &seen, None, W, later), None);
        assert_eq!(check.t_a(), Some(later));
        assert_eq!(names(&cache, &check), None);
        cache.expire();
        assert_eq!(
            names(&cache, &check),
            Some((7, NS, false, vec!["web-6c9f8d7b5", "web-7d4b9c6f5"]))
        );
        // The other actions read nothing.
        let limit = accept(Acting::RaiseMemoryLimit, &pods, &keyed, t0);
        assert_eq!(names(&Cache::default(), &limit), None);
    }

    #[test]
    fn this_adr_share_of_a_full_table_is_within_bar_4() {
        // Pinned on a 64-bit target. Per entry: 0029's marks beside the table and the pointer to a
        // pending check; per check: its bytes, which 0029's Costs bound at 80 with the allocator's
        // header and rounding, not measured here; the drop times of point 1 at 100 namespaces.
        let marks = size_of::<End>();
        let pointer = size_of::<Option<Box<Check>>>();
        let check = size_of::<Check>();
        assert_eq!((marks, pointer, check), (24, 8, 64));
        let allocated = 80;
        assert!(check <= allocated);
        let drops = 3 * (1 + 100) * size_of::<Option<Instant>>();
        let without = full_of_longest(false).bytes();
        let table = full_of_longest(true).bytes() + CAPACITY * (pointer + allocated);
        let share = table - without + drops;
        assert_eq!(
            (without, table, drops, share),
            (392_000, 448_000, 4_848, 60_848)
        );
        // 0028's bar 3, not raised: 0.5 MiB at 500 entries; this ADR's share: at most 64 KiB.
        assert!(table <= 524_288);
        assert!(share <= 65_536);
    }
}
