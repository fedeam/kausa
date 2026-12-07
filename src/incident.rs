//! From detections to incidents: signals, grouping by top-level owner, and the settle window.
//! The signals come from Pods and Warning events, and from Deployments past their progress
//! deadline.
//!
//! Everything here is a pure function of its inputs and of the time it is given, so the same
//! cluster state always produces the same incidents and fingerprints.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use k8s_openapi::jiff::{SignedDuration, Timestamp};

use crate::detect::{
    Detection, detect_event, detect_evicted, detect_pod_container, detect_rollout,
    detect_unschedulable,
};
use crate::fingerprint::{fingerprint, normalize};
use crate::record::{DeploymentRecord, EventRecord, OwnerRef, PodRecord};

/// How long a state signal (a container state, a Pod that cannot be scheduled or was evicted) may
/// be missing
/// before its failure is forgotten. Between two back-offs a crash-looping container runs for a
/// while, and the kubelet's back-off grows to five minutes, so the gap has to be longer than that.
pub const STATE_GRACE: SignedDuration = SignedDuration::from_secs(330);

/// The most Pod names a pending failure keeps. While a failure lasts, its Pods may keep being
/// replaced; past this many, only the names first in sorted order are kept, whatever the order
/// the Pods were seen in.
pub const MAX_PODS: usize = 100;

/// What makes two failures the same incident: the namespace, the top-level owner and the
/// detection.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct IncidentKey {
    pub namespace: String,
    pub owner_kind: String,
    pub owner_name: String,
    pub detection: Detection,
}

/// One observation of a failure: a state read from a Pod, or a Warning event.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Signal {
    pub key: IncidentKey,
    pub owner: OwnerRef,
    /// When it was observed: now, for a state; the event's last occurrence, for an event.
    pub observed_at: Timestamp,
    /// For an event, its UID and, when its own series shows it repeated, when it first happened.
    pub event: Option<(String, Option<Timestamp>)>,
    /// For an event, the kind of the object it is about (`regarding`), which may not be the
    /// owner's: a Job's event is keyed to its CronJob. `None` for a state.
    pub regarding_kind: Option<String>,
    pub pod: Option<String>,
    /// The UID of the Pod record the signal was taken from: two records of one name are held at
    /// once while a relist is open, the old one of a Pod deleted in a watch gap and its
    /// replacement (docs/adr/0028-incident-resource-and-remediation-report.md, point 3).
    pub pod_uid: Option<String>,
    pub container: Option<String>,
    pub image: Option<String>,
    /// The waiting or termination reason, the `PodScheduled` condition's reason (`Unschedulable`
    /// or `SchedulerError`), `Evicted`, or the event reason.
    pub reason: String,
    pub message: String,
    pub exit_code: Option<i32>,
}

/// A Pod record and the top-level owner it was correlated to.
pub struct PodView<'a> {
    pub record: &'a PodRecord,
    pub owner: &'a OwnerRef,
}

/// An event record and, for an event about an object that is not a Pod (a Job, a ReplicaSet), that
/// object's top-level owner when `run.rs` resolved it (events about Pods take their Pod's).
pub struct EventView<'a> {
    pub record: &'a EventRecord,
    pub job_owner: Option<&'a OwnerRef>,
}

/// All the signals in the current state: one per failing container, per Pod that cannot be
/// scheduled and per recently evicted Pod, and one per recent Warning event that a detection
/// matches. Events whose last occurrence, and evictions whose failure time, is older than
/// `freshness` are ignored, and so is an eviction with no failure time: evicted Pods are not
/// deleted, and an old one must not become an incident again each time kausa starts. A timestamp
/// in the future counts as now.
pub fn collect_signals(
    pods: &[PodView<'_>],
    events: &[EventView<'_>],
    now: Timestamp,
    freshness: SignedDuration,
) -> Vec<Signal> {
    let mut signals = Vec::new();
    let mut by_name: HashMap<(&str, &str), &PodView<'_>> = HashMap::new();
    for pod in pods {
        let record = pod.record;
        by_name.insert((&record.namespace, &record.name), pod);
        let state =
            |detection, container: Option<&str>, image, reason, message, exit_code| Signal {
                key: key(&record.namespace, pod.owner, detection),
                owner: pod.owner.clone(),
                observed_at: now,
                event: None,
                regarding_kind: None,
                pod: Some(record.name.clone()),
                pod_uid: Some(record.uid.clone()),
                container: container.map(str::to_owned),
                image,
                reason,
                message,
                exit_code,
            };
        if detect_unschedulable(record) {
            signals.push(state(
                Detection::Unschedulable,
                None,
                None,
                record
                    .unschedulable_reason
                    .clone()
                    .unwrap_or_else(|| "Unschedulable".to_owned()),
                record.unschedulable.clone().unwrap_or_default(),
                None,
            ));
        }
        let recent = |at: Option<Timestamp>| {
            at.is_some_and(|at| now.duration_since(at.min(now)) <= freshness)
        };
        if detect_evicted(record) && recent(record.failed_at) {
            signals.push(state(
                Detection::PodEvicted,
                None,
                None,
                "Evicted".to_owned(),
                record.message.clone().unwrap_or_default(),
                None,
            ));
        }
        for container in &record.containers {
            let Some(detection) = detect_pod_container(record, container) else {
                continue;
            };
            let (reason, exit_code) = if detection == Detection::OutOfMemory {
                let code = container
                    .last_termination_exit_code
                    .or(container.terminated_exit_code);
                ("OOMKilled".to_owned(), code)
            } else {
                let waiting = container.waiting_reason.as_deref();
                // A process the runtime cannot start: one reason, whichever of its two waiting
                // states the kubelet reports (`detect_container`), as `OOMKilled` for D003.
                let reason = if detection == Detection::ContainerCreate
                    && matches!(waiting, Some("RunContainerError" | "CrashLoopBackOff"))
                {
                    "RunContainerError".to_owned()
                } else {
                    waiting
                        .map(str::to_owned)
                        .or_else(|| container.terminated_reason.clone())
                        .unwrap_or_default()
                };
                let code = container
                    .terminated_exit_code
                    .or(container.last_termination_exit_code);
                (reason, code)
            };
            signals.push(state(
                detection,
                Some(&container.name),
                container.image.clone(),
                reason,
                container.waiting_message.clone().unwrap_or_default(),
                exit_code,
            ));
        }
    }
    for event in events {
        let record = event.record;
        let Some(detection) = detect_event(record) else {
            continue;
        };
        let Some(last_seen) = record.last_seen.map(|seen| seen.min(now)) else {
            continue;
        };
        if now.duration_since(last_seen) > freshness {
            continue;
        }
        let regarding = &record.regarding;
        // An event about an object that is not a Pod (`D008`, `D011` to `D013`) needs no Pod: it is
        // about the object's top-level owner, or the object itself when there is none or it is not
        // known (a claim, an autoscaler).
        let (owner, pod) = if regarding.kind != "Pod" {
            let fallback = OwnerRef {
                api_version: regarding.api_version.clone(),
                kind: regarding.kind.clone(),
                name: regarding.name.clone(),
                uid: regarding.uid.clone().unwrap_or_default(),
            };
            (event.job_owner.cloned().unwrap_or(fallback), None)
        } else {
            let Some(pod) = by_name.get(&(regarding.namespace.as_str(), regarding.name.as_str()))
            else {
                continue; // the Pod is gone, or not seen yet
            };
            (pod.owner.clone(), Some(pod.record))
        };
        let series_first = (record.count > 1)
            .then_some(record.first_seen)
            .flatten()
            .map(|first| first.min(last_seen));
        signals.push(Signal {
            key: key(&regarding.namespace, &owner, detection),
            owner,
            observed_at: last_seen,
            event: Some((record.uid.clone(), series_first)),
            regarding_kind: Some(regarding.kind.clone()),
            pod: pod.map(|pod| pod.name.clone()),
            pod_uid: pod.map(|pod| pod.uid.clone()),
            container: None,
            image: None,
            reason: record.reason.clone(),
            message: record.note.clone().unwrap_or_default(),
            exit_code: None,
        });
    }
    signals
}

/// One state signal per Deployment past its progress deadline (`D014`), about the Deployment
/// itself, observed `now`. A record that `detect_rollout` does not match gives none. The message is
/// `revision <n>` when the revision annotation parsed, and empty otherwise: it is the fingerprint's
/// text, one per rollout.
pub fn rollout_signals(rollouts: &[&DeploymentRecord], now: Timestamp) -> Vec<Signal> {
    rollouts
        .iter()
        .filter(|record| detect_rollout(record))
        .map(|record| {
            let owner = OwnerRef {
                api_version: "apps/v1".to_owned(),
                kind: "Deployment".to_owned(),
                name: record.name.clone(),
                uid: record.uid.clone(),
            };
            Signal {
                key: key(&record.namespace, &owner, Detection::RolloutStalled),
                owner,
                observed_at: now,
                event: None,
                regarding_kind: None,
                pod: None,
                pod_uid: None,
                container: None,
                image: None,
                reason: "ProgressDeadlineExceeded".to_owned(),
                message: record
                    .revision
                    .map(|revision| format!("revision {revision}"))
                    .unwrap_or_default(),
                exit_code: None,
            }
        })
        .collect()
}

fn key(namespace: &str, owner: &OwnerRef, detection: Detection) -> IncidentKey {
    IncidentKey {
        namespace: namespace.to_owned(),
        owner_kind: owner.kind.clone(),
        owner_name: owner.name.clone(),
        detection,
    }
}

/// An incident: a failure of one workload that persisted through the settle window.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Incident {
    pub key: IncidentKey,
    pub owner: OwnerRef,
    pub fingerprint: String,
    pub first_seen: Timestamp,
    pub last_seen: Timestamp,
    /// The Pods whose failures make up the incident, sorted: the first `MAX_PODS` in order of
    /// those seen while it was pending, and every Pod failing when it settled.
    pub pods: BTreeSet<String>,
    /// The first signal in a fixed order (by Pod, container, reason, message), as the example.
    pub sample: Signal,
}

/// The end of what kausa observed of an emitted incident: its key dropped from the tracker on
/// this tick. `first_seen` is the incident's, frozen when it was emitted, and `last_signal_at` the
/// last check that had a signal for it (docs/adr/0029-incident-end-report.md, point 1).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Closing {
    pub key: IncidentKey,
    pub first_seen: Timestamp,
    pub last_signal_at: Timestamp,
}

#[derive(Debug)]
struct Pending {
    first_seen: Timestamp,
    last_seen: Timestamp,
    /// The last check that had a signal for this failure.
    last_signal_at: Timestamp,
    /// Every Pod seen failing while the failure was pending, so that replicas whose crash loops
    /// are out of step all count; at most `MAX_PODS`, the first in sorted order.
    pods: BTreeSet<String>,
    emitted: bool,
}

/// A pending entry as one check left it.
struct Seen {
    first_seen: Timestamp,
    last_seen: Timestamp,
    emitted: bool,
    pods: BTreeSet<String>,
}

/// The namespace, owner kind and owner name of a key: the workload it is about.
fn owner_of(key: &IncidentKey) -> (String, String, String) {
    (
        key.namespace.clone(),
        key.owner_kind.clone(),
        key.owner_name.clone(),
    )
}

/// Whether the signals of `key` have to persist through the settle window before they are an
/// incident: as its detection says, except that a CronJob that cannot create its Jobs (a `D011`
/// event whose `regarding` is the CronJob) is an incident at once, like a failed Job. The CronJob
/// controller retries the Job of one scheduled time for about 40 s in one event's series, then
/// writes one new event per scheduled time, naming a new Job (seen on kind, Kubernetes v1.36.4, on
/// 2026-11-02): with the default 60 s window no event would ever settle, and an hourly CronJob's
/// next event comes after the last one is no longer fresh. The exemption follows the event's
/// object, not the key: a Job of a CronJob whose Pods are refused is keyed to the CronJob too, but
/// the Job controller keeps retrying while the Job is active, so its events still settle.
fn settles(key: &IncidentKey, group: &[Signal]) -> bool {
    key.detection.settles()
        && !(key.detection == Detection::PodCreate
            && group
                .iter()
                .any(|signal| signal.regarding_kind.as_deref() == Some("CronJob")))
}

/// Tracks failures from one check to the next and says when one becomes an incident.
#[derive(Debug)]
pub struct Tracker {
    settle: SignedDuration,
    pending: BTreeMap<IncidentKey, Pending>,
    /// When kausa first saw each Warning event that is still a signal, by UID.
    event_first_seen: HashMap<String, Timestamp>,
}

impl Tracker {
    pub fn new(settle: SignedDuration) -> Self {
        Self {
            settle,
            pending: BTreeMap::new(),
            event_first_seen: HashMap::new(),
        }
    }

    /// Feeds the signals of the check at `now`. Returns the incidents that settled now, each once
    /// while the failure lasts, and the closings: the emitted keys dropped now, a `D014` handled
    /// by another incident included, a failed Job (`D008`) excluded, since it is a terminal fact.
    ///
    /// - A state settles when it has been present over at least the settle window. It is
    ///   forgotten when it has been missing for longer than `STATE_GRACE`, so the moments a
    ///   crash-looping container runs between back-offs do not split one failure in several.
    /// - An event settles when the same event happened again at least a settle window after it
    ///   was first seen, by kausa or in its own series. Events of different Pods never add up.
    ///   It is forgotten as soon as no recent event remains.
    /// - A failed Job settles at once, and so does a CronJob that cannot create its Jobs (a `D011`
    ///   event about the CronJob itself). A Job of a CronJob that cannot create its Pods is an
    ///   event like any other.
    ///
    /// A stalled rollout (`D014`) yields to an explained incident of the same Deployment. Every
    /// other key is decided first, so the order of the keys does not matter; then a `D014` that
    /// was not emitted yet, with another pending key of the same namespace, owner kind and owner
    /// name, is:
    ///
    /// - handled, with no incident, when one of those keys was emitted, on this tick or before. It
    ///   stays silent while its signal lasts, and `STATE_GRACE` after.
    /// - deferred, when none of them was: its settle window keeps running, and it is emitted on
    ///   the first tick the others are gone, so a signal that never settles delays it but does
    ///   not silence it.
    ///
    /// A key that starts after `D014` was emitted is still an incident.
    pub fn tick(&mut self, now: Timestamp, signals: Vec<Signal>) -> (Vec<Incident>, Vec<Closing>) {
        let mut groups: BTreeMap<IncidentKey, Vec<Signal>> = BTreeMap::new();
        let mut live_events = HashSet::new();
        for signal in signals {
            if let Some((uid, _)) = &signal.event {
                live_events.insert(uid.clone());
                self.event_first_seen
                    .entry(uid.clone())
                    .or_insert(signal.observed_at);
            }
            groups.entry(signal.key.clone()).or_default().push(signal);
        }
        self.event_first_seen
            .retain(|uid, _| live_events.contains(uid));
        let mut closings = Vec::new();
        self.pending.retain(|key, pending| {
            let kept = groups.contains_key(key)
                || (key.detection.is_state()
                    && now.duration_since(pending.last_signal_at) <= STATE_GRACE);
            if !kept && pending.emitted && key.detection != Detection::JobFailed {
                closings.push(Closing {
                    key: key.clone(),
                    first_seen: pending.first_seen,
                    last_signal_at: pending.last_signal_at,
                });
            }
            kept
        });

        let (rollouts, others): (Vec<_>, Vec<_>) = groups
            .into_iter()
            .partition(|(key, _)| key.detection == Detection::RolloutStalled);
        let mut incidents = Vec::new();
        for (key, group) in others {
            let Some(seen) = self.observe(now, &key, &group) else {
                continue;
            };
            if !seen.emitted {
                incidents.extend(self.emit(key, group, seen));
            }
        }

        // The owners of the other keys, after the first pass: explained when one of their keys
        // was emitted, waiting when one is pending and not emitted.
        let mut explained = HashSet::new();
        let mut waiting = HashSet::new();
        for (key, pending) in &self.pending {
            if key.detection == Detection::RolloutStalled {
                continue;
            }
            let owner = owner_of(key);
            if pending.emitted {
                explained.insert(owner);
            } else {
                waiting.insert(owner);
            }
        }
        for (key, group) in rollouts {
            let Some(seen) = self.observe(now, &key, &group) else {
                continue;
            };
            if seen.emitted {
                continue;
            }
            let owner = owner_of(&key);
            if explained.contains(&owner) {
                // Handled: another incident about the Deployment was explained.
                if let Some(entry) = self.pending.get_mut(&key) {
                    entry.emitted = true;
                }
                continue;
            }
            if waiting.contains(&owner) {
                continue; // deferred
            }
            incidents.extend(self.emit(key, group, seen));
        }
        (incidents, closings)
    }

    /// Records the signals of `key` seen `now` in its pending entry, and returns the entry as it
    /// now is. `None` for an empty group. An emitted entry keeps its `first_seen`, the incident's,
    /// so that its closing matches it whatever later signals say.
    fn observe(&mut self, now: Timestamp, key: &IncidentKey, group: &[Signal]) -> Option<Seen> {
        let first = group.iter().map(|s| s.observed_at).min()?;
        let last = group.iter().map(|s| s.observed_at).max()?;
        let entry = self.pending.entry(key.clone()).or_insert(Pending {
            first_seen: first,
            last_seen: last,
            last_signal_at: now,
            pods: BTreeSet::new(),
            emitted: false,
        });
        if !entry.emitted {
            entry.first_seen = entry.first_seen.min(first);
        }
        entry.last_seen = entry.last_seen.max(last);
        entry.last_signal_at = now;
        entry
            .pods
            .extend(group.iter().filter_map(|s| s.pod.clone()));
        while entry.pods.len() > MAX_PODS {
            entry.pods.pop_last();
        }
        Some(Seen {
            first_seen: entry.first_seen,
            last_seen: entry.last_seen,
            emitted: entry.emitted,
            pods: entry.pods.clone(),
        })
    }

    /// The incident of `key`, marked as emitted, when it settled; `None` otherwise.
    fn emit(&mut self, key: IncidentKey, mut group: Vec<Signal>, seen: Seen) -> Option<Incident> {
        if group.is_empty() || !self.settled(&key, seen.first_seen, seen.last_seen, &group) {
            return None;
        }
        if let Some(entry) = self.pending.get_mut(&key) {
            entry.emitted = true;
        }
        group.sort_by(|a, b| {
            (&a.pod, &a.container, &a.reason, &a.message).cmp(&(
                &b.pod,
                &b.container,
                &b.reason,
                &b.message,
            ))
        });
        // The Pods failing now count even past the cap, so that the sample's own name is
        // normalized in the fingerprint and the explanation finds Pods that still exist.
        let mut pods = seen.pods;
        pods.extend(group.iter().filter_map(|s| s.pod.clone()));
        let sample = group.swap_remove(0);
        Some(Incident {
            fingerprint: incident_fingerprint(&key, &sample, &pods),
            owner: sample.owner.clone(),
            key,
            first_seen: seen.first_seen,
            last_seen: seen.last_seen,
            pods,
            sample,
        })
    }

    fn settled(
        &self,
        key: &IncidentKey,
        first_seen: Timestamp,
        last_seen: Timestamp,
        group: &[Signal],
    ) -> bool {
        if !settles(key, group) {
            return true;
        }
        if key.detection.is_state() {
            return last_seen.duration_since(first_seen) >= self.settle;
        }
        group.iter().any(|signal| {
            let Some((uid, series_first)) = &signal.event else {
                return false;
            };
            let seen_first = self.event_first_seen.get(uid).copied();
            let start = match (seen_first, *series_first) {
                (Some(a), Some(b)) => a.min(b),
                (a, b) => a.or(b).unwrap_or(signal.observed_at),
            };
            signal.observed_at.duration_since(start) >= self.settle
        })
    }
}

/// The fingerprint of an incident. The text it hashes is the sample's normalized message, except
/// for an image that cannot be pulled, whose message alternates between `ErrImagePull` and
/// `ImagePullBackOff`: there it is the image reference. A crash loop or an out-of-memory kill
/// alternates too, between waiting in `CrashLoopBackOff` (with the back-off message) and
/// terminated (with none), so which one the sample is depends on when kausa looked: there the
/// text is the container's name, and so it is for a container whose process cannot start (`D004`
/// with reason `RunContainerError`), whose message alternates between the runtime's and the
/// back-off's. For a stalled rollout it is the message as it is, `revision <n>`
/// or empty, since `normalize` would turn every revision into the same text. For a workload that
/// cannot create Pods or Jobs, the names of the Pods its controller tried to create (or, for a
/// CronJob, of the Job of each scheduled time) count as the incident's Pods too, and so, for a
/// failed Job, do the names of its Pods in the note (a `PodFailurePolicy` note names the Pod that
/// matched the rule, whose name changes with each scheduled time of a CronJob or each rerun of a
/// Job).
fn incident_fingerprint(key: &IncidentKey, sample: &Signal, pods: &BTreeSet<String>) -> String {
    let mut names: Vec<&str> = pods.iter().map(String::as_str).collect();
    if matches!(key.detection, Detection::PodCreate | Detection::JobFailed) {
        names.extend(generated_names(&sample.message, &key.owner_name));
    }
    let text = match key.detection {
        Detection::ImagePull => sample.image.clone().unwrap_or_default(),
        Detection::CrashLoop | Detection::OutOfMemory => {
            sample.container.clone().unwrap_or_default()
        }
        Detection::ContainerCreate if sample.reason == "RunContainerError" => {
            sample.container.clone().unwrap_or_default()
        }
        Detection::RolloutStalled => sample.message.clone(),
        _ => normalize(&sample.message, &names),
    };
    fingerprint(
        key.detection.id(),
        &key.namespace,
        &key.owner_kind,
        &key.owner_name,
        &text,
    )
}

/// The names in `message` that start with `owner` and a hyphen: the Pods a controller tried to
/// create and the API server refused (`D011`; for a CronJob, the Job `<cronjob>-<n>` of a
/// scheduled time), and the Pod a failed Job's `PodFailurePolicy` note names (`D008`:
/// `<job>-<suffix>`, or `<cronjob>-<n>-<suffix>` when the owner is the Job's CronJob). Their
/// suffix is generated (a ReplicaSet's or a Job's Pods), an ordinal (a StatefulSet's) or the
/// scheduled time (a CronJob's Jobs); a refused Pod or Job never existed, and a Job's failed Pod
/// is replaced by another name at the next run, so the name is no part of what failed. A name is
/// a run of the characters of a Kubernetes name, `[a-z0-9.-]`.
fn generated_names<'a>(message: &'a str, owner: &str) -> Vec<&'a str> {
    if owner.is_empty() {
        return Vec::new();
    }
    let prefix = format!("{owner}-");
    message
        .split(|c: char| !(c.is_ascii_lowercase() || c.is_ascii_digit() || c == '.' || c == '-'))
        .map(|word| word.trim_end_matches(['.', '-']))
        .filter(|word| word.len() > prefix.len() && word.starts_with(&prefix))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::explain::reads_logs;
    use crate::record::{ContainerRecord, MAX_TEXT_BYTES, Regarding};
    use serde_json::{Value, json};

    impl Tracker {
        /// The incidents of `tick`, for the tests that do not look at closings.
        fn incidents(&mut self, now: Timestamp, signals: Vec<Signal>) -> Vec<Incident> {
            self.tick(now, signals).0
        }
    }

    fn t(seconds: i64) -> Timestamp {
        Timestamp::from_second(1_800_000_000 + seconds).expect("a valid timestamp")
    }

    fn owner(kind: &str, name: &str) -> OwnerRef {
        OwnerRef {
            api_version: "apps/v1".into(),
            kind: kind.into(),
            name: name.into(),
            uid: format!("uid-{name}"),
        }
    }

    fn pod(name: &str, phase: &str, waiting: Option<&str>) -> PodRecord {
        PodRecord {
            namespace: "shop".into(),
            name: name.into(),
            uid: format!("uid-{name}"),
            controller: None,
            phase: Some(phase.into()),
            unschedulable: None,
            unschedulable_reason: None,
            reason: None,
            message: None,
            failed_at: None,
            node_name: None,
            service_account: None,
            image_pull_secrets: 0,
            scheduling: None,
            containers: vec![ContainerRecord {
                name: "api".into(),
                image: Some("registry.example.com/shop/api:1.4.2".into()),
                waiting_reason: waiting.map(Into::into),
                waiting_message: waiting.map(|_| format!("back-off restarting {name}")),
                last_termination_exit_code: Some(1),
                ..Default::default()
            }],
        }
    }

    fn event(uid: &str, reason: &str, kind: &str, name: &str, last: Timestamp) -> EventRecord {
        EventRecord {
            uid: uid.into(),
            reason: reason.into(),
            note: Some(format!("{reason} for {name}")),
            regarding: Regarding {
                api_version: if kind == "Job" { "batch/v1" } else { "v1" }.into(),
                kind: kind.into(),
                namespace: "shop".into(),
                name: name.into(),
                uid: None,
            },
            reporting_controller: None,
            first_seen: Some(last),
            last_seen: Some(last),
            count: 1,
        }
    }

    const SETTLE: SignedDuration = SignedDuration::from_secs(60);
    const FRESH: SignedDuration = SignedDuration::from_secs(600);

    /// Runs one check per entry, at its time and with its Pods, and returns how many incidents
    /// each check produced.
    fn checks(
        tracker: &mut Tracker,
        timeline: &[(i64, Vec<PodRecord>)],
        deploy: &OwnerRef,
    ) -> Vec<usize> {
        timeline
            .iter()
            .map(|(at, records)| {
                let views: Vec<_> = records
                    .iter()
                    .map(|record| PodView {
                        record,
                        owner: deploy,
                    })
                    .collect();
                tracker
                    .incidents(t(*at), collect_signals(&views, &[], t(*at), FRESH))
                    .len()
            })
            .collect()
    }

    #[test]
    fn crashing_replicas_are_one_incident_after_the_settle_window() {
        let deploy = owner("Deployment", "api");
        let pods = [
            pod("api-a", "Running", Some("CrashLoopBackOff")),
            pod("api-b", "Running", Some("CrashLoopBackOff")),
            pod("web-a", "Running", None),
        ];
        let views: Vec<_> = pods
            .iter()
            .map(|record| PodView {
                record,
                owner: &deploy,
            })
            .collect();
        let mut tracker = Tracker::new(SETTLE);
        assert!(
            tracker
                .incidents(t(0), collect_signals(&views, &[], t(0), FRESH))
                .is_empty()
        );
        assert!(
            tracker
                .incidents(t(30), collect_signals(&views, &[], t(30), FRESH))
                .is_empty()
        );
        let incidents = tracker.incidents(t(60), collect_signals(&views, &[], t(60), FRESH));
        assert_eq!(incidents.len(), 1);
        let incident = &incidents[0];
        assert_eq!(incident.key.detection, Detection::CrashLoop);
        assert_eq!(incident.key.owner_name, "api");
        assert_eq!(incident.pods.iter().collect::<Vec<_>>(), ["api-a", "api-b"]);
        assert_eq!(incident.sample.pod.as_deref(), Some("api-a"));
        assert_eq!(incident.first_seen, t(0));
        assert!(
            tracker
                .incidents(t(90), collect_signals(&views, &[], t(90), FRESH))
                .is_empty()
        );
    }

    #[test]
    fn a_crash_loop_that_runs_between_back_offs_is_one_incident() {
        // The kubelet restarts the container when each back-off ends: for a check it is running,
        // then it crashes and waits again, for up to five minutes.
        let deploy = owner("Deployment", "api");
        let waiting = vec![pod("api-a", "Running", Some("CrashLoopBackOff"))];
        let running = vec![pod("api-a", "Running", None)];
        let mut timeline = Vec::new();
        for cycle in 0..3 {
            let start = cycle * 305;
            for s in (0..300).step_by(5) {
                timeline.push((start + s, waiting.clone()));
            }
            timeline.push((start + 300, running.clone()));
        }
        let mut tracker = Tracker::new(SETTLE);
        let total: usize = checks(&mut tracker, &timeline, &deploy).iter().sum();
        assert_eq!(total, 1);
        // A settle window longer than one back-off still settles.
        let mut tracker = Tracker::new(SignedDuration::from_secs(600));
        let total: usize = checks(&mut tracker, &timeline, &deploy).iter().sum();
        assert_eq!(total, 1);
    }

    #[test]
    fn replicas_out_of_step_all_count() {
        // Two replicas crash out of step: at each check only one of them is in back-off.
        let deploy = owner("Deployment", "api");
        let a = pod("api-a", "Running", Some("CrashLoopBackOff"));
        let b = pod("api-b", "Running", Some("CrashLoopBackOff"));
        let mut tracker = Tracker::new(SETTLE);
        let mut found = Vec::new();
        for (i, at) in (0..=60).step_by(5).enumerate() {
            let record = if i % 2 == 0 { &a } else { &b };
            let views = [PodView {
                record,
                owner: &deploy,
            }];
            found.extend(tracker.incidents(t(at), collect_signals(&views, &[], t(at), FRESH)));
        }
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].pods.iter().collect::<Vec<_>>(), ["api-a", "api-b"]);
    }

    #[test]
    fn a_failure_that_clears_for_good_is_forgotten_and_can_settle_again() {
        let deploy = owner("Deployment", "api");
        let failing = vec![pod("api-a", "Running", Some("ImagePullBackOff"))];
        let healthy = vec![pod("api-a", "Running", None)];
        let mut tracker = Tracker::new(SETTLE);
        let produced = checks(
            &mut tracker,
            &[
                (0, failing.clone()),
                (40, healthy.clone()),  // recovered before settling
                (400, healthy),         // gone for longer than the grace period
                (410, failing.clone()), // a new first sighting
                (460, failing.clone()),
                (470, failing),
            ],
            &deploy,
        );
        assert_eq!(produced, [0, 0, 0, 0, 0, 1]);
    }

    #[test]
    fn a_single_event_does_not_settle_but_a_repeated_one_does() {
        let deploy = owner("Deployment", "api");
        let pods = [pod("api-a", "Running", None)];
        let views: Vec<_> = pods
            .iter()
            .map(|record| PodView {
                record,
                owner: &deploy,
            })
            .collect();
        let mut tracker = Tracker::new(SETTLE);
        let check = |tracker: &mut Tracker, record: &EventRecord, now: i64| {
            let ev = [EventView {
                record,
                job_owner: None,
            }];
            tracker
                .incidents(t(now), collect_signals(&views, &ev, t(now), FRESH))
                .len()
        };
        let once = event("e1", "Unhealthy", "Pod", "api-a", t(0));
        assert_eq!(check(&mut tracker, &once, 10), 0);
        assert_eq!(check(&mut tracker, &once, 300), 0);
        // The same event, updated by its series 65 seconds after kausa first saw it.
        let mut again = once.clone();
        again.last_seen = Some(t(65));
        again.count = 2;
        assert_eq!(check(&mut tracker, &again, 70), 1);
    }

    #[test]
    fn single_events_of_different_pods_do_not_add_up() {
        // A rolling update: each new Pod fails its readiness probe once while it starts.
        let deploy = owner("Deployment", "api");
        let pods = [pod("api-a", "Running", None), pod("api-b", "Running", None)];
        let views: Vec<_> = pods
            .iter()
            .map(|record| PodView {
                record,
                owner: &deploy,
            })
            .collect();
        let a = event("ea", "Unhealthy", "Pod", "api-a", t(0));
        let b = event("eb", "Unhealthy", "Pod", "api-b", t(70));
        let ev = [
            EventView {
                record: &a,
                job_owner: None,
            },
            EventView {
                record: &b,
                job_owner: None,
            },
        ];
        let mut tracker = Tracker::new(SETTLE);
        assert!(
            tracker
                .incidents(t(75), collect_signals(&views, &ev, t(75), FRESH))
                .is_empty()
        );
    }

    #[test]
    fn an_event_whose_own_series_spans_the_window_settles_at_once() {
        // kausa starts while a probe has been failing for minutes.
        let deploy = owner("Deployment", "api");
        let pods = [pod("api-a", "Running", None)];
        let views: Vec<_> = pods
            .iter()
            .map(|record| PodView {
                record,
                owner: &deploy,
            })
            .collect();
        let mut long = event("e1", "Unhealthy", "Pod", "api-a", t(300));
        long.first_seen = Some(t(0));
        long.count = 30;
        let ev = [EventView {
            record: &long,
            job_owner: None,
        }];
        let mut tracker = Tracker::new(SETTLE);
        let incidents = tracker.incidents(t(301), collect_signals(&views, &ev, t(301), FRESH));
        assert_eq!(incidents.len(), 1);
    }

    #[test]
    fn an_unschedulable_pod_settles_like_a_state() {
        let deploy = owner("Deployment", "api");
        let mut pending = pod("api-a", "Pending", None);
        pending.unschedulable = Some("0/3 nodes are available: 3 Insufficient memory.".into());
        let mut running = pending.clone();
        running.phase = Some("Running".into());
        let mut tracker = Tracker::new(SETTLE);
        let produced = checks(
            &mut tracker,
            &[
                (0, vec![pending.clone()]),
                (30, vec![pending.clone()]),
                (65, vec![pending]),
            ],
            &deploy,
        );
        assert_eq!(produced, [0, 0, 1]);
        // A running Pod is not unschedulable, whatever stale condition it carries.
        let views = [PodView {
            record: &running,
            owner: &deploy,
        }];
        assert!(collect_signals(&views, &[], t(0), FRESH).is_empty());
    }

    #[test]
    fn a_failed_job_is_an_incident_at_once_about_its_cronjob() {
        let cron = OwnerRef {
            api_version: "batch/v1".into(),
            kind: "CronJob".into(),
            name: "report".into(),
            uid: "uid-report".into(),
        };
        let failed = event("ej", "BackoffLimitExceeded", "Job", "report-29000000", t(0));
        let ev = [EventView {
            record: &failed,
            job_owner: Some(&cron),
        }];
        let mut tracker = Tracker::new(SETTLE);
        let incidents = tracker.incidents(t(1), collect_signals(&[], &ev, t(1), FRESH));
        assert_eq!(incidents.len(), 1);
        assert_eq!(incidents[0].key.owner_kind, "CronJob");
        assert_eq!(incidents[0].key.detection, Detection::JobFailed);
        assert!(incidents[0].pods.is_empty());
    }

    #[test]
    fn an_event_dated_in_the_future_counts_as_now() {
        let failed = event("ej", "BackoffLimitExceeded", "Job", "report-1", t(10_000));
        let ev = [EventView {
            record: &failed,
            job_owner: None,
        }];
        let signals = collect_signals(&[], &ev, t(0), FRESH);
        assert_eq!(signals[0].observed_at, t(0));
    }

    #[test]
    fn the_fingerprint_does_not_depend_on_the_pod_or_the_back_off() {
        let deploy = owner("Deployment", "api");
        let run = |name: &str, waiting: &str, message: &str| {
            let mut record = pod(name, "Running", Some(waiting));
            record.containers[0].waiting_message = Some(message.to_owned());
            let views = [PodView {
                record: &record,
                owner: &deploy,
            }];
            let mut tracker = Tracker::new(SignedDuration::ZERO);
            tracker.incidents(t(0), collect_signals(&views, &[], t(0), FRESH))[0]
                .fingerprint
                .clone()
        };
        assert_eq!(
            run(
                "api-1-a",
                "CrashLoopBackOff",
                "back-off 40s restarting failed container=api pod=api-1-a"
            ),
            run(
                "api-1-b",
                "CrashLoopBackOff",
                "back-off 5m0s restarting failed container=api pod=api-1-b"
            ),
        );
        // ErrImagePull and ImagePullBackOff are the same failure of the same image.
        assert_eq!(
            run("api-1-a", "ErrImagePull", "rpc error: code = NotFound"),
            run("api-1-a", "ImagePullBackOff", "Back-off pulling image"),
        );
        // Between restarts the same crash loop is a terminated container with no message, and an
        // out-of-memory kill is the same whether its container is waiting or terminated.
        let terminated = |reason: &str, last: Option<&str>| {
            let mut record = pod("api-1-a", "Running", None);
            record.containers[0].restart_count = 3;
            record.containers[0].terminated_reason = Some(reason.to_owned());
            record.containers[0].last_termination_reason = last.map(str::to_owned);
            let views = [PodView {
                record: &record,
                owner: &deploy,
            }];
            let mut tracker = Tracker::new(SignedDuration::ZERO);
            let incident = &tracker.incidents(t(0), collect_signals(&views, &[], t(0), FRESH))[0];
            (incident.key.detection, incident.fingerprint.clone())
        };
        let waiting = run(
            "api-1-a",
            "CrashLoopBackOff",
            "back-off 40s restarting failed container=api pod=api-1-a",
        );
        assert_eq!(
            terminated("Error", None),
            (Detection::CrashLoop, waiting.clone())
        );
        let mut oom = pod("api-1-a", "Running", Some("CrashLoopBackOff"));
        oom.containers[0].last_termination_reason = Some("OOMKilled".into());
        let views = [PodView {
            record: &oom,
            owner: &deploy,
        }];
        let mut tracker = Tracker::new(SignedDuration::ZERO);
        let waiting_oom = &tracker.incidents(t(0), collect_signals(&views, &[], t(0), FRESH))[0];
        assert_eq!(waiting_oom.key.detection, Detection::OutOfMemory);
        assert_eq!(
            terminated("OOMKilled", None),
            (Detection::OutOfMemory, waiting_oom.fingerprint.clone())
        );
    }

    // The shapes below follow what the kubelet and the scheduler wrote on kind (Kubernetes 1.37,
    // 2026-10-28); names, quantities and identifiers are invented.

    /// The kubelet's message when a Pod's containers outgrow their `ephemeral-storage` limits.
    const LIMIT: &str =
        "Pod ephemeral local storage usage exceeds the total limit of containers 50Mi. ";
    /// The kubelet's message when an `emptyDir` outgrows its `sizeLimit`.
    const EMPTY_DIR: &str = "Usage of EmptyDir volume \"scratch\" exceeds the limit \"20Mi\". ";
    /// The kubelet's message when it evicts a Pod to relieve node pressure.
    const PRESSURE: &str = "The node was low on resource: ephemeral-storage. Threshold quantity: \
        14711Mi, available: 14523Mi. Container cache was using 48Ki, request is 0, has larger \
        consumption of ephemeral-storage. ";
    /// The kubelet's message when it refuses a new Pod on a node under pressure (also reason
    /// `Evicted`): a consequence of the node's state, not of the workload.
    const REJECTED: &str = "Pod was rejected: The node had condition: [DiskPressure]. ";
    /// The kubelet's message for a Pod past its `activeDeadlineSeconds`.
    const DEADLINE: &str = "Pod was active on the node longer than the specified deadline";

    /// A Pod record reduced from a whole Pod, the way the watch delivers it.
    fn record_of(pod: Value) -> PodRecord {
        let pod = serde_json::from_value(pod).expect("the fixture is a valid Pod");
        PodRecord::from_pod(&pod).expect("a complete Pod")
    }

    /// A Pod of the Deployment `cache` that the kubelet failed at `t(at)` with `reason` and
    /// `message`: phase `Failed`, its container terminated `Error` with exit code 137 after
    /// `restarts` restarts, and `Ready` turned `False` for `PodFailed` at the same time.
    fn failed_pod(name: &str, reason: &str, message: &str, restarts: i32, at: i64) -> Value {
        let (started, at) = (t(at - 20).to_string(), t(at).to_string());
        let last_state = if restarts > 0 {
            json!({"terminated": {"reason": "Error", "exitCode": 1}})
        } else {
            json!({})
        };
        json!({
            "apiVersion": "v1",
            "kind": "Pod",
            "metadata": {
                "name": name,
                "namespace": "shop",
                "uid": format!("uid-{name}"),
                "ownerReferences": [{"apiVersion": "apps/v1", "kind": "ReplicaSet",
                                     "name": "cache-6b7f9d8c5d", "uid": "uid-cache-rs",
                                     "controller": true}]
            },
            "spec": {
                "nodeName": "worker-2",
                "containers": [{"name": "cache", "image": "busybox:1.37",
                                "resources": {"limits": {"ephemeral-storage": "50Mi"}}}]
            },
            "status": {
                "phase": "Failed",
                "reason": reason,
                "message": message,
                "conditions": [
                    {"type": "PodReadyToStartContainers", "status": "False",
                     "lastTransitionTime": at},
                    {"type": "Initialized", "status": "True", "lastTransitionTime": started},
                    {"type": "Ready", "status": "False", "reason": "PodFailed",
                     "lastTransitionTime": at},
                    {"type": "ContainersReady", "status": "False", "reason": "PodFailed",
                     "lastTransitionTime": at},
                    {"type": "PodScheduled", "status": "True", "lastTransitionTime": started}
                ],
                "containerStatuses": [{
                    "name": "cache", "image": "busybox:1.37", "imageID": "", "ready": false,
                    "restartCount": restarts,
                    "state": {"terminated": {"reason": "Error", "exitCode": 137,
                                             "startedAt": started, "finishedAt": at}},
                    "lastState": last_state
                }]
            }
        })
    }

    /// A Pod of the Deployment `db` still `Pending`, whose `PodScheduled` condition is `False`
    /// for `reason` with `message`.
    fn unscheduled_pod(name: &str, reason: &str, message: &str) -> Value {
        json!({
            "apiVersion": "v1",
            "kind": "Pod",
            "metadata": {"name": name, "namespace": "shop", "uid": format!("uid-{name}")},
            "spec": {"containers": [{"name": "db", "image": "busybox:1.37"}]},
            "status": {
                "phase": "Pending",
                "conditions": [{"type": "PodScheduled", "status": "False", "reason": reason,
                                "message": message,
                                "lastTransitionTime": t(0).to_string()}]
            }
        })
    }

    /// The signals of `records`, all correlated to the Deployment `cache`, at `now`.
    fn state_signals(records: &[PodRecord], now: Timestamp) -> Vec<Signal> {
        let deploy = owner("Deployment", "cache");
        let views: Vec<_> = records
            .iter()
            .map(|record| PodView {
                record,
                owner: &deploy,
            })
            .collect();
        collect_signals(&views, &[], now, FRESH)
    }

    fn ids(signals: &[Signal]) -> Vec<&'static str> {
        signals.iter().map(|s| s.key.detection.id()).collect()
    }

    #[test]
    fn a_failed_pod_is_never_a_crash_loop() {
        // On kind, a container that had restarted once and was then evicted for its
        // ephemeral-storage limit was reported as D001 with exit code 137, for every replacement
        // Pod, and the incident never cleared. A Pod past its deadline after a restart has the
        // same container state.
        for (reason, message) in [("Evicted", LIMIT), ("DeadlineExceeded", DEADLINE)] {
            let failed = record_of(failed_pod("cache-a", reason, message, 1, -30));
            let found = ids(&state_signals(&[failed], t(0)));
            assert!(!found.contains(&"D001"), "{reason}: {found:?}");
        }
        // The same container state in a Pod that still runs is the crash loop.
        let mut running = failed_pod("cache-a", "Evicted", LIMIT, 1, -30);
        running["status"]["phase"] = json!("Running");
        let status = running["status"].as_object_mut().expect("a status");
        status.remove("reason");
        status.remove("message");
        assert_eq!(ids(&state_signals(&[record_of(running)], t(0))), ["D001"]);
        // A Job's Pod that failed for good with an out-of-memory kill is still D003.
        let mut oom = failed_pod("report-a", "Evicted", LIMIT, 0, -30);
        let status = oom["status"].as_object_mut().expect("a status");
        status.remove("reason");
        status.remove("message");
        oom["status"]["containerStatuses"][0]["state"]["terminated"]["reason"] = json!("OOMKilled");
        assert_eq!(ids(&state_signals(&[record_of(oom)], t(0))), ["D003"]);
    }

    #[test]
    fn an_evicted_pod_is_a_d009_state_that_reads_no_logs() {
        for message in [LIMIT, EMPTY_DIR, PRESSURE] {
            let evicted = record_of(failed_pod("cache-a", "Evicted", message, 0, -30));
            let signals = state_signals(&[evicted], t(0));
            assert_eq!(ids(&signals), ["D009"], "{message}");
            let signal = &signals[0];
            assert_eq!(signal.reason, "Evicted");
            assert!(
                signal.message.contains(message.trim()),
                "the status message is the signal's message: {:?}",
                signal.message
            );
            assert_eq!(signal.pod.as_deref(), Some("cache-a"));
            assert_eq!(signal.key.owner_name, "cache");
            // A state read from the Pod at every check; the evicted container's log is gone.
            assert!(signal.key.detection.is_state());
            assert!(!reads_logs(signal.key.detection));
        }
        // Not an eviction incident: the kubelet refusing a new Pod on a node under pressure (the
        // conditions are fresh, so only the message tells it apart), and a Pod past its deadline.
        let mut rejected = failed_pod("cache-b", "Evicted", REJECTED, 0, -30);
        let status = rejected["status"].as_object_mut().expect("a status");
        status.remove("containerStatuses");
        assert!(state_signals(&[record_of(rejected)], t(0)).is_empty());
        let deadline = record_of(failed_pod("cache-c", "DeadlineExceeded", DEADLINE, 0, -30));
        assert!(!ids(&state_signals(&[deadline], t(0))).contains(&"D009"));
    }

    #[test]
    fn only_a_recent_eviction_is_a_signal() {
        // Evicted Pods are not deleted: they stay in phase Failed for days. An old eviction must
        // not become an incident again each time kausa starts.
        let recent = record_of(failed_pod("cache-a", "Evicted", LIMIT, 0, -30));
        assert_eq!(ids(&state_signals(&[recent], t(0))), ["D009"]);
        let three_days = 3 * 24 * 3600;
        let old = record_of(failed_pod("cache-a", "Evicted", LIMIT, 0, -three_days));
        assert!(state_signals(&[old], t(0)).is_empty());
    }

    #[test]
    fn evictions_of_one_workload_are_one_incident() {
        // The ReplicaSet replaces each evicted Pod and the replacement is evicted again, every
        // 15 to 20 seconds; these containers had restarted once first.
        let pods: Vec<_> = [("cache-a", 0), ("cache-b", 20), ("cache-c", 40)]
            .into_iter()
            .map(|(name, at)| record_of(failed_pod(name, "Evicted", LIMIT, 1, at)))
            .collect();
        let mut tracker = Tracker::new(SETTLE);
        let mut found = Vec::new();
        for at in [40, 75, 110] {
            found.extend(tracker.incidents(t(at), state_signals(&pods, t(at))));
        }
        let found_ids: Vec<_> = found.iter().map(|i| i.key.detection.id()).collect();
        assert_eq!(found_ids, ["D009"]);
        assert_eq!(
            found[0].pods.iter().collect::<Vec<_>>(),
            ["cache-a", "cache-b", "cache-c"]
        );
        assert_eq!(found[0].key.owner_name, "cache");
    }

    #[test]
    fn a_failure_keeps_at_most_max_pods_names() {
        // A Deployment whose new Pods fail too: the ReplicaSet replaces one every 5 seconds,
        // through a settle window of 10 minutes and for as long again after the incident.
        let deploy = owner("Deployment", "api");
        let failing = |i: i64| {
            let mut record = pod(&format!("api-{i:03}"), "Pending", None);
            record.containers[0].waiting_reason = Some("CreateContainerConfigError".into());
            record.containers[0].waiting_message = Some(format!("secret not found for api-{i:03}"));
            record
        };
        let settle = SignedDuration::from_secs(600);
        let timeline: Vec<_> = (0..=240).map(|i| (5 * i, vec![failing(i)])).collect();
        let mut tracker = Tracker::new(settle);
        assert_eq!(
            checks(&mut tracker, &timeline[..120], &deploy),
            [0; 120],
            "nothing settles before the window"
        );
        let views = [PodView {
            record: &timeline[120].1[0],
            owner: &deploy,
        }];
        let found = tracker.incidents(t(600), collect_signals(&views, &[], t(600), FRESH));
        assert_eq!(found.len(), 1);
        let incident = &found[0];
        assert_eq!(incident.key.detection.id(), "D004");
        // The first 100 names in order, and the Pod failing now, which is the sample.
        let mut expected: Vec<_> = (0..100).map(|i| format!("api-{i:03}")).collect();
        expected.push("api-120".into());
        assert_eq!(
            incident.pods.iter().collect::<Vec<_>>(),
            expected.iter().collect::<Vec<_>>()
        );
        assert_eq!(incident.sample.pod.as_deref(), Some("api-120"));
        // The fingerprint is the one of the same failure in a single Pod.
        let mut small = Tracker::new(settle);
        let one: Vec<_> = (0..=120).map(|i| (5 * i, vec![failing(7)])).collect();
        let small_found: Vec<_> = one
            .iter()
            .flat_map(|(at, records)| {
                let views: Vec<_> = records
                    .iter()
                    .map(|record| PodView {
                        record,
                        owner: &deploy,
                    })
                    .collect();
                small.incidents(t(*at), collect_signals(&views, &[], t(*at), FRESH))
            })
            .collect();
        assert_eq!(small_found.len(), 1);
        assert_eq!(small_found[0].pods.len(), 1);
        assert_eq!(incident.fingerprint, small_found[0].fingerprint);
        // While the failure lasts, the names stop growing at the cap.
        assert_eq!(
            checks(&mut tracker, &timeline[121..], &deploy),
            [0; 120],
            "one incident while the failure lasts"
        );
        let pending: Vec<_> = tracker.pending.values().map(|p| p.pods.len()).collect();
        assert_eq!(pending, [MAX_PODS]);
    }

    #[test]
    fn the_eviction_message_is_bounded() {
        let long = format!("{LIMIT}{}", "x".repeat(4 * MAX_TEXT_BYTES));
        let evicted = record_of(failed_pod("cache-a", "Evicted", &long, 0, -30));
        let signals = state_signals(&[evicted], t(0));
        assert_eq!(ids(&signals), ["D009"]);
        assert!(signals[0].message.len() <= MAX_TEXT_BYTES);
    }

    #[test]
    fn a_pod_the_scheduler_failed_on_is_unschedulable() {
        // A claim the scheduler cannot bind in PreBind (a ReadWriteMany claim on a
        // WaitForFirstConsumer class): the Pod stayed Pending for 25 minutes with this condition.
        let message =
            "running PreBind plugin \"VolumeBinding\": binding volumes: context deadline exceeded";
        let pending = record_of(unscheduled_pod("db-a", "SchedulerError", message));
        let signals = state_signals(std::slice::from_ref(&pending), t(0));
        assert_eq!(ids(&signals), ["D005"]);
        assert_eq!(signals[0].reason, "SchedulerError");
        assert_eq!(signals[0].message, message);
        // It settles like a state.
        let deploy = owner("Deployment", "db");
        let mut tracker = Tracker::new(SETTLE);
        let timeline = [
            (0, vec![pending.clone()]),
            (30, vec![pending.clone()]),
            (65, vec![pending]),
        ];
        assert_eq!(checks(&mut tracker, &timeline, &deploy), [0, 0, 1]);
        // A Pod held on purpose by its scheduling gates is not a failure.
        let gated = record_of(unscheduled_pod(
            "db-b",
            "SchedulingGated",
            "Scheduling is blocked due to non-empty scheduling gates",
        ));
        assert!(state_signals(&[gated], t(0)).is_empty());
    }

    #[test]
    fn a_sandbox_that_cannot_be_created_settles_like_an_event() {
        // A RuntimeClass whose handler the nodes do not have: the Pod waits in ContainerCreating,
        // which matches no state, and the kubelet keeps updating one Warning event.
        let deploy = owner("Deployment", "api");
        let pods = [pod("api-a", "Pending", Some("ContainerCreating"))];
        let views: Vec<_> = pods
            .iter()
            .map(|record| PodView {
                record,
                owner: &deploy,
            })
            .collect();
        let mut once = event("es", "FailedCreatePodSandBox", "Pod", "api-a", t(0));
        once.reporting_controller = Some("kubelet".into());
        once.note = Some(format!(
            "Failed to create pod sandbox: rpc error: code = Unknown desc = unable to get OCI \
             runtime for sandbox \"{}\": no runtime for \"no-such-handler\" is configured",
            "0123456789abcdef".repeat(4)
        ));
        let check = |tracker: &mut Tracker, record: &EventRecord, now: i64| {
            let ev = [EventView {
                record,
                job_owner: None,
            }];
            tracker.incidents(t(now), collect_signals(&views, &ev, t(now), FRESH))
        };
        let ev = [EventView {
            record: &once,
            job_owner: None,
        }];
        let signals = collect_signals(&views, &ev, t(10), FRESH);
        assert_eq!(ids(&signals), ["D010"]);
        let detection = signals[0].key.detection;
        assert!(detection.settles());
        assert!(!detection.is_state());
        assert!(!reads_logs(detection));
        // One event does not settle; the same event updated a settle window later does.
        let mut tracker = Tracker::new(SETTLE);
        assert!(check(&mut tracker, &once, 10).is_empty());
        let mut again = once.clone();
        again.last_seen = Some(t(65));
        again.count = 2;
        let incidents = check(&mut tracker, &again, 70);
        assert_eq!(incidents.len(), 1);
        assert_eq!(incidents[0].key.detection.id(), "D010");
        assert_eq!(incidents[0].key.owner_name, "api");
        assert_eq!(incidents[0].pods.iter().collect::<Vec<_>>(), ["api-a"]);
    }

    #[test]
    fn the_age_bound_of_an_eviction_is_the_event_freshness() {
        // A failure time exactly at the freshness is still recent, one second older is not, and a
        // failure time ahead of kausa's clock counts as now.
        let at = |seconds: i64| record_of(failed_pod("cache-a", "Evicted", LIMIT, 0, seconds));
        let fresh = FRESH.as_secs();
        assert_eq!(ids(&state_signals(&[at(-fresh)], t(0))), ["D009"]);
        assert!(state_signals(&[at(-fresh - 1)], t(0)).is_empty());
        assert_eq!(ids(&state_signals(&[at(120)], t(0))), ["D009"]);
    }

    #[test]
    fn an_eviction_with_no_failure_time_is_no_signal() {
        // The failure time comes from the Ready condition's last transition or a container's
        // finish time. With neither, kausa cannot tell a new eviction from one days old.
        let mut timeless = failed_pod("cache-a", "Evicted", LIMIT, 0, -30);
        let status = timeless["status"].as_object_mut().expect("a status");
        status.remove("conditions");
        status.remove("containerStatuses");
        assert!(state_signals(&[record_of(timeless)], t(0)).is_empty());
        // A container the kubelet could no longer find has no finish time; the Ready condition's
        // last transition is enough.
        let mut unknown = failed_pod("cache-a", "Evicted", PRESSURE, 0, -30);
        let terminated = &mut unknown["status"]["containerStatuses"][0]["state"]["terminated"];
        terminated["reason"] = json!("ContainerStatusUnknown");
        terminated
            .as_object_mut()
            .expect("a terminated state")
            .remove("finishedAt");
        assert_eq!(ids(&state_signals(&[record_of(unknown)], t(0))), ["D009"]);
    }

    #[test]
    fn rejected_pods_do_not_join_the_eviction_incident() {
        // On a node under pressure the kubelet evicts one Pod and then refuses its replacements
        // (also reason Evicted); the incident counts only the eviction.
        let mut pods = vec![record_of(failed_pod("cache-a", "Evicted", PRESSURE, 0, 0))];
        for name in ["cache-b", "cache-c", "cache-d"] {
            let mut rejected = failed_pod(name, "Evicted", REJECTED, 0, 5);
            let status = rejected["status"].as_object_mut().expect("a status");
            status.remove("containerStatuses");
            pods.push(record_of(rejected));
        }
        let mut tracker = Tracker::new(SETTLE);
        let mut found = Vec::new();
        for at in [5, 40, 70] {
            found.extend(tracker.incidents(t(at), state_signals(&pods, t(at))));
        }
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].key.detection.id(), "D009");
        assert_eq!(found[0].pods.iter().collect::<Vec<_>>(), ["cache-a"]);
    }

    #[test]
    fn an_eviction_is_explained_once_and_not_again_after_a_restart() {
        // One eviction: it settles once while it is recent, and a fresh process (a new tracker)
        // that starts after the freshness raises nothing for the same Pod.
        let evicted = record_of(failed_pod("cache-a", "Evicted", LIMIT, 0, 0));
        let deploy = owner("Deployment", "cache");
        let mut tracker = Tracker::new(SETTLE);
        let timeline: Vec<_> = [0, 65, 300, 600, 700, 1000]
            .into_iter()
            .map(|at| (at, vec![evicted.clone()]))
            .collect();
        assert_eq!(checks(&mut tracker, &timeline, &deploy), [0, 1, 0, 0, 0, 0]);
        let mut restarted = Tracker::new(SETTLE);
        let later: Vec<_> = [601, 700]
            .into_iter()
            .map(|at| (at, vec![evicted.clone()]))
            .collect();
        assert_eq!(checks(&mut restarted, &later, &deploy), [0, 0]);
    }

    #[test]
    fn a_scheduler_error_counts_only_while_the_pod_is_pending() {
        let message =
            "running PreBind plugin \"VolumeBinding\": binding volumes: context deadline exceeded";
        let mut stale = unscheduled_pod("db-a", "SchedulerError", message);
        stale["status"]["phase"] = json!("Running");
        assert!(state_signals(&[record_of(stale)], t(0)).is_empty());
    }

    // Acceptance tests for `D011`, `D012` and `D013`, written before the code. Their events are
    // about the object that fails, never about a Pod: `collect_signals` keys them on the top-level
    // owner the event view carries (the Deployment of a ReplicaSet and the CronJob of a Job, which
    // `run.rs` resolves through `owner.rs`, as it does for `D008`) or, without one, on the object
    // itself, and needs no Pod. The shapes follow what the controllers wrote on kind (Kubernetes
    // 1.37, 2026-10-28); names and numbers are invented.

    /// A Warning event about the object `(api_version, kind, name)` in `shop`, whose series ran
    /// from `first` to `last` with `count` occurrences.
    fn event_about(
        uid: &str,
        (api_version, kind, name): (&str, &str, &str),
        reason: &str,
        note: &str,
        (first, last, count): (Timestamp, Timestamp, i32),
    ) -> EventRecord {
        EventRecord {
            uid: uid.into(),
            reason: reason.into(),
            note: Some(note.into()),
            regarding: Regarding {
                api_version: api_version.into(),
                kind: kind.into(),
                namespace: "shop".into(),
                name: name.into(),
                uid: Some(format!("uid-{name}")),
            },
            reporting_controller: None,
            first_seen: Some(first),
            last_seen: Some(last),
            count,
        }
    }

    /// The views of events, each with the top-level owner it was resolved to, if any.
    fn views(events: &[(EventRecord, Option<OwnerRef>)]) -> Vec<EventView<'_>> {
        events
            .iter()
            .map(|(record, owner)| EventView {
                record,
                job_owner: owner.as_ref(),
            })
            .collect()
    }

    /// The API server's refusal of a Pod by a ResourceQuota, as the controllers write it.
    fn quota_refusal(pod: &str) -> String {
        format!(
            "Error creating: pods \"{pod}\" is forbidden: exceeded quota: compute-budget, \
             requested: pods=1, used: pods=3, limited: pods=3"
        )
    }

    const COMBINED: &str = "(combined from similar events): ";
    const REPLICASET: (&str, &str, &str) = ("apps/v1", "ReplicaSet", "checkout-7fffb9bf5c");
    const CLAIM: (&str, &str, &str) = ("v1", "PersistentVolumeClaim", "orders-data");
    const NO_CLASS: &str = r#"storageclass.storage.k8s.io "fast-ssd" not found"#;

    fn cronjob(name: &str) -> OwnerRef {
        OwnerRef {
            api_version: "batch/v1".into(),
            kind: "CronJob".into(),
            name: name.into(),
            uid: format!("uid-{name}"),
        }
    }

    #[test]
    fn a_replicaset_that_cannot_create_pods_is_one_incident_about_its_deployment() {
        let deploy = owner("Deployment", "checkout");
        // The first refusals are separate events, one per generated Pod name: they never add up.
        let mut events: Vec<_> = [(0, "d98v6"), (2, "7frqt"), (4, "k2m4p"), (6, "x8w2n")]
            .into_iter()
            .map(|(at, suffix)| {
                let note = quota_refusal(&format!("checkout-7fffb9bf5c-{suffix}"));
                let event = event_about(
                    &format!("e-{suffix}"),
                    REPLICASET,
                    "FailedCreate",
                    &note,
                    (t(at), t(at), 1),
                );
                (event, Some(deploy.clone()))
            })
            .collect();
        let mut tracker = Tracker::new(SETTLE);
        let mut check = |events: &[(EventRecord, Option<OwnerRef>)], now: i64| {
            tracker.incidents(t(now), collect_signals(&[], &views(events), t(now), FRESH))
        };
        assert!(check(&events, 10).is_empty());
        // Then client-go folds them into one event that it keeps updating; it settles once its
        // series spans the settle window.
        let combined = |last: i64, count: i32| {
            let note = format!("{COMBINED}{}", quota_refusal("checkout-7fffb9bf5c-b6n3s"));
            let event = event_about(
                "e-combined",
                REPLICASET,
                "FailedCreate",
                &note,
                (t(20), t(last), count),
            );
            (event, Some(deploy.clone()))
        };
        events.push(combined(20, 2));
        assert!(check(&events, 20).is_empty());
        events.pop();
        events.push(combined(85, 9));
        let incidents = check(&events, 90);
        assert_eq!(incidents.len(), 1, "{incidents:?}");
        let incident = &incidents[0];
        assert_eq!(incident.key.detection.id(), "D011");
        assert_eq!(
            (
                incident.key.owner_kind.as_str(),
                incident.key.owner_name.as_str()
            ),
            ("Deployment", "checkout")
        );
        assert_eq!(incident.owner, deploy);
        assert!(incident.pods.is_empty());
        assert_eq!(incident.sample.reason, "FailedCreate");
        assert_eq!(incident.sample.pod, None);
        // Once a settle window has passed, the incident is not raised again while it lasts.
        assert!(check(&events, 95).is_empty());
    }

    #[test]
    fn an_event_about_a_controller_names_its_owner_or_the_controller_itself() {
        let deploy = owner("Deployment", "checkout");
        let statefulset = "Create Pod db-0 in StatefulSet db failed error: pods \"db-0\" is \
                           forbidden: exceeded quota: compute-budget, requested: pods=1, used: \
                           pods=3, limited: pods=3";
        let pod_security = "Error creating: pods \"node-agent-x7k2p\" is forbidden: violates \
                            PodSecurity \"restricted:latest\": privileged (container \"collector\" \
                            must not set securityContext.privileged=true)";
        let cases = [
            // A ReplicaSet resolved to its Deployment, and one whose lookup failed.
            (
                REPLICASET,
                quota_refusal("checkout-7fffb9bf5c-d98v6"),
                Some(deploy.clone()),
                ("apps/v1", "Deployment", "checkout"),
            ),
            (
                REPLICASET,
                quota_refusal("checkout-7fffb9bf5c-d98v6"),
                None,
                ("apps/v1", "ReplicaSet", "checkout-7fffb9bf5c"),
            ),
            // A Job resolved to its CronJob.
            (
                ("batch/v1", "Job", "report-29000000"),
                quota_refusal("report-29000000-m4q9z"),
                Some(cronjob("report")),
                ("batch/v1", "CronJob", "report"),
            ),
            // StatefulSets and DaemonSets are top-level owners, named from the event alone.
            (
                ("apps/v1", "StatefulSet", "db"),
                statefulset.to_owned(),
                None,
                ("apps/v1", "StatefulSet", "db"),
            ),
            (
                ("apps/v1", "DaemonSet", "node-agent"),
                pod_security.to_owned(),
                None,
                ("apps/v1", "DaemonSet", "node-agent"),
            ),
        ];
        for (about, note, resolved, (api_version, kind, name)) in cases {
            let events = [(
                event_about("e1", about, "FailedCreate", &note, (t(0), t(0), 1)),
                resolved,
            )];
            let signals = collect_signals(&[], &views(&events), t(1), FRESH);
            assert_eq!(ids(&signals), ["D011"], "{about:?}");
            let signal = &signals[0];
            assert_eq!(
                (
                    signal.key.owner_kind.as_str(),
                    signal.key.owner_name.as_str()
                ),
                (kind, name),
                "{about:?}"
            );
            assert_eq!(signal.owner.api_version, api_version, "{about:?}");
            assert_eq!(signal.owner.uid, format!("uid-{name}"), "{about:?}");
            assert_eq!(signal.pod, None);
            assert_eq!(signal.message, note);
        }
    }

    #[test]
    fn the_d011_fingerprint_does_not_depend_on_the_generated_pod_name() {
        // Each refusal names the Pod the controller tried to create, a name the API server
        // generated and nobody will see again; the aggregated event adds the prefix. The same
        // refusal must keep one fingerprint, so that an incident that clears while the
        // controller backs off and comes back reuses its explanation.
        let fingerprint = |about, owner: Option<OwnerRef>, note: &str| {
            let events = [(
                event_about("e1", about, "FailedCreate", note, (t(0), t(0), 1)),
                owner,
            )];
            let mut tracker = Tracker::new(SignedDuration::ZERO);
            tracker
                .incidents(t(0), collect_signals(&[], &views(&events), t(0), FRESH))
                .first()
                .expect("a D011 incident")
                .fingerprint
                .clone()
        };
        let deploy = Some(owner("Deployment", "checkout"));
        let job = ("batch/v1", "Job", "report-29000000");
        let daemonset = ("apps/v1", "DaemonSet", "node-agent");
        for (about, owner, a, b) in [
            (
                REPLICASET,
                deploy.clone(),
                "checkout-7fffb9bf5c-d98v6",
                "checkout-7fffb9bf5c-7frqt",
            ),
            (
                job,
                Some(cronjob("report")),
                "report-29000000-x7k2p",
                "report-29000000-m4q9z",
            ),
            (daemonset, None, "node-agent-x7k2p", "node-agent-b2c4d"),
        ] {
            assert_eq!(
                fingerprint(about, owner.clone(), &quota_refusal(a)),
                fingerprint(about, owner, &format!("{COMBINED}{}", quota_refusal(b))),
                "{about:?}"
            );
        }
        // A different refusal of the same workload is a different failure.
        let pod_security = "Error creating: pods \"checkout-7fffb9bf5c-d98v6\" is forbidden: \
                            violates PodSecurity \"restricted:latest\": privileged (container \
                            \"api\" must not set securityContext.privileged=true)";
        assert_ne!(
            fingerprint(
                REPLICASET,
                deploy.clone(),
                &quota_refusal("checkout-7fffb9bf5c-d98v6")
            ),
            fingerprint(REPLICASET, deploy, pod_security)
        );
    }

    #[test]
    fn a_claim_that_cannot_be_provisioned_is_an_incident_about_the_claim() {
        // A claim whose StorageClass does not exist: the PersistentVolume controller updates one
        // event about every 15 seconds. No Pod has to use the claim.
        let mut tracker = Tracker::new(SETTLE);
        let mut check = |last: i64, count: i32| {
            let events = [(
                event_about(
                    "e1",
                    CLAIM,
                    "ProvisioningFailed",
                    NO_CLASS,
                    (t(0), t(last), count),
                ),
                None,
            )];
            tracker.incidents(
                t(last + 1),
                collect_signals(&[], &views(&events), t(last + 1), FRESH),
            )
        };
        assert!(check(0, 1).is_empty());
        let incidents = check(75, 6);
        assert_eq!(incidents.len(), 1, "{incidents:?}");
        let incident = &incidents[0];
        assert_eq!(incident.key.detection.id(), "D012");
        assert_eq!(
            (
                incident.key.owner_kind.as_str(),
                incident.key.owner_name.as_str()
            ),
            ("PersistentVolumeClaim", "orders-data")
        );
        assert_eq!(
            (
                incident.owner.api_version.as_str(),
                incident.owner.uid.as_str()
            ),
            ("v1", "uid-orders-data")
        );
        assert!(incident.pods.is_empty());
        // An external provisioner that backs off stops updating its event while the claim stays
        // Pending: after the freshness the event is no signal, like any other.
        let silent = [(
            event_about(
                "e2",
                CLAIM,
                "ProvisioningFailed",
                "failed to provision volume with StorageClass \"fast-ssd\": NodePath only \
                 supports ReadWriteOnce and ReadWriteOncePod (1.22+) access modes",
                (t(0), t(0), 8),
            ),
            None,
        )];
        assert!(collect_signals(&[], &views(&silent), t(601), FRESH).is_empty());
    }

    #[test]
    fn an_unbound_claim_explains_the_claim_and_the_workload_apart() {
        // A Deployment whose Pod mounts a claim with an unknown StorageClass: the Pod cannot be
        // scheduled (D005, on the Deployment) and the claim cannot be provisioned (D012, on the
        // claim). They are two incidents about two objects, each Event on the object it explains:
        // kausa does not record which claims a Pod mounts, and an external provisioner's event
        // goes quiet while the Pod's condition holds (docs/reference/rules.md).
        let deploy = owner("Deployment", "orders");
        let mut pending = pod("orders-7c9d5b8f6-q4w2e", "Pending", None);
        pending.unschedulable = Some(
            "0/3 nodes are available: pod has unbound immediate PersistentVolumeClaims. \
             preemption: 0/3 nodes are available: 3 Preemption is not helpful for scheduling."
                .into(),
        );
        let pods = [PodView {
            record: &pending,
            owner: &deploy,
        }];
        let mut tracker = Tracker::new(SETTLE);
        let mut produced = Vec::new();
        for (at, count) in [(0, 1), (30, 3), (65, 5)] {
            let events = [(
                event_about(
                    "e1",
                    CLAIM,
                    "ProvisioningFailed",
                    NO_CLASS,
                    (t(0), t(at), count),
                ),
                None,
            )];
            produced.extend(
                tracker.incidents(t(at), collect_signals(&pods, &views(&events), t(at), FRESH)),
            );
        }
        let mut keys: Vec<_> = produced
            .iter()
            .map(|i| {
                (
                    i.key.detection.id(),
                    i.key.owner_kind.as_str(),
                    i.key.owner_name.as_str(),
                )
            })
            .collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            [
                ("D005", "Deployment", "orders"),
                ("D012", "PersistentVolumeClaim", "orders-data")
            ]
        );
    }

    #[test]
    fn an_autoscaler_that_cannot_get_metrics_is_one_incident_per_autoscaler() {
        // No metrics API: the controller updates FailedGetResourceMetric about every 15 seconds,
        // and stops updating FailedComputeMetricsReplicas after about three minutes while the
        // failure goes on. An autoscaler whose target does not exist gets FailedGetScale.
        let hpa = ("autoscaling/v2", "HorizontalPodAutoscaler", "checkout");
        let orphan = ("autoscaling/v2", "HorizontalPodAutoscaler", "orphan");
        let cpu = "failed to get cpu utilization: unable to get metrics for resource cpu: unable \
                   to fetch metrics from resource metrics API: the server could not find the \
                   requested resource (get pods.metrics.k8s.io)";
        let replicas = format!(
            "invalid metrics (1 invalid out of 1), first error is: failed to get cpu resource \
             metric value: {cpu}"
        );
        let at = |metric_last: i64, metric_count: i32| {
            [
                (
                    event_about(
                        "e-metric",
                        hpa,
                        "FailedGetResourceMetric",
                        cpu,
                        (t(0), t(metric_last), metric_count),
                    ),
                    None,
                ),
                (
                    event_about(
                        "e-replicas",
                        hpa,
                        "FailedComputeMetricsReplicas",
                        &replicas,
                        (t(0), t(180), 12),
                    ),
                    None,
                ),
                (
                    event_about(
                        "e-scale",
                        orphan,
                        "FailedGetScale",
                        r#"deployments.apps "storefront" not found"#,
                        (t(metric_last - 300), t(metric_last), 21),
                    ),
                    None,
                ),
            ]
        };
        // Early on, both reasons of one autoscaler are one incident.
        let early = at(195, 14);
        let mut tracker = Tracker::new(SETTLE);
        let incidents =
            tracker.incidents(t(200), collect_signals(&[], &views(&early), t(200), FRESH));
        let mut owners: Vec<_> = incidents
            .iter()
            .map(|i| (i.key.detection.id(), i.key.owner_name.as_str()))
            .collect();
        owners.sort_unstable();
        assert_eq!(owners, [("D013", "checkout"), ("D013", "orphan")]);
        for incident in &incidents {
            assert_eq!(incident.key.owner_kind, "HorizontalPodAutoscaler");
            assert_eq!(incident.owner.api_version, "autoscaling/v2");
            assert!(incident.pods.is_empty());
        }
        // Later, the event that keeps repeating carries the failure alone.
        let late = at(1200, 81);
        let signals = collect_signals(&[], &views(&late), t(1205), FRESH);
        let mut reasons: Vec<_> = signals.iter().map(|s| s.reason.as_str()).collect();
        reasons.sort_unstable();
        assert_eq!(reasons, ["FailedGetResourceMetric", "FailedGetScale"]);
        assert_eq!(ids(&signals), ["D013", "D013"]);
    }

    #[test]
    fn generated_names_are_the_words_that_extend_the_owner_name() {
        // A StatefulSet's ordinals, quoted or not, and a Pod name at the end of a sentence.
        assert_eq!(
            generated_names(
                "Create Pod db-0 in StatefulSet db failed error: pods \"db-0\" is forbidden",
                "db"
            ),
            ["db-0", "db-0"]
        );
        assert_eq!(
            generated_names("refused pod web-7d9c8b6f4d-d98v6.", "web"),
            ["web-7d9c8b6f4d-d98v6"]
        );
        // Not generated: the owner's own name, the bare prefix, a longer word that does not
        // continue it with a hyphen, a name that only contains it, and nothing for no owner.
        assert!(
            generated_names(
                "web web- webapp-1 api-web-1 Web-1 (get pods.metrics.k8s.io)",
                "web"
            )
            .is_empty()
        );
        assert!(generated_names("pods \"-1\" is forbidden", "").is_empty());
    }

    #[test]
    fn the_d011_fingerprint_keeps_the_names_that_are_not_generated() {
        // Only the names that extend the top-level owner's name are dropped: a quota that is
        // another object stays in the fingerprint, so two quotas are two failures.
        let fingerprint = |note: &str| {
            let events = [(
                event_about("e1", REPLICASET, "FailedCreate", note, (t(0), t(0), 1)),
                Some(owner("Deployment", "checkout")),
            )];
            let mut tracker = Tracker::new(SignedDuration::ZERO);
            tracker
                .incidents(t(0), collect_signals(&[], &views(&events), t(0), FRESH))
                .first()
                .expect("a D011 incident")
                .fingerprint
                .clone()
        };
        let refusal = |quota: &str| {
            format!(
                "Error creating: pods \"checkout-7fffb9bf5c-d98v6\" is forbidden: exceeded \
                 quota: {quota}, requested: pods=1, used: pods=3, limited: pods=3"
            )
        };
        assert_ne!(
            fingerprint(&refusal("compute-budget")),
            fingerprint(&refusal("team-pods"))
        );
    }

    // Acceptance tests for `D014` (docs/adr/0018-stuck-rollouts.md), written before the code. A
    // Deployment past its progress deadline is a state signal about the Deployment itself, from
    // `rollout_signals`, keyed like the Pod rules and `D011` of the same Deployment. It yields only
    // to an incident of the same owner that was emitted (it is then handled, and silent for the
    // whole stall), waits while one is pending but not emitted (deferred), and is emitted
    // otherwise. Names and numbers are invented.

    /// The Deployment `name` in `namespace`, past its progress deadline at `revision`.
    fn stalled(
        namespace: &str,
        name: &str,
        revision: Option<u64>,
    ) -> crate::record::DeploymentRecord {
        crate::record::DeploymentRecord {
            namespace: namespace.into(),
            name: name.into(),
            uid: format!("uid-{name}"),
            generation: Some(3),
            observed_generation: Some(3),
            paused: false,
            revision,
            replicas: Some(3),
            progress_deadline_seconds: Some(600),
            min_ready_seconds: Some(0),
            updated_replicas: 1,
            ready_replicas: 2,
            available_replicas: 2,
            unavailable_replicas: 1,
            progressing_status: Some("False".into()),
            progressing_reason: Some("ProgressDeadlineExceeded".into()),
        }
    }

    fn rollout_key(namespace: &str, name: &str) -> IncidentKey {
        IncidentKey {
            namespace: namespace.into(),
            owner_kind: "Deployment".into(),
            owner_name: name.into(),
            detection: Detection::RolloutStalled,
        }
    }

    /// One check at `t(at)`, with the signals `State::tick` gathers: those of `collect_signals`,
    /// then those of `rollout_signals`.
    fn rollout_check(
        tracker: &mut Tracker,
        at: i64,
        pods: &[PodView<'_>],
        events: &[EventView<'_>],
        rollouts: &[&crate::record::DeploymentRecord],
    ) -> Vec<Incident> {
        let mut signals = collect_signals(pods, events, t(at), FRESH);
        signals.extend(rollout_signals(rollouts, t(at)));
        tracker.incidents(t(at), signals)
    }

    /// What one check sees: the Pods with their top-level owner, the events with the owner
    /// `run.rs` resolved for an object that is not a Pod, and the stalled Deployments.
    #[derive(Default)]
    struct Seen {
        pods: Vec<(PodRecord, OwnerRef)>,
        events: Vec<(EventRecord, Option<OwnerRef>)>,
        rollouts: Vec<crate::record::DeploymentRecord>,
    }

    /// Runs a check every 5 seconds from `from` to `to`, both included, with what `seen` gives at
    /// each time, and returns each time that produced incidents with their ids, in order.
    fn timeline(
        tracker: &mut Tracker,
        (from, to): (i64, i64),
        seen: impl Fn(i64) -> Seen,
    ) -> Vec<(i64, Vec<&'static str>)> {
        let mut produced = Vec::new();
        for at in (from..=to).step_by(5) {
            let seen = seen(at);
            let pods: Vec<_> = seen
                .pods
                .iter()
                .map(|(record, owner)| PodView { record, owner })
                .collect();
            let rollouts: Vec<_> = seen.rollouts.iter().collect();
            let incidents = rollout_check(tracker, at, &pods, &views(&seen.events), &rollouts);
            if !incidents.is_empty() {
                produced.push((at, incidents.iter().map(|i| i.key.detection.id()).collect()));
            }
        }
        produced
    }

    /// Whether the tracker holds `key` and has emitted it (or handled it, for `D014`).
    fn emitted(tracker: &Tracker, key: &IncidentKey) -> Option<bool> {
        tracker.pending.get(key).map(|pending| pending.emitted)
    }

    const CHECKOUT_POD: &str = "checkout-7fffb9bf5c-d98v6";

    /// The Pod of `checkout` in `shop`, crash-looping or healthy, grouped under `owner`.
    fn checkout_pod(crashing: bool, owner: &OwnerRef) -> (PodRecord, OwnerRef) {
        let waiting = crashing.then_some("CrashLoopBackOff");
        (pod(CHECKOUT_POD, "Running", waiting), owner.clone())
    }

    #[test]
    fn a_stalled_rollout_alone_is_one_incident_about_the_deployment() {
        let record = stalled("shop", "checkout", Some(7));
        let mut tracker = Tracker::new(SETTLE);
        assert!(rollout_check(&mut tracker, 0, &[], &[], &[&record]).is_empty());
        assert!(rollout_check(&mut tracker, 30, &[], &[], &[&record]).is_empty());
        let incidents = rollout_check(&mut tracker, 60, &[], &[], &[&record]);
        assert_eq!(incidents.len(), 1);
        let incident = &incidents[0];
        assert_eq!(incident.key, rollout_key("shop", "checkout"));
        assert_eq!(
            incident.owner,
            OwnerRef {
                api_version: "apps/v1".into(),
                kind: "Deployment".into(),
                name: "checkout".into(),
                uid: "uid-checkout".into(),
            }
        );
        assert!(incident.pods.is_empty());
        assert_eq!((incident.first_seen, incident.last_seen), (t(0), t(60)));
        let sample = &incident.sample;
        assert_eq!(sample.key, incident.key);
        assert_eq!(sample.owner, incident.owner);
        assert_eq!(sample.observed_at, t(60));
        assert_eq!(sample.reason, "ProgressDeadlineExceeded");
        assert_eq!(sample.message, "revision 7");
        assert_eq!(
            (
                &sample.event,
                &sample.pod,
                &sample.container,
                &sample.image,
                sample.exit_code
            ),
            (&None, &None, &None, &None, None)
        );
        // Once, while the stall lasts.
        assert!(rollout_check(&mut tracker, 65, &[], &[], &[&record]).is_empty());

        // A state: forgotten `STATE_GRACE` after it is gone, and an incident again after that.
        let mut tracker = Tracker::new(SETTLE);
        let produced = timeline(&mut tracker, (0, 600), |at| Seen {
            rollouts: if at <= 60 || at >= 400 {
                vec![record.clone()]
            } else {
                vec![]
            },
            ..Default::default()
        });
        assert_eq!(produced, [(60, vec!["D014"]), (460, vec!["D014"])]);
    }

    #[test]
    fn rollout_signals_are_the_matching_records_only() {
        let revision_7 = stalled("shop", "checkout", Some(7));
        let unknown = stalled("shop", "cart", None);
        let mut paused = stalled("shop", "search", Some(2));
        paused.paused = true;
        let mut progressing = stalled("shop", "web", Some(4));
        progressing.progressing_status = Some("True".into());
        progressing.progressing_reason = Some("ReplicaSetUpdated".into());
        let mut stale = stalled("shop", "api", Some(9));
        stale.observed_generation = Some(2);
        assert!(rollout_signals(&[], t(10)).is_empty());
        assert!(rollout_signals(&[&paused, &progressing, &stale], t(10)).is_empty());

        let signals = rollout_signals(
            &[&paused, &revision_7, &progressing, &unknown, &stale],
            t(10),
        );
        assert_eq!(signals.len(), 2);
        let signal = |name: &str| {
            signals
                .iter()
                .find(|s| s.key.owner_name == name)
                .expect("a signal for the Deployment")
        };
        assert_eq!(
            *signal("checkout"),
            Signal {
                key: rollout_key("shop", "checkout"),
                owner: OwnerRef {
                    api_version: "apps/v1".into(),
                    kind: "Deployment".into(),
                    name: "checkout".into(),
                    uid: "uid-checkout".into(),
                },
                observed_at: t(10),
                event: None,
                regarding_kind: None,
                pod: None,
                pod_uid: None,
                container: None,
                image: None,
                reason: "ProgressDeadlineExceeded".into(),
                message: "revision 7".into(),
                exit_code: None,
            }
        );
        // No revision that parsed: no text.
        assert_eq!(signal("cart").message, "");
        assert_eq!(signal("cart").key, rollout_key("shop", "cart"));
    }

    #[test]
    fn an_emitted_crash_loop_of_the_deployment_handles_d014_for_the_whole_stall() {
        let deploy = owner("Deployment", "checkout");
        let record = stalled("shop", "checkout", Some(7));
        let crash_key = IncidentKey {
            detection: Detection::CrashLoop,
            ..rollout_key("shop", "checkout")
        };
        // The crash loop clears at 200 and is forgotten `STATE_GRACE` later; the stall lasts until
        // 1200, then returns, alone, once its own entry is forgotten.
        let seen = |at: i64| Seen {
            pods: vec![checkout_pod(at < 200, &deploy)],
            rollouts: if at <= 1200 || at >= 1600 {
                vec![record.clone()]
            } else {
                vec![]
            },
            ..Default::default()
        };

        // Both settle on the same tick: only the crash loop is an incident.
        let mut tracker = Tracker::new(SETTLE);
        assert_eq!(
            timeline(&mut tracker, (0, 1200), seen),
            [(60, vec!["D001"])]
        );
        assert_eq!(
            emitted(&tracker, &rollout_key("shop", "checkout")),
            Some(true),
            "handled"
        );
        assert_eq!(
            emitted(&tracker, &crash_key),
            None,
            "the crash loop is forgotten"
        );
        assert_eq!(
            timeline(&mut tracker, (1205, 1700), seen),
            [(1660, vec!["D014"])],
            "a new stall after the handled one was forgotten"
        );

        // The crash loop is new on the tick where both settle (no settle window): it is decided
        // first, whatever the order of the keys.
        let mut tracker = Tracker::new(SignedDuration::ZERO);
        assert_eq!(timeline(&mut tracker, (0, 1200), seen), [(0, vec!["D001"])]);

        // The crash loop was explained before the stall began.
        let mut tracker = Tracker::new(SETTLE);
        let later = |at: i64| Seen {
            pods: vec![checkout_pod(at < 200, &deploy)],
            rollouts: if at >= 100 {
                vec![record.clone()]
            } else {
                vec![]
            },
            ..Default::default()
        };
        assert_eq!(
            timeline(&mut tracker, (0, 1200), later),
            [(60, vec!["D001"])]
        );
    }

    #[test]
    fn an_emitted_d011_of_the_deployment_handles_d014_for_the_whole_stall() {
        let deploy = owner("Deployment", "checkout");
        let record = stalled("shop", "checkout", Some(7));
        // The ReplicaSet's `FailedCreate` event is first seen at 60, its own series already
        // spanning the settle window, so `D011` is new on the tick where `D014` settles. The event
        // stops being updated at 120 while the refusal lasts, and is stale after 720.
        let seen = |at: i64| Seen {
            events: if at >= 60 {
                let note = quota_refusal("checkout-7fffb9bf5c-b6n3s");
                let series = (t(0), t(at.min(120)), 9);
                let event = event_about("e-fc", REPLICASET, "FailedCreate", &note, series);
                vec![(event, Some(deploy.clone()))]
            } else {
                vec![]
            },
            rollouts: vec![record.clone()],
            ..Default::default()
        };
        let mut tracker = Tracker::new(SETTLE);
        assert_eq!(
            timeline(&mut tracker, (0, 1500), seen),
            [(60, vec!["D011"])]
        );
        let refused_key = IncidentKey {
            detection: Detection::PodCreate,
            ..rollout_key("shop", "checkout")
        };
        assert_eq!(
            emitted(&tracker, &refused_key),
            None,
            "the stale event is gone"
        );
        assert_eq!(
            emitted(&tracker, &rollout_key("shop", "checkout")),
            Some(true)
        );
    }

    #[test]
    fn one_fresh_probe_failure_defers_d014_until_it_is_stale() {
        // One Warning `Unhealthy` event (count 1) about a Pod of the Deployment: a `D006` signal
        // while fresh, which never settles. It must not silence the stall.
        let deploy = owner("Deployment", "checkout");
        let record = stalled("shop", "checkout", Some(7));
        let probe = event("e-probe", "Unhealthy", "Pod", CHECKOUT_POD, t(0));
        let seen = |_: i64| Seen {
            pods: vec![checkout_pod(false, &deploy)],
            events: vec![(probe.clone(), None)],
            rollouts: vec![record.clone()],
        };
        let probe_key = IncidentKey {
            detection: Detection::ProbeFailure,
            ..rollout_key("shop", "checkout")
        };
        let mut tracker = Tracker::new(SETTLE);
        // Fresh until 600 (`FRESH` after it happened): deferred, neither emitted nor handled.
        assert_eq!(timeline(&mut tracker, (0, 600), seen), []);
        assert_eq!(emitted(&tracker, &probe_key), Some(false));
        assert_eq!(
            emitted(&tracker, &rollout_key("shop", "checkout")),
            Some(false),
            "deferred, not handled"
        );
        // The first check after the event is stale.
        assert_eq!(
            timeline(&mut tracker, (605, 1500), seen),
            [(605, vec!["D014"])]
        );
    }

    #[test]
    fn a_short_unschedulable_spell_defers_d014_until_it_is_forgotten() {
        let deploy = owner("Deployment", "checkout");
        let record = stalled("shop", "checkout", Some(7));
        let mut unschedulable = pod(CHECKOUT_POD, "Pending", None);
        unschedulable.unschedulable =
            Some("0/3 nodes are available: 3 Insufficient memory.".into());
        let scheduled = pod(CHECKOUT_POD, "Running", None);
        // `D005` from 0 to 30, shorter than the settle window, then gone: forgotten once more
        // than `STATE_GRACE` has passed since 30.
        let seen = |at: i64| Seen {
            pods: vec![(
                if at <= 30 {
                    unschedulable.clone()
                } else {
                    scheduled.clone()
                },
                deploy.clone(),
            )],
            rollouts: vec![record.clone()],
            ..Default::default()
        };
        let mut tracker = Tracker::new(SETTLE);
        assert_eq!(
            timeline(&mut tracker, (0, 1000), seen),
            [(365, vec!["D014"])]
        );
    }

    #[test]
    fn a_crash_loop_that_settles_later_is_explained_instead_of_d014() {
        // The stall could settle at 60, but the crash loop that began at 30 is still pending:
        // `D014` waits, and is handled once the crash loop is emitted at 90.
        let deploy = owner("Deployment", "checkout");
        let record = stalled("shop", "checkout", Some(7));
        let seen = |at: i64| Seen {
            pods: vec![checkout_pod((30..400).contains(&at), &deploy)],
            rollouts: vec![record.clone()],
            ..Default::default()
        };
        let mut tracker = Tracker::new(SETTLE);
        assert_eq!(timeline(&mut tracker, (0, 85), seen), []);
        assert_eq!(
            emitted(&tracker, &rollout_key("shop", "checkout")),
            Some(false),
            "deferred"
        );
        assert_eq!(
            timeline(&mut tracker, (90, 1200), seen),
            [(90, vec!["D001"])]
        );
    }

    #[test]
    fn a_crash_loop_between_back_offs_still_defers_d014() {
        // The container crashes from 0 to 25, runs from 30 to 115 (a back-off ended), and waits
        // in back-off again from 120: the crash loop stays pending in between, and settles at 120.
        let deploy = owner("Deployment", "checkout");
        let record = stalled("shop", "checkout", Some(7));
        let seen = |at: i64| Seen {
            pods: vec![checkout_pod(at < 30 || (120..400).contains(&at), &deploy)],
            rollouts: vec![record.clone()],
            ..Default::default()
        };
        let mut tracker = Tracker::new(SETTLE);
        assert_eq!(
            timeline(&mut tracker, (0, 1200), seen),
            [(120, vec!["D001"])]
        );
    }

    #[test]
    fn d014_is_not_held_by_another_owner() {
        let record = stalled("shop", "checkout", Some(7));
        let in_tenant = {
            let (mut record, deploy) = checkout_pod(true, &owner("Deployment", "checkout"));
            record.namespace = "tenant".into();
            (record, deploy)
        };
        for (case, crashing) in [
            ("the same name in another namespace", in_tenant),
            (
                "a StatefulSet of the same name",
                checkout_pod(true, &owner("StatefulSet", "checkout")),
            ),
            (
                "a Pod grouped under its ReplicaSet (a failed lookup)",
                checkout_pod(true, &owner("ReplicaSet", "checkout-7fffb9bf5c")),
            ),
        ] {
            let seen = |_: i64| Seen {
                pods: vec![crashing.clone()],
                rollouts: vec![record.clone()],
                ..Default::default()
            };
            let mut tracker = Tracker::new(SETTLE);
            assert_eq!(
                timeline(&mut tracker, (0, 600), seen),
                [(60, vec!["D001", "D014"])],
                "{case}"
            );
        }
    }

    #[test]
    fn a_pod_rule_after_an_emitted_d014_is_still_an_incident() {
        let deploy = owner("Deployment", "checkout");
        let record = stalled("shop", "checkout", Some(7));
        let seen = |at: i64| Seen {
            pods: vec![checkout_pod(at >= 100, &deploy)],
            rollouts: vec![record.clone()],
            ..Default::default()
        };
        let mut tracker = Tracker::new(SETTLE);
        assert_eq!(
            timeline(&mut tracker, (0, 600), seen),
            [(60, vec!["D014"]), (160, vec!["D001"])]
        );
    }

    #[test]
    fn the_d014_fingerprint_is_one_per_revision_and_not_normalized() {
        let fingerprint_of = |record: &crate::record::DeploymentRecord, at: i64| {
            let mut tracker = Tracker::new(SignedDuration::ZERO);
            rollout_check(&mut tracker, at, &[], &[], &[record])
                .first()
                .expect("a D014 incident")
                .fingerprint
                .clone()
        };
        let revision_7 = stalled("shop", "checkout", Some(7));
        let mut later_7 = revision_7.clone();
        (later_7.ready_replicas, later_7.unavailable_replicas) = (0, 3);
        let revision_8 = stalled("shop", "checkout", Some(8));
        // The same rollout, seen at another time or after a restart, with other counts.
        assert_eq!(
            fingerprint_of(&revision_7, 0),
            fingerprint_of(&later_7, 5000)
        );
        // The next stalled rollout is another failure.
        assert_ne!(
            fingerprint_of(&revision_7, 0),
            fingerprint_of(&revision_8, 0)
        );
        // The text is hashed as it is: `normalize` would turn both into `revision #`.
        assert_eq!(
            fingerprint_of(&revision_7, 0),
            fingerprint("D014", "shop", "Deployment", "checkout", "revision 7")
        );
        assert_ne!(
            fingerprint_of(&revision_7, 0),
            fingerprint("D014", "shop", "Deployment", "checkout", "revision #")
        );
        assert_eq!(
            fingerprint_of(&stalled("shop", "checkout", None), 0),
            fingerprint("D014", "shop", "Deployment", "checkout", "")
        );
    }

    // Acceptance tests for the coverage gaps of v0.5 (no ADR), written before the code.
    // The shapes follow what the Job and CronJob controllers and the kubelet wrote on kind
    // (Kubernetes v1.36.4, 2026-11-02); names and numbers are invented.

    /// The Job controller's note when a `podFailurePolicy` `FailJob` rule matches a container's
    /// exit code (pkg/controller/job/pod_failure_policy.go:57 at v1.36.4).
    fn policy_note(container: &str, pod: &str, code: i32) -> String {
        format!(
            "Container {container} for pod shop/{pod} failed with exit code {code} matching \
             FailJob rule at index 0"
        )
    }

    /// The CronJob controller's note when the API server refuses the Job of a scheduled time
    /// (pkg/controller/cronjob/cronjob_controllerv2.go:640 at v1.36.4).
    fn job_refusal(job: &str) -> String {
        format!(
            "Error creating job: jobs.batch \"{job}\" is forbidden: exceeded quota: no-jobs, \
             requested: count/jobs.batch=1, used: count/jobs.batch=0, limited: \
             count/jobs.batch=0"
        )
    }

    const CRONJOB: (&str, &str, &str) = ("batch/v1", "CronJob", "report");

    #[test]
    fn every_failed_condition_reason_of_a_job_is_an_incident_at_once() {
        for (reason, note) in [
            (
                "PodFailurePolicy",
                policy_note("exporter", "migrate-x7k2p", 42),
            ),
            (
                "MaxFailedIndexesExceeded",
                "Job has exceeded the specified maximal number of failed indexes".to_owned(),
            ),
            ("FailedIndexes", "Job has failed indexes".to_owned()),
            (
                "BackoffLimitExceeded",
                "Job has reached the specified backoff limit".to_owned(),
            ),
            (
                "DeadlineExceeded",
                "Job was active longer than specified deadline".to_owned(),
            ),
        ] {
            let events = [(
                event_about(
                    "e1",
                    ("batch/v1", "Job", "migrate"),
                    reason,
                    &note,
                    (t(0), t(0), 1),
                ),
                None,
            )];
            let mut tracker = Tracker::new(SETTLE);
            let incidents =
                tracker.incidents(t(1), collect_signals(&[], &views(&events), t(1), FRESH));
            assert_eq!(incidents.len(), 1, "{reason}");
            let incident = &incidents[0];
            assert_eq!(incident.key.detection, Detection::JobFailed, "{reason}");
            assert_eq!(
                (
                    incident.key.owner_kind.as_str(),
                    incident.key.owner_name.as_str()
                ),
                ("Job", "migrate")
            );
            // The `incident` log line's `sample.reason` is the event's.
            assert_eq!(incident.sample.reason, reason);
            assert_eq!(incident.sample.message, note);
            assert!(incident.pods.is_empty());
        }
    }

    #[test]
    fn the_d008_fingerprint_does_not_depend_on_the_generated_pod_name() {
        // The `PodFailurePolicy` note names the failed Pod, whose suffix is generated: the next
        // scheduled time of a CronJob, or a rerun of a Job, fails the same way under another
        // name. A D008 incident gathers no Pod, so the name is not one of its Pods.
        let fingerprint = |job: &str, owner: Option<OwnerRef>, note: &str| {
            let events = [(
                event_about(
                    "e1",
                    ("batch/v1", "Job", job),
                    "PodFailurePolicy",
                    note,
                    (t(0), t(0), 1),
                ),
                owner,
            )];
            let mut tracker = Tracker::new(SignedDuration::ZERO);
            tracker
                .incidents(t(0), collect_signals(&[], &views(&events), t(0), FRESH))
                .first()
                .expect("a D008 incident")
                .fingerprint
                .clone()
        };
        let report = Some(cronjob("report"));
        assert_eq!(
            fingerprint(
                "report-29000000",
                report.clone(),
                &policy_note("exporter", "report-29000000-x7k2p", 42)
            ),
            fingerprint(
                "report-29000001",
                report.clone(),
                &policy_note("exporter", "report-29000001-b6n3s", 42)
            ),
        );
        assert_eq!(
            fingerprint(
                "migrate",
                None,
                &policy_note("db-migrate", "migrate-x7k2p", 2)
            ),
            fingerprint(
                "migrate",
                None,
                &policy_note("db-migrate", "migrate-q9w8e", 2)
            ),
        );
        // Another container failing is another failure.
        assert_ne!(
            fingerprint(
                "report-29000000",
                report.clone(),
                &policy_note("exporter", "report-29000000-x7k2p", 42)
            ),
            fingerprint(
                "report-29000000",
                report,
                &policy_note("loader", "report-29000000-x7k2p", 42)
            ),
        );
    }

    #[test]
    fn a_cronjob_that_cannot_create_its_job_is_one_incident_at_once() {
        // A ResourceQuota with `count/jobs.batch: "0"`: the CronJob controller retried the Job
        // of the first scheduled time for 41 s (one event, count 14), then wrote one event per
        // scheduled time, each naming a new Job. With a 60 s settle window and events of their
        // own, it would never settle; it is an incident at once, like a failed Job.
        let report = cronjob("report");
        let a = |last: i64, count: i32| {
            event_about(
                "e-a",
                CRONJOB,
                "FailedCreate",
                &job_refusal("report-29000000"),
                (t(0), t(last), count),
            )
        };
        let b = event_about(
            "e-b",
            CRONJOB,
            "FailedCreate",
            &job_refusal("report-29000001"),
            (t(82), t(82), 1),
        );
        let c = event_about(
            "e-c",
            CRONJOB,
            "FailedCreate",
            &job_refusal("report-29000002"),
            (t(164), t(164), 1),
        );
        // `run.rs` resolves a CronJob in `regarding` to itself (no hop in `owner.rs`).
        let with_owner = |events: Vec<EventRecord>| -> Vec<(EventRecord, Option<OwnerRef>)> {
            events
                .into_iter()
                .map(|e| (e, Some(report.clone())))
                .collect()
        };
        let mut tracker = Tracker::new(SETTLE);
        let mut check = |events: Vec<EventRecord>, now: i64| {
            let events = with_owner(events);
            tracker.incidents(t(now), collect_signals(&[], &views(&events), t(now), FRESH))
        };
        let first = check(vec![a(0, 1)], 1);
        assert_eq!(first.len(), 1, "{first:?}");
        let incident = &first[0];
        assert_eq!(incident.key.detection.id(), "D011");
        assert_eq!(
            (
                incident.key.namespace.as_str(),
                incident.key.owner_kind.as_str(),
                incident.key.owner_name.as_str()
            ),
            ("shop", "CronJob", "report")
        );
        assert_eq!(incident.owner, report);
        assert!(incident.pods.is_empty());
        assert_eq!(incident.sample.reason, "FailedCreate");
        assert_eq!(incident.sample.pod, None);
        // The rest of the series and the next scheduled times raise nothing while it lasts.
        let later: Vec<usize> = [
            (vec![a(20, 7)], 21),
            (vec![a(41, 14)], 42),
            (vec![a(41, 14), b.clone()], 83),
            (vec![a(41, 14), b.clone(), c.clone()], 165),
        ]
        .into_iter()
        .map(|(events, now)| check(events, now).len())
        .collect();
        assert_eq!(later, [0, 0, 0, 0]);
        // Each scheduled time alone gives the same fingerprint: the Job's number is no part of
        // what failed.
        let fingerprint_of = |event: EventRecord, now: i64| {
            let events = with_owner(vec![event]);
            let mut tracker = Tracker::new(SETTLE);
            tracker
                .incidents(t(now), collect_signals(&[], &views(&events), t(now), FRESH))
                .first()
                .expect("a D011 incident")
                .fingerprint
                .clone()
        };
        assert_eq!(fingerprint_of(a(41, 14), 42), incident.fingerprint);
        assert_eq!(fingerprint_of(b, 83), incident.fingerprint);
        assert_eq!(fingerprint_of(c, 165), incident.fingerprint);
        // Without a resolved owner the CronJob is named from `regarding`: the same key and owner.
        let alone = [(a(0, 1), None)];
        let signals = collect_signals(&[], &views(&alone), t(1), FRESH);
        assert_eq!(ids(&signals), ["D011"]);
        assert_eq!(signals[0].key, incident.key);
        assert_eq!(signals[0].owner, report);
    }

    #[test]
    fn only_a_cronjob_own_refusal_skips_the_settle_window() {
        // Both events are keyed to the CronJob's D011; only the one about the CronJob itself is an
        // incident at once. The Job controller keeps retrying the Pods of an active Job, so a
        // refusal that fixes itself (a webhook down for a moment) never repeats a window later.
        let job_of_cronjob = |last: i64, count: i32| {
            event_about(
                "e-job",
                ("batch/v1", "Job", "report-29000000"),
                "FailedCreate",
                &quota_refusal("report-29000000-m4q9z"),
                (t(0), t(last), count),
            )
        };
        let report = Some(cronjob("report"));
        let mut tracker = Tracker::new(SETTLE);
        let mut check = |event: EventRecord, now: i64| {
            let events = [(event, report.clone())];
            let signals = collect_signals(&[], &views(&events), t(now), FRESH);
            assert_eq!(ids(&signals), ["D011"]);
            assert_eq!(signals[0].key.owner_kind, "CronJob");
            tracker.incidents(t(now), signals)
        };
        assert!(check(job_of_cronjob(0, 1), 1).is_empty());
        assert!(check(job_of_cronjob(30, 4), 31).is_empty());
        // The same event repeated a window after it first happened: it settles.
        let settled = check(job_of_cronjob(60, 7), 61);
        assert_eq!(settled.len(), 1, "{settled:?}");
        assert_eq!(settled[0].key.detection.id(), "D011");
        assert_eq!(settled[0].key.owner_kind, "CronJob");
        // The CronJob's own refusal of a Job does not wait.
        let events = [(
            event_about(
                "e-cronjob",
                CRONJOB,
                "FailedCreate",
                &job_refusal("report-29000000"),
                (t(0), t(0), 1),
            ),
            report,
        )];
        let mut tracker = Tracker::new(SETTLE);
        let incidents = tracker.incidents(t(1), collect_signals(&[], &views(&events), t(1), FRESH));
        assert_eq!(incidents.len(), 1, "{incidents:?}");
        assert_eq!(incidents[0].key.owner_kind, "CronJob");
        // Every other owner of a D011 still waits for the window: a Job of its own and a
        // ReplicaSet's Deployment.
        for (about, owner) in [
            (("batch/v1", "Job", "migrate"), None),
            (REPLICASET, Some(owner("Deployment", "checkout"))),
        ] {
            let events = [(
                event_about(
                    "e1",
                    about,
                    "FailedCreate",
                    &quota_refusal(&format!("{}-d98v6", about.2)),
                    (t(0), t(0), 1),
                ),
                owner,
            )];
            let signals = collect_signals(&[], &views(&events), t(1), FRESH);
            assert_eq!(ids(&signals), ["D011"], "{about:?}");
            let mut tracker = Tracker::new(SETTLE);
            assert!(tracker.incidents(t(1), signals).is_empty(), "{about:?}");
        }
    }

    /// The runtime's message when the container's entrypoint does not exist.
    const NO_ENTRYPOINT: &str = "failed to create containerd task: failed to create shim task: \
        OCI runtime create failed: runc create failed: unable to start container process: error \
        during container init: exec: \"/kausa-no-such-binary\": stat /kausa-no-such-binary: no \
        such file or directory";

    /// The Pod `api-1-a` whose container `api` cannot start: waiting in `waiting` (the runtime's
    /// message with `RunContainerError`, the back-off message with `CrashLoopBackOff`), its last
    /// termination `StartError` with exit code 128.
    fn cannot_start(waiting: &str, runtime_message: &str) -> PodRecord {
        let mut record = pod("api-1-a", "Running", Some(waiting));
        let container = &mut record.containers[0];
        container.waiting_message = Some(if waiting == "CrashLoopBackOff" {
            "back-off 40s restarting failed container=api pod=api-1-a_shop(uid-api-1-a)".to_owned()
        } else {
            runtime_message.to_owned()
        });
        container.last_termination_reason = Some("StartError".into());
        container.last_termination_exit_code = Some(128);
        container.restart_count = 4;
        record
    }

    #[test]
    fn a_container_that_cannot_start_is_a_d004_signal_named_run_container_error() {
        let deploy = owner("Deployment", "api");
        for waiting in ["RunContainerError", "CrashLoopBackOff"] {
            let record = cannot_start(waiting, NO_ENTRYPOINT);
            let views = [PodView {
                record: &record,
                owner: &deploy,
            }];
            let signals = collect_signals(&views, &[], t(0), FRESH);
            assert_eq!(ids(&signals), ["D004"], "{waiting}");
            let signal = &signals[0];
            assert_eq!(signal.reason, "RunContainerError", "{waiting}");
            assert_eq!(
                Some(&signal.message),
                record.containers[0].waiting_message.as_ref(),
                "{waiting}"
            );
            assert_eq!(signal.container.as_deref(), Some("api"));
        }
        // The other D004 signals keep their waiting reason.
        let mut config = pod("api-1-a", "Pending", Some("CreateContainerConfigError"));
        config.containers[0].waiting_message =
            Some("couldn't find key db-url in ConfigMap shop/settings".into());
        let views = [PodView {
            record: &config,
            owner: &deploy,
        }];
        let signals = collect_signals(&views, &[], t(0), FRESH);
        assert_eq!(ids(&signals), ["D004"]);
        assert_eq!(signals[0].reason, "CreateContainerConfigError");
    }

    #[test]
    fn a_container_that_cannot_start_is_one_d004_incident_settled_like_a_state() {
        // Over the settle window the kubelet alternates between the two states: one incident,
        // D004, and no crash loop.
        let deploy = owner("Deployment", "api");
        let mut tracker = Tracker::new(SETTLE);
        let mut found = Vec::new();
        for (i, at) in (0..=60).step_by(5).enumerate() {
            let waiting = if i % 3 == 2 {
                "CrashLoopBackOff"
            } else {
                "RunContainerError"
            };
            let record = cannot_start(waiting, NO_ENTRYPOINT);
            let views = [PodView {
                record: &record,
                owner: &deploy,
            }];
            let incidents = tracker.incidents(t(at), collect_signals(&views, &[], t(at), FRESH));
            assert!(at == 60 || incidents.is_empty(), "at {at}: {incidents:?}");
            found.extend(incidents);
        }
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].key.detection, Detection::ContainerCreate);
        assert_eq!(found[0].first_seen, t(0));
        assert!(!reads_logs(Detection::ContainerCreate));
    }

    #[test]
    fn a_container_that_cannot_start_has_one_fingerprint_whichever_state_is_the_sample() {
        let deploy = owner("Deployment", "api");
        let fingerprint_of = |record: &PodRecord| {
            let views = [PodView {
                record,
                owner: &deploy,
            }];
            let mut tracker = Tracker::new(SignedDuration::ZERO);
            let incidents = tracker.incidents(t(0), collect_signals(&views, &[], t(0), FRESH));
            let incident = incidents.first().expect("a D004 incident");
            assert_eq!(incident.key.detection, Detection::ContainerCreate);
            incident.fingerprint.clone()
        };
        let runtime = fingerprint_of(&cannot_start("RunContainerError", NO_ENTRYPOINT));
        assert_eq!(
            fingerprint_of(&cannot_start("CrashLoopBackOff", NO_ENTRYPOINT)),
            runtime
        );
        // The text is the container's name, as for D001 and D003.
        assert_eq!(
            runtime,
            fingerprint("D004", "shop", "Deployment", "api", "api")
        );
    }

    #[test]
    fn an_image_the_policy_never_pulls_is_fingerprinted_by_its_reference() {
        let deploy = owner("Deployment", "api");
        let run = |waiting: &str, message: &str| {
            let mut record = pod("api-1-a", "Pending", Some(waiting));
            record.containers[0].waiting_message = Some(message.to_owned());
            let views = [PodView {
                record: &record,
                owner: &deploy,
            }];
            let mut tracker = Tracker::new(SignedDuration::ZERO);
            let incidents = tracker.incidents(t(0), collect_signals(&views, &[], t(0), FRESH));
            let incident = incidents.first().expect("a D002 incident");
            (
                incident.key.detection,
                incident.sample.reason.clone(),
                incident.fingerprint.clone(),
            )
        };
        let (detection, reason, never) = run(
            "ErrImageNeverPull",
            "Container image \"registry.example.com/shop/api:1.4.2\" is not present with pull \
             policy of Never",
        );
        assert_eq!(detection, Detection::ImagePull);
        assert_eq!(reason, "ErrImageNeverPull");
        assert_eq!(never, run("ErrImagePull", "rpc error: code = NotFound").2);
        assert_eq!(
            never,
            fingerprint(
                "D002",
                "shop",
                "Deployment",
                "api",
                "registry.example.com/shop/api:1.4.2"
            )
        );
    }

    #[test]
    fn the_fingerprints_of_existing_failures_are_unchanged() {
        // Goldens computed before the coverage changes (v0.4.1 and the good first issues): a
        // repeated incident must keep reusing its explanation. Never update one to pass.
        let deploy = owner("Deployment", "api");
        let of_pod = |record: PodRecord| {
            let views = [PodView {
                record: &record,
                owner: &deploy,
            }];
            let mut tracker = Tracker::new(SignedDuration::ZERO);
            let incidents = tracker.incidents(t(0), collect_signals(&views, &[], t(0), FRESH));
            let incident = incidents.first().expect("an incident");
            (incident.key.detection.id(), incident.fingerprint.clone())
        };
        let of_event = |event: EventRecord, owner: Option<OwnerRef>| {
            let events = [(event, owner)];
            let mut tracker = Tracker::new(SignedDuration::ZERO);
            let incidents =
                tracker.incidents(t(0), collect_signals(&[], &views(&events), t(0), FRESH));
            let incident = incidents.first().expect("an incident");
            (incident.key.detection.id(), incident.fingerprint.clone())
        };
        let mut crash = pod("api-1-a", "Running", Some("CrashLoopBackOff"));
        crash.containers[0].last_termination_reason = Some("Error".into());
        let mut oom = pod("api-1-a", "Running", Some("CrashLoopBackOff"));
        oom.containers[0].last_termination_reason = Some("OOMKilled".into());
        let mut pull = pod("api-1-a", "Pending", Some("ErrImagePull"));
        pull.containers[0].waiting_message = Some("rpc error: code = NotFound".into());
        let mut config = pod("api-1-a", "Pending", Some("CreateContainerConfigError"));
        config.containers[0].waiting_message =
            Some("couldn't find key db-url in ConfigMap shop/settings".into());
        let mut create = pod("api-1-a", "Pending", Some("CreateContainerError"));
        create.containers[0].waiting_message =
            Some("Error: failed to reserve container name \"api_api-1-a_shop_0\"".into());
        let backoff = event_about(
            "e1",
            ("batch/v1", "Job", "report-29000000"),
            "BackoffLimitExceeded",
            "Job has reached the specified backoff limit",
            (t(0), t(0), 1),
        );
        let refused = event_about(
            "e1",
            REPLICASET,
            "FailedCreate",
            &quota_refusal("checkout-7fffb9bf5c-d98v6"),
            (t(0), t(0), 1),
        );
        let found = [
            of_pod(crash),
            of_pod(pull),
            of_pod(oom),
            of_pod(config),
            of_pod(create),
            of_event(backoff, Some(cronjob("report"))),
            of_event(refused, Some(owner("Deployment", "checkout"))),
        ];
        let expected = [
            ("D001", "38c050655df35c17"),
            ("D002", "874e9389b5564193"),
            ("D003", "6c8bb7d7636d8409"),
            ("D004", "3f2c307b363d352b"),
            ("D004", "66d84da307146e55"),
            ("D008", "a2052ddf854f6bb5"),
            ("D011", "da966eeffe498964"),
        ];
        for (case, ((id, fingerprint), (expected_id, golden))) in
            found.iter().zip(expected).enumerate()
        {
            assert_eq!(
                (*id, fingerprint.as_str()),
                (expected_id, golden),
                "case {case}"
            );
        }
    }

    #[test]
    fn a_signal_names_the_uid_of_the_record_it_was_taken_from() {
        // docs/adr/0028-incident-resource-and-remediation-report.md, point 3: two records of one
        // name, an old crashing one and a new running one.
        let deploy = owner("Deployment", "api");
        let old = pod("api-a", "Running", Some("CrashLoopBackOff"));
        let new = PodRecord {
            uid: "uid-api-a-new".into(),
            ..pod("api-a", "Running", None)
        };
        let view = |record| PodView {
            record,
            owner: &deploy,
        };
        for records in [[&old, &new], [&new, &old]] {
            let views = records.map(view);
            let signals = collect_signals(&views, &[], t(0), FRESH);
            let uids: Vec<_> = signals.iter().map(|s| s.pod_uid.as_deref()).collect();
            assert_eq!(uids, [Some("uid-api-a")]);
        }
        // An event about a Pod takes the record it takes the owner from; one about a Job, none.
        let views = [view(&old)];
        let events = [
            event("e1", "FailedMount", "Pod", "api-a", t(0)),
            event("e2", "BackoffLimitExceeded", "Job", "nightly", t(0)),
        ];
        let events: Vec<_> = events
            .iter()
            .map(|record| EventView {
                record,
                job_owner: None,
            })
            .collect();
        let signals = collect_signals(&views, &events, t(0), FRESH);
        let of = |uid: &str| {
            let signal = signals
                .iter()
                .find(|s| s.event.as_ref().is_some_and(|e| e.0 == uid));
            signal.expect("a signal").pod_uid.clone()
        };
        assert_eq!((of("e1"), of("e2")), (Some("uid-api-a".into()), None));
        // The UID costs each signal and each incident 24 bytes, on a 64-bit target.
        assert_eq!((size_of::<Signal>(), size_of::<Incident>()), (416, 672));
    }

    // docs/adr/0029-incident-end-report.md, point 1: the closings `tick` returns beside the
    // incidents. Names and numbers are invented.

    /// An `Unhealthy` event about the Pod `api-a` whose own series spans the settle window: last
    /// at `t(last)`, first 70 seconds before.
    fn probe_series(uid: &str, last: i64) -> EventRecord {
        let mut record = event(uid, "Unhealthy", "Pod", "api-a", t(last));
        record.first_seen = Some(t(last - 70));
        record.count = 30;
        record
    }

    /// The Pod `api-a` of `api`, crash-looping or healthy.
    fn api_pod(crashing: bool) -> (PodRecord, OwnerRef) {
        let waiting = crashing.then_some("CrashLoopBackOff");
        (pod("api-a", "Running", waiting), owner("Deployment", "api"))
    }

    /// The eviction of `cache-a` at `t(at)`.
    fn evicted(at: i64) -> (PodRecord, OwnerRef) {
        (
            record_of(failed_pod("cache-a", "Evicted", LIMIT, 0, at)),
            owner("Deployment", "cache"),
        )
    }

    /// Items, each with the time of the check that returned it.
    type Timed<T> = Vec<(i64, T)>;

    /// Runs a check every 5 seconds from `from` to `to`, both included, with what `seen` gives at
    /// each time, and returns the incidents and the closings, each with the time of its check.
    fn ticks(
        tracker: &mut Tracker,
        (from, to): (i64, i64),
        seen: impl Fn(i64) -> Seen,
    ) -> (Timed<Incident>, Timed<Closing>) {
        let (mut incidents, mut closings) = (Vec::new(), Vec::new());
        for at in (from..=to).step_by(5) {
            let seen = seen(at);
            let pods: Vec<_> = seen
                .pods
                .iter()
                .map(|(record, owner)| PodView { record, owner })
                .collect();
            let rollouts: Vec<_> = seen.rollouts.iter().collect();
            let mut signals = collect_signals(&pods, &views(&seen.events), t(at), FRESH);
            signals.extend(rollout_signals(&rollouts, t(at)));
            let (new, closed) = tracker.tick(t(at), signals);
            incidents.extend(new.into_iter().map(|incident| (at, incident)));
            closings.extend(closed.into_iter().map(|closing| (at, closing)));
        }
        (incidents, closings)
    }

    #[test]
    fn a_later_event_with_an_earlier_time_does_not_move_the_closing_from_its_incident() {
        // The probe's series settles at once at 100; from 120 a second event of the same key,
        // whose writer set its `lastTimestamp` at 5, is a signal too. Both are gone at 155.
        let seen = |at: i64| Seen {
            pods: vec![api_pod(false)],
            events: [
                (at <= 150).then(|| (probe_series("e1", 100), None)),
                (120..=150).contains(&at).then(|| {
                    let early = event("e2", "Unhealthy", "Pod", "api-a", t(5));
                    (early, None)
                }),
            ]
            .into_iter()
            .flatten()
            .collect(),
            ..Default::default()
        };
        let mut tracker = Tracker::new(SETTLE);
        let (incidents, closings) = ticks(&mut tracker, (100, 300), seen);
        assert_eq!(incidents.len(), 1, "{incidents:?}");
        let (at, incident) = &incidents[0];
        assert_eq!(*at, 100);
        assert_ne!(incident.first_seen, t(5));
        assert_eq!(
            closings,
            [(
                155,
                Closing {
                    key: incident.key.clone(),
                    first_seen: incident.first_seen,
                    last_signal_at: t(150),
                }
            )]
        );
    }

    #[test]
    fn closings_come_at_the_bounds_of_their_basis() {
        let ids = |closings: &[(i64, Closing)]| -> Vec<(i64, &'static str, Timestamp)> {
            closings
                .iter()
                .map(|(at, c)| (*at, c.key.detection.id(), c.last_signal_at))
                .collect()
        };

        // A state: the last check that counted it at 100, then 330 s kept, closed at 335.
        let mut tracker = Tracker::new(SETTLE);
        let state = |at: i64| Seen {
            pods: vec![api_pod(at <= 100)],
            ..Default::default()
        };
        let (incidents, closings) = ticks(&mut tracker, (0, 600), state);
        assert_eq!(incidents.len(), 1);
        assert_eq!(ids(&closings), [(435, "D001", t(100))]);

        // An event: last occurrence at 100, fresh for 600 s, closed at the next tick, 605.
        let mut tracker = Tracker::new(SETTLE);
        let probe = |_: i64| Seen {
            pods: vec![api_pod(false)],
            events: vec![(probe_series("e1", 100), None)],
            ..Default::default()
        };
        let (incidents, closings) = ticks(&mut tracker, (100, 900), probe);
        assert_eq!(incidents.len(), 1);
        assert_eq!(ids(&closings), [(705, "D006", t(700))]);

        // An eviction at 0: a signal while it is recent, 600 s, then 330 s kept: 935.
        let mut tracker = Tracker::new(SETTLE);
        let eviction = |_: i64| Seen {
            pods: vec![evicted(0)],
            ..Default::default()
        };
        let (incidents, closings) = ticks(&mut tracker, (0, 1200), eviction);
        assert_eq!(incidents.len(), 1);
        assert_eq!(ids(&closings), [(935, "D009", t(600))]);

        // A failed Job is a terminal fact: an incident, and no closing when its event goes stale.
        let mut tracker = Tracker::new(SETTLE);
        let job = |_: i64| Seen {
            events: vec![(
                event("ej", "BackoffLimitExceeded", "Job", "report-1", t(0)),
                None,
            )],
            ..Default::default()
        };
        let (incidents, closings) = ticks(&mut tracker, (0, 1200), job);
        assert_eq!(incidents.len(), 1);
        assert!(closings.is_empty(), "{closings:?}");
    }

    #[test]
    fn a_handled_d014_closes_and_its_closing_matches_no_incident() {
        let deploy = owner("Deployment", "checkout");
        let record = stalled("shop", "checkout", Some(7));
        // The crash loop clears at 200; the stall it handled lasts until 1200.
        let seen = |at: i64| Seen {
            pods: vec![checkout_pod(at < 200, &deploy)],
            rollouts: if at <= 1200 {
                vec![record.clone()]
            } else {
                vec![]
            },
            ..Default::default()
        };
        let mut tracker = Tracker::new(SETTLE);
        let (incidents, closings) = ticks(&mut tracker, (0, 1700), seen);
        let ids: Vec<_> = incidents
            .iter()
            .map(|(at, i)| (*at, i.key.detection.id()))
            .collect();
        assert_eq!(ids, [(60, "D001")]);
        let matches = |closing: &Closing| {
            incidents
                .iter()
                .any(|(_, i)| i.key == closing.key && i.first_seen == closing.first_seen)
        };
        let found: Vec<_> = closings
            .iter()
            .map(|(at, c)| (*at, c.key.detection.id(), matches(c)))
            .collect();
        assert_eq!(found, [(530, "D001", true), (1535, "D014", false)]);
    }

    /// The `closed` line of an `event` basis, with its two times left out: the same for each
    /// cause of the closing (docs/adr/0029-incident-end-report.md, point 4).
    const EVENT_CLOSED_LINE: &str = "kausa: stopped seeing a fresh Warning event for probe \
        failures (D006) in shop, Deployment web at {at} UTC (last seen {last}; 2 Pods held).";

    #[test]
    fn an_event_closing_has_one_line_for_its_three_causes() {
        use crate::end::{Closed, How, Recorded};
        // The probe's series about `api-a` of `api`, last at 100, and a second Pod of `api` that
        // stays. From 300 the Event is gone, or `api-a` is and `api-c` replaces it, or neither and
        // the Event grows old.
        let stays = || (pod("api-b", "Running", None), owner("Deployment", "api"));
        /// A cause: its name and what each check sees.
        type Cause = (&'static str, fn(i64) -> Seen);
        let causes: [Cause; 3] = [
            ("aged", |_| Seen {
                pods: vec![api_pod(false)],
                events: vec![(probe_series("e1", 100), None)],
                ..Default::default()
            }),
            ("event deleted", |at| Seen {
                pods: vec![api_pod(false)],
                events: (at < 300)
                    .then(|| (probe_series("e1", 100), None))
                    .into_iter()
                    .collect(),
                ..Default::default()
            }),
            ("pod deleted", |at| Seen {
                pods: vec![if at < 300 {
                    api_pod(false)
                } else {
                    (pod("api-c", "Running", None), owner("Deployment", "api"))
                }],
                events: vec![(probe_series("e1", 100), None)],
                ..Default::default()
            }),
        ];
        let clock = |time: Timestamp| time.strftime("%H:%M:%S").to_string();
        let mut found = Vec::new();
        for (cause, seen) in causes {
            let seen = |at: i64| {
                let mut seen = seen(at);
                seen.pods.push(stays());
                seen
            };
            let mut tracker = Tracker::new(SETTLE);
            let (incidents, closings) = ticks(&mut tracker, (100, 900), seen);
            assert_eq!(incidents.len(), 1, "{cause}");
            let [(at, closing)] = closings.as_slice() else {
                panic!("{cause}: {closings:?}");
            };
            assert_eq!(closing.key.detection, Detection::ProbeFailure, "{cause}");
            found.push((cause, *at, closing.last_signal_at));
            let entry =
                crate::remediation::example_entry(Detection::ProbeFailure, "5d0c2b7e9a1f4c38");
            let held = seen(*at)
                .pods
                .iter()
                .filter(|(_, o)| o.name == "api")
                .count();
            let times = (closing.last_signal_at, t(*at));
            let c = Closed::new(
                &entry,
                How::StoppedObserving,
                times,
                held,
                Recorded::NotRead,
            )
            .expect("an event closes");
            let line = crate::notification::closed_text(&c)
                .replace(&clock(t(*at)), "{at}")
                .replace(&clock(closing.last_signal_at), "{last}");
            assert_eq!(line, EVENT_CLOSED_LINE, "{cause}");
        }
        // Grown old, the series is seen for 600 s; deleted, or its Pod deleted, it closes at the
        // next tick, seconds after `last_seen`.
        assert_eq!(
            found,
            [
                ("aged", 705, t(700)),
                ("event deleted", 300, t(295)),
                ("pod deleted", 300, t(295)),
            ]
        );
    }

    /// What a run of the checks below writes, from the incidents alone: each incident with the
    /// time of its check, every field (`Debug`), and its statement. The log line, the `Detected`
    /// Event and the messages are built from these and from records the tracker does not touch.
    fn rendered_timeline() -> String {
        let deploy = owner("Deployment", "checkout");
        let record = stalled("shop", "checkout", Some(7));
        let seen = |at: i64| Seen {
            pods: [
                Some(checkout_pod(at < 200, &deploy)),
                Some(api_pod((300..500).contains(&at))),
                (at >= 500).then(|| evicted(500)),
            ]
            .into_iter()
            .flatten()
            .collect(),
            events: [
                (100..=150)
                    .contains(&at)
                    .then(|| (probe_series("e1", 100), None)),
                (at >= 1000).then(|| (probe_series("e3", at), None)),
                (120..=150).contains(&at).then(|| {
                    let early = event("e2", "Unhealthy", "Pod", "api-a", t(5));
                    (early, None)
                }),
                (at >= 50).then(|| {
                    let failed = event("ej", "BackoffLimitExceeded", "Job", "report-1", t(50));
                    (failed, None)
                }),
            ]
            .into_iter()
            .flatten()
            .collect(),
            rollouts: if at <= 1200 || at >= 1600 {
                vec![record.clone()]
            } else {
                vec![]
            },
        };
        let mut tracker = Tracker::new(SETTLE);
        let mut out = String::new();
        for at in (0..=2000).step_by(5) {
            let seen = seen(at);
            let pods: Vec<_> = seen
                .pods
                .iter()
                .map(|(record, owner)| PodView { record, owner })
                .collect();
            let rollouts: Vec<_> = seen.rollouts.iter().collect();
            let mut signals = collect_signals(&pods, &views(&seen.events), t(at), FRESH);
            signals.extend(rollout_signals(&rollouts, t(at)));
            for incident in tracker.incidents(t(at), signals) {
                let statement = crate::fact::statement(&incident, 1).text;
                out.push_str(&format!("{at}\n{incident:?}\n{statement}\n"));
            }
        }
        out
    }

    #[test]
    fn with_no_closing_consumer_the_incidents_are_those_of_dcd209a() {
        // The golden file is `rendered_timeline` as `dcd209a` ran it, before `tick` returned
        // closings and before an emitted entry kept its `first_seen`: the timeline lowers that of
        // an emitted entry (`e2`), handles a `D014`, and closes and reopens incidents.
        assert_eq!(
            rendered_timeline(),
            include_str!("../tests/golden/incidents-without-closings.txt")
        );
    }
}
