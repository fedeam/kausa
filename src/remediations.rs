//! The watch of kurita's Remediations (docs/adr/0028-incident-resource-and-remediation-report.md,
//! points 6 and 7): with `--report-remediations` only, and only while the lease term holds, a
//! `list` and a `watch` of `remediations` in `kurita.fedeam.com/v1alpha1`, on the whole cluster or
//! one per namespace, each record checked by `remediation::check` against the table of the
//! Incidents this process created, and a reportable one queued as a `remediation` message of the
//! lower class. Not `remediation.rs`, the pure parse and checks.
//!
//! While an Incident create of the fact slot waits for its answer, the watch takes nothing, for at
//! most `WRITE_BOUND` (10 s) ([`next`]): the server stores the Incident before its answer reaches
//! kausa, and a Remediation read in between would find no entry. A create whose answer is lost,
//! or comes past `WRITE_BOUND`, after the server stored the Incident inserts no entry, and a
//! Remediation of that Incident is ignored as `incident-unknown`; the Incident is not read back.
//!
//! A Remediation is untrusted. Its typed value is reduced as it is deserialized, never built whole,
//! to the fields the parse reads ([`SHAPE`]), each a string of at most `owner::MAX_NAME_LEN`
//! bytes, or `null`; nothing else of it is kept, and nothing of it is stored once its event is
//! handled: no cache of the watch, no store (invariant 8 of ARCHITECTURE.md). The raw bytes are
//! another matter: the client buffers each watch event whole, as one line (kube-client's
//! `LinesCodec::new()`, with no maximum length), and each list page whole, of at most
//! `LIST_PAGE_SIZE` (50) records, before either is deserialized. kausa sets no byte bound on them;
//! only the API server's own limit on an object's size does.
//!
//! The watch is not one of the watches kausa's readiness waits for, and it counts nothing in
//! `kausa_watch_relists_total`, `kausa_watch_restarts_total` or `kausa_watch_errors_total`: a
//! source that is missing (`404`), refused (`403`) or failing for good leaves kausa Ready, and
//! only sets `kausa_remediation_source_ready` to 0 and logs `remediation source missing`, at most
//! once an hour. With one watch per namespace, the gauge is 1 only while every one of them has
//! listed since its last failure.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::fmt;
use std::io;
use std::time::{Duration, Instant};

use futures::{Stream, StreamExt};
use k8s_openapi::apimachinery::pkg::apis::meta::v1::ObjectMeta;
use k8s_openapi::jiff::Timestamp;
use k8s_openapi::serde::de::{
    self, Deserialize, DeserializeSeed, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor,
};
use kube::Client;
use kube::core::NamespaceResourceScope;
use kube::runtime::utils::Backoff;
use kube::runtime::watcher;
use serde_json::{Map, Value, json};

use crate::history::api_failure;
use crate::incidents::Incidents;
use crate::log;
use crate::notify::{Low, LowEnqueued, Outbox};
use crate::owner::MAX_NAME_LEN;
use crate::remediation::{Limiter, Outcome, Reason, checked};
use crate::run::{WatchKey, Watches, watcher_config, watches_with};

/// The counters and the gauge of `metrics::REMEDIATION_COUNTERS` and
/// `metrics::REMEDIATION_GAUGES`, only with `--report-remediations`.
pub(crate) const IGNORED: &str = "kausa_remediations_ignored_total";
pub(crate) const NOTIFICATIONS: &str = "kausa_remediation_notifications_total";
pub(crate) const SOURCE_READY: &str = "kausa_remediation_source_ready";

/// The least time between two `remediation source missing` lines.
pub(crate) const MISSING_LOG_PERIOD: Duration = Duration::from_secs(3600);

/// The reason logged for a `404`.
const NOT_INSTALLED: &str =
    "the CustomResourceDefinition remediations.kurita.fedeam.com is not installed";
/// The reason logged for a `403`.
const NOT_ALLOWED: &str = "kausa may not list or watch remediations.kurita.fedeam.com";
/// The reason logged for any other failure but an answer of the API server: its text is not
/// logged, since a failed read of an object can quote it.
const FAILED: &str = "the request to the API server failed";

/// What is kept of a field: a string, or a map of some of its keys.
#[derive(Clone, Copy, Debug)]
enum Shape {
    Leaf,
    Map(&'static [(&'static str, Shape)]),
}

/// The fields `remediation::parse` and `remediation::Limiter::line` read, and the
/// `resourceVersion` the watch resumes from: nothing else of a Remediation is kept.
const SHAPE: Shape = Shape::Map(&[
    (
        "metadata",
        Shape::Map(&[
            ("namespace", Shape::Leaf),
            ("name", Shape::Leaf),
            ("resourceVersion", Shape::Leaf),
        ]),
    ),
    (
        "spec",
        Shape::Map(&[
            (
                "incident",
                Shape::Map(&[
                    ("name", Shape::Leaf),
                    ("uid", Shape::Leaf),
                    ("detection", Shape::Leaf),
                    ("fingerprint", Shape::Leaf),
                ]),
            ),
            (
                "target",
                Shape::Map(&[
                    ("apiVersion", Shape::Leaf),
                    ("kind", Shape::Leaf),
                    ("name", Shape::Leaf),
                    ("uid", Shape::Leaf),
                ]),
            ),
            ("action", Shape::Leaf),
            ("mode", Shape::Leaf),
            ("proposedAt", Shape::Leaf),
        ]),
    ),
]);

/// One Remediation, reduced as it is read: its `resourceVersion` in `metadata`, for the watch,
/// and the fields of [`SHAPE`] in `object`. Every key of `SHAPE` the object holds is kept, its
/// value turned to `null` when it is not of its shape (a leaf that is not a string of at most
/// `MAX_NAME_LEN` bytes, a map that is not a map), so that the checks give the same outcome, and
/// the `remediation ignored` line the same fields, as on the whole object: every field they read
/// is shorter (the longest, `target.name`, is a DNS subdomain of at most 253 bytes).
#[derive(Clone, Debug)]
pub(crate) struct Remediation {
    metadata: ObjectMeta,
    object: Value,
}

impl kube::Resource for Remediation {
    type DynamicType = ();
    type Scope = NamespaceResourceScope;

    fn kind(_: &()) -> std::borrow::Cow<'_, str> {
        "Remediation".into()
    }

    fn group(_: &()) -> std::borrow::Cow<'_, str> {
        "kurita.fedeam.com".into()
    }

    fn version(_: &()) -> std::borrow::Cow<'_, str> {
        "v1alpha1".into()
    }

    fn plural(_: &()) -> std::borrow::Cow<'_, str> {
        "remediations".into()
    }

    fn meta(&self) -> &ObjectMeta {
        &self.metadata
    }

    fn meta_mut(&mut self) -> &mut ObjectMeta {
        &mut self.metadata
    }
}

impl<'de> Deserialize<'de> for Remediation {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let mut object = Reduced(SHAPE).deserialize(deserializer)?;
        let resource_version = object
            .get_mut("metadata")
            .and_then(Value::as_object_mut)
            .and_then(|metadata| metadata.remove("resourceVersion"))
            .and_then(|version| version.as_str().map(str::to_owned));
        Ok(Remediation {
            metadata: ObjectMeta {
                resource_version,
                ..ObjectMeta::default()
            },
            object,
        })
    }
}

/// Reads one value of `Shape` and keeps only what the shape names; never fails on what the value
/// holds, so that one odd item does not fail the whole page it is listed in.
struct Reduced(Shape);

impl<'de> DeserializeSeed<'de> for Reduced {
    type Value = Value;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Value, D::Error> {
        deserializer.deserialize_any(Reducer(self.0))
    }
}

struct Reducer(Shape);

impl Reducer {
    fn leaf(&self, text: &str) -> Value {
        match self.0 {
            Shape::Leaf if text.len() <= MAX_NAME_LEN => Value::String(text.to_owned()),
            _ => Value::Null,
        }
    }
}

impl<'de> Visitor<'de> for Reducer {
    type Value = Value;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("any JSON value")
    }

    fn visit_bool<E: de::Error>(self, _: bool) -> Result<Value, E> {
        Ok(Value::Null)
    }

    fn visit_i64<E: de::Error>(self, _: i64) -> Result<Value, E> {
        Ok(Value::Null)
    }

    fn visit_u64<E: de::Error>(self, _: u64) -> Result<Value, E> {
        Ok(Value::Null)
    }

    fn visit_i128<E: de::Error>(self, _: i128) -> Result<Value, E> {
        Ok(Value::Null)
    }

    fn visit_u128<E: de::Error>(self, _: u128) -> Result<Value, E> {
        Ok(Value::Null)
    }

    fn visit_f64<E: de::Error>(self, _: f64) -> Result<Value, E> {
        Ok(Value::Null)
    }

    fn visit_str<E: de::Error>(self, text: &str) -> Result<Value, E> {
        Ok(self.leaf(text))
    }

    fn visit_bytes<E: de::Error>(self, _: &[u8]) -> Result<Value, E> {
        Ok(Value::Null)
    }

    fn visit_unit<E: de::Error>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }

    fn visit_none<E: de::Error>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }

    fn visit_some<D: Deserializer<'de>>(self, deserializer: D) -> Result<Value, D::Error> {
        deserializer.deserialize_any(self)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Value, A::Error> {
        while seq.next_element::<IgnoredAny>()?.is_some() {}
        Ok(Value::Null)
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Value, A::Error> {
        let Shape::Map(fields) = self.0 else {
            while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
            return Ok(Value::Null);
        };
        let mut kept = Map::new();
        while let Some(field) = map.next_key_seed(Key(fields))? {
            match field {
                Some((name, shape)) => {
                    let value = map.next_value_seed(Reduced(shape))?;
                    kept.insert(name.to_owned(), value);
                }
                None => {
                    map.next_value::<IgnoredAny>()?;
                }
            }
        }
        Ok(Value::Object(kept))
    }
}

/// Reads a key and finds it among `fields`, without keeping it.
struct Key(&'static [(&'static str, Shape)]);

impl<'de> DeserializeSeed<'de> for Key {
    type Value = Option<(&'static str, Shape)>;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_str(self)
    }
}

impl<'de> Visitor<'de> for Key {
    type Value = Option<(&'static str, Shape)>;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a key")
    }

    fn visit_str<E: de::Error>(self, key: &str) -> Result<Self::Value, E> {
        Ok(self.0.iter().copied().find(|(name, _)| *name == key))
    }

    fn visit_bytes<E: de::Error>(self, _: &[u8]) -> Result<Self::Value, E> {
        Ok(None)
    }
}

/// The shortest and the longest wait before a list or a watch of Remediations that failed is
/// tried again: the wait doubles from the first to the second after each failure in a row, and is
/// back to the first once a Remediation arrives. A missing (`404`) or refused (`403`) source is so
/// asked again at most every `RETRY_WAIT_MAX`, for as long as the term lasts.
pub(crate) const RETRY_WAIT_MIN: Duration = Duration::from_secs(1);
pub(crate) const RETRY_WAIT_MAX: Duration = Duration::from_secs(30);

/// The wait of [`RETRY_WAIT_MIN`] doubling to [`RETRY_WAIT_MAX`], with no jitter.
#[derive(Debug)]
pub(crate) struct RetryWait {
    next: Duration,
}

impl Default for RetryWait {
    fn default() -> Self {
        RetryWait {
            next: RETRY_WAIT_MIN,
        }
    }
}

impl Iterator for RetryWait {
    type Item = Duration;

    fn next(&mut self) -> Option<Duration> {
        let wait = self.next;
        self.next = (wait * 2).min(RETRY_WAIT_MAX);
        Some(wait)
    }
}

impl Backoff for RetryWait {
    fn reset(&mut self) {
        self.next = RETRY_WAIT_MIN;
    }
}

/// The watches of Remediations, on the whole cluster or one per namespace in `namespaces`, as
/// kausa's own (`run::watches`), in pages of `LIST_PAGE_SIZE` and started over after a `403` or an
/// error inside an open watch, but waiting [`RetryWait`] after each failure.
pub(crate) fn watch(client: &Client, namespaces: &[String]) -> Watches<Remediation> {
    watches_with::<Remediation, _>(client, namespaces, &watcher_config(), RetryWait::default)
}

/// What the watch keeps across terms, for as long as the process lives: the limiter of the
/// `remediation ignored` line and when the `remediation source missing` line was last written;
/// and, for the current term only, whether each of its watches has listed since its last failure.
#[derive(Debug, Default)]
pub(crate) struct State {
    limiter: RefCell<Limiter>,
    missing: Cell<Option<Instant>>,
    /// How many `remediation source missing` lines were written.
    missing_lines: Cell<u64>,
    /// Each watch of the term, the whole cluster's or one per namespace, and whether it has
    /// listed since its last failure: one entry per watch, set again by [`State::begin`].
    listed: RefCell<BTreeMap<WatchKey, bool>>,
}

impl State {
    /// A new term: the watches of `namespaces`, or the one of the whole cluster when it is empty,
    /// none of them listed yet.
    pub(crate) fn begin(&self, namespaces: &[String]) {
        let mut listed = self.listed.borrow_mut();
        listed.clear();
        if namespaces.is_empty() {
            listed.insert(None, false);
        } else {
            listed.extend(namespaces.iter().map(|n| (Some(n.clone()), false)));
        }
    }

    /// Whether every watch of the term has listed since its last failure: what `SOURCE_READY`
    /// reads while the term holds. Before the first term, no watch has.
    pub(crate) fn ready(&self) -> bool {
        let listed = self.listed.borrow();
        !listed.is_empty() && listed.values().all(|&done| done)
    }

    /// Records whether `watch` has listed, and says whether every watch of the term has.
    fn set_listed(&self, watch: &WatchKey, done: bool) -> bool {
        let mut listed = self.listed.borrow_mut();
        listed.insert(watch.clone(), done);
        listed.values().all(|&done| done)
    }

    /// How many `remediation source missing` lines were written.
    #[cfg(test)]
    pub(crate) fn missing_lines(&self) -> u64 {
        self.missing_lines.get()
    }
}

/// The next item of `watches`, taken only while no create of `incidents` waits for its answer
/// (`Incidents::poll_no_create`): the server stores an Incident before its answer reaches kausa,
/// and kurita may propose for it in between; read then, its Remediation would find no entry and
/// be ignored as `incident-unknown`. A create waits at most `WRITE_BOUND`, and the watch as long.
/// Cancel-safe, as `StreamExt::next` is: an item is taken only when it is returned.
pub(crate) fn next<S: Stream + Unpin>(
    watches: &mut S,
    incidents: &Incidents,
) -> impl Future<Output = Option<S::Item>> {
    futures::future::poll_fn(move |cx| {
        std::task::ready!(incidents.poll_no_create(cx));
        watches.poll_next_unpin(cx)
    })
}

/// Handles one item of `watch`: a record listed or changed is checked, then queued, then marked;
/// a delete is ignored; `InitDone` sets the gauge to 1 once every watch of the term has listed,
/// and a list or a watch that could not start sets it to 0 and logs. Nothing here touches
/// readiness or the watch counters. Only an unwritable log is returned.
pub(crate) fn handle(
    watch: &WatchKey,
    item: Result<watcher::Event<Remediation>, watcher::Error>,
    incidents: &Incidents,
    outbox: &Outbox,
) -> io::Result<()> {
    let Some(state) = incidents.remediations() else {
        return Ok(());
    };
    match item {
        Ok(watcher::Event::Apply(record) | watcher::Event::InitApply(record)) => {
            if outbox.term.holds() {
                return report(&record.object, incidents, state, outbox);
            }
            Ok(())
        }
        Ok(watcher::Event::Delete(_) | watcher::Event::Init) => Ok(()),
        Ok(watcher::Event::InitDone) => {
            let ready = state.set_listed(watch, true);
            incidents
                .metrics()
                .set_gauge(SOURCE_READY, &[], u64::from(ready));
            Ok(())
        }
        Err(watcher::Error::InitialListFailed(error) | watcher::Error::WatchStartFailed(error)) => {
            state.set_listed(watch, false);
            missing(&error, incidents, state)
        }
        // An error inside an open watch: the watch lists again, and the gauge says the source is
        // there until a list or a watch fails to start.
        Err(_) => Ok(()),
    }
}

/// One record, in this order: the checks against the table and the clock; on a record that passed
/// them, its acceptance, kept apart from `reported` by a table that keeps 0029's marks and by no
/// other; on a report, the queue; the mark, only when the message was queued; on an ignored
/// record, its counter and, when the limiter gives one, a `remediation ignored` line with only its
/// checked namespace and name.
fn report(object: &Value, incidents: &Incidents, state: &State, outbox: &Outbox) -> io::Result<()> {
    let (outcome, acceptance) = {
        let table = incidents.table();
        let (outcome, acceptance) = checked(object, &table, Timestamp::now());
        let outcome = match outcome {
            Outcome::Report(report) => Ok(Some((report.key(), report.proposal()))),
            Outcome::Nothing => Ok(None),
            Outcome::Ignored(reason) => Err(reason),
        };
        (outcome, acceptance)
    };
    if let Some(acceptance) = acceptance {
        incidents
            .table_mut()
            .accept(acceptance.slot, acceptance.uid, acceptance.accepted);
    }
    match outcome {
        Ok(None) => Ok(()),
        Ok(Some(((slot, uid), proposal))) => {
            let queued =
                outbox.enqueue_low(Low::Remediation(proposal), tokio::time::Instant::now())?;
            if queued == LowEnqueued::Queued {
                incidents.table_mut().mark_reported(slot, uid);
            }
            Ok(())
        }
        Err(reason) => ignored(reason, object, incidents, state),
    }
}

fn ignored(reason: Reason, object: &Value, incidents: &Incidents, state: &State) -> io::Result<()> {
    incidents
        .metrics()
        .inc(IGNORED, &[("reason", reason.as_str())]);
    let mut limiter = state.limiter.borrow_mut();
    let Some(line) = limiter.line(reason, object, Instant::now()) else {
        return Ok(());
    };
    log::warn(
        "remediation ignored",
        json!({
            "reason": line.reason.as_str(),
            "namespace": line.namespace,
            "name": line.name,
        }),
    )
}

/// A list or a watch that could not start: the gauge goes to 0 and, at most once an hour, the
/// line says why, with the code and the reason of the API server's answer and never its message.
fn missing(error: &kube::Error, incidents: &Incidents, state: &State) -> io::Result<()> {
    incidents.metrics().set_gauge(SOURCE_READY, &[], 0);
    let now = Instant::now();
    if state
        .missing
        .get()
        .is_some_and(|at| now.saturating_duration_since(at) < MISSING_LOG_PERIOD)
    {
        return Ok(());
    }
    state.missing.set(Some(now));
    state
        .missing_lines
        .set(state.missing_lines.get().saturating_add(1));
    let reason = match error {
        kube::Error::Api(status) if status.code == 404 => NOT_INSTALLED.to_owned(),
        kube::Error::Api(status) if status.code == 403 => NOT_ALLOWED.to_owned(),
        kube::Error::Api(_) => api_failure(error),
        _ => FAILED.to_owned(),
    };
    log::warn("remediation source missing", json!({"reason": reason}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::detect::Detection;
    use crate::incident_resource::table::{Accepted, Table};
    use crate::incidents::Settings;
    use crate::incidents::tests::{SETTINGS, client, metrics, runtime};
    use crate::leader::Term;
    use crate::metrics::Metrics;
    use crate::notify::tests::{TTL, detected_for, nowhere};
    use crate::notify::{DEFAULT_MAX_PER_HOUR, QUEUE_LIMIT};
    use crate::remediation::{Action, check, example_entry};
    use kube::core::Status;

    const FP: &str = "5d0c2b7e9a1f4c38";
    const OTHER_FP: &str = "0a1b2c3d4e5f6a7b";
    const INCIDENT_UID: &str = "00000000-0000-4000-8000-0000000000aa";
    const OTHER_UID: &str = "00000000-0000-4000-8000-0000000000bb";
    const TARGET_UID: &str = "00000000-0000-4000-8000-000000000003";
    /// The `firstSeen` of `example_entry`, and a proposal 12 seconds later.
    const FIRST_SEEN: &str = "2026-11-24T10:00:00Z";
    const PROPOSED_AT: &str = "2026-11-24T10:00:12Z";

    const ON: Settings = Settings {
        report_remediations: true,
        ..SETTINGS
    };

    /// The Incidents of a server never reached, with the report on, holding the crash loop of
    /// `shop/web` of each fingerprint of `fingerprints`.
    fn incidents_of(fingerprints: &[&str]) -> Incidents<'static> {
        let incidents = Incidents::new(client("http://127.0.0.1:9"), ON, metrics());
        for fp in fingerprints {
            incidents
                .table_mut()
                .insert(example_entry(Detection::CrashLoop, fp), Instant::now())
                .expect("room in the table");
        }
        incidents
    }

    fn outbox_with<'a>(metrics: &'a Metrics, term: &'a Term) -> Outbox<'a> {
        Outbox::new(nowhere(), TTL, DEFAULT_MAX_PER_HOUR, metrics, term)
    }

    /// `<fingerprint>.<firstSeenUnix>` of the Incident of `fp`.
    fn rest(fp: &str) -> String {
        let first: Timestamp = FIRST_SEEN.parse().expect("a timestamp");
        format!("{fp}.{}", first.as_second())
    }

    /// kurita's record of the Incident of `fp`, proposing `action`, with fields kausa does not
    /// read.
    fn record(fp: &str, action: &str) -> Value {
        json!({
            "apiVersion": "kurita.fedeam.com/v1alpha1",
            "kind": "Remediation",
            "metadata": {
                "namespace": "shop",
                "name": format!("kurita.{}", rest(fp)),
                "uid": "00000000-0000-4000-8000-0000000000cc",
                "resourceVersion": "5",
                "labels": {"app.kubernetes.io/name": "kurita"},
                "managedFields": [{"manager": "kurita", "fieldsV1": {"f:spec": {}}}],
            },
            "spec": {
                "incident": {
                    "name": format!("kausa.{}", rest(fp)),
                    "uid": INCIDENT_UID,
                    "detection": "D001",
                    "fingerprint": fp,
                },
                "target": {
                    "apiVersion": "apps/v1",
                    "kind": "Deployment",
                    "name": "web",
                    "uid": TARGET_UID,
                },
                "action": action,
                "mode": "proposed",
                "proposedAt": PROPOSED_AT,
                "rolloutUndo": {"fromRevision": 7, "toRevision": 6},
                "decider": {"rule": "R001", "version": "0.1.0"},
            },
        })
    }

    fn with(mut record: Value, pointer: &str, value: Value) -> Value {
        *record.pointer_mut(pointer).expect("the field exists") = value;
        record
    }

    fn reduced(record: &Value) -> Remediation {
        serde_json::from_value(record.clone()).expect("a reduced Remediation")
    }

    fn apply(record: &Value) -> Result<watcher::Event<Remediation>, watcher::Error> {
        Ok(watcher::Event::Apply(reduced(record)))
    }

    /// One record for each reason a record is ignored, against `incidents_of(&[FP])`; the
    /// duplicate is the valid record, once its Incident was reported.
    fn ignored_records() -> [(Reason, Value); 5] {
        let valid = record(FP, "rollout-undo");
        [
            (
                Reason::IncidentUnknown,
                with(valid.clone(), "/spec/incident/uid", json!(OTHER_UID)),
            ),
            (
                Reason::Invalid,
                with(valid.clone(), "/spec/proposedAt", json!("yesterday")),
            ),
            (
                Reason::UnknownAction,
                with(valid.clone(), "/spec/action", json!("scale-to-zero")),
            ),
            (
                Reason::TargetMismatch,
                with(valid.clone(), "/spec/target/name", json!("api")),
            ),
            (
                Reason::TimeOutOfRange,
                with(valid, "/spec/proposedAt", json!("2026-11-24T09:59:59Z")),
            ),
        ]
    }

    fn ignored_count(incidents: &Incidents, reason: Reason) -> u64 {
        incidents
            .metrics()
            .counter(IGNORED, &[("reason", reason.as_str())])
    }

    fn reported(incidents: &Incidents, fp: &str) -> bool {
        let name = format!("kausa.{}", rest(fp));
        let uid = crate::incident_resource::Uid::parse(INCIDENT_UID).expect("a UID");
        let table = incidents.table();
        let (_, entry) = table.find("shop", &name, uid).expect("the entry");
        entry.reported()
    }

    #[test]
    fn a_valid_record_is_checked_then_queued_then_its_incident_marked() {
        let rt = runtime();
        let _guard = rt.enter();
        let incidents = incidents_of(&[FP]);
        let (metrics, term) = (Metrics::default(), Term::unbounded());
        let outbox = outbox_with(&metrics, &term);
        handle(
            &None,
            apply(&record(FP, "rollout-undo")),
            &incidents,
            &outbox,
        )
        .expect("the log");
        assert_eq!(outbox.low_queue().len(), 1);
        assert!(reported(&incidents, FP));
        let Low::Remediation(proposal) = &outbox.low_queue()[0] else {
            panic!("a remediation");
        };
        assert_eq!(proposal.action(), "rollout-undo");
        assert_eq!(proposal.fingerprint(), FP);
        // Nothing is counted as ignored.
        for reason in Reason::ALL {
            assert_eq!(ignored_count(&incidents, reason), 0, "{reason:?}");
        }
    }

    #[test]
    fn a_record_dropped_on_arrival_is_not_marked_and_the_next_relist_reports_it() {
        let rt = runtime();
        let _guard = rt.enter();
        let incidents = incidents_of(&[FP]);
        let (metrics, term) = (Metrics::default(), Term::unbounded());
        let outbox = outbox_with(&metrics, &term);
        // A queue full of `detected` messages: a lower message is dropped on arrival.
        for i in 0..QUEUE_LIMIT {
            outbox
                .enqueue(detected_for(&format!("fp-{i}")))
                .expect("the log");
        }
        let valid = record(FP, "rollout-undo");
        handle(&None, apply(&valid), &incidents, &outbox).expect("the log");
        assert!(outbox.low_queue().is_empty());
        assert!(!reported(&incidents, FP));
        // Once there is room, a relist evaluates the record again and reports it.
        outbox.clear();
        let relist = [
            Ok(watcher::Event::Init),
            Ok(watcher::Event::InitApply(reduced(&valid))),
            Ok(watcher::Event::InitDone),
        ];
        for item in relist {
            handle(&None, item, &incidents, &outbox).expect("the log");
        }
        assert_eq!(outbox.low_queue().len(), 1);
        assert!(reported(&incidents, FP));
        assert_eq!(ignored_count(&incidents, Reason::Duplicate), 0);
    }

    /// The record accepted for the Incident of `fp`, if any.
    fn accepted(incidents: &Incidents, fp: &str) -> Option<Accepted> {
        let name = format!("kausa.{}", rest(fp));
        let uid = crate::incident_resource::Uid::parse(INCIDENT_UID).expect("a UID");
        let table = incidents.table();
        let (slot, _) = table.find("shop", &name, uid).expect("the entry");
        table.accepted(slot, uid)
    }

    #[test]
    fn with_ends_a_dropped_message_and_none_still_record_the_acceptance() {
        let rt = runtime();
        let _guard = rt.enter();
        let proposed = PROPOSED_AT
            .parse::<Timestamp>()
            .expect("a timestamp")
            .as_second();
        let with_ends = |fp: &str| {
            let incidents = Incidents::new(client("http://127.0.0.1:9"), ON, metrics());
            *incidents.table_mut() = Table::with_ends();
            incidents
                .table_mut()
                .insert(example_entry(Detection::CrashLoop, fp), Instant::now())
                .expect("room in the table");
            incidents
        };
        // A message dropped on arrival marks nothing, and its record is accepted.
        let incidents = with_ends(FP);
        let (metrics, term) = (Metrics::default(), Term::unbounded());
        let outbox = outbox_with(&metrics, &term);
        for i in 0..QUEUE_LIMIT {
            outbox
                .enqueue(detected_for(&format!("fp-{i}")))
                .expect("the log");
        }
        let valid = record(FP, "rollout-undo");
        handle(&None, apply(&valid), &incidents, &outbox).expect("the log");
        assert!(outbox.low_queue().is_empty());
        assert!(!reported(&incidents, FP));
        let rollback = Accepted {
            action: Action::RolloutUndo,
            proposed_at: proposed,
        };
        assert_eq!(accepted(&incidents, FP), Some(rollback));
        // Its report on a relist leaves the first acceptance as it is.
        outbox.clear();
        handle(&None, apply(&valid), &incidents, &outbox).expect("the log");
        assert_eq!(outbox.low_queue().len(), 1);
        assert!(reported(&incidents, FP));
        assert_eq!(accepted(&incidents, FP), Some(rollback));
        // `none` is accepted, and nothing else changes.
        let incidents = with_ends(FP);
        let outbox = outbox_with(&metrics, &term);
        handle(&None, apply(&record(FP, "none")), &incidents, &outbox).expect("the log");
        assert!(outbox.low_queue().is_empty());
        assert!(!reported(&incidents, FP));
        assert_eq!(
            accepted(&incidents, FP),
            Some(Accepted {
                action: Action::None,
                proposed_at: proposed,
            })
        );
        // Without ends, 0028's table: nothing is accepted.
        let incidents = incidents_of(&[FP]);
        handle(&None, apply(&record(FP, "none")), &incidents, &outbox).expect("the log");
        assert_eq!(accepted(&incidents, FP), None);
    }

    #[test]
    fn each_reason_is_counted_and_queues_nothing() {
        let rt = runtime();
        let _guard = rt.enter();
        for (reason, ignored) in ignored_records() {
            let incidents = incidents_of(&[FP]);
            let (metrics, term) = (Metrics::default(), Term::unbounded());
            let outbox = outbox_with(&metrics, &term);
            handle(&None, apply(&ignored), &incidents, &outbox).expect("the log");
            assert!(outbox.low_queue().is_empty(), "{reason:?}");
            assert!(!reported(&incidents, FP), "{reason:?}");
            for other in Reason::ALL {
                let expected = u64::from(other == reason);
                assert_eq!(ignored_count(&incidents, other), expected, "{reason:?}");
            }
        }
        // The duplicate: the same record again once its Incident was reported.
        let incidents = incidents_of(&[FP]);
        let (metrics, term) = (Metrics::default(), Term::unbounded());
        let outbox = outbox_with(&metrics, &term);
        let valid = record(FP, "rollout-undo");
        handle(&None, apply(&valid), &incidents, &outbox).expect("the log");
        handle(&None, apply(&valid), &incidents, &outbox).expect("the log");
        assert_eq!(outbox.low_queue().len(), 1);
        assert_eq!(ignored_count(&incidents, Reason::Duplicate), 1);
        // Every reason is covered.
        let mut covered: Vec<Reason> = ignored_records().map(|(r, _)| r).to_vec();
        covered.push(Reason::Duplicate);
        assert_eq!(covered, Reason::ALL);
    }

    #[test]
    fn none_is_never_queued_nor_counted_nor_marked() {
        let rt = runtime();
        let _guard = rt.enter();
        let incidents = incidents_of(&[FP]);
        let (metrics, term) = (Metrics::default(), Term::unbounded());
        let outbox = outbox_with(&metrics, &term);
        handle(&None, apply(&record(FP, "none")), &incidents, &outbox).expect("the log");
        assert!(outbox.low_queue().is_empty());
        assert!(!reported(&incidents, FP));
        for reason in Reason::ALL {
            assert_eq!(ignored_count(&incidents, reason), 0, "{reason:?}");
        }
    }

    #[test]
    fn one_message_per_incident_across_a_relist() {
        let rt = runtime();
        let _guard = rt.enter();
        let incidents = incidents_of(&[FP, OTHER_FP]);
        let (metrics, term) = (Metrics::default(), Term::unbounded());
        let outbox = outbox_with(&metrics, &term);
        let records = [record(FP, "rollout-undo"), record(OTHER_FP, "inspect")];
        for _ in 0..2 {
            handle(&None, Ok(watcher::Event::Init), &incidents, &outbox).expect("the log");
            for r in &records {
                handle(
                    &None,
                    Ok(watcher::Event::InitApply(reduced(r))),
                    &incidents,
                    &outbox,
                )
                .expect("the log");
            }
            handle(&None, Ok(watcher::Event::InitDone), &incidents, &outbox).expect("the log");
        }
        let fingerprints: Vec<String> = outbox
            .low_queue()
            .iter()
            .map(|item| match item {
                Low::Remediation(p) => p.fingerprint().to_owned(),
                other => panic!("a remediation, not {:?}", other.kind()),
            })
            .collect();
        assert_eq!(fingerprints, [FP, OTHER_FP]);
        assert_eq!(ignored_count(&incidents, Reason::Duplicate), 2);
    }

    #[test]
    fn a_delete_is_ignored() {
        let rt = runtime();
        let _guard = rt.enter();
        let incidents = incidents_of(&[FP]);
        let (metrics, term) = (Metrics::default(), Term::unbounded());
        let outbox = outbox_with(&metrics, &term);
        let deleted = Ok(watcher::Event::Delete(reduced(&record(FP, "rollout-undo"))));
        handle(&None, deleted, &incidents, &outbox).expect("the log");
        assert!(outbox.low_queue().is_empty());
        assert!(!reported(&incidents, FP));
    }

    #[test]
    fn past_the_term_a_record_is_neither_checked_nor_queued_nor_marked() {
        let rt = runtime();
        let _guard = rt.enter();
        let incidents = incidents_of(&[FP]);
        let (metrics, term) = (Metrics::default(), Term::unbounded());
        let outbox = outbox_with(&metrics, &term);
        term.close();
        handle(
            &None,
            apply(&record(FP, "rollout-undo")),
            &incidents,
            &outbox,
        )
        .expect("the log");
        let unknown = with(
            record(FP, "rollout-undo"),
            "/spec/incident/uid",
            json!(OTHER_UID),
        );
        handle(&None, apply(&unknown), &incidents, &outbox).expect("the log");
        assert!(outbox.low_queue().is_empty());
        assert!(!reported(&incidents, FP));
        assert_eq!(ignored_count(&incidents, Reason::IncidentUnknown), 0);
    }

    fn list_failed(code: u16) -> Result<watcher::Event<Remediation>, watcher::Error> {
        let status = Status::failure("an invented message", "an invented reason").with_code(code);
        Err(watcher::Error::InitialListFailed(kube::Error::Api(
            status.boxed(),
        )))
    }

    fn source_ready(metrics: &Metrics) -> Option<String> {
        metrics
            .render()
            .lines()
            .find(|l| l.starts_with(SOURCE_READY))
            .map(str::to_owned)
    }

    /// The watch counters and readiness are kausa's own watches': a failing source of
    /// Remediations touches none of them.
    fn assert_untouched(metrics: &Metrics) {
        assert!(metrics.is_ready());
        for counter in [
            "kausa_watch_relists_total",
            "kausa_watch_restarts_total",
            "kausa_watch_errors_total",
        ] {
            assert!(
                !metrics
                    .render()
                    .contains(&format!("{counter}{{watch=\"remediations\"")),
                "{counter}"
            );
            for watch in ["pods", "events", "deployments", "remediations"] {
                assert_eq!(
                    metrics.counter(counter, &[("watch", watch)]),
                    0,
                    "{counter}"
                );
            }
        }
    }

    #[test]
    fn a_missing_or_refused_source_sets_the_gauge_and_logs_once_an_hour() {
        for code in [404, 403] {
            let rt = runtime();
            let _guard = rt.enter();
            let incidents = incidents_of(&[FP]);
            let metrics = incidents.metrics();
            metrics.set_ready();
            let term = Term::unbounded();
            let outbox = outbox_with(metrics, &term);
            let state = incidents.remediations().expect("the report is on");
            for _ in 0..5 {
                handle(&None, list_failed(code), &incidents, &outbox).expect("the log");
            }
            assert_eq!(state.missing_lines(), 1, "{code}");
            assert_eq!(
                source_ready(metrics).as_deref(),
                Some("kausa_remediation_source_ready 0")
            );
            assert_untouched(metrics);
            // A list that succeeds shows the source; a later failure hides it again, with no
            // line within the hour.
            handle(&None, Ok(watcher::Event::Init), &incidents, &outbox).expect("the log");
            handle(&None, Ok(watcher::Event::InitDone), &incidents, &outbox).expect("the log");
            assert_eq!(
                source_ready(metrics).as_deref(),
                Some("kausa_remediation_source_ready 1")
            );
            handle(&None, list_failed(code), &incidents, &outbox).expect("the log");
            assert_eq!(
                source_ready(metrics).as_deref(),
                Some("kausa_remediation_source_ready 0")
            );
            assert_eq!(state.missing_lines(), 1, "{code}");
            // An hour after the line, the next failure writes it again.
            let hour_ago = Instant::now()
                .checked_sub(MISSING_LOG_PERIOD)
                .expect("an hour after the clock's start");
            state.missing.set(Some(hour_ago));
            handle(&None, list_failed(code), &incidents, &outbox).expect("the log");
            assert_eq!(state.missing_lines(), 2, "{code}");
            assert_untouched(metrics);
        }
    }

    #[test]
    fn with_a_watch_per_namespace_the_source_is_ready_only_once_every_one_has_listed() {
        let shop = Some("shop".to_owned());
        let pay = Some("pay".to_owned());
        // Either order: a refused namespace keeps the gauge at 0 whatever the other one does.
        for refused_first in [true, false] {
            let rt = runtime();
            let _guard = rt.enter();
            let incidents = incidents_of(&[FP]);
            let metrics = incidents.metrics();
            metrics.set_ready();
            let term = Term::unbounded();
            let outbox = outbox_with(metrics, &term);
            let state = incidents.remediations().expect("the report is on");
            // Before the first term, no watch has listed.
            assert!(!state.ready());
            state.begin(&["shop".to_owned(), "pay".to_owned()]);
            let gauge = |metrics: &Metrics| source_ready(metrics).unwrap_or_default();
            if refused_first {
                handle(&shop, list_failed(403), &incidents, &outbox).expect("the log");
                handle(&pay, Ok(watcher::Event::InitDone), &incidents, &outbox).expect("the log");
            } else {
                handle(&pay, Ok(watcher::Event::InitDone), &incidents, &outbox).expect("the log");
                assert_eq!(gauge(metrics), "kausa_remediation_source_ready 0");
                handle(&shop, list_failed(403), &incidents, &outbox).expect("the log");
            }
            assert_eq!(gauge(metrics), "kausa_remediation_source_ready 0");
            assert!(!state.ready());
            // The refused namespace lists: both have, and the source is ready.
            handle(&shop, Ok(watcher::Event::InitDone), &incidents, &outbox).expect("the log");
            assert_eq!(gauge(metrics), "kausa_remediation_source_ready 1");
            assert!(state.ready());
            // One fails again: 0, though the other still lists.
            handle(&pay, list_failed(403), &incidents, &outbox).expect("the log");
            assert_eq!(gauge(metrics), "kausa_remediation_source_ready 0");
            handle(&shop, Ok(watcher::Event::InitDone), &incidents, &outbox).expect("the log");
            assert_eq!(gauge(metrics), "kausa_remediation_source_ready 0");
            // A new term starts every watch unlisted again.
            handle(&pay, Ok(watcher::Event::InitDone), &incidents, &outbox).expect("the log");
            assert_eq!(gauge(metrics), "kausa_remediation_source_ready 1");
            state.begin(&["shop".to_owned(), "pay".to_owned()]);
            handle(&shop, Ok(watcher::Event::InitDone), &incidents, &outbox).expect("the log");
            assert_eq!(gauge(metrics), "kausa_remediation_source_ready 0");
            assert_untouched(metrics);
        }
    }

    #[test]
    fn a_namespace_refused_over_the_api_server_keeps_the_source_not_ready() {
        use crate::incidents::tests::{Answer, api_server, failure, reply};
        use futures::StreamExt;
        let list = json!({
            "apiVersion": "kurita.fedeam.com/v1alpha1",
            "kind": "RemediationList",
            "metadata": {"resourceVersion": "10"},
            "items": [],
        });
        let (url, _requests) = api_server(move |request| {
            if request.path.contains("watch=true") {
                Answer::Hang
            } else if request.path.contains("/namespaces/shop/") {
                failure(403)
            } else {
                reply(200, list.clone())
            }
        });
        let rt = runtime();
        rt.block_on(async {
            let incidents = Incidents::new(client(&url), ON, metrics());
            let metrics = incidents.metrics();
            metrics.set_ready();
            let term = Term::unbounded();
            let outbox = outbox_with(metrics, &term);
            let namespaces = ["shop".to_owned(), "pay".to_owned()];
            incidents
                .remediations()
                .expect("the report is on")
                .begin(&namespaces);
            let mut watch = watch(incidents.client(), &namespaces);
            // Until the listing namespace has listed and the refused one has failed twice, in
            // whatever order the two watches bring them.
            let (mut listed, mut refused) = (false, 0);
            while !listed || refused < 2 {
                let item = tokio::time::timeout(Duration::from_secs(10), watch.next())
                    .await
                    .expect("an item within 10 seconds");
                let Some((key, Some(item))) = item else {
                    panic!("the watch ended");
                };
                match (key.as_deref(), &item) {
                    (Some("pay"), Ok(watcher::Event::InitDone)) => listed = true,
                    (Some("shop"), Err(_)) => refused += 1,
                    (Some("pay"), Err(_)) => panic!("the listing namespace failed"),
                    _ => {}
                }
                handle(&key, item, &incidents, &outbox).expect("the log");
                if listed && refused > 0 {
                    assert_eq!(
                        source_ready(metrics).as_deref(),
                        Some("kausa_remediation_source_ready 0")
                    );
                }
            }
            assert_untouched(metrics);
        });
    }

    #[test]
    fn the_retry_wait_doubles_to_its_bound_and_starts_over_on_reset() {
        let mut wait = RetryWait::default();
        let waits: Vec<u64> = (&mut wait).take(7).map(|d| d.as_secs()).collect();
        assert_eq!(waits, [1, 2, 4, 8, 16, 30, 30]);
        wait.reset();
        assert_eq!(wait.next(), Some(RETRY_WAIT_MIN));
        assert_eq!(RETRY_WAIT_MAX, Duration::from_secs(30));
    }

    #[test]
    fn a_404_then_a_list_over_the_api_server_shows_the_source_without_a_restart() {
        use crate::incidents::tests::{Answer, api_server, failure, reply, sent};
        use futures::StreamExt;
        use std::sync::atomic::{AtomicUsize, Ordering};
        let lists = AtomicUsize::new(0);
        let valid = record(FP, "rollout-undo");
        let list = json!({
            "apiVersion": "kurita.fedeam.com/v1alpha1",
            "kind": "RemediationList",
            "metadata": {"resourceVersion": "10"},
            "items": [valid],
        });
        let (url, requests) = api_server(move |request| {
            if request.path.contains("watch=true") {
                Answer::Hang
            } else if lists.fetch_add(1, Ordering::SeqCst) == 0 {
                failure(404)
            } else {
                reply(200, list.clone())
            }
        });
        let rt = runtime();
        rt.block_on(async {
            let incidents = Incidents::new(client(&url), ON, metrics());
            incidents
                .table_mut()
                .insert(example_entry(Detection::CrashLoop, FP), Instant::now())
                .expect("room in the table");
            let metrics = incidents.metrics();
            metrics.set_ready();
            let term = Term::unbounded();
            let outbox = outbox_with(metrics, &term);
            let mut watch = watch(incidents.client(), &[]);
            let mut seen = Vec::new();
            loop {
                let item = tokio::time::timeout(Duration::from_secs(10), watch.next())
                    .await
                    .expect("an item within 10 seconds");
                let Some((key, Some(item))) = item else {
                    panic!("the watch ended");
                };
                assert_eq!(key, None);
                let done = matches!(item, Ok(watcher::Event::InitDone));
                seen.push(match &item {
                    Ok(watcher::Event::Init) => "init",
                    Ok(watcher::Event::InitApply(_)) => "init-apply",
                    Ok(watcher::Event::InitDone) => "init-done",
                    Ok(_) => "other",
                    Err(_) => "error",
                });
                if seen.last() == Some(&"error") {
                    handle(&key, item, &incidents, &outbox).expect("the log");
                    assert_eq!(
                        source_ready(metrics).as_deref(),
                        Some("kausa_remediation_source_ready 0")
                    );
                } else {
                    handle(&key, item, &incidents, &outbox).expect("the log");
                }
                if done {
                    break;
                }
            }
            // The watcher announces a list before it asks for one.
            assert_eq!(seen, ["init", "error", "init", "init-apply", "init-done"]);
            assert_eq!(
                source_ready(metrics).as_deref(),
                Some("kausa_remediation_source_ready 1")
            );
            let state = incidents.remediations().expect("the report is on");
            assert_eq!(state.missing_lines(), 1);
            assert_untouched(metrics);
            assert_eq!(outbox.low_queue().len(), 1);
        });
        let paths: Vec<String> = sent(&requests).into_iter().map(|r| r.path).collect();
        assert!(paths.len() >= 2, "{paths:?}");
        for path in &paths[..2] {
            assert!(
                path.starts_with("/apis/kurita.fedeam.com/v1alpha1/remediations?"),
                "{path}"
            );
            assert!(!path.contains("watch=true"), "{path}");
        }
        assert!(
            sent(&requests).iter().all(|r| r.method == "GET"),
            "only list and watch"
        );
    }

    #[test]
    fn the_watch_is_per_namespace_when_namespaces_are_listed() {
        use crate::incidents::tests::{Answer, api_server, sent};
        use futures::StreamExt;
        let (url, requests) = api_server(|_| Answer::Hang);
        let rt = runtime();
        rt.block_on(async {
            let mut watch = watch(&client(&url), &["shop".to_owned(), "pay".to_owned()]);
            let deadline = tokio::time::Instant::now() + Duration::from_millis(500);
            while tokio::time::timeout_at(deadline, watch.next())
                .await
                .is_ok()
            {}
        });
        let mut paths: Vec<String> = sent(&requests).into_iter().map(|r| r.path).collect();
        paths.sort();
        assert_eq!(paths.len(), 2, "{paths:?}");
        assert!(
            paths[0].starts_with("/apis/kurita.fedeam.com/v1alpha1/namespaces/pay/remediations?")
        );
        assert!(
            paths[1].starts_with("/apis/kurita.fedeam.com/v1alpha1/namespaces/shop/remediations?")
        );
    }

    /// Records whose checks must give the same outcome reduced as whole: the valid ones, each
    /// ignored one, and fields of the wrong type or too long where the checks read them.
    fn equivalence_cases() -> Vec<Value> {
        let valid = record(FP, "rollout-undo");
        let long = "a".repeat(MAX_NAME_LEN + 1);
        let at_bound = "a".repeat(MAX_NAME_LEN);
        let mut cases = vec![valid.clone(), record(FP, "none"), record(FP, "inspect")];
        cases.extend(ignored_records().map(|(_, r)| r));
        for pointer in [
            "/metadata/namespace",
            "/metadata/name",
            "/spec/incident/name",
            "/spec/incident/uid",
            "/spec/incident/detection",
            "/spec/incident/fingerprint",
            "/spec/target/apiVersion",
            "/spec/target/kind",
            "/spec/target/name",
            "/spec/target/uid",
            "/spec/action",
            "/spec/mode",
            "/spec/proposedAt",
        ] {
            for value in [
                json!(null),
                json!(7),
                json!(true),
                json!(["web"]),
                json!({"name": "web"}),
                json!(long),
                json!(at_bound),
                json!(""),
            ] {
                cases.push(with(valid.clone(), pointer, value));
            }
        }
        for pointer in ["/spec/incident", "/spec/target", "/spec", "/metadata"] {
            for value in [json!(null), json!("web"), json!([]), json!(3)] {
                cases.push(with(valid.clone(), pointer, value));
            }
        }
        cases
    }

    #[test]
    fn the_reduced_record_checks_as_the_whole_one() {
        let rt = runtime();
        let _guard = rt.enter();
        let incidents = incidents_of(&[FP]);
        let now = Timestamp::now();
        let cases = equivalence_cases();
        assert!(cases.len() > 100);
        for whole in cases {
            let reduced = reduced(&whole);
            let table = incidents.table();
            assert_eq!(
                check(&reduced.object, &table, now),
                check(&whole, &table, now),
                "{whole}"
            );
            // The `remediation ignored` line gives the same fields.
            for reason in Reason::ALL {
                let (mut a, mut b) = (Limiter::default(), Limiter::default());
                let at = Instant::now();
                assert_eq!(
                    a.line(reason, &reduced.object, at),
                    b.line(reason, &whole, at),
                    "{whole}"
                );
            }
        }
    }

    #[test]
    fn the_reduced_record_keeps_only_its_shape_and_its_resource_version() {
        let mut whole = record(FP, "rollout-undo");
        whole["spec"]["incident"]["fingerprint"] = json!("f".repeat(1 << 20));
        let reduced = reduced(&whole);
        assert_eq!(reduced.metadata.resource_version.as_deref(), Some("5"));
        assert_eq!(
            reduced.object,
            json!({
                "metadata": {"namespace": "shop", "name": format!("kurita.{}", rest(FP))},
                "spec": {
                    "incident": {
                        "name": format!("kausa.{}", rest(FP)),
                        "uid": INCIDENT_UID,
                        "detection": "D001",
                        "fingerprint": null,
                    },
                    "target": {
                        "apiVersion": "apps/v1",
                        "kind": "Deployment",
                        "name": "web",
                        "uid": TARGET_UID,
                    },
                    "action": "rollout-undo",
                    "mode": "proposed",
                    "proposedAt": PROPOSED_AT,
                },
            })
        );
        // Not even a malformed object fails: it is reduced to what it holds of the shape.
        let odd: Remediation =
            serde_json::from_value(json!({"metadata": 3, "spec": [1, {"a": null}], "x": {}}))
                .expect("a reduced Remediation");
        assert_eq!(odd.object, json!({"metadata": null, "spec": null}));
        assert_eq!(odd.metadata.resource_version, None);
    }
}
