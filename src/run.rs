//! `kausa run`: the controller loop. It watches Pods, Warning events and, unless `--no-rollouts`,
//! Deployments, keeps small records, correlates owners and logs each incident when it settles.
//!
//! Status as of 2026-11-04 (v0.6.0, with the metrics of its own observability): incidents are
//! written to kausa's log and, with `--endpoint` or `--dry-run`, explained by the model or their
//! request logged (`explain.rs`); with `--endpoint` and without `--no-events`, the explanation is also an
//! Event (`events.rs`). The API calls are the watches (one of Pods, one of Warning events and,
//! unless `--no-rollouts`, one of Deployments on the whole cluster, or one of each per watched
//! namespace; docs/adr/0018-stuck-rollouts.md), the metadata reads of ReplicaSets and
//! Jobs, `pods/log` for `D001`, `D003` and `D008` unless `--no-logs`, the Event writes and, with
//! `--history`, the Explanation writes and their sweep, at start and hourly in the explanation
//! slot (docs/reference/permissions.md, docs/adr/0014-explanation-history.md).
//! Each settled incident's fact statement is in its log line and, unless `--no-events` or
//! `--dry-run`, written as a `Detected` Event from a slot of its own that never waits for the
//! model (`report.rs`, docs/adr/0027-fact-statement-for-the-detections.md). With
//! `--notify-url-file`, each detection and each new explanation is also posted to the webhook, one
//! at a time, from a slot of its own beside the explanation's (`notify.rs`,
//! docs/adr/0015-notifications.md). `--metrics-address` serves the counters (`metrics.rs`).
//!
//! With `--leader-lease`, only the holder of that Lease acts (docs/adr/0019-high-availability.md):
//! `run` keeps what lives across terms (the metrics and their listener, the term, the budget and
//! the deduplication cache), a standby reads the Lease and nothing else, and each term of the
//! leader runs `lead`, whose watches, records, queues and owner cache are dropped when it ends.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::convert::Infallible;
use std::fmt::Debug;
use std::future::Future;
use std::io;
use std::pin::{Pin, pin};
use std::task::{Context, Poll, ready};
use std::time::{Duration, Instant};

use futures::stream::{self, BoxStream, FuturesUnordered, SelectAll};
use futures::{Stream, StreamExt};
use k8s_openapi::api::apps::v1::{Deployment, ReplicaSet};
use k8s_openapi::api::batch::v1::Job;
use k8s_openapi::api::core::v1::Pod;
use k8s_openapi::api::events::v1::Event;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::ObjectMeta;
use k8s_openapi::jiff::{SignedDuration, Timestamp};
use k8s_openapi::serde::de::DeserializeOwned;
use kube::config::KubeConfigOptions;
use kube::core::NamespaceResourceScope;
use kube::runtime::utils::Backoff;
use kube::runtime::watcher;
use kube::{Api, Client, Config, Resource};
use serde_json::json;
use tokio::net::{TcpListener, TcpStream};
use tokio::signal::unix::{SignalKind, signal};

use crate::breaker::{Breaker, State as BreakerState};
use crate::budget::{Allowance, Budget, Dedup, HOURLY_SPENT};
use crate::context::Gathered;
use crate::detect::{Detection, detect_event, detect_rollout};
use crate::end;
use crate::events::Writer;
use crate::explain::{self, LogSource, Next, QUEUE_LIMIT, Settings, Shared, Work};
use crate::fact;
use crate::history::{self, History};
use crate::incident::{
    Closing, EventView, Incident, PodView, Tracker, collect_signals, rollout_signals,
};
use crate::incident_resource::table::{self, Accepted, Refusal};
use crate::incidents::{self, Incidents};
use crate::leader::pure::{TIMINGS, Timings};
use crate::leader::{self, KubeLease, LEASE_ERROR_PERIOD, LeaseApi, LeaseErrors, Lost, Term};
use crate::log;
use crate::metrics::{self, Metrics};
use crate::notify::{Low, LowOutcome, LowType, Notifier, Outbox, Outgoing};
use crate::outcome::{ByOwner, Verdict};
use crate::owner::{
    CacheReads, Hop, OwnerLookup, REFUSED, bounded_name, is_dns_label, is_dns_subdomain, top_owner,
};
use crate::prompt;
use crate::record::{
    DeploymentRecord, EventRecord, OwnerRef, PodRecord, REVISION_ANNOTATION, Uid, controller_of,
    parse_revision,
};
use crate::remediation::Reason;
use crate::remediations;
use crate::report::{self, About, Fact, IncidentData, MaybeUid, Reporter};

/// The reporting controller of the Events kausa writes, excluded from its own watch.
pub const REPORTING_CONTROLLER: &str = "kausa";

/// How often the current state is turned into signals.
const TICK: Duration = Duration::from_secs(5);
/// How long a Warning event counts as a current signal after it last happened. Chosen longer than
/// the interval at which client-go's event recorder is thought to update a repeated event (about
/// five minutes at most; a hypothesis to verify on a live cluster), so that a probe that keeps
/// failing stays a signal between two updates of its event.
pub const EVENT_FRESHNESS: SignedDuration = SignedDuration::from_mins(10);
/// How long an owner lookup is reused, and how long a failed one is not retried.
const OWNER_CACHE_TTL: Duration = Duration::from_secs(600);
const OWNER_ERROR_TTL: Duration = Duration::from_secs(30);
/// How many metrics connections are answered at once; more wait in the listen backlog.
const MAX_CONNECTIONS: usize = 8;
/// How long to wait after a failed accept (for example, out of file descriptors).
const ACCEPT_BACKOFF: Duration = Duration::from_millis(100);
/// How long one owner lookup may take before it counts as failed.
const OWNER_LOOKUP_TIMEOUT: Duration = Duration::from_secs(5);
/// Objects per list request of the Pod, Event and Deployment watches, instead of kube-runtime's
/// 500: a watch holds a whole page while it decodes it, and a page of 500 Deployments with large
/// annotations is about 129 MB. Chosen in docs/research/2026-11-02-list-pages.md: the lowest peak
/// of 500, 250, 100 and 50 with such a page, for about ten times the list requests.
const LIST_PAGE_SIZE: u32 = 50;

pub struct Options {
    pub settle: SignedDuration,
    /// How to explain incidents; `None` logs them only.
    pub explain: Option<Settings>,
    /// Where to serve `/metrics`, `/healthz` and `/readyz`, if anywhere.
    pub metrics_address: Option<String>,
    /// The namespaces to watch, in the order given; empty watches the whole cluster.
    pub namespaces: Vec<String>,
    /// Whether to watch Deployments for stalled rollouts (`D014`); `--no-rollouts` turns it off
    /// (docs/adr/0018-stuck-rollouts.md).
    pub rollouts: bool,
    /// With `--leader-lease`, the Lease this replica acts under: it acts only while it holds it,
    /// and waits as a standby otherwise (docs/adr/0019-high-availability.md).
    pub leader_lease: Option<LeaderLease>,
    /// Whether to write a `Detected` Event for each settled incident, and the reporting instance
    /// it is written with: unless `--no-events` or `--dry-run`
    /// (docs/adr/0027-fact-statement-for-the-detections.md, point 2).
    pub detected: Option<String>,
    /// With `--notify-url-file`, the webhook and the bounds of its `detected` messages
    /// (docs/adr/0015-notifications.md, docs/adr/0027-fact-statement-for-the-detections.md).
    pub notify: Option<Notify>,
    /// With `--incidents`, each settled fact keeps what its Incident needs, the fact slot creates
    /// it and a slot of its own sweeps them
    /// (docs/adr/0028-incident-resource-and-remediation-report.md, points 1, 3 and 4).
    pub incidents: Option<crate::incidents::Settings>,
}

/// The webhook of `--notify-url-file` and the bounds of its `detected` messages.
pub struct Notify {
    pub notifier: Notifier,
    /// `--notify-max-per-hour`: the most `detected` messages started in any 60 minutes.
    pub max_per_hour: usize,
    /// `--dedup-hours`: a fingerprint's `detected` message is sent once in this time.
    pub dedup_ttl: Duration,
}

/// The Lease of `--leader-lease` and this replica's identity in it.
pub struct LeaderLease {
    pub namespace: String,
    pub name: String,
    /// `POD_NAME`, compared byte for byte with the Lease's holder.
    pub identity: String,
}

impl LeaderLease {
    /// The flag's own `<namespace>/<name>`, the only name of the Lease that kausa logs.
    fn flag(&self) -> String {
        format!("{}/{}", self.namespace, self.name)
    }
}

/// Which watch an item comes from: `None` is the cluster-wide watch, `Some(n)` the watch of
/// namespace `n` (docs/adr/0013-namespaced-install-mode.md).
pub type WatchKey = Option<String>;

/// Which kind of object a watch reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    Pods,
    Events,
    Deployments,
}

/// Whether a record in `namespace` comes from `watch`: every record does for the cluster-wide
/// watch, and only its namespace's records for a namespace's watch.
fn inside(watch: &WatchKey, namespace: &str) -> bool {
    watch.as_deref().is_none_or(|n| n == namespace)
}

/// Whether a watch error is the API server refusing the list or the watch (`403`). The status
/// code decides, not the reason (docs/adr/0013-namespaced-install-mode.md). kube-client 5.3.0
/// checks the watch response's status, so a refused watch is a `WatchStartFailed`; with 4.2.1 it
/// was a `WatchFailed`. Both are matched.
fn forbidden(error: &watcher::Error) -> bool {
    match error {
        watcher::Error::InitialListFailed(kube::Error::Api(status))
        | watcher::Error::WatchStartFailed(kube::Error::Api(status))
        | watcher::Error::WatchFailed(kube::Error::Api(status))
        | watcher::Error::WatchError(status) => status.code == 403,
        _ => false,
    }
}

/// Whether a watch error is an expired resource version (`410` in the watch): the watcher lists
/// again, which `kausa_watch_relists_total` counts, so it is not a watch error. On a cluster that
/// serves the Event watch without a watch cache, such as k3s, it comes every few minutes
/// (docs/research/2026-10-26-resource-use-on-a-raspberry-pi.md).
fn expired(error: &watcher::Error) -> bool {
    matches!(error, watcher::Error::WatchError(status) if status.code == 410)
}

/// Whether a watch error came inside an open watch (`WatchError`): the API server could not go on
/// from the watch's resource version. kube-runtime 4.2.0 lists again only after a `410` and
/// resumes after any other from the same resource version, where the API server can fail the same
/// way until that version expires. k3s does, for minutes at a time, on the Event watch
/// (docs/journal/2026-11-18-the-soak-sampler-on-macos.md), so `Restarting` lists again instead.
fn interrupted(error: &watcher::Error) -> bool {
    matches!(error, watcher::Error::WatchError(_))
}

/// Which watches have sent `InitDone` at least once. kausa is ready once every watch has: 3 on
/// the whole cluster, or 3 per namespace, and 2 for each with `--no-rollouts`
/// (docs/adr/0013-namespaced-install-mode.md, docs/adr/0018-stuck-rollouts.md).
struct Readiness {
    total: usize,
    listed: HashSet<(Kind, WatchKey)>,
}

impl Readiness {
    /// The watches `run` starts for `namespaces`: one Pod, one event and, with `rollouts`, one
    /// Deployment watch per namespace, or one of each on the whole cluster when the list is empty.
    fn new(namespaces: &[String], rollouts: bool) -> Self {
        Readiness {
            total: (2 + usize::from(rollouts)) * namespaces.len().max(1),
            listed: HashSet::new(),
        }
    }

    /// Records that `watch` of `kind` has listed, and says whether every watch now has. A repeated
    /// `InitDone` of one watch counts once, and readiness never goes back.
    fn listed(&mut self, kind: Kind, watch: &WatchKey) -> bool {
        self.listed.insert((kind, watch.clone()));
        self.listed.len() >= self.total
    }

    /// Whether `watch` of `kind` has sent `InitDone` in this term; changes nothing. An `Init` of
    /// such a watch begins a relist.
    fn has_listed(&self, kind: Kind, watch: &WatchKey) -> bool {
        self.listed.contains(&(kind, watch.clone()))
    }
}

/// How long a watch error that repeats with the same text is folded. Once its backoff has grown,
/// a watch retries every 30 seconds, so an error that lasts gives one line in ten; a new or
/// changed error is still logged at once, and the counter sees every one.
const WATCH_ERROR_PERIOD: Duration = Duration::from_secs(300);

/// What `WatchErrors::report` decides for one error.
#[derive(Debug, PartialEq)]
struct Reported {
    /// The text this error replaced and the repeats of it that were folded and never reported,
    /// present only when there were some.
    superseded: Option<(String, u64)>,
    /// How many repeats were folded since this error's last line; `None` folds the error.
    line: Option<u64>,
}

/// The watch error lines of one term: every error is counted in `kausa_watch_errors_total`, and
/// logged the first time, when its text changes, and at most once per `WATCH_ERROR_PERIOD` while
/// it repeats, with how many repeats were folded since the last line. When the text changes, the
/// repeats folded of the old text get a line of their own first, so no folded repeat goes
/// unreported. A watch that works in between does not end the error: a `PrevKv=nil` error comes
/// back after each relist (docs/research/2026-10-26-resource-use-on-a-raspberry-pi.md). Memory
/// is bounded: one entry per watch, since texts that carry a key never repeat.
#[derive(Default)]
struct WatchErrors {
    /// Per watch, the text last logged, when, and the repeats folded since.
    logged: HashMap<(Kind, WatchKey), (String, Instant, u64)>,
}

impl WatchErrors {
    /// Decides what to log for an error of `watch` with `text` at `now`.
    fn report(&mut self, kind: Kind, watch: &WatchKey, text: &str, now: Instant) -> Reported {
        let key = (kind, watch.clone());
        if let Some((last, at, folded)) = self.logged.get_mut(&key)
            && last == text
        {
            if now.duration_since(*at) < WATCH_ERROR_PERIOD {
                *folded += 1;
                return Reported {
                    superseded: None,
                    line: None,
                };
            }
            let count = *folded;
            (*at, *folded) = (now, 0);
            return Reported {
                superseded: None,
                line: Some(count),
            };
        }
        let superseded = self
            .logged
            .insert(key, (text.to_owned(), now, 0))
            .and_then(|(old, _, folded)| (folded > 0).then_some((old, folded)));
        Reported {
            superseded,
            line: Some(0),
        }
    }

    /// Logs `msg` for an error of `watch` at `now`, unless it is folded; `folded` is present only
    /// when repeats were. A changed text first logs the old one with the repeats folded of it.
    fn log(
        &mut self,
        msg: &str,
        kind: Kind,
        watch: &WatchKey,
        error: &watcher::Error,
        now: Instant,
    ) -> io::Result<()> {
        let text = error.to_string();
        let reported = self.report(kind, watch, &text, now);
        if let Some((old, folded)) = reported.superseded {
            log::warn(
                msg,
                json!({"namespace": watch, "error": old, "folded": folded}),
            )?;
        }
        let Some(folded) = reported.line else {
            return Ok(());
        };
        let mut fields = json!({"namespace": watch, "error": text});
        if folded > 0 {
            fields["folded"] = json!(folded);
        }
        log::warn(msg, fields)
    }
}

/// The error of a watch that ended: kausa stops, since a watcher with a backoff only ends when
/// its stream does.
fn ended(kind: Kind, watch: &WatchKey) -> RunError {
    let kind = match kind {
        Kind::Pods => "pod",
        Kind::Events => "event",
        Kind::Deployments => "deployment",
    };
    RunError::Failure(match watch {
        None => format!("the {kind} watch ended"),
        Some(namespace) => format!("the {kind} watch of namespace {namespace} ended"),
    })
}

/// An item of one watch, tagged with its watch; `None` once that watch has ended.
pub(crate) type Tagged<K> = (WatchKey, Option<Result<watcher::Event<K>, watcher::Error>>);

/// The watches of one kind, merged: one on the whole cluster, or one per namespace.
pub(crate) type Watches<K> = SelectAll<BoxStream<'static, Tagged<K>>>;

/// One watch that starts over with a fresh watcher after a `403`, so that it lists again once
/// access is back: kube-runtime 4.2.0 relists only after a failed list, and resumes a refused watch
/// (a `WatchStartFailed` with kube-client 5.3.0, which checks the watch response's status; a
/// `WatchFailed` with 4.2.1) from its resource version, which would never bring back the objects
/// that did not change while `State` had dropped them (docs/adr/0013-namespaced-install-mode.md).
/// It starts over the same way after any error inside an open watch (`interrupted`), so that a
/// watch the API server cannot resume lists again instead of asking for the same resource version
/// until it expires. After every error it waits for `backoff` before the next poll, as
/// `StreamBackoff` does, but only an object the watch brings resets the delay, not a list: every
/// fresh watcher sends `Init` and lists, so a refused namespace, or a watch that fails after every list, still backs off to the
/// longest delay instead of being retried at the shortest one.
struct Restarting<S, F, B> {
    start: F,
    watch: Option<S>,
    backoff: B,
    delay: Option<Pin<Box<tokio::time::Sleep>>>,
}

impl<S, F, B> Restarting<S, F, B> {
    fn new(start: F, backoff: B) -> Self {
        Restarting {
            start,
            watch: None,
            backoff,
            delay: None,
        }
    }
}

impl<K, S, F, B> Stream for Restarting<S, F, B>
where
    S: Stream<Item = Result<watcher::Event<K>, watcher::Error>> + Unpin,
    F: FnMut() -> S + Unpin,
    B: Backoff,
{
    type Item = S::Item;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = &mut *self;
        if let Some(delay) = this.delay.as_mut() {
            ready!(delay.as_mut().poll(cx));
            this.delay = None;
        }
        let watch = this.watch.get_or_insert_with(&mut this.start);
        let item = ready!(watch.poll_next_unpin(cx));
        match &item {
            Some(Err(error)) => {
                if forbidden(error) || interrupted(error) {
                    this.watch = None;
                }
                // The default backoff never runs out; one that did would retry without a delay.
                if let Some(delay) = this.backoff.next() {
                    this.delay = Some(Box::pin(tokio::time::sleep(delay)));
                }
            }
            Some(Ok(watcher::Event::Apply(_) | watcher::Event::Delete(_))) => {
                this.backoff.reset();
            }
            Some(Ok(_)) | None => {}
        }
        Poll::Ready(item)
    }
}

/// The watcher settings every watch starts from: lists in pages of [`LIST_PAGE_SIZE`].
pub(crate) fn watcher_config() -> watcher::Config {
    watcher::Config::default().page_size(LIST_PAGE_SIZE)
}

/// Starts one watch of `K` per namespace, or one on the whole cluster when `namespaces` is empty,
/// each with `config` and kube-runtime's default backoff (0.8 to 30 seconds, and back to the
/// shortest after 2 minutes without an error), started over after a `403` or an error inside an
/// open watch (`Restarting`). Each watch ends with a `(watch, None)` item, so the loop knows
/// which one ended.
fn watches<K>(client: &Client, namespaces: &[String], config: &watcher::Config) -> Watches<K>
where
    K: Resource<Scope = NamespaceResourceScope> + Clone + DeserializeOwned + Debug + Send + 'static,
    K::DynamicType: Default,
{
    watches_with(client, namespaces, config, watcher::DefaultBackoff::default)
}

/// [`watches`] with the backoff `backoff` starts for each watch instead of kube-runtime's default.
pub(crate) fn watches_with<K, B>(
    client: &Client,
    namespaces: &[String],
    config: &watcher::Config,
    backoff: fn() -> B,
) -> Watches<K>
where
    K: Resource<Scope = NamespaceResourceScope> + Clone + DeserializeOwned + Debug + Send + 'static,
    K::DynamicType: Default,
    B: Backoff + Send + Unpin + 'static,
{
    let apis: Vec<(WatchKey, Api<K>)> = if namespaces.is_empty() {
        vec![(None, Api::all(client.clone()))]
    } else {
        namespaces
            .iter()
            .map(|n| (Some(n.clone()), Api::namespaced(client.clone(), n)))
            .collect()
    };
    stream::select_all(apis.into_iter().map(|(watch, api)| {
        let end = watch.clone();
        let config = config.clone();
        let start = move || watcher(api.clone(), config.clone()).boxed();
        Restarting::new(start, backoff())
            .map(move |item| (watch.clone(), Some(item)))
            .chain(stream::once(async move { (end, None) }))
            .boxed()
    }))
}

/// How many explanations the deduplication cache keeps at most.
const DEDUP_CAPACITY: usize = 1024;

/// Why `kausa run` stopped with an error.
pub enum RunError {
    /// It could not start, or a watch ended (exit code 1).
    Failure(String),
    /// Its log could not be written (exit code 2).
    Output(io::Error),
}

impl From<io::Error> for RunError {
    fn from(error: io::Error) -> Self {
        RunError::Output(error)
    }
}

/// The client configuration: the in-cluster service account when kausa runs in a Pod (the API
/// server's address is in its environment), otherwise the current context of the kubeconfig. No
/// debug overrides from the environment (impersonation, another server address) are applied.
async fn client() -> Result<Client, String> {
    let config = if std::env::var_os("KUBERNETES_SERVICE_HOST").is_some() {
        Config::incluster().map_err(|e| e.to_string())?
    } else {
        Config::from_kubeconfig(&KubeConfigOptions::default())
            .await
            .map_err(|e| e.to_string())?
    };
    Client::try_from(config).map_err(|e| e.to_string())
}

/// The `namespaces` field of the `started` line: the watched namespaces sorted, so that an
/// operator can check the list, or `null` for the whole cluster.
fn watched(namespaces: &[String]) -> serde_json::Value {
    if namespaces.is_empty() {
        return serde_json::Value::Null;
    }
    let mut sorted = namespaces.to_vec();
    sorted.sort();
    json!(sorted)
}

/// The `notifications` field of the `started` line: the format and the webhook's host (never its
/// path, query or token), or `null` with notifications off.
fn notifications(notifier: Option<&Notifier>) -> serde_json::Value {
    notifier.map_or(
        serde_json::Value::Null,
        |n| json!({"format": n.format().name(), "host": n.host()}),
    )
}

/// The `leader_lease` field of the `started` line: the flag's own `<namespace>/<name>`, or `null`
/// without `--leader-lease`.
fn leader_lease(lease: Option<&LeaderLease>) -> serde_json::Value {
    lease.map_or(serde_json::Value::Null, |l| json!(l.flag()))
}

/// Runs until `SIGTERM` or `SIGINT`.
pub async fn run(options: Options) -> Result<(), RunError> {
    let client = client()
        .await
        .map_err(|e| RunError::Failure(format!("cannot configure the Kubernetes client: {e}")))?;
    let version = client
        .apiserver_version()
        .await
        .map_err(|e| RunError::Failure(format!("cannot reach the Kubernetes API server: {e}")))?;
    log::info(
        "started",
        json!({
            "version": env!("CARGO_PKG_VERSION"),
            "server": version.git_version,
            "settle_seconds": options.settle.as_secs(),
            "namespaces": watched(&options.namespaces),
            "rollouts": options.rollouts,
            "notifications": notifications(options.notify.as_ref().map(|n| &n.notifier)),
            "leader_lease": leader_lease(options.leader_lease.as_ref()),
            // `null` without a model client: no --endpoint, or --dry-run.
            "model_timeout_seconds": options
                .explain
                .as_ref()
                .and_then(|s| s.model.as_ref())
                .map(|client| client.timeout().as_secs()),
        }),
    )?;

    let listen = |kind, name: &str| {
        signal(kind).map_err(|e| RunError::Failure(format!("cannot listen for {name}: {e}")))
    };
    let mut terminate = listen(SignalKind::terminate(), "SIGTERM")?;
    let mut interrupt = listen(SignalKind::interrupt(), "SIGINT")?;
    let metrics = Metrics::default();
    let listener = match &options.metrics_address {
        Some(address) => Some(
            TcpListener::bind(address)
                .await
                .map_err(|e| RunError::Failure(format!("cannot listen on {address}: {e}")))?,
        ),
        None => None,
    };
    // Unbounded without --leader-lease; closed while this replica is a standby
    // (docs/adr/0019-high-availability.md).
    let term = if options.leader_lease.is_some() {
        Term::closed()
    } else {
        Term::unbounded()
    };
    // The webhook's queue, its table of `detected` messages sent and its cap, across terms.
    let outbox = options
        .notify
        .as_ref()
        .map(|n| Outbox::new(&n.notifier, n.dedup_ttl, n.max_per_hour, &metrics, &term));
    let shared = options.explain.as_ref().map(|settings| Shared {
        budget: RefCell::new(Budget::new(
            settings.calls_per_hour,
            settings.calls_per_day,
            Instant::now(),
        )),
        dedup: RefCell::new(Dedup::new(settings.dedup_ttl, DEDUP_CAPACITY)),
        breaker: RefCell::new(Breaker::new()),
        writer: (settings.events && settings.model.is_some())
            .then(|| Writer::new(client.clone(), settings.instance.clone())),
        history: settings
            .history_days
            .filter(|_| settings.model.is_some())
            .map(|days| History::new(client.clone(), days)),
        metrics: &metrics,
        outbox: outbox.as_ref(),
        term: &term,
    });
    let incidents = incidents_of(&client, &options, &metrics);
    let reporter = reporter(
        &client,
        &options,
        outbox.as_ref(),
        incidents.as_ref(),
        &metrics,
        &term,
    );
    show_start(&metrics, &options, shared.as_ref(), Instant::now());
    let lease = options
        .leader_lease
        .as_ref()
        .map(|l| KubeLease::new(client.clone(), &l.namespace, &l.name, TIMINGS.call_timeout));
    let cluster = KubeCluster::new(client, &options);
    // A signal ends the process, so the stop is awaited at most once.
    let stop = async move {
        tokio::select! {
            biased;
            _ = terminate.recv() => {}
            _ = interrupt.recv() => {}
        }
    };
    Serving {
        options: &options,
        lease: lease.as_ref(),
        cluster: &cluster,
        shared: shared.as_ref(),
        reporter: reporter.as_ref(),
        outbox: outbox.as_ref(),
        metrics: &metrics,
        term: &term,
        listener: listener.as_ref(),
        timings: TIMINGS,
        tick: TICK,
    }
    .serve(stop)
    .await
}

/// What a term acts on: its watches, its owner lookups and its explanations. `KubeCluster` in
/// production; the tests script it.
trait Cluster {
    type Lookup: OwnerLookup;

    /// Starts the watches of one term: Pods, Warning events and, with `rollouts`, Deployments, one
    /// of each per namespace or on the whole cluster (docs/adr/0013-namespaced-install-mode.md,
    /// docs/adr/0018-stuck-rollouts.md).
    fn watch(&self, namespaces: &[String], rollouts: bool) -> Watched;

    /// An owner lookup whose cache is empty, for one term.
    fn lookup(&self) -> Self::Lookup;

    /// The explanation of `job` (`explain::run`).
    fn explain<'a>(
        &'a self,
        job: Work,
        settings: &'a Settings,
        shared: &'a Shared<'_>,
    ) -> Explaining<'a>;
}

/// The watches of one term.
struct Watched {
    pods: Watches<Pod>,
    events: Watches<Event>,
    /// `None` with `--no-rollouts`.
    deployments: Option<Watches<Deployment>>,
}

/// The Incidents and their table, across terms, only with `options.incidents`
/// (docs/adr/0028-incident-resource-and-remediation-report.md, point 1).
fn incidents_of<'a>(
    client: &Client,
    options: &Options,
    metrics: &'a Metrics,
) -> Option<Incidents<'a>> {
    options
        .incidents
        .map(|settings| Incidents::new(client.clone(), settings, metrics))
}

/// The fact path: its Events, its `detected` messages, its Incidents, or any of them; `None` with
/// none of them.
fn reporter<'a>(
    client: &Client,
    options: &Options,
    outbox: Option<&'a Outbox<'a>>,
    incidents: Option<&'a Incidents<'a>>,
    metrics: &'a Metrics,
    term: &'a Term,
) -> Option<Reporter<'a>> {
    (options.detected.is_some() || outbox.is_some() || incidents.is_some()).then(|| Reporter {
        writer: options
            .detected
            .as_ref()
            .map(|instance| Writer::new(client.clone(), instance.clone())),
        outbox,
        incidents,
        metrics,
        term,
    })
}

/// The cluster through the API server.
struct KubeCluster {
    client: Client,
    /// Whether the owner lookups keep a ReplicaSet's revision: with incidents on.
    keep_revision: bool,
}

impl KubeCluster {
    /// The cluster of `client`, whose owner lookups keep a ReplicaSet's revision only with
    /// `options.incidents` (docs/adr/0028-incident-resource-and-remediation-report.md, point 3).
    fn new(client: Client, options: &Options) -> KubeCluster {
        KubeCluster {
            client,
            keep_revision: options.incidents.is_some(),
        }
    }
}

impl Cluster for KubeCluster {
    type Lookup = KubeLookup;

    fn watch(&self, namespaces: &[String], rollouts: bool) -> Watched {
        let selector = format!("type=Warning,reportingController!={REPORTING_CONTROLLER}");
        Watched {
            pods: watches::<Pod>(&self.client, namespaces, &watcher_config()),
            events: watches::<Event>(
                &self.client,
                namespaces,
                &watcher_config().fields(&selector),
            ),
            // Only Deployments past their progress deadline are kept, as records
            // (docs/adr/0018-stuck-rollouts.md).
            deployments: rollouts
                .then(|| watches::<Deployment>(&self.client, namespaces, &watcher_config())),
        }
    }

    fn lookup(&self) -> KubeLookup {
        KubeLookup {
            client: self.client.clone(),
            cache: RefCell::new(HashMap::new()),
            keep_revision: self.keep_revision,
        }
    }

    fn explain<'a>(
        &'a self,
        job: Work,
        settings: &'a Settings,
        shared: &'a Shared<'_>,
    ) -> Explaining<'a> {
        Box::pin(explain::run(job, self.client.clone(), settings, shared))
    }
}

/// Everything that lives across terms (docs/adr/0019-high-availability.md): the metrics and their
/// listener, the term, `Shared` (the budget, the deduplication cache and the writers), the fact
/// path's `Reporter` and the webhook's `Outbox`. A term's own state lives in `lead`.
struct Serving<'a, L, C> {
    options: &'a Options,
    /// The Lease's API. kausa elects only with `options.leader_lease` too; without the flag, no
    /// Lease call is ever made.
    lease: Option<&'a L>,
    cluster: &'a C,
    shared: Option<&'a Shared<'a>>,
    /// The fact path: its Event writer and the outbox of its `detected` messages
    /// (docs/adr/0027-fact-statement-for-the-detections.md).
    reporter: Option<&'a Reporter<'a>>,
    /// With `--notify-url-file`: the webhook's queue, its table of `detected` messages sent and its
    /// cap, kept across terms; the queue is emptied when a term ends.
    outbox: Option<&'a Outbox<'a>>,
    metrics: &'a Metrics,
    term: &'a Term,
    listener: Option<&'a TcpListener>,
    timings: Timings,
    tick: Duration,
}

/// The election of this process: the flag, the Lease's API and the `lease error` log.
struct Election<'a, L> {
    flag: &'a LeaderLease,
    api: &'a L,
    /// The flag's own `<namespace>/<name>`, the only name of the Lease that is logged.
    name: String,
    errors: LeaseErrors,
}

/// Why a leading phase ended.
enum Ending {
    /// `SIGTERM` or `SIGINT`.
    Stop,
    /// The controller stopped on an error (a watch ended, the log could not be written).
    Ended(RunError),
    /// The Lease was lost; the process stays, as a standby.
    Lost(Lost),
}

/// What the unbiased arms of a leading phase gave.
enum Step {
    Ended(RunError),
    Accepted(io::Result<TcpStream>),
    Served,
}

/// The next metrics connection.
async fn accept(listener: Option<&TcpListener>) -> io::Result<TcpStream> {
    let listener = listener.expect("guarded by the condition");
    listener.accept().await.map(|(stream, _)| stream)
}

/// After a failed accept (for example, out of file descriptors): logs it and waits a little.
async fn accept_failed(error: &io::Error) -> io::Result<()> {
    log::warn("metrics accept error", json!({"error": error.to_string()}))?;
    tokio::time::sleep(ACCEPT_BACKOFF).await;
    Ok(())
}

impl<L: LeaseApi, C: Cluster> Serving<'_, L, C> {
    /// Serves the metrics and runs the controller until `stop`. Without `--leader-lease`, one
    /// leading phase that never ends but on `stop` or an error, as before. With it, a standby
    /// phase (the Lease read every retry period, and nothing else) and a leading phase in turn: a
    /// lost Lease drops the term and goes back to standby, never out of the process.
    ///
    /// Each phase is one `select!`, `biased` only for `stop` and then the election (the standby's
    /// reads, the leader's keeper), so that a clean stop wins and a term that ended steps down
    /// before the controller is polled again. The controller and the metrics arms share the rest
    /// at random, as in v0.3.0: a flood of metrics connections cannot starve the controller while
    /// the keeper renews.
    async fn serve(self, stop: impl Future<Output = ()>) -> Result<(), RunError> {
        let election = self
            .options
            .leader_lease
            .as_ref()
            .zip(self.lease)
            .map(|(flag, api)| {
                let name = flag.flag();
                Election {
                    errors: LeaseErrors::new(&name, LEASE_ERROR_PERIOD),
                    flag,
                    api,
                    name,
                }
            });
        if election.is_some() {
            // A standby until it holds the Lease: no model call, no write, gauge 0, and the
            // endpoint shown closed (it calls nothing).
            self.term.close();
            self.metrics.set_leading(false);
            show_endpoint(self.metrics, BreakerState::Closed);
        }
        let mut stop = pin!(stop);
        let mut connections = FuturesUnordered::new();
        'run: loop {
            let acquired = match &election {
                None => None,
                Some(election) => {
                    let mut standing = pin!(leader::standby(
                        election.api,
                        &election.flag.identity,
                        &self.timings,
                        self.metrics,
                        &election.errors,
                    ));
                    let acquired = loop {
                        tokio::select! {
                            biased;
                            () = &mut stop => break 'run,
                            acquired = &mut standing => break acquired?,
                            accepted = accept(self.listener),
                                if self.listener.is_some() && connections.len() < MAX_CONNECTIONS =>
                                match accepted {
                                    Ok(stream) => {
                                        self.refresh_budget();
                                        connections.push(metrics::answer(stream, self.metrics));
                                    }
                                    Err(e) => accept_failed(&e).await?,
                                },
                            Some(()) = connections.next(), if !connections.is_empty() => {}
                        }
                    };
                    log::info("leading", json!({"lease": election.name}))?;
                    self.metrics
                        .inc("kausa_leadership_changes_total", &[("to", "leader")]);
                    self.metrics.set_leading(true);
                    // A takeover brings at most the start burst, whatever credit accrued while a
                    // standby (docs/adr/0021-refill-the-call-budget.md). Without --leader-lease
                    // the process start is the term start: `Budget::new` holds the burst.
                    if let Some(shared) = self.shared {
                        shared.budget.borrow_mut().start_term(Instant::now());
                    }
                    Some(acquired)
                }
            };
            // The leading phase. Its block drops the controller, with everything in flight, and
            // the keeper before the term's end is handled.
            let ending = {
                let mut leading = pin!(lead(
                    self.options,
                    self.cluster,
                    self.shared,
                    self.reporter,
                    self.outbox,
                    self.metrics,
                    self.tick
                ));
                let mut holding = pin!(async {
                    match (acquired, &election) {
                        (Some(acquired), Some(election)) => {
                            leader::hold(
                                election.api,
                                &election.flag.identity,
                                acquired,
                                self.term,
                                &self.timings,
                                self.metrics,
                                &election.errors,
                            )
                            .await
                        }
                        // Without --leader-lease the term never ends.
                        _ => std::future::pending().await,
                    }
                });
                loop {
                    tokio::select! {
                        biased;
                        () = &mut stop => break Ending::Stop,
                        lost = &mut holding => break match lost {
                            Ok(lost) => Ending::Lost(lost),
                            Err(error) => Ending::Ended(error.into()),
                        },
                        // Not biased: the controller and the metrics arms share at random.
                        step = async {
                            tokio::select! {
                                result = &mut leading => {
                                    let Err(error) = result;
                                    Step::Ended(error)
                                }
                                accepted = accept(self.listener),
                                    if self.listener.is_some()
                                        && connections.len() < MAX_CONNECTIONS =>
                                    Step::Accepted(accepted),
                                Some(()) = connections.next(), if !connections.is_empty() => {
                                    Step::Served
                                }
                            }
                        } => match step {
                            Step::Ended(error) => break Ending::Ended(error),
                            Step::Accepted(Ok(stream)) => {
                                self.refresh_budget();
                                connections.push(metrics::answer(stream, self.metrics));
                            }
                            Step::Accepted(Err(e)) => accept_failed(&e).await?,
                            Step::Served => {}
                        },
                    }
                }
            };
            match ending {
                Ending::Stop => {
                    // The Lease is released even if the lost ends cannot be logged.
                    let lost = self.lose_ends();
                    self.release(election.as_ref()).await?;
                    lost?;
                    break 'run;
                }
                Ending::Ended(error) => {
                    // kausa exits with the error that ended the term (1, or 2 for its log), even
                    // if the release cannot be logged.
                    let _ = self.release(election.as_ref()).await;
                    return Err(error);
                }
                Ending::Lost(lost) => {
                    self.lose_ends()?;
                    if let Some(election) = &election {
                        self.step_down(election, lost)?;
                    }
                }
            }
        }
        log::info("stopped", json!({}))?;
        Ok(())
    }

    /// Counts what the term's end loses of the end report: the closings not yet taken
    /// (docs/adr/0029-incident-end-report.md, point 7). Nothing without it.
    fn lose_ends(&self) -> io::Result<()> {
        match self.reporter.and_then(|r| r.incidents) {
            Some(incidents) => incidents.end_term(Instant::now()),
            None => Ok(()),
        }
    }

    /// Releases the Lease once the controller has stopped, while the term still holds: once, and
    /// the term is closed first, so nothing writes after it. Nothing without `--leader-lease`.
    async fn release(&self, election: Option<&Election<'_, L>>) -> io::Result<()> {
        let Some(election) = election else {
            return Ok(());
        };
        if !self.term.holds() {
            return Ok(());
        }
        let Some(version) = self.term.version() else {
            return Ok(());
        };
        self.term.close();
        leader::release(election.api, &version, &election.name, &self.timings).await
    }

    /// Sets `kausa_budget_calls_remaining` from the budget as it is now, before a metrics
    /// connection is answered: the bucket refills between scrapes with no pass of the controller
    /// (a standby runs none). Only when kausa explains with a model.
    fn refresh_budget(&self) {
        if let (Some(settings), Some(shared)) = (self.options.explain.as_ref(), self.shared)
            && settings.model.is_some()
        {
            show_budget(self.metrics, &shared.budget.borrow(), Instant::now());
        }
    }

    /// Steps down after a lost Lease, in place: the term is closed (the controller was already
    /// dropped with its records, queue, retries and owner cache), the notifications waiting for
    /// the webhook are dropped and counted, and the budget, the deduplication cache, the table of
    /// `detected` messages sent and their cap are kept for the next term: the budget's windows are kept, and its credit is cut to the start burst
    /// when the next term starts (docs/adr/0021-refill-the-call-budget.md). The queue, the records
    /// and the owner cache went with the controller, so their gauges read 0; the deduplication
    /// cache's gauge is left as it is. The breaker is kept too, and the endpoint is shown closed
    /// while a standby (docs/adr/0020-check-the-endpoint.md). A standby runs no tick, so the
    /// tick's gauges are cleared (docs/adr/0029-incident-end-report.md, point 6).
    fn step_down(&self, election: &Election<'_, L>, lost: Lost) -> io::Result<()> {
        self.term.close();
        let reason = match lost {
            Lost::NotRenewed => "not renewed in time",
            Lost::HeldByAnother => "held by another",
        };
        log::warn(
            "leadership lost",
            json!({"lease": election.name, "reason": reason}),
        )?;
        self.metrics
            .inc("kausa_leadership_changes_total", &[("to", "standby")]);
        self.metrics.set_leading(false);
        show_endpoint(self.metrics, BreakerState::Closed);
        show_held(self.metrics, self.options.rollouts, [0; 3], 0);
        self.metrics.clear_tick();
        if self.shared.is_some() {
            self.metrics.set_gauge(QUEUE_GAUGE, &[], 0);
        }
        if let Some(outbox) = self.outbox {
            let cleared = outbox.clear();
            if cleared > 0 {
                self.metrics.add(
                    "kausa_notifications_total",
                    &[("outcome", "dropped")],
                    cleared as u64,
                );
            }
            // The messages of the lower classes dropped with the queue.
            if reports_low(self.reporter, Some(outbox)) {
                count_low(outbox, self.metrics);
            }
            // The source shown not ready while a standby, with `--report-remediations` only.
            if reports_remediations(self.reporter, Some(outbox)) {
                self.metrics.set_gauge(remediations::SOURCE_READY, &[], 0);
            }
        }
        Ok(())
    }
}

/// One term of the controller: the watches (Pods, Warning events and, unless `--no-rollouts`,
/// Deployments), the records, the tracker, the tick, the explanation queue and slot, the
/// notification slot, the delayed retries and a fresh owner lookup. All of it is dropped when the
/// term ends. Returns only on an error: a watch that ended, or a log that cannot be written.
async fn lead<C: Cluster>(
    options: &Options,
    cluster: &C,
    shared: Option<&Shared<'_>>,
    reporter: Option<&Reporter<'_>>,
    outbox: Option<&Outbox<'_>>,
    metrics: &Metrics,
    tick: Duration,
) -> Result<Infallible, RunError> {
    let lookup = cluster.lookup();
    let Watched {
        mut pods,
        mut events,
        mut deployments,
    } = cluster.watch(&options.namespaces, options.rollouts);
    let mut readiness = Readiness::new(&options.namespaces, options.rollouts);
    let mut watch_errors = WatchErrors::default();
    // The Incidents whose end is reported, with the end report only
    // (docs/adr/0029-incident-end-report.md).
    let end_report = reporter
        .and_then(|r| r.incidents)
        .filter(|i| i.reports_end());
    let mut state = State::default();
    if end_report.is_some() {
        state.drops = Drops::new(&options.namespaces);
    }
    let mut tracker = Tracker::new(options.settle);
    let mut ticker = tokio::time::interval(tick);
    let mut queue: VecDeque<Work> = VecDeque::new();
    let mut running: Option<Explaining<'_>> = None;
    // The notification being sent, beside the explanation slot: a slow webhook never holds it.
    let mut notifying: Option<Notifying<'_>> = None;
    // Jobs whose first call failed with a transient error while the breaker stayed closed, and
    // when they may be tried again.
    let mut delayed: Vec<(Instant, Work)> = Vec::new();

    // When the last sweep of the history began (docs/adr/0014-explanation-history.md): a sweep is
    // due at once in each term.
    let mut last_sweep: Option<Instant> = None;
    // Whether the budget made the slot wait the last time it was asked
    // (docs/adr/0021-refill-the-call-budget.md; not the breaker), and whether `explanations
    // waiting` was logged since the queue was last empty.
    let mut waiting = false;
    let mut announced = false;

    // The facts of this term's settled incidents, and the `Detected` Event being written: a slot
    // of its own, which no model call and no webhook holds
    // (docs/adr/0027-fact-statement-for-the-detections.md).
    let mut facts = report::Queue::default();
    let mut reporting: Option<Notifying<'_>> = None;
    // The Incident sweep being run, and when the last one began: never in the fact slot nor in
    // the explanation slot, so a fact waits for it no longer than for a write (invariant 6).
    let mut incident_sweeping: Option<Notifying<'_>> = None;
    let mut last_incident_sweep: Option<Instant> = None;
    // The forced reads of the outcome checks, only with the end report
    // (docs/adr/0029-incident-end-report.md, point 2): nothing is listed otherwise.
    let mut read_slot = ReadSlot::new();
    // kurita's Remediations, only with `--report-remediations`: a watch of this term that no
    // readiness waits for and no watch counter counts
    // (docs/adr/0028-incident-resource-and-remediation-report.md, point 7).
    let remediation_report = reports_remediations(reporter, outbox);
    // The lower classes are sent with it or with the end report.
    let low_report = reports_low(reporter, outbox);
    // With the end report, each term numbers the Incidents it creates, and only those can be
    // closed in it (docs/adr/0029-incident-end-report.md, point 1).
    if let Some(incidents) = reporter.and_then(|r| r.incidents)
        && incidents.reports_end()
    {
        incidents.table_mut().begin_term();
    }
    let mut remediation_watch = remediation_report
        .then(|| reporter.and_then(|r| r.incidents))
        .flatten()
        .map(|incidents| {
            // Each watch of the term starts unlisted, so that the gauge is 1 only once all have
            // listed.
            if let Some(state) = incidents.remediations() {
                state.begin(&options.namespaces);
            }
            // The Incidents beside the stream: their creates gate what it gives.
            (
                remediations::watch(incidents.client(), &options.namespaces),
                incidents,
            )
        });

    loop {
        // The watch of Remediations lives only while the term holds: past its end, it is dropped
        // at the next pass, before `lead` itself is (docs/adr/0028, point 7).
        if remediation_watch.is_some() && !outbox.is_some_and(|o| o.term.holds()) {
            remediation_watch = None;
        }
        if let Some(reporter) = reporter
            && reporting.is_none()
            && let Some(fact) = facts.pop()
        {
            reporting = Some(Box::pin(reporter.report(fact, &lookup)));
        }
        // The Incident sweep, in a slot of its own, with incidents on: at the start of each term
        // and then hourly, while the term holds (docs/adr/0028, point 4).
        if let Some(reporter) = reporter
            && let Some(incidents) = reporter.incidents
            && incident_sweeping.is_none()
            && reporter.term.holds()
            && sweep_due(last_incident_sweep, Instant::now())
        {
            last_incident_sweep = Some(Instant::now());
            let namespaces = &options.namespaces;
            incident_sweeping = Some(Box::pin(async move {
                incidents.sweep(namespaces, reporter.term).await.map(drop)
            }));
        }
        if let (Some(settings), Some(shared)) = (options.explain.as_ref(), shared) {
            let now = Instant::now();
            let queue_empty = queue.is_empty();
            // The breaker's state, before the budget's (docs/adr/0020-check-the-endpoint.md).
            let breaker = shared.breaker.borrow().state(now);
            if settings.model.is_some() {
                show_endpoint(metrics, breaker);
            }
            // When the next call is due and why, if a gate holds every queued job on this pass.
            let mut held: Option<(Instant, &'static str)> = None;
            let history = shared.history.as_ref();
            match next_in_slot(
                running.is_some(),
                history.is_some(),
                last_sweep,
                now,
                !queue.is_empty(),
            ) {
                Some(Slot::Sweep) => {
                    if let Some(history) = history {
                        last_sweep = Some(now);
                        let namespaces = &options.namespaces;
                        running = Some(Box::pin(async move {
                            history
                                .sweep(namespaces, shared.metrics, shared.term)
                                .await
                                .map(|()| Next::Done)
                        }));
                    }
                }
                Some(Slot::Explain) => {
                    let allowance = allowance(settings, shared, now);
                    let gate = holding_gate(&allowance, breaker);
                    waiting = gate == Some(HOURLY_SPENT);
                    let job = admit(&mut queue, &allowance, &shared.dedup.borrow(), now);
                    match (job, allowance, gate) {
                        (Some(job), _, _) => {
                            running = Some(cluster.explain(job, settings, shared));
                        }
                        (None, Allowance::Wait { until }, Some(gate)) => {
                            held = Some((until, gate));
                        }
                        (None, _, _) => {}
                    }
                }
                None => {}
            }
            metrics.set_gauge(QUEUE_GAUGE, &[], queue.len() as u64);
            if announce(&mut announced, queue_empty, held.is_some())
                && let Some((until, reason)) = held
            {
                let due = until.saturating_duration_since(now);
                let seconds = due.as_secs() + u64::from(due.subsec_nanos() > 0);
                log::info(
                    "explanations waiting",
                    json!({
                        "reason": reason,
                        "queued": queue.len(),
                        "next_call_in_seconds": seconds,
                    }),
                )?;
            }
        }
        // The notification slot: `detected` messages with or without a model, `explained` ones
        // with it.
        if let Some(outbox) = outbox
            && notifying.is_none()
        {
            let next = {
                let dedup = shared.map(|s| s.dedup.borrow());
                next_message(
                    outbox,
                    dedup.as_deref(),
                    low_report,
                    tokio::time::Instant::now(),
                )?
            };
            notifying = match next {
                Some(Message::Ranked(item)) => {
                    Some(Box::pin(outbox.deliver(item, shared.map(|s| &s.dedup))))
                }
                Some(Message::Low(item)) => Some(Box::pin(outbox.deliver_low(item))),
                None => None,
            };
        }
        if low_report && let Some(outbox) = outbox {
            count_low(outbox, metrics);
        }
        // The read slot, beside the fact slot: the run loop never waits for a revision
        // (docs/adr/0029-incident-end-report.md, point 2).
        read_slot.start(&lookup, tokio::time::Instant::now(), |slot| {
            end_report.is_some_and(|incidents| incidents.checks_slot(slot))
        });
        tokio::select! {
            result = async { running.as_mut().expect("guarded by the condition").await },
                if running.is_some() => {
                running = None;
                match result? {
                    Next::Done => {}
                    Next::Retry(job, delay) => delayed.push((Instant::now() + delay, job)),
                    // The back of the queue, within its limit
                    // (docs/adr/0020-check-the-endpoint.md).
                    Next::Requeue(job) => enqueue(&mut queue, job, metrics, waiting)?,
                }
            }
            result = async { notifying.as_mut().expect("guarded by the condition").await },
                if notifying.is_some() => {
                notifying = None;
                // A failed send is only logged and counted; the error is kausa's own log.
                result?;
            }
            result = async { reporting.as_mut().expect("guarded by the condition").await },
                if reporting.is_some() => {
                reporting = None;
                // A failed write is only logged and counted; the error is kausa's own log.
                result?;
            }
            result = async { incident_sweeping.as_mut().expect("guarded by the condition").await },
                if incident_sweeping.is_some() => {
                incident_sweeping = None;
                // A failed call is only logged and counted; the error is kausa's own log.
                result?;
            }
            () = read_slot.wait(), if read_slot.waits() => {}
            item = pods.next() => match item {
                Some((watch, Some(Ok(event)))) => {
                    let listed = matches!(event, watcher::Event::InitDone);
                    // A watch that listed in this term starts its list again.
                    if matches!(event, watcher::Event::Init)
                        && readiness.has_listed(Kind::Pods, &watch)
                    {
                        metrics.inc("kausa_watch_relists_total", &[("watch", "pods")]);
                    }
                    state.on_pod(&watch, event, &lookup).await?;
                    if listed && readiness.listed(Kind::Pods, &watch) {
                        metrics.set_ready();
                    }
                }
                Some((_, Some(Err(e)))) if expired(&e) => {}
                Some((watch, Some(Err(e)))) => {
                    metrics.inc("kausa_watch_errors_total", &[("watch", "pods")]);
                    if forbidden(&e) {
                        // `Restarting` starts a new watcher after a refusal.
                        metrics.inc("kausa_watch_restarts_total", &[("watch", "pods")]);
                    }
                    watch_errors.log("pod watch error", Kind::Pods, &watch, &e, Instant::now())?;
                    state.on_watch_error(Kind::Pods, &watch, &e);
                }
                Some((watch, None)) => return Err(ended(Kind::Pods, &watch)),
                None => return Err(ended(Kind::Pods, &None)),
            },
            item = events.next() => match item {
                Some((watch, Some(Ok(event)))) => {
                    let listed = matches!(event, watcher::Event::InitDone);
                    // A watch that listed in this term starts its list again.
                    if matches!(event, watcher::Event::Init)
                        && readiness.has_listed(Kind::Events, &watch)
                    {
                        metrics.inc("kausa_watch_relists_total", &[("watch", "events")]);
                    }
                    state.on_event(&watch, event, &lookup).await?;
                    if listed && readiness.listed(Kind::Events, &watch) {
                        metrics.set_ready();
                    }
                }
                Some((_, Some(Err(e)))) if expired(&e) => {}
                Some((watch, Some(Err(e)))) => {
                    metrics.inc("kausa_watch_errors_total", &[("watch", "events")]);
                    if forbidden(&e) {
                        // `Restarting` starts a new watcher after a refusal.
                        metrics.inc("kausa_watch_restarts_total", &[("watch", "events")]);
                    }
                    watch_errors.log("event watch error", Kind::Events, &watch, &e, Instant::now())?;
                    state.on_watch_error(Kind::Events, &watch, &e);
                }
                Some((watch, None)) => return Err(ended(Kind::Events, &watch)),
                None => return Err(ended(Kind::Events, &None)),
            },
            item = async { deployments.as_mut().expect("guarded by the condition").next().await },
                if deployments.is_some() => match item {
                Some((watch, Some(Ok(event)))) => {
                    let listed = matches!(event, watcher::Event::InitDone);
                    // A watch that listed in this term starts its list again.
                    if matches!(event, watcher::Event::Init)
                        && readiness.has_listed(Kind::Deployments, &watch)
                    {
                        metrics.inc("kausa_watch_relists_total", &[("watch", "deployments")]);
                    }
                    state.on_deployment(&watch, event);
                    if listed && readiness.listed(Kind::Deployments, &watch) {
                        metrics.set_ready();
                    }
                }
                Some((_, Some(Err(e)))) if expired(&e) => {}
                Some((watch, Some(Err(e)))) => {
                    metrics.inc("kausa_watch_errors_total", &[("watch", "deployments")]);
                    if forbidden(&e) {
                        // `Restarting` starts a new watcher after a refusal.
                        metrics.inc("kausa_watch_restarts_total", &[("watch", "deployments")]);
                    }
                    watch_errors.log("deployment watch error", Kind::Deployments, &watch, &e, Instant::now())?;
                    state.on_watch_error(Kind::Deployments, &watch, &e);
                }
                Some((watch, None)) => return Err(ended(Kind::Deployments, &watch)),
                None => return Err(ended(Kind::Deployments, &None)),
            },
            item = async {
                let (watches, incidents) =
                    remediation_watch.as_mut().expect("guarded by the condition");
                remediations::next(watches, incidents).await
            }, if remediation_watch.is_some() => match item {
                Some((watch, Some(item))) => {
                    if let (Some(incidents), Some(outbox)) =
                        (reporter.and_then(|r| r.incidents), outbox)
                    {
                        remediations::handle(&watch, item, incidents, outbox)?;
                    }
                    // A check starts at its record's acceptance, from the Pods held then
                    // (docs/adr/0029-incident-end-report.md, point 2).
                    if let Some(incidents) = end_report {
                        let ended = incidents.start_checks(|| state.by_owner(), Instant::now());
                        report_outcomes(incidents, ended, outbox, Timestamp::now())?;
                    }
                }
                Some((_, None)) | None => {
                    return Err(RunError::Failure("the remediation watch ended".to_owned()));
                }
            },
            _ = ticker.tick() => {
                let (now, tick_at) = (Timestamp::now(), Instant::now());
                state.prune_events(now);
                let (ready, later): (Vec<_>, Vec<_>) =
                    delayed.drain(..).partition(|(at, _)| *at <= Instant::now());
                delayed = later;
                // Retries obey the queue's limit too (docs/adr/0021-refill-the-call-budget.md).
                for (_, job) in ready {
                    enqueue(&mut queue, job, metrics, waiting)?;
                }
                let (incidents, closings) = state.tick(&mut tracker, now);
                for incident in incidents {
                    metrics.inc("kausa_incidents_total", &[("detection", incident.key.detection.id())]);
                    let pods_total = state.pods_of(&incident.key.namespace, &incident.owner);
                    let statement = fact::statement(&incident, pods_total);
                    if statement.reason_omitted {
                        metrics.inc("kausa_fact_reasons_omitted_total", &[]);
                    }
                    log_incident(&incident, pods_total, &statement.text)?;
                    if reporter.is_some() {
                        report::enqueue(
                            &mut facts,
                            state.fact(&incident, statement.facts, options, now),
                            metrics,
                            reporter.as_ref().and_then(|r| r.outbox),
                        )?;
                    }
                    if options.explain.is_some() {
                        enqueue(&mut queue, state.job(incident), metrics, waiting)?;
                    }
                }
                // Without the end report, the closings are dropped here.
                if let Some(incidents) = end_report {
                    close(&state, &closings, incidents, outbox, (now, tick_at))?;
                    // The checks look after the tick's closings, at what the tick left, and then
                    // list what the read slot reads next.
                    if incidents.checking() {
                        let by_owner = state.by_owner();
                        let ended = incidents.tick_checks(
                            &by_owner,
                            &CacheReads(&lookup),
                            |namespace| state.drops.covering(Kind::Pods, namespace),
                            Instant::now(),
                        );
                        report_outcomes(incidents, ended, outbox, now)?;
                        let listed = incidents.listed(
                            &by_owner,
                            &CacheReads(&lookup),
                            read_slot.last(),
                            read_slot.in_flight(),
                        );
                        read_slot.list(listed);
                    }
                }
                let records = [state.pods.len(), state.events.len(), state.deployments.len()];
                show_held(metrics, options.rollouts, records, lookup.cached());
                if let (Some(settings), Some(shared)) = (options.explain.as_ref(), shared)
                    && settings.model.is_some()
                {
                    metrics.set_gauge(DEDUP_GAUGE, &[], shared.dedup.borrow().count() as u64);
                }
                // The tick's start and duration, with the end report only: bar 5 of
                // docs/adr/0029-incident-end-report.md reads them.
                if end_report.is_some() {
                    let start = now.as_microsecond() as f64 / 1e6;
                    metrics.set_tick(start, tick_at.elapsed().as_secs_f64());
                }
            }
        }
    }
}

/// The gauge of the incidents waiting for an explanation (docs/adr/0021-refill-the-call-budget.md).
const QUEUE_GAUGE: &str = "kausa_explanation_queue_length";

/// The gauge of the explanations in the deduplication cache.
const DEDUP_GAUGE: &str = "kausa_dedup_cache_entries";

/// Sets the gauges a process shows from its start. Those of
/// docs/adr/0021-refill-the-call-budget.md: the queue whenever kausa explains, the budget only with
/// a model (a dry run has none to show). Those of docs/adr/0020-check-the-endpoint.md: the
/// endpoint's state always (closed without one), and its last success only with a model. The build
/// info always, the records and the owner cache at 0 until a term holds some, and the
/// deduplication cache at 0 only with a model. The counters with fixed labels at 0 in each mode
/// that can count them (`show_zero_counters`).
fn show_start(metrics: &Metrics, options: &Options, shared: Option<&Shared<'_>>, now: Instant) {
    show_zero_counters(metrics, options);
    metrics.set_gauge(
        "kausa_build_info",
        &[
            ("version", env!("CARGO_PKG_VERSION")),
            ("prompt_version", prompt::PROMPT_VERSION),
        ],
        1,
    );
    show_endpoint(metrics, BreakerState::Closed);
    show_held(metrics, options.rollouts, [0; 3], 0);
    if let (Some(settings), Some(shared)) = (options.explain.as_ref(), shared) {
        metrics.set_gauge(QUEUE_GAUGE, &[], 0);
        if settings.model.is_some() {
            show_budget(metrics, &shared.budget.borrow(), now);
            metrics.set_gauge(explain::LAST_SUCCESS_GAUGE, &[], 0);
            metrics.set_gauge(DEDUP_GAUGE, &[], 0);
        }
    }
}

/// Adds 0 to each series of the counters with fixed labels that this mode can count, so that each
/// shows from the start: the watch counters always (deployments only with the Deployment watch),
/// the model calls only with a model, the skips whenever kausa explains, the notifications with a
/// webhook, the leadership changes with the Lease and the `Detected` Events when they are written. Elsewhere a counter keeps its unlabelled 0.
fn show_zero_counters(metrics: &Metrics, options: &Options) {
    let watches: &[&str] = if options.rollouts {
        &["pods", "events", "deployments"]
    } else {
        &["pods", "events"]
    };
    let settings = options.explain.as_ref();
    let refusals = Refusal::ALL.map(Refusal::as_str);
    let counters: [(&'static str, &str, &[&str], bool); 10] = [
        ("kausa_watch_errors_total", "watch", watches, true),
        ("kausa_watch_relists_total", "watch", watches, true),
        ("kausa_watch_restarts_total", "watch", watches, true),
        (
            "kausa_model_calls_total",
            "outcome",
            &["ok", "error", "invalid"],
            settings.is_some_and(|s| s.model.is_some()),
        ),
        (
            "kausa_explanations_skipped_total",
            "reason",
            &explain::SKIP_REASONS,
            settings.is_some(),
        ),
        (
            "kausa_notifications_total",
            "outcome",
            &["sent", "failed", "dropped", "capped"],
            options.notify.is_some(),
        ),
        (
            "kausa_leadership_changes_total",
            "to",
            &["leader", "standby"],
            options.leader_lease.is_some(),
        ),
        (
            "kausa_events_written_total",
            "reason",
            &["Detected"],
            options.detected.is_some(),
        ),
        // The counters of the Incidents (docs/adr/0028-incident-resource-and-remediation-report.md)
        // have no line at all with incidents off.
        (
            incidents::REFUSED,
            "reason",
            &refusals,
            options.incidents.is_some(),
        ),
        (
            incidents::DELETED,
            "reason",
            &["age", "cap"],
            options.incidents.is_some(),
        ),
    ];
    for (name, label, values, shown) in counters {
        if shown {
            for value in values {
                metrics.add(name, &[(label, value)], 0);
            }
        }
    }
    if options.incidents.is_some() {
        metrics.add(incidents::WRITE_ERRORS, &[], 0);
        metrics.add(incidents::SWEEP_ERRORS, &[], 0);
    }
    // The counters of the end report (docs/adr/0029-incident-end-report.md, point 6), only with it.
    if options.incidents.is_some_and(|s| s.report_end) {
        end::start_counters(metrics);
    }
    // The report of kurita's Remediations (docs/adr/0028-incident-resource-and-remediation-report.md,
    // points 6 and 10): its counters and its gauge only with the switch on.
    if options.incidents.is_some_and(|s| s.report_remediations) {
        for reason in Reason::ALL {
            metrics.add(remediations::IGNORED, &[("reason", reason.as_str())], 0);
        }
        for outcome in LowOutcome::ALL {
            metrics.add(
                remediations::NOTIFICATIONS,
                &[("outcome", outcome.as_str())],
                0,
            );
        }
        metrics.set_gauge(remediations::SOURCE_READY, &[], 0);
    }
}

/// The next message the notification slot sends.
#[derive(Debug)]
enum Message {
    /// A `detected`, `explained` or `capped` message.
    Ranked(Outgoing),
    /// A message of a lower class, only when none of the others waits.
    Low(Low),
}

/// The next message to send: the dequeue rule's first, and only when it gives none and
/// `low_report` holds, the next message of a lower class
/// (docs/adr/0028-incident-resource-and-remediation-report.md, point 6).
fn next_message(
    outbox: &Outbox<'_>,
    dedup: Option<&Dedup>,
    low_report: bool,
    now: tokio::time::Instant,
) -> io::Result<Option<Message>> {
    if let Some(item) = outbox.take_next(dedup, now)? {
        return Ok(Some(Message::Ranked(item)));
    }
    if !low_report {
        return Ok(None);
    }
    Ok(outbox.take_low(now)?.map(Message::Low))
}

/// Whether kurita's Remediations are reported: with `--report-remediations`, which needs incidents
/// and a webhook.
fn reports_remediations(reporter: Option<&Reporter<'_>>, outbox: Option<&Outbox<'_>>) -> bool {
    outbox.is_some()
        && reporter
            .and_then(|r| r.incidents)
            .is_some_and(|i| i.remediations().is_some())
}

/// Whether messages of a lower class are sent: `remediation` ones with `--report-remediations`,
/// `closed` and `outcome` ones with the end report of docs/adr/0029-incident-end-report.md, which
/// no flag sets yet. Either needs incidents and a webhook.
fn reports_low(reporter: Option<&Reporter<'_>>, outbox: Option<&Outbox<'_>>) -> bool {
    reports_remediations(reporter, outbox)
        || (outbox.is_some()
            && reporter
                .and_then(|r| r.incidents)
                .is_some_and(|i| i.reports_end()))
}

/// Adds the outcomes of the lower classes since the last call to each type's counter: the
/// `remediation` messages exist only with `--report-remediations`, and the `closed` and `outcome`
/// messages of docs/adr/0029-incident-end-report.md only with the end report, so with neither
/// nothing is counted.
fn count_low(outbox: &Outbox<'_>, metrics: &Metrics) {
    for (kind, outcome, count) in outbox.take_low_outcomes() {
        match kind {
            LowType::Remediation => {
                metrics.add(
                    remediations::NOTIFICATIONS,
                    &[("outcome", outcome.as_str())],
                    count,
                );
            }
            LowType::Closed | LowType::Outcome => {
                metrics.add(
                    end::NOTIFICATIONS,
                    &[("type", kind.as_str()), ("outcome", outcome.as_str())],
                    count,
                );
            }
        }
    }
}

/// Sets `kausa_records` from `records` (pods, events and deployments; deployments only with the
/// Deployment watch, `rollouts`) and `kausa_owner_cache_entries` from `owners`: what a term holds,
/// or 0 outside one.
fn show_held(metrics: &Metrics, rollouts: bool, records: [usize; 3], owners: usize) {
    let [pods, events, deployments] = records;
    metrics.set_gauge("kausa_records", &[("kind", "pods")], pods as u64);
    metrics.set_gauge("kausa_records", &[("kind", "events")], events as u64);
    if rollouts {
        metrics.set_gauge(
            "kausa_records",
            &[("kind", "deployments")],
            deployments as u64,
        );
    }
    metrics.set_gauge("kausa_owner_cache_entries", &[], owners as u64);
}

/// Sets `kausa_endpoint_state`: `state` at 1, the other two at 0
/// (docs/adr/0020-check-the-endpoint.md).
fn show_endpoint(metrics: &Metrics, state: BreakerState) {
    for (label, of) in [
        ("closed", BreakerState::Closed),
        ("half_open", BreakerState::HalfOpen),
        ("open", BreakerState::Open),
    ] {
        metrics.set_gauge(
            "kausa_endpoint_state",
            &[("state", label)],
            u64::from(of == state),
        );
    }
}

/// Sets `kausa_budget_calls_remaining` from `budget` at `now`: the hour window is cut to the start
/// burst while this process does not lead, since a takeover brings no more.
fn show_budget(metrics: &Metrics, budget: &Budget, now: Instant) {
    let (hour, day) = budget.remaining(now, metrics.is_leading());
    let name = "kausa_budget_calls_remaining";
    metrics.set_gauge(name, &[("window", "hour")], hour);
    metrics.set_gauge(name, &[("window", "day")], day);
}

/// The fields of the `owner lookup failed` line of an event about `object`: the namespace and the
/// name come from an Event's `regarding`, unbounded, so each is cut at 253 characters.
fn owner_lookup_failed_fields(
    namespace: &str,
    object: &OwnerRef,
    error: &str,
) -> serde_json::Value {
    json!({
        "namespace": bounded_name(namespace),
        object.kind.to_ascii_lowercase(): bounded_name(&object.name),
        "error": error,
    })
}

/// The closings of one tick, with the end report (docs/adr/0029-incident-end-report.md, points 1,
/// 3 and 6). One that takes an Incident of the term is logged as `incident closed`, with the
/// fields of its `closed` message, queued as that message with a webhook, and counted by how it
/// closed: `source-lost` when a watch that
/// covers the Incident's namespace and counts for its detection dropped its records on a `403`
/// after the last signal, `stopped-observing` otherwise. One that takes none is counted
/// `no-incident`, and nothing else. `now` and `at` are the tick's time on the wall clock and on
/// the monotonic one, read together: the last signal's age is taken on the first, as
/// `last_signal_at` is, and the drops' on the second.
fn close(
    state: &State,
    closings: &[Closing],
    incidents: &Incidents<'_>,
    outbox: Option<&Outbox<'_>>,
    (now, at): (Timestamp, Instant),
) -> io::Result<()> {
    let metrics = incidents.metrics();
    for closing in closings {
        let taken = {
            let mut table = incidents.table_mut();
            let taken = table
                .take_closing(closing)
                .map(|(slot, entry)| (slot, entry.clone()));
            taken.map(|(slot, entry)| {
                let accepted = table.accepted(slot, entry.uid());
                (entry, accepted)
            })
        };
        let Some((entry, accepted)) = taken else {
            metrics.inc(
                end::ENDS,
                &[("kind", "closed"), ("result", end::NO_INCIDENT)],
            );
            continue;
        };
        // How long before this tick the last signal was: a drop less long ago came after it.
        let signal_age =
            Duration::try_from(now.duration_since(closing.last_signal_at)).unwrap_or_default();
        let how = if state
            .drops
            .lost_since(entry.detection(), entry.namespace(), signal_age, at)
        {
            end::How::SourceLost
        } else {
            end::How::StoppedObserving
        };
        // A target with no UID is no Pod's owner kausa can name.
        let pods_now = entry
            .target()
            .uid()
            .map_or(0, |uid| state.pods_in(entry.namespace(), &uid.to_string()));
        let recorded = recorded(incidents, accepted);
        // `None` only for `D008`, which the tracker never closes.
        let Some(closed) = end::Closed::new(
            &entry,
            how,
            (closing.last_signal_at, now),
            pods_now,
            recorded,
        ) else {
            continue;
        };
        metrics.inc(end::ENDS, &[("kind", "closed"), ("result", how.as_str())]);
        log::info(
            "incident closed",
            crate::notification::closed_json_body(&closed, env!("CARGO_PKG_VERSION")),
        )?;
        // Its message waits in the `End` class, behind every other.
        if let Some(outbox) = outbox {
            outbox.enqueue_low(Low::Closed(Box::new(closed)), tokio::time::Instant::now())?;
        }
    }
    Ok(())
}

/// The checks that ended, with the end report and the remediation report
/// (docs/adr/0029-incident-end-report.md, points 2, 3 and 6): each counted by its result, logged
/// as `incident outcome` with the fields of its `outcome` message, and queued as that message with
/// a webhook.
fn report_outcomes(
    incidents: &Incidents<'_>,
    ended: Vec<(table::Slot, Verdict)>,
    outbox: Option<&Outbox<'_>>,
    now: Timestamp,
) -> io::Result<()> {
    for (slot, verdict) in ended {
        // `None` only for a slot no longer holding its entry, which a check never outlives.
        let Some(outcome) = incidents.ended(slot, verdict, now) else {
            continue;
        };
        incidents.metrics().inc(
            end::ENDS,
            &[("kind", "outcome"), ("result", verdict.as_str())],
        );
        log::info(
            "incident outcome",
            crate::notification::outcome_json_body(&outcome, env!("CARGO_PKG_VERSION")),
        )?;
        // Its message waits in the `End` class, behind every other.
        if let Some(outbox) = outbox {
            outbox.enqueue_low(Low::Outcome(Box::new(outcome)), tokio::time::Instant::now())?;
        }
    }
    Ok(())
}

/// What kausa holds of kurita's record for an Incident, `accepted` being the record accepted for
/// it (`remediation.recorded`, docs/adr/0029-incident-end-report.md, point 4): `not-read` with the
/// report off; else `yes` with a record accepted, whatever 0028's gauge reads now; else
/// `source-missing` while that gauge is 0, and `no` once it is 1.
fn recorded(incidents: &Incidents<'_>, accepted: Option<Accepted>) -> end::Recorded {
    let Some(state) = incidents.remediations() else {
        return end::Recorded::NotRead;
    };
    // An accepted `proposedAt` is a time 0028's check parsed, always in range.
    match accepted.and_then(|a| Some((a.action, Timestamp::from_second(a.proposed_at).ok()?))) {
        Some((action, at)) => end::Recorded::Yes(action, at),
        None if state.ready() => end::Recorded::No,
        None => end::Recorded::SourceMissing,
    }
}

fn log_incident(incident: &Incident, pods_total: usize, statement: &str) -> io::Result<()> {
    let sample = &incident.sample;
    log::info(
        "incident",
        json!({
            "detection": incident.key.detection.id(),
            "detection_name": incident.key.detection.name(),
            "namespace": incident.key.namespace,
            "owner": {
                "apiVersion": incident.owner.api_version,
                "kind": incident.owner.kind,
                "name": incident.owner.name,
            },
            "pods": incident.pods,
            "pods_total": pods_total,
            "fingerprint": incident.fingerprint,
            "first_seen": incident.first_seen.to_string(),
            "sample": {
                "pod": sample.pod,
                "container": sample.container,
                "reason": sample.reason,
                "message": sample.message,
                "exit_code": sample.exit_code,
            },
            "statement": statement,
        }),
    )
}

/// A Pod's record, its top-level owner, and whether that owner was resolved (a failed lookup
/// leaves the ReplicaSet or Job as a stand-in, retried on the Pod's next update).
type PodEntry = (PodRecord, OwnerRef, bool);

/// An Event's record, the top-level owner of the object it is about when that is not a Pod, and
/// whether that owner's lookup failed.
type EventEntry = (EventRecord, Option<OwnerRef>, bool);

/// The records kausa keeps, keyed by UID.
#[derive(Default)]
struct State {
    pods: HashMap<String, PodEntry>,
    /// Only Warning events that a detection matches, with the top-level owner of the object an
    /// event is about when that is not a Pod (the Job's for `D008`, the controller's for `D011`,
    /// the claim or the autoscaler itself for `D012` and `D013`), and whether that owner's lookup
    /// failed.
    events: HashMap<String, EventEntry>,
    /// The UIDs seen during the open relist of each watch, to drop the ones that disappeared
    /// from that watch.
    pod_relist: HashMap<WatchKey, HashSet<String>>,
    event_relist: HashMap<WatchKey, HashSet<String>>,
    /// Only Deployments that `detect_rollout` matches (`D014`), by UID: a rollout that moves on,
    /// completes or is paused drops its record (docs/adr/0018-stuck-rollouts.md).
    deployments: HashMap<String, DeploymentRecord>,
    deployment_relist: HashMap<WatchKey, HashSet<String>>,
    /// When each watch of the term last dropped its records on a `403`; empty without the end
    /// report.
    drops: Drops,
}

/// When each watch of the term last dropped its records on a `403`, with the end report
/// (docs/adr/0029-incident-end-report.md, point 1): a fixed array of 3 kinds × (1 + n) watches,
/// for n listed namespaces, each kind's watches in the order of `options.namespaces` after the
/// cluster's, which a term with listed namespaces never has. Empty, it records nothing.
#[derive(Debug, Default)]
struct Drops {
    namespaces: Vec<String>,
    at: Vec<Option<Instant>>,
}

impl Drops {
    /// The drop times of a term watching `namespaces`, none dropped yet.
    fn new(namespaces: &[String]) -> Drops {
        Drops {
            namespaces: namespaces.to_vec(),
            at: vec![None; 3 * (1 + namespaces.len())],
        }
    }

    /// The position of the `kind` watch of `watch` (`None`: the cluster's), if the term has it.
    fn position(&self, kind: Kind, watch: Option<&str>) -> Option<usize> {
        let index = match watch {
            None => 0,
            Some(namespace) => 1 + self.namespaces.iter().position(|n| n == namespace)?,
        };
        let kind = match kind {
            Kind::Pods => 0,
            Kind::Events => 1,
            Kind::Deployments => 2,
        };
        Some(kind * (1 + self.namespaces.len()) + index)
    }

    /// Records that the `kind` watch `watch` dropped its records at `now`.
    fn record(&mut self, kind: Kind, watch: &WatchKey, now: Instant) {
        if let Some(at) = self
            .position(kind, watch.as_deref())
            .and_then(|i| self.at.get_mut(i))
        {
            *at = Some(now);
        }
    }

    /// The last drop of a `kind` watch that covers `namespace`: the cluster's, or the namespace's.
    fn covering(&self, kind: Kind, namespace: &str) -> Option<Instant> {
        [None, Some(namespace)]
            .into_iter()
            .filter_map(|watch| self.position(kind, watch))
            .filter_map(|i| self.at.get(i).copied().flatten())
            .max()
    }

    /// Whether a watch that covers `namespace` and counts for `detection` dropped its records
    /// less than `age` before `now`: the Pods watch for `D001` to `D005` and `D009`, the
    /// Deployments watch for `D014`, the Events watch for the `event` basis, and the Pods watch as
    /// well for `D006`, `D007` and `D010`, whose Events give a signal only while kausa holds
    /// their Pod. `D008` has none.
    fn lost_since(
        &self,
        detection: Detection,
        namespace: &str,
        age: Duration,
        now: Instant,
    ) -> bool {
        use Detection::*;
        let kinds: &[Kind] = match detection {
            CrashLoop | ImagePull | OutOfMemory | ContainerCreate | Unschedulable | PodEvicted => {
                &[Kind::Pods]
            }
            RolloutStalled => &[Kind::Deployments],
            ProbeFailure | VolumeFailure | SandboxCreate => &[Kind::Events, Kind::Pods],
            PodCreate | ClaimProvisioning | AutoscalerMetrics => &[Kind::Events],
            JobFailed => &[],
        };
        kinds
            .iter()
            .filter_map(|&kind| self.covering(kind, namespace))
            .any(|dropped| now.saturating_duration_since(dropped) < age)
    }
}

impl State {
    /// Applies an item of the Pod watch `watch`. A relist (`Init` to `InitDone`) drops only the
    /// Pods inside that watch that it did not see.
    async fn on_pod<L: OwnerLookup>(
        &mut self,
        watch: &WatchKey,
        event: watcher::Event<Pod>,
        lookup: &L,
    ) -> io::Result<()> {
        match event {
            watcher::Event::Init => {
                self.pod_relist.insert(watch.clone(), HashSet::new());
            }
            watcher::Event::InitDone => {
                if let Some(seen) = self.pod_relist.remove(watch) {
                    self.pods.retain(|uid, (record, _, _)| {
                        !inside(watch, &record.namespace) || seen.contains(uid)
                    });
                }
            }
            watcher::Event::Apply(pod) | watcher::Event::InitApply(pod) => {
                let Some(record) = PodRecord::from_pod(&pod) else {
                    return Ok(());
                };
                if let Some(seen) = self.pod_relist.get_mut(watch) {
                    seen.insert(record.uid.clone());
                }
                let (owner, resolved) = match self.pods.get(&record.uid) {
                    // The owner rarely changes: reuse it while the controller reference is the
                    // same and the lookup worked.
                    Some((old, owner, true)) if old.controller == record.controller => {
                        (owner.clone(), true)
                    }
                    _ => {
                        let itself = OwnerRef {
                            api_version: "v1".into(),
                            kind: "Pod".into(),
                            name: record.name.clone(),
                            uid: record.uid.clone(),
                        };
                        let controller = record.controller.as_ref();
                        let (owner, error) =
                            top_owner(lookup, &record.namespace, controller, &itself).await;
                        if let Some(error) = &error {
                            log::warn(
                                "owner lookup failed",
                                json!({
                                    "namespace": record.namespace,
                                    "pod": record.name,
                                    "error": error,
                                }),
                            )?;
                        }
                        (owner, error.is_none())
                    }
                };
                self.pods
                    .insert(record.uid.clone(), (record, owner, resolved));
            }
            watcher::Event::Delete(pod) => {
                if let Some(uid) = pod.metadata.uid {
                    self.pods.remove(&uid);
                }
            }
        }
        Ok(())
    }

    /// Applies an item of the event watch `watch`. A relist drops only the events inside that
    /// watch that it did not see; an event is inside by the namespace of the object it is about,
    /// which `EventRecord::from_event` makes equal to the Event's own namespace.
    async fn on_event<L: OwnerLookup>(
        &mut self,
        watch: &WatchKey,
        event: watcher::Event<Event>,
        lookup: &L,
    ) -> io::Result<()> {
        match event {
            watcher::Event::Init => {
                self.event_relist.insert(watch.clone(), HashSet::new());
            }
            watcher::Event::InitDone => {
                if let Some(seen) = self.event_relist.remove(watch) {
                    self.events.retain(|uid, (record, _, _)| {
                        !inside(watch, &record.regarding.namespace) || seen.contains(uid)
                    });
                }
            }
            watcher::Event::Apply(event) | watcher::Event::InitApply(event) => {
                let Some(record) = EventRecord::from_event(&event) else {
                    return Ok(());
                };
                if let Some(seen) = self.event_relist.get_mut(watch) {
                    seen.insert(record.uid.clone());
                }
                let now = Timestamp::now();
                let current = record
                    .last_seen
                    .is_some_and(|seen| now.duration_since(seen.min(now)) <= EVENT_FRESHNESS);
                let own = record.reporting_controller.as_deref() == Some(REPORTING_CONTROLLER);
                let detection = detect_event(&record);
                // Keep only what can be a signal: never kausa's own Events (in case a server does
                // not apply the field selector), and only recent events a detection matches.
                if own || detection.is_none() || !current {
                    self.events.remove(&record.uid);
                    return Ok(());
                }
                // An event about an object that is not a Pod is about that object's top-level
                // owner: a Job's CronJob, a ReplicaSet's Deployment, through the hops kausa may
                // follow (`owner.rs`); any other object is its own.
                let (job_owner, lookup_failed) = if record.regarding.kind == "Pod" {
                    (None, false)
                } else {
                    let object = OwnerRef {
                        api_version: record.regarding.api_version.clone(),
                        kind: record.regarding.kind.clone(),
                        name: record.regarding.name.clone(),
                        uid: record.regarding.uid.clone().unwrap_or_default(),
                    };
                    let namespace = record.regarding.namespace.clone();
                    let (owner, error) =
                        top_owner(lookup, &namespace, Some(&object), &object).await;
                    if let Some(error) = &error {
                        log::warn(
                            "owner lookup failed",
                            owner_lookup_failed_fields(&namespace, &object, error),
                        )?;
                    }
                    (Some(owner), error.is_some())
                };
                self.events
                    .insert(record.uid.clone(), (record, job_owner, lookup_failed));
            }
            watcher::Event::Delete(event) => {
                if let Some(uid) = event.metadata.uid {
                    self.events.remove(&uid);
                }
            }
        }
        Ok(())
    }

    /// Applies an item of the Deployment watch `watch`. Each Deployment is reduced to its record at
    /// once (invariant 8), kept only while `detect_rollout` matches it and removed otherwise; a
    /// relist drops only the records inside that watch that it did not see.
    fn on_deployment(&mut self, watch: &WatchKey, event: watcher::Event<Deployment>) {
        match event {
            watcher::Event::Init => {
                self.deployment_relist.insert(watch.clone(), HashSet::new());
            }
            watcher::Event::InitDone => {
                if let Some(seen) = self.deployment_relist.remove(watch) {
                    self.deployments.retain(|uid, record| {
                        !inside(watch, &record.namespace) || seen.contains(uid)
                    });
                }
            }
            watcher::Event::Apply(deployment) | watcher::Event::InitApply(deployment) => {
                let Some(record) = DeploymentRecord::from_deployment(&deployment) else {
                    return;
                };
                if let Some(seen) = self.deployment_relist.get_mut(watch) {
                    seen.insert(record.uid.clone());
                }
                if detect_rollout(&record) {
                    self.deployments.insert(record.uid.clone(), record);
                } else {
                    self.deployments.remove(&record.uid);
                }
            }
            watcher::Event::Delete(deployment) => {
                if let Some(uid) = deployment.metadata.uid {
                    self.deployments.remove(&uid);
                }
            }
        }
    }

    /// Forgets what a watch had shown when the API server refuses it (`403`): that kind's records
    /// inside the watch and its open relist, so that a revoked namespace stops giving signals.
    /// `Restarting` then starts a new watcher, whose relist brings them back once access is.
    /// Any other error keeps the records: the watcher retries, or a new one lists again.
    fn on_watch_error(&mut self, kind: Kind, watch: &WatchKey, error: &watcher::Error) {
        if !forbidden(error) {
            return;
        }
        self.drops.record(kind, watch, Instant::now());
        match kind {
            Kind::Pods => {
                self.pod_relist.remove(watch);
                self.pods
                    .retain(|_, (record, _, _)| !inside(watch, &record.namespace));
            }
            Kind::Events => {
                self.event_relist.remove(watch);
                self.events
                    .retain(|_, (record, _, _)| !inside(watch, &record.regarding.namespace));
            }
            Kind::Deployments => {
                self.deployment_relist.remove(watch);
                self.deployments
                    .retain(|_, record| !inside(watch, &record.namespace));
            }
        }
    }

    /// Drops events that can no longer be a signal, so the map holds only what happened in the
    /// last few minutes.
    fn prune_events(&mut self, now: Timestamp) {
        self.events.retain(|_, (record, _, _)| {
            record
                .last_seen
                .is_some_and(|seen| now.duration_since(seen.min(now)) <= EVENT_FRESHNESS)
        });
    }

    fn tick(&self, tracker: &mut Tracker, now: Timestamp) -> (Vec<Incident>, Vec<Closing>) {
        let pods: Vec<_> = self
            .pods
            .values()
            .map(|(record, owner, _)| PodView { record, owner })
            .collect();
        let events: Vec<_> = self
            .events
            .values()
            .map(|(record, job_owner, _)| EventView {
                record,
                job_owner: job_owner.as_ref(),
            })
            .collect();
        let mut signals = collect_signals(&pods, &events, now, EVENT_FRESHNESS);
        let rollouts: Vec<_> = self.deployments.values().collect();
        signals.extend(rollout_signals(&rollouts, now));
        tracker.tick(now, signals)
    }

    /// The fact of `incident` for the fact slot, with `facts` from its statement. With
    /// `options.incidents`, it keeps what the incident's Incident needs, from the records of this
    /// tick (docs/adr/0028-incident-resource-and-remediation-report.md, point 3): one map read by
    /// UID for the sample Pod, the Event or the Deployment, never by name and never a scan.
    fn fact(
        &self,
        incident: &Incident,
        facts: fact::Facts,
        options: &Options,
        now: Timestamp,
    ) -> Fact {
        let mut fact = Fact::new(incident, facts);
        if options.incidents.is_none() {
            return fact;
        }
        let (about, owner_lookup_failed) = if incident.key.detection == Detection::RolloutStalled {
            (
                About::deployment(self.deployments.get(&incident.owner.uid)),
                false,
            )
        } else if incident.sample.pod.is_some() {
            // The record the sample was taken from, by its UID: a name can name two records.
            let record = incident
                .sample
                .pod_uid
                .as_ref()
                .and_then(|uid| self.pods.get(uid));
            match record {
                Some((record, _, resolved)) => (About::sample(record), !resolved),
                // Not reached: the tick emits an incident about a Pod only from the records it
                // holds, and nothing changes them before its facts. The Incident's check refuses
                // a sample with no UID.
                None => (
                    About::Sample {
                        pod_uid: None,
                        controller: None,
                    },
                    false,
                ),
            }
        } else {
            let event = incident
                .sample
                .event
                .as_ref()
                .and_then(|(uid, _)| self.events.get(uid));
            match event {
                Some((record, _, lookup_failed)) => {
                    (About::regarding(&record.regarding), *lookup_failed)
                }
                // Not reached either; the check refuses a `regarding` with no kind.
                None => (
                    About::Regarding {
                        kind: None,
                        name: None,
                        uid: MaybeUid::Absent,
                    },
                    false,
                ),
            }
        };
        fact.incident = Some(Box::new(IncidentData {
            settled_at: now,
            owner_lookup_failed,
            about,
        }));
        fact
    }

    /// What an explanation needs about an incident, copied out of the state: the incident's Pods
    /// (sample first), their events, which log to read and, for `D014`, the Deployment's record
    /// if kausa still keeps it.
    fn job(&self, incident: Incident) -> Work {
        let namespace = incident.key.namespace.clone();
        let sample = incident.sample.pod.clone();
        let mut pods: Vec<PodRecord> = self
            .pods
            .values()
            .filter(|(record, owner, _)| {
                record.namespace == namespace
                    && owner.uid == incident.owner.uid
                    && incident.pods.contains(&record.name)
            })
            .map(|(record, _, _)| record.clone())
            .collect();
        pods.sort_by_key(|p| (Some(&p.name) != sample.as_ref(), p.name.clone()));
        let mut events: Vec<EventRecord> = self
            .events
            .values()
            .filter(|(record, job_owner, _)| {
                record.regarding.namespace == namespace
                    && (incident.pods.contains(&record.regarding.name)
                        || job_owner
                            .as_ref()
                            .is_some_and(|o| o.uid == incident.owner.uid))
            })
            .map(|(record, _, _)| record.clone())
            .collect();
        events.sort_by(|a, b| b.last_seen.cmp(&a.last_seen).then(a.uid.cmp(&b.uid)));
        let log = self.log_source(&incident, &pods);
        let rollout = (incident.key.detection == Detection::RolloutStalled)
            .then(|| self.deployments.get(&incident.owner.uid).cloned())
            .flatten();
        Work {
            gathered: Gathered {
                pods_total: self.pods_of(&incident.key.namespace, &incident.owner),
                incident,
                pods,
                events,
                log_tail: None,
                rollout,
            },
            log,
            attempt: 0,
        }
    }

    /// The container whose log explains the incident, for the detections that read logs: the
    /// sample's container, or for a failed Job the failed container of one of its Pods.
    fn log_source(&self, incident: &Incident, pods: &[PodRecord]) -> Option<LogSource> {
        if !explain::reads_logs(incident.key.detection) {
            return None;
        }
        let candidates: Vec<&PodRecord> = if pods.is_empty() {
            let mut of_owner: Vec<&PodRecord> = self
                .pods
                .values()
                .filter(|(record, owner, _)| {
                    record.namespace == incident.key.namespace && owner.uid == incident.owner.uid
                })
                .map(|(record, _, _)| record)
                .collect();
            of_owner.sort_by(|a, b| a.name.cmp(&b.name));
            of_owner
        } else {
            pods.iter().collect()
        };
        candidates.into_iter().find_map(|pod| {
            let container = pod.containers.iter().find(|c| {
                incident.sample.container.as_deref() == Some(c.name.as_str())
                    || c.terminated_reason
                        .as_deref()
                        .is_some_and(|r| r != "Completed")
                    || c.last_termination_reason.is_some()
            })?;
            // The current instance runs or waits again after a crash: its log is the previous
            // instance's. A container still terminated holds its own log.
            let previous = container.restart_count > 0 && container.terminated_reason.is_none();
            Some(LogSource {
                namespace: pod.namespace.clone(),
                pod: pod.name.clone(),
                container: container.name.clone(),
                previous,
            })
        })
    }

    /// The Pods kausa holds in the incident's `namespace` whose top-level owner has `owner`'s UID.
    /// A controller reference kausa does not follow is kept as the Pod carries it, UID included
    /// (`owner.rs`), so the UID alone would count a Pod of another namespace that names it.
    fn pods_of(&self, namespace: &str, owner: &OwnerRef) -> usize {
        self.pods_in(namespace, &owner.uid)
    }

    /// The Pods kausa holds, by top-level owner, for the outcome checks.
    fn by_owner(&self) -> ByOwner<'_> {
        ByOwner::new(self.pods.values().map(|(pod, top, _)| (pod, top)))
    }

    /// The Pods kausa holds in `namespace` whose top-level owner has the UID `uid`.
    fn pods_in(&self, namespace: &str, uid: &str) -> usize {
        self.pods
            .values()
            .filter(|(record, o, _)| record.namespace == namespace && o.uid == uid)
            .count()
    }
}

/// What holds the explanation slot: an explanation, which ends with what becomes of its job (done,
/// retried after a delay, or back to the queue), or a sweep of the history, which ends done.
type Explaining<'a> = Pin<Box<dyn Future<Output = io::Result<Next>> + 'a>>;

/// What holds the notification slot: the delivery of one notification, with its retry and the
/// least interval before the next.
type Notifying<'a> = Pin<Box<dyn Future<Output = io::Result<()>> + 'a>>;

/// The least time between the starts of two `get`s of the read slot: 5 / 16 seconds, so at most 16
/// in any half-open 5 seconds (docs/adr/0029-incident-end-report.md, point 2).
const READ_SPACING: Duration = Duration::from_micros(312_500);

/// A name of the read slot: the table slot of its check, the namespace and the ReplicaSet's name.
type Listed = (usize, String, String);

/// The read slot of docs/adr/0029-incident-end-report.md, point 2: the forced reads of the
/// ReplicaSets that the pending `rollout-undo` checks need, one `get` in flight at a time, in a
/// future polled as one more branch of the run loop's `select!`, so that the run loop, and the
/// fact slot beside it, never wait for one. It holds the tick's list, the read in flight, the
/// start of the last `get`, and the table slot of the check whose read ended last, where the next
/// list starts.
///
/// What bounds the memory of its reads: one `get` in flight, of a ReplicaSet's metadata only
/// (`get_metadata`), within `OWNER_LOOKUP_TIMEOUT`. `run.rs` spawns no task, so this slot, the fact
/// slot's read and `on_pod`'s lookup are served by one task, each with at most one `get` in flight,
/// and an answer is decoded and consumed with no `await` in between, so at most one parse is alive
/// at a time beside the bodies in transit. What that peak is with a ReplicaSet of about 1.5 MiB of
/// metadata read by the three at once is measured, not claimed here.
struct ReadSlot<'a> {
    /// The names the last tick listed, the one in flight excluded, at most `outcome::MAX_NAMES`.
    listed: VecDeque<Listed>,
    in_flight: Option<Listed>,
    reading: Option<Pin<Box<dyn Future<Output = ()> + 'a>>>,
    /// When the last `get` started.
    started: Option<tokio::time::Instant>,
    /// The table slot of the check whose read ended last, answered, failed or timed out.
    last: Option<usize>,
}

impl<'a> ReadSlot<'a> {
    fn new() -> Self {
        Self {
            listed: VecDeque::new(),
            in_flight: None,
            reading: None,
            started: None,
            last: None,
        }
    }

    /// The tick's list, which replaces the last one.
    fn list(&mut self, listed: Vec<Listed>) {
        self.listed = listed.into();
    }

    fn last(&self) -> Option<usize> {
        self.last
    }

    fn in_flight(&self) -> Option<(usize, &str, &str)> {
        self.in_flight
            .as_ref()
            .map(|(slot, namespace, name)| (*slot, namespace.as_str(), name.as_str()))
    }

    /// Starts the forced read of the next listed name whose check is still `pending`, if none is
    /// in flight and the last started `READ_SPACING` or more before `now`. The names of a check
    /// that ended outside the tick, the last one included, are dropped unread.
    fn start<L: OwnerLookup>(
        &mut self,
        lookup: &'a L,
        now: tokio::time::Instant,
        pending: impl Fn(usize) -> bool,
    ) {
        if self.reading.is_some()
            || self
                .started
                .is_some_and(|started| now < started + READ_SPACING)
        {
            return;
        }
        let (slot, namespace, name) = loop {
            match self.listed.pop_front() {
                None => return,
                Some(listed) if pending(listed.0) => break listed,
                Some(_) => {}
            }
        };
        self.started = Some(now);
        self.in_flight = Some((slot, namespace.clone(), name.clone()));
        self.reading = Some(Box::pin(async move {
            lookup.force_replica_set(&namespace, &name).await;
        }));
    }

    /// Whether the run loop has something to wait for here: a read in flight, or a name listed.
    fn waits(&self) -> bool {
        self.reading.is_some() || !self.listed.is_empty()
    }

    /// The end of the read in flight, or, with none, the time the next may start. Cancel-safe:
    /// the read lives in the slot, and its end is taken in the same poll that sees it.
    async fn wait(&mut self) {
        match self.reading.as_mut() {
            Some(reading) => {
                reading.await;
                self.reading = None;
                self.last = self.in_flight.take().map(|(slot, _, _)| slot);
            }
            None => {
                if let Some(started) = self.started {
                    tokio::time::sleep_until(started + READ_SPACING).await;
                }
            }
        }
    }
}

/// What takes the free explanation slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Slot {
    /// A sweep of the history.
    Sweep,
    /// The next job of the queue.
    Explain,
}

/// Whether a sweep of the history is due: at start, and once `SWEEP_INTERVAL` has passed since the
/// last one began.
fn sweep_due(last: Option<Instant>, now: Instant) -> bool {
    last.is_none_or(|last| now.saturating_duration_since(last) >= history::SWEEP_INTERVAL)
}

/// What takes the explanation slot: nothing while it is `busy`; with the history on, a due sweep
/// before the queue, so a queue that never empties cannot starve retention; otherwise the next job,
/// if one is `queued`.
fn next_in_slot(
    busy: bool,
    history: bool,
    last_sweep: Option<Instant>,
    now: Instant,
    queued: bool,
) -> Option<Slot> {
    if busy {
        None
    } else if history && sweep_due(last_sweep, now) {
        Some(Slot::Sweep)
    } else {
        queued.then_some(Slot::Explain)
    }
}

/// Whether the next queued job may make a model call: always `Now` without a model (a dry run
/// makes no call and spends no budget); while the endpoint's breaker is open, `Wait` until its
/// probe is due (docs/adr/0020-check-the-endpoint.md); else the budget's answer
/// (docs/adr/0021-refill-the-call-budget.md). The one admission function of the slot: the
/// breaker, then the budget. In half-open the admitted job is the probe and waits for the budget
/// like any call.
fn allowance(settings: &Settings, shared: &Shared<'_>, now: Instant) -> Allowance {
    if settings.model.is_none() {
        return Allowance::Now;
    }
    let breaker = shared.breaker.borrow();
    if let (BreakerState::Open, Some(until)) = (breaker.state(now), breaker.open_until()) {
        return Allowance::Wait { until };
    }
    shared.budget.borrow().check(now)
}

/// Which gate holds the slot, as the reason of `explanations waiting`: `None` unless `allowance`
/// is `Wait`; the breaker's while it is open (`allowance` asks it first), else the budget's. Only
/// the budget's makes `explanation dropped` say `waiting_for_budget`.
fn holding_gate(allowance: &Allowance, breaker: BreakerState) -> Option<&'static str> {
    match (allowance, breaker) {
        (Allowance::Wait { .. }, BreakerState::Open) => Some(explain::ENDPOINT_UNAVAILABLE),
        (Allowance::Wait { .. }, _) => Some(HOURLY_SPENT),
        _ => None,
    }
}

/// Which queued job takes the free explanation slot (docs/adr/0021-refill-the-call-budget.md):
/// the oldest while a call may start or never will (skipped at once in `explain::run`); while a
/// gate holds, the first job the deduplication cache answers, out of order, else the oldest once
/// the queue holds `QUEUE_LIMIT` (refused in `explain::run` with an Event), else none, and the
/// queue is left as it was.
///
/// A cache entry that expires between `is_fresh` here and `explain::run`'s lookup makes that job a
/// budget skip, which `explain::run` refuses before reading any log.
fn admit(
    queue: &mut VecDeque<Work>,
    allowance: &Allowance,
    dedup: &Dedup,
    now: Instant,
) -> Option<Work> {
    match allowance {
        Allowance::Now | Allowance::Never(_) => queue.pop_front(),
        Allowance::Wait { .. } => {
            if let Some(i) = queue
                .iter()
                .position(|job| dedup.is_fresh(&job.gathered.incident.fingerprint, now))
            {
                return queue.remove(i);
            }
            if queue.len() >= QUEUE_LIMIT {
                queue.pop_front()
            } else {
                None
            }
        }
    }
}

/// Pushes `job` at the back of the queue, first dropping the oldest when it holds `QUEUE_LIMIT`:
/// counted and logged, with no Event (a write in the tick arm would hold the watches). For new
/// incidents and delayed retries alike, so the queue never holds more than `QUEUE_LIMIT`.
/// `waiting`: whether the budget made the slot wait the last time it was asked.
fn enqueue(
    queue: &mut VecDeque<Work>,
    job: Work,
    metrics: &Metrics,
    waiting: bool,
) -> io::Result<()> {
    let dropped = if queue.len() >= QUEUE_LIMIT {
        queue.pop_front()
    } else {
        None
    };
    queue.push_back(job);
    if let Some(dropped) = dropped {
        metrics.inc("kausa_explanations_dropped_total", &[]);
        log::warn(
            "explanation dropped",
            json!({
                "fingerprint": dropped.gathered.incident.fingerprint,
                "reason": "the queue is full",
                "waiting_for_budget": waiting,
            }),
        )?;
    }
    Ok(())
}

/// Whether to log `explanations waiting` on this pass: once per waiting period, on the first pass
/// that `held` the queue (the budget waits and no job took the slot). A pass that starts with the
/// queue empty ends the period.
fn announce(announced: &mut bool, queue_empty: bool, held: bool) -> bool {
    if queue_empty {
        *announced = false;
        return false;
    }
    if held && !*announced {
        *announced = true;
        return true;
    }
    false
}

/// A cached owner lookup: the answer (or the error), when it was read and, with incidents on,
/// what the answer of a ReplicaSet's `get` said of it (`ReplicaSetRead`).
type CachedLookup = (
    Result<Option<OwnerRef>, String>,
    Instant,
    Option<Box<ReplicaSetRead>>,
);

/// A ReplicaSet's `metadata.uid` and the revision in its annotation, kept only when both parse
/// (docs/adr/0028-incident-resource-and-remediation-report.md, point 3).
type ReplicaSetRead = (Uid, u64);

/// Owner lookups against the API server: metadata only, with a timeout, cached for a while.
struct KubeLookup {
    client: Client,
    cache: RefCell<HashMap<(Hop, String, String), CachedLookup>>,
    /// Whether a ReplicaSet's `get` keeps its UID and revision: with incidents on. Off, no
    /// annotation is read and every entry's read is `None`.
    keep_revision: bool,
}

impl OwnerLookup for KubeLookup {
    async fn controller_of(
        &self,
        hop: Hop,
        namespace: &str,
        name: &str,
    ) -> Result<Option<OwnerRef>, String> {
        self.get(hop, namespace, name, false).await
    }

    async fn replica_set(&self, namespace: &str, name: &str) -> Result<(Uid, u64), ()> {
        // Off, nothing is kept to answer from: no request.
        if !self.keep_revision {
            return Err(());
        }
        // The same name rule, the same cache, timeout and error TTL: the `get` is
        // `controller_of`'s, which keeps the read in the entry it answers from.
        self.controller_of(Hop::ReplicaSet, namespace, name)
            .await
            .map_err(|_| ())?;
        let key = (Hop::ReplicaSet, namespace.to_owned(), name.to_owned());
        self.cache
            .borrow()
            .get(&key)
            .and_then(|(_, _, read)| read.as_deref().copied())
            .ok_or(())
    }

    fn read(&self, namespace: &str, name: &str) -> Option<crate::outcome::Read> {
        if !self.keep_revision {
            return None;
        }
        let key = (Hop::ReplicaSet, namespace.to_owned(), name.to_owned());
        let cache = self.cache.borrow();
        let (answer, at, read) = cache.get(&key)?;
        Some(crate::outcome::Read {
            filled_at: *at,
            fresh: fresh(answer, at),
            answer: match answer {
                Ok(_) => Ok(read.as_deref().copied()),
                Err(_) => Err(()),
            },
        })
    }

    async fn force_replica_set(&self, namespace: &str, name: &str) {
        if self.keep_revision {
            // A failure fills the entry too; the check reads it from there.
            let _ = self.get(Hop::ReplicaSet, namespace, name, true).await;
        }
    }

    fn cached(&self) -> usize {
        self.cache.borrow().len()
    }
}

/// Whether a cached answer read at `at` is still used: `OWNER_CACHE_TTL` for an answer,
/// `OWNER_ERROR_TTL` for a failure.
fn fresh(answer: &Result<Option<OwnerRef>, String>, at: &Instant) -> bool {
    let ttl = if answer.is_ok() {
        OWNER_CACHE_TTL
    } else {
        OWNER_ERROR_TTL
    };
    at.elapsed() < ttl
}

impl KubeLookup {
    /// The `get` of `controller_of`, answered from a fresh cache entry unless `forced`.
    async fn get(
        &self,
        hop: Hop,
        namespace: &str,
        name: &str,
        forced: bool,
    ) -> Result<Option<OwnerRef>, String> {
        // The name comes from an `ownerReference` or an Event's `regarding`, unbounded, and the
        // namespace from an Event's `regarding` (a Pod's is its own): both go into the URL path.
        // No request, and no cache entry, for a name that is not a DNS-1123 subdomain or a
        // namespace that is not a DNS-1123 label, whoever calls.
        if !is_dns_subdomain(name) || !is_dns_label(namespace) {
            return Err(REFUSED.to_owned());
        }
        let key = (hop, namespace.to_owned(), name.to_owned());
        if !forced
            && let Some((answer, at, _)) = self.cache.borrow().get(&key)
            && fresh(answer, at)
        {
            return answer.clone();
        }
        let get = async {
            match hop {
                Hop::ReplicaSet => Api::<ReplicaSet>::namespaced(self.client.clone(), namespace)
                    .get_metadata(name)
                    .await
                    .map(|m| m.metadata),
                Hop::Job => Api::<Job>::namespaced(self.client.clone(), namespace)
                    .get_metadata(name)
                    .await
                    .map(|m| m.metadata),
            }
        };
        let (answer, read) = match tokio::time::timeout(OWNER_LOOKUP_TIMEOUT, get).await {
            Ok(Ok(metadata)) => {
                let read = (self.keep_revision && hop == Hop::ReplicaSet)
                    .then(|| replica_set_read(&metadata))
                    .flatten()
                    .map(Box::new);
                (Ok(controller_of(metadata.owner_references.as_ref())), read)
            }
            Ok(Err(error)) => (Err(error.to_string()), None),
            Err(_) => (
                Err(format!(
                    "no answer within {} seconds",
                    OWNER_LOOKUP_TIMEOUT.as_secs()
                )),
                None,
            ),
        };
        let mut cache = self.cache.borrow_mut();
        cache.retain(|_, (answer, at, _)| fresh(answer, at));
        cache.insert(key, (answer.clone(), Instant::now(), read));
        answer
    }
}

/// What a ReplicaSet's metadata says for an Incident: its UID as 16 bytes and its revision, or
/// `None` when either does not parse. Nothing of the annotation's text is kept.
fn replica_set_read(metadata: &ObjectMeta) -> Option<ReplicaSetRead> {
    let uid = Uid::parse(metadata.uid.as_deref()?)?;
    let revision = parse_revision(metadata.annotations.as_ref()?.get(REVISION_ANNOTATION)?)?;
    Some((uid, revision))
}

// Tests of the namespaced mode (docs/adr/0013-namespaced-install-mode.md), without a cluster: the
// relists and refusals of each watch (`State::on_pod`, `State::on_event`,
// `State::on_watch_error`, `forbidden`), the new watcher after a refusal and its backoff
// (`Restarting`, over scripted watchers), readiness (`Readiness`) and the error of an ended watch
// (`ended`).
#[cfg(test)]
mod tests {
    use super::*;
    use k8s_openapi::apimachinery::pkg::apis::meta::v1::MicroTime;
    use kube::core::Status;

    /// Incidents on, with the gate's default window of 24 hours.
    const INCIDENTS: crate::incidents::Settings = crate::incidents::Settings {
        window: Duration::from_secs(24 * 3600),
        days: 1,
        report_remediations: false,
        report_end: false,
        outcome_window: crate::outcome::DEFAULT_WINDOW,
    };

    /// Every Pod in these tests has no owner, so no lookup is made; a lookup is an error.
    struct NoLookup;

    impl OwnerLookup for NoLookup {
        async fn controller_of(
            &self,
            _hop: Hop,
            namespace: &str,
            name: &str,
        ) -> Result<Option<OwnerRef>, String> {
            Err(format!("unexpected owner lookup of {namespace}/{name}"))
        }
    }

    fn block_on<F: Future>(future: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .expect("a runtime")
            .block_on(future)
    }

    fn ns(name: &str) -> WatchKey {
        Some(name.to_owned())
    }

    const CLUSTER: WatchKey = None;

    fn pod_uid(namespace: &str, name: &str) -> String {
        format!("pod-{namespace}-{name}")
    }

    fn event_uid(namespace: &str, name: &str) -> String {
        format!("event-{namespace}-{name}")
    }

    // Invented values only: no real cluster output (AGENTS.md, Security rules).
    fn pod(namespace: &str, name: &str) -> Pod {
        serde_json::from_value(json!({
            "apiVersion": "v1",
            "kind": "Pod",
            "metadata": {"name": name, "namespace": namespace, "uid": pod_uid(namespace, name)},
            "spec": {"containers": [{"name": "app", "image": "registry.example.com/app:1"}]},
            "status": {"phase": "Running"}
        }))
        .expect("the fixture is a valid Pod")
    }

    /// A fresh Warning Event that a detection matches (`D004`, a failing probe), so `State` keeps
    /// it.
    fn event(namespace: &str, name: &str) -> Event {
        let mut event: Event = serde_json::from_value(json!({
            "apiVersion": "events.k8s.io/v1",
            "kind": "Event",
            "metadata": {"name": format!("{name}.1"), "namespace": namespace,
                         "uid": event_uid(namespace, name)},
            "reason": "Unhealthy",
            "note": "Readiness probe failed: HTTP probe failed with statuscode: 503",
            "type": "Warning",
            "action": "Probe",
            "reportingController": "kubelet",
            "reportingInstance": "node-1",
            "regarding": {"apiVersion": "v1", "kind": "Pod", "namespace": namespace,
                          "name": name, "uid": pod_uid(namespace, name)}
        }))
        .expect("the fixture is a valid Event");
        event.event_time = Some(MicroTime(Timestamp::now()));
        event
    }

    fn on_pod(state: &mut State, watch: &WatchKey, event: watcher::Event<Pod>) {
        block_on(state.on_pod(watch, event, &NoLookup)).expect("the log is written");
    }

    fn on_event(state: &mut State, watch: &WatchKey, event: watcher::Event<Event>) {
        block_on(state.on_event(watch, event, &NoLookup)).expect("the log is written");
    }

    fn has_pod(state: &State, namespace: &str, name: &str) -> bool {
        state.pods.contains_key(&pod_uid(namespace, name))
    }

    fn has_event(state: &State, namespace: &str, name: &str) -> bool {
        state.events.contains_key(&event_uid(namespace, name))
    }

    /// A state with Pods `p1` and `p2` and Events about them in namespaces `a` and `b`, each
    /// applied by the watch of its namespace.
    fn two_namespaces() -> State {
        let mut state = State::default();
        for namespace in ["a", "b"] {
            for name in ["p1", "p2"] {
                on_pod(
                    &mut state,
                    &ns(namespace),
                    watcher::Event::Apply(pod(namespace, name)),
                );
                on_event(
                    &mut state,
                    &ns(namespace),
                    watcher::Event::Apply(event(namespace, name)),
                );
            }
        }
        assert_eq!((state.pods.len(), state.events.len()), (4, 4));
        state
    }

    /// The same records, applied by the cluster-wide watch.
    fn whole_cluster() -> State {
        let mut state = State::default();
        for namespace in ["a", "b"] {
            for name in ["p1", "p2"] {
                on_pod(
                    &mut state,
                    &CLUSTER,
                    watcher::Event::Apply(pod(namespace, name)),
                );
                on_event(
                    &mut state,
                    &CLUSTER,
                    watcher::Event::Apply(event(namespace, name)),
                );
            }
        }
        assert_eq!((state.pods.len(), state.events.len()), (4, 4));
        state
    }

    fn api_error(code: u16) -> kube::Error {
        kube::Error::Api(Box::new(
            Status::failure("an invented message", "an invented reason").with_code(code),
        ))
    }

    fn status(code: u16, reason: &str) -> Box<Status> {
        Box::new(Status::failure("an invented message", reason).with_code(code))
    }

    /// The four shapes in which kube reports a refused list or watch.
    fn forbidden_errors() -> Vec<watcher::Error> {
        vec![
            watcher::Error::InitialListFailed(api_error(403)),
            watcher::Error::WatchStartFailed(api_error(403)),
            watcher::Error::WatchFailed(api_error(403)),
            watcher::Error::WatchError(status(403, "Forbidden")),
        ]
    }

    #[test]
    fn a_relist_of_one_namespace_drops_only_its_unseen_records() {
        let mut state = two_namespaces();
        on_pod(&mut state, &ns("a"), watcher::Event::Init);
        on_pod(
            &mut state,
            &ns("a"),
            watcher::Event::InitApply(pod("a", "p1")),
        );
        on_pod(&mut state, &ns("a"), watcher::Event::InitDone);
        assert!(has_pod(&state, "a", "p1"));
        assert!(!has_pod(&state, "a", "p2"), "unseen by a's relist");
        assert!(has_pod(&state, "b", "p1") && has_pod(&state, "b", "p2"));
        assert_eq!(state.events.len(), 4, "a Pod relist leaves the Events");

        on_event(&mut state, &ns("b"), watcher::Event::Init);
        on_event(
            &mut state,
            &ns("b"),
            watcher::Event::InitApply(event("b", "p2")),
        );
        on_event(&mut state, &ns("b"), watcher::Event::InitDone);
        assert!(!has_event(&state, "b", "p1"), "unseen by b's relist");
        assert!(has_event(&state, "b", "p2"));
        assert!(has_event(&state, "a", "p1") && has_event(&state, "a", "p2"));
        assert_eq!(state.pods.len(), 3, "an Event relist leaves the Pods");
    }

    #[test]
    fn relists_of_two_namespaces_at_once_do_not_mix() {
        let mut state = two_namespaces();
        // Both watches restart; b finishes first, while a's relist is still open.
        on_pod(&mut state, &ns("a"), watcher::Event::Init);
        on_pod(&mut state, &ns("b"), watcher::Event::Init);
        on_pod(
            &mut state,
            &ns("a"),
            watcher::Event::InitApply(pod("a", "p1")),
        );
        on_pod(
            &mut state,
            &ns("b"),
            watcher::Event::InitApply(pod("b", "p2")),
        );
        on_pod(&mut state, &ns("b"), watcher::Event::InitDone);
        assert!(has_pod(&state, "a", "p1") && has_pod(&state, "a", "p2"));
        assert!(!has_pod(&state, "b", "p1") && has_pod(&state, "b", "p2"));
        on_pod(
            &mut state,
            &ns("a"),
            watcher::Event::InitApply(pod("a", "p2")),
        );
        on_pod(&mut state, &ns("a"), watcher::Event::InitDone);
        assert!(has_pod(&state, "a", "p1") && has_pod(&state, "a", "p2"));
        assert_eq!(state.pods.len(), 3);

        on_event(&mut state, &ns("a"), watcher::Event::Init);
        on_event(&mut state, &ns("b"), watcher::Event::Init);
        on_event(
            &mut state,
            &ns("b"),
            watcher::Event::InitApply(event("b", "p1")),
        );
        on_event(&mut state, &ns("a"), watcher::Event::InitDone);
        assert!(!has_event(&state, "a", "p1") && !has_event(&state, "a", "p2"));
        assert!(has_event(&state, "b", "p1") && has_event(&state, "b", "p2"));
        on_event(&mut state, &ns("b"), watcher::Event::InitDone);
        assert!(has_event(&state, "b", "p1") && !has_event(&state, "b", "p2"));
    }

    #[test]
    fn a_forbidden_pod_watch_drops_only_the_pods_of_its_namespace() {
        for error in forbidden_errors() {
            assert!(forbidden(&error), "{error}");
            let mut state = two_namespaces();
            state.on_watch_error(Kind::Pods, &ns("a"), &error);
            assert!(
                !has_pod(&state, "a", "p1") && !has_pod(&state, "a", "p2"),
                "{error}"
            );
            assert!(
                has_pod(&state, "b", "p1") && has_pod(&state, "b", "p2"),
                "{error}"
            );
            assert_eq!(state.events.len(), 4, "{error}: the Events stay");
        }
    }

    /// The drop times of a term watching `namespaces`, with the end report.
    fn drops_of(namespaces: &[&str]) -> Drops {
        Drops::new(
            &namespaces
                .iter()
                .map(|n| (*n).to_owned())
                .collect::<Vec<_>>(),
        )
    }

    #[test]
    fn a_forbidden_watch_records_its_drop_time_and_another_error_does_not() {
        let mut state = State {
            drops: drops_of(&["a", "b"]),
            ..State::default()
        };
        let before = Instant::now();
        state.on_watch_error(
            Kind::Pods,
            &ns("a"),
            &watcher::Error::InitialListFailed(api_error(500)),
        );
        assert_eq!(state.drops.covering(Kind::Pods, "a"), None);
        for error in forbidden_errors() {
            state.on_watch_error(Kind::Pods, &ns("a"), &error);
            assert!(
                state.drops.covering(Kind::Pods, "a") >= Some(before),
                "{error}"
            );
        }
        assert_eq!(state.drops.covering(Kind::Pods, "b"), None);
        assert_eq!(state.drops.covering(Kind::Events, "a"), None);
        // Without the end report the array is empty, and a drop records nothing.
        let mut off = State::default();
        off.on_watch_error(Kind::Pods, &CLUSTER, &forbidden_errors().remove(0));
        assert!(off.drops.at.is_empty());
        assert_eq!(off.drops.covering(Kind::Pods, "a"), None);
    }

    #[test]
    fn a_drop_counts_for_the_detections_of_its_kind_in_the_namespaces_it_covers() {
        use Detection::*;
        let start = Instant::now();
        let now = start + Duration::from_secs(60);
        let age = Duration::from_secs(120);
        let mut drops = drops_of(&["a", "b"]);
        drops.record(Kind::Pods, &ns("a"), start);
        for (detection, lost) in [
            (CrashLoop, true),
            (ImagePull, true),
            (OutOfMemory, true),
            (ContainerCreate, true),
            (Unschedulable, true),
            (PodEvicted, true),
            (ProbeFailure, true),
            (VolumeFailure, true),
            (SandboxCreate, true),
            (PodCreate, false),
            (ClaimProvisioning, false),
            (AutoscalerMetrics, false),
            (RolloutStalled, false),
            (JobFailed, false),
        ] {
            assert_eq!(
                drops.lost_since(detection, "a", age, now),
                lost,
                "{detection:?}"
            );
            assert!(!drops.lost_since(detection, "b", age, now), "{detection:?}");
        }
        // A drop before the last signal is no loss.
        assert!(!drops.lost_since(CrashLoop, "a", Duration::from_secs(60), now));
        assert!(!drops.lost_since(CrashLoop, "a", Duration::from_secs(30), now));
        // The Events and the Deployments watches, each for its own detections.
        let mut drops = drops_of(&["a"]);
        drops.record(Kind::Events, &ns("a"), start);
        assert!(drops.lost_since(PodCreate, "a", age, now));
        assert!(drops.lost_since(ProbeFailure, "a", age, now));
        assert!(!drops.lost_since(CrashLoop, "a", age, now));
        drops.record(Kind::Deployments, &ns("a"), start);
        assert!(drops.lost_since(RolloutStalled, "a", age, now));
        // The cluster's watch covers every namespace; a watch the term lacks records nothing.
        let mut cluster = drops_of(&[]);
        cluster.record(Kind::Pods, &CLUSTER, start);
        cluster.record(Kind::Events, &ns("c"), start);
        assert!(cluster.lost_since(CrashLoop, "anywhere", age, now));
        assert!(!cluster.lost_since(PodCreate, "c", age, now));
        assert_eq!(cluster.at.len(), 3);
        assert_eq!(drops_of(&["a", "b"]).at.len(), 9);
    }

    /// The Incidents of an API server never reached, with the end report and, with
    /// `remediations`, the remediation report, holding `entry` in a new term.
    fn ending(
        remediations: bool,
        entry: crate::incident_resource::table::Entry,
    ) -> Incidents<'static> {
        let settings = crate::incidents::Settings {
            report_remediations: remediations,
            report_end: true,
            outcome_window: crate::outcome::DEFAULT_WINDOW,
            ..INCIDENTS
        };
        let incidents = Incidents::new(
            crate::incidents::tests::client("http://127.0.0.1:9"),
            settings,
            crate::incidents::tests::metrics(),
        );
        incidents.table_mut().begin_term();
        incidents
            .table_mut()
            .insert(entry, Instant::now())
            .expect("room in the table");
        incidents
    }

    /// The closing of `entry`'s Incident, whose last signal was at `last_signal_at`.
    fn closing_of(
        entry: &crate::incident_resource::table::Entry,
        last_signal_at: Timestamp,
    ) -> Closing {
        Closing {
            key: crate::incident::IncidentKey {
                namespace: entry.namespace().into(),
                owner_kind: entry.target().kind().into(),
                owner_name: entry.target().name().into(),
                detection: entry.detection(),
            },
            first_seen: entry.first_seen(),
            last_signal_at,
        }
    }

    /// A webhook that is never reached: its messages are only queued.
    fn webhook_never_reached() -> Notifier {
        Notifier::new(
            "http://192.0.2.1/hook".parse().expect("a URL"),
            crate::notify::Format::Json,
            None,
            true,
        )
        .expect("a notifier")
    }

    fn at(text: &str) -> Timestamp {
        text.parse().expect("a timestamp")
    }

    fn closed(metrics: &Metrics, result: &str) -> u64 {
        metrics.counter(end::ENDS, &[("kind", "closed"), ("result", result)])
    }

    #[test]
    fn a_closing_is_counted_by_how_it_closed_and_takes_its_incident_once() {
        let rt = runtime();
        let _guard = rt.enter();
        let entry = crate::remediation::example_entry(Detection::CrashLoop, "5d0c2b7e9a1f4c38");
        let closing = closing_of(&entry, at("2026-11-24T10:05:00Z"));
        let now = at("2026-11-24T10:20:00Z");
        // No drop: it stopped observing, and the closing takes the Incident.
        let incidents = ending(false, entry.clone());
        let metrics = incidents.metrics();
        let mut state = State {
            drops: drops_of(&["shop", "pay"]),
            ..State::default()
        };
        let (notified, term) = (Metrics::default(), Term::unbounded());
        let notifier = webhook_never_reached();
        let outbox = Outbox::new(&notifier, Duration::ZERO, 30, &notified, &term);
        close(
            &state,
            std::slice::from_ref(&closing),
            &incidents,
            Some(&outbox),
            (now, Instant::now()),
        )
        .expect("the log");
        // Its `closed` message waits in the `End` class.
        assert!(matches!(outbox.low_queue()[..], [Low::Closed(_)]));
        assert_eq!(closed(metrics, "stopped-observing"), 1);
        // The same closing again matches no Incident: counted, and nothing else.
        close(
            &state,
            std::slice::from_ref(&closing),
            &incidents,
            Some(&outbox),
            (now, Instant::now()),
        )
        .expect("the log");
        assert_eq!(outbox.low_queue().len(), 1);
        assert_eq!(closed(metrics, end::NO_INCIDENT), 1);
        assert_eq!(closed(metrics, "stopped-observing"), 1);
        // A drop before the last signal, or of another namespace, or of a watch that does not
        // count for the detection: still stopped observing.
        let incidents = ending(false, entry.clone());
        let metrics = incidents.metrics();
        let long_ago = Instant::now()
            .checked_sub(Duration::from_secs(20 * 60))
            .expect("an earlier instant");
        state.drops.record(Kind::Pods, &ns("shop"), long_ago);
        state.on_watch_error(Kind::Pods, &ns("pay"), &forbidden_errors().remove(0));
        state.on_watch_error(Kind::Events, &ns("shop"), &forbidden_errors().remove(0));
        close(
            &state,
            std::slice::from_ref(&closing),
            &incidents,
            None,
            (now, Instant::now()),
        )
        .expect("the log");
        assert_eq!(closed(metrics, "stopped-observing"), 1);
        assert_eq!(closed(metrics, "source-lost"), 0);
        // The Pods watch of its namespace refused after the last signal: the source was lost.
        let incidents = ending(false, entry);
        let metrics = incidents.metrics();
        state.on_watch_error(Kind::Pods, &ns("shop"), &forbidden_errors().remove(0));
        close(
            &state,
            std::slice::from_ref(&closing),
            &incidents,
            None,
            (now, Instant::now()),
        )
        .expect("the log");
        assert_eq!(closed(metrics, "source-lost"), 1);
        assert_eq!(closed(metrics, "stopped-observing"), 0);
    }

    #[test]
    fn a_closing_takes_the_drops_age_at_the_ticks_instant() {
        let rt = runtime();
        let _guard = rt.enter();
        let entry = crate::remediation::example_entry(Detection::CrashLoop, "5d0c2b7e9a1f4c38");
        // The last signal was 15 minutes before the tick, on the wall clock.
        let closing = closing_of(&entry, at("2026-11-24T10:05:00Z"));
        let now = at("2026-11-24T10:20:00Z");
        let incidents = ending(false, entry);
        let metrics = incidents.metrics();
        let mut state = State {
            drops: drops_of(&["shop"]),
            ..State::default()
        };
        // The Pods watch of its namespace dropped its records 16 minutes before the tick's
        // instant: before the last signal, so it stopped observing, however late `close` runs.
        let dropped = Instant::now();
        state.drops.record(Kind::Pods, &ns("shop"), dropped);
        let tick_at = dropped
            .checked_add(Duration::from_secs(16 * 60))
            .expect("a later instant");
        close(
            &state,
            std::slice::from_ref(&closing),
            &incidents,
            None,
            (now, tick_at),
        )
        .expect("the log");
        assert_eq!(closed(metrics, "stopped-observing"), 1);
        assert_eq!(closed(metrics, "source-lost"), 0);
    }

    #[test]
    fn an_ended_check_is_counted_logged_and_queued_as_its_outcome_message() {
        let rt = runtime();
        let _guard = rt.enter();
        let entry = crate::remediation::example_entry(Detection::CrashLoop, "5d0c2b7e9a1f4c38");
        let uid = entry.uid();
        let incidents = ending(true, entry);
        let slot = {
            let mut table = incidents.table_mut();
            let (slot, _) = table.at(0).expect("the entry");
            let record = Accepted {
                action: crate::remediation::Action::RolloutUndo,
                proposed_at: 1_795_500_000,
            };
            assert!(table.accept(slot, uid, record));
            slot
        };
        let (notified, term) = (Metrics::default(), Term::unbounded());
        let notifier = webhook_never_reached();
        let outbox = Outbox::new(&notifier, Duration::ZERO, 30, &notified, &term);
        let now = at("2026-11-24T11:30:00Z");
        report_outcomes(
            &incidents,
            vec![(slot, Verdict::NotObserved)],
            Some(&outbox),
            now,
        )
        .expect("the log");
        // Its `outcome` message waits in the `End` class.
        assert!(matches!(outbox.low_queue()[..], [Low::Outcome(_)]));
        let ends = |result: &str| {
            incidents
                .metrics()
                .counter(end::ENDS, &[("kind", "outcome"), ("result", result)])
        };
        assert_eq!(ends("not-observed"), 1);
        // A slot that no longer holds its entry: nothing.
        let empty = Incidents::new(
            crate::incidents::tests::client("http://127.0.0.1:9"),
            INCIDENTS,
            crate::incidents::tests::metrics(),
        );
        report_outcomes(&empty, vec![(slot, Verdict::Observed)], Some(&outbox), now)
            .expect("the log");
        assert_eq!(outbox.low_queue().len(), 1);
        assert_eq!(
            empty
                .metrics()
                .counter(end::ENDS, &[("kind", "outcome"), ("result", "observed")]),
            0
        );
    }

    #[test]
    fn the_pods_held_now_are_those_of_the_target_in_its_namespace() {
        let mut state = State::default();
        let deployment = |uid: &str| OwnerRef {
            api_version: "apps/v1".into(),
            kind: "Deployment".into(),
            name: "web".into(),
            uid: uid.into(),
        };
        let target = "00000000-0000-4000-8000-000000000003";
        for (namespace, name, uid) in [
            ("shop", "web-1", target),
            ("shop", "web-2", target),
            ("pay", "web-3", target),
            ("shop", "api-1", "00000000-0000-4000-8000-000000000004"),
        ] {
            let record = PodRecord {
                namespace: namespace.into(),
                name: name.into(),
                uid: pod_uid(namespace, name),
                ..PodRecord::default()
            };
            state
                .pods
                .insert(record.uid.clone(), (record, deployment(uid), true));
        }
        assert_eq!(state.pods_in("shop", target), 2);
        assert_eq!(state.pods_in("pay", target), 1);
        assert_eq!(state.pods_in("other", target), 0);
    }

    #[test]
    fn what_kausa_holds_of_kuritas_record_follows_the_order_of_point_4() {
        let rt = runtime();
        let _guard = rt.enter();
        let entry = crate::remediation::example_entry(Detection::CrashLoop, "5d0c2b7e9a1f4c38");
        let proposed = at("2026-11-24T10:02:00Z");
        let accepted = Accepted {
            action: crate::remediation::Action::RolloutUndo,
            proposed_at: proposed.as_second(),
        };
        let yes = end::Recorded::Yes(crate::remediation::Action::RolloutUndo, proposed);
        // The report off: not read, whatever is held.
        let off = ending(false, entry.clone());
        assert_eq!(recorded(&off, Some(accepted)), end::Recorded::NotRead);
        assert_eq!(recorded(&off, None), end::Recorded::NotRead);
        // On, before its watch has listed: the source is missing, unless a record was accepted.
        let on = ending(true, entry);
        let source = on.remediations().expect("the report is on");
        source.begin(&[]);
        assert_eq!(recorded(&on, None), end::Recorded::SourceMissing);
        assert_eq!(recorded(&on, Some(accepted)), yes);
        // Once it has listed: no record, or the one accepted.
        let (metrics, term) = (Metrics::default(), Term::unbounded());
        let notifier = webhook_never_reached();
        let outbox = Outbox::new(&notifier, Duration::ZERO, 30, &metrics, &term);
        remediations::handle(&CLUSTER, Ok(watcher::Event::InitDone), &on, &outbox)
            .expect("the log");
        assert!(source.ready());
        assert_eq!(recorded(&on, None), end::Recorded::No);
        assert_eq!(recorded(&on, Some(accepted)), yes);
    }

    #[test]
    fn a_forbidden_event_watch_drops_only_the_events_of_its_namespace() {
        for error in forbidden_errors() {
            let mut state = two_namespaces();
            state.on_watch_error(Kind::Events, &ns("b"), &error);
            assert!(
                !has_event(&state, "b", "p1") && !has_event(&state, "b", "p2"),
                "{error}"
            );
            assert!(
                has_event(&state, "a", "p1") && has_event(&state, "a", "p2"),
                "{error}"
            );
            assert_eq!(state.pods.len(), 4, "{error}: the Pods stay");
        }
    }

    /// An item of a watcher of Pods, as kube sends it.
    type PodItem = Result<watcher::Event<Pod>, watcher::Error>;

    /// What the loop sees of an item: its kind, and the Pod's name.
    fn label(item: &PodItem) -> String {
        let name = |pod: &Pod| pod.metadata.name.clone().unwrap_or_default();
        match item {
            Ok(watcher::Event::Init) => "Init".into(),
            Ok(watcher::Event::InitApply(pod)) => format!("InitApply {}", name(pod)),
            Ok(watcher::Event::InitDone) => "InitDone".into(),
            Ok(watcher::Event::Apply(pod)) => format!("Apply {}", name(pod)),
            Ok(watcher::Event::Delete(pod)) => format!("Delete {}", name(pod)),
            Err(error) if forbidden(error) => "forbidden".into(),
            Err(_) => "error".into(),
        }
    }

    /// A backoff with no delay that records how `Restarting` uses it.
    #[derive(Clone, Default)]
    struct Recorded(std::sync::Arc<std::sync::Mutex<Vec<&'static str>>>);

    impl Recorded {
        fn calls(&self) -> Vec<&'static str> {
            self.0.lock().expect("not poisoned").clone()
        }
    }

    impl Iterator for Recorded {
        type Item = Duration;

        fn next(&mut self) -> Option<Duration> {
            self.0.lock().expect("not poisoned").push("next");
            Some(Duration::ZERO)
        }
    }

    impl Backoff for Recorded {
        fn reset(&mut self) {
            self.0.lock().expect("not poisoned").push("reset");
        }
    }

    /// Runs `Restarting` over scripted watchers, the first script for the first watcher and so
    /// on, until a watcher's script ends. Returns the items and how many watchers were started.
    fn restarting(scripts: Vec<Vec<PodItem>>, backoff: Recorded) -> (Vec<PodItem>, usize) {
        let scripts = RefCell::new(VecDeque::from(scripts));
        let started = std::cell::Cell::new(0);
        let start = || {
            started.set(started.get() + 1);
            stream::iter(scripts.borrow_mut().pop_front().unwrap_or_default())
        };
        let items = block_on(Restarting::new(start, backoff).collect::<Vec<_>>());
        (items, started.get())
    }

    #[test]
    fn a_forbidden_resumed_watch_lists_again_and_brings_back_its_pods() {
        // A tenant deletes kausa's RoleBinding in a: the open watch ends at its timeout and
        // resuming it is refused. kube-runtime would resume from its resource version once access
        // is back, sending only the Pods that changed (p3); Restarting starts a new watcher, which
        // lists a again.
        let scripts = vec![
            vec![
                Ok(watcher::Event::Init),
                Ok(watcher::Event::InitApply(pod("a", "p1"))),
                Ok(watcher::Event::InitApply(pod("a", "p2"))),
                Ok(watcher::Event::InitDone),
                Err(watcher::Error::WatchStartFailed(api_error(403))),
                Ok(watcher::Event::Apply(pod("a", "p3"))),
            ],
            vec![
                Ok(watcher::Event::Init),
                Ok(watcher::Event::InitApply(pod("a", "p1"))),
                Ok(watcher::Event::InitApply(pod("a", "p2"))),
                Ok(watcher::Event::InitDone),
            ],
        ];
        let (items, started) = restarting(scripts, Recorded::default());
        assert_eq!(started, 2);
        assert_eq!(
            items.iter().map(label).collect::<Vec<_>>(),
            [
                "Init",
                "InitApply p1",
                "InitApply p2",
                "InitDone",
                "forbidden",
                "Init",
                "InitApply p1",
                "InitApply p2",
                "InitDone",
            ]
        );
        let mut state = two_namespaces();
        for item in items {
            match item {
                Ok(event) => on_pod(&mut state, &ns("a"), event),
                Err(error) => {
                    state.on_watch_error(Kind::Pods, &ns("a"), &error);
                    assert!(!has_pod(&state, "a", "p1") && !has_pod(&state, "a", "p2"));
                    assert!(has_pod(&state, "b", "p1") && has_pod(&state, "b", "p2"));
                }
            }
        }
        assert!(has_pod(&state, "a", "p1") && has_pod(&state, "a", "p2"));
        assert!(!has_pod(&state, "a", "p3"), "the resumed watch was dropped");
        assert!(has_pod(&state, "b", "p1") && has_pod(&state, "b", "p2"));
    }

    #[test]
    fn every_shape_of_a_refusal_starts_a_new_watcher() {
        for error in forbidden_errors() {
            let text = error.to_string();
            let scripts = vec![
                vec![
                    Ok(watcher::Event::InitDone),
                    Err(error),
                    Ok(watcher::Event::Apply(pod("a", "p3"))),
                ],
                vec![Ok(watcher::Event::Init), Ok(watcher::Event::InitDone)],
            ];
            let (items, started) = restarting(scripts, Recorded::default());
            assert_eq!(started, 2, "{text}");
            assert_eq!(
                items.iter().map(label).collect::<Vec<_>>(),
                ["InitDone", "forbidden", "Init", "InitDone"],
                "{text}"
            );
        }
    }

    #[test]
    fn an_error_inside_an_open_watch_lists_again() {
        // The API server ends the open watch with an error, and would answer the same to every
        // resume from that resource version (the two errors left in the first script) until the
        // version expires. Restarting starts a new watcher instead, whose list brings p2.
        let failed = || Err(watcher::Error::WatchError(status(500, "InternalError")));
        let scripts = vec![
            vec![
                Ok(watcher::Event::Init),
                Ok(watcher::Event::InitApply(pod("a", "p1"))),
                Ok(watcher::Event::InitDone),
                failed(),
                failed(),
                failed(),
            ],
            vec![
                Ok(watcher::Event::Init),
                Ok(watcher::Event::InitApply(pod("a", "p1"))),
                Ok(watcher::Event::InitApply(pod("a", "p2"))),
                Ok(watcher::Event::InitDone),
            ],
        ];
        let (items, started) = restarting(scripts, Recorded::default());
        assert_eq!(started, 2);
        assert_eq!(
            items.iter().map(label).collect::<Vec<_>>(),
            [
                "Init",
                "InitApply p1",
                "InitDone",
                "error",
                "Init",
                "InitApply p1",
                "InitApply p2",
                "InitDone",
            ]
        );
    }

    #[test]
    fn every_status_inside_an_open_watch_starts_a_new_watcher() {
        // The code does not matter: kube-runtime lists again by itself only after a 410.
        for (code, reason) in [
            (0, "Forbidden"),
            (410, "Expired"),
            (429, "TooManyRequests"),
            (500, "InternalError"),
            (504, "Timeout"),
        ] {
            let error = watcher::Error::WatchError(status(code, reason));
            assert!(interrupted(&error), "{code}");
            let scripts = vec![
                vec![
                    Ok(watcher::Event::InitDone),
                    Err(error),
                    Ok(watcher::Event::Apply(pod("a", "p3"))),
                ],
                vec![Ok(watcher::Event::Init), Ok(watcher::Event::InitDone)],
            ];
            let (items, started) = restarting(scripts, Recorded::default());
            assert_eq!(started, 2, "{code}");
            assert_eq!(items.len(), 4, "{code}");
        }
    }

    #[test]
    fn a_watch_that_fails_after_every_list_backs_off_across_new_watchers() {
        // Every new watcher lists before its watch fails; the list must not reset the delay, or
        // the API server would be listed again at the shortest delay for as long as it fails.
        let failing = || {
            vec![
                Ok(watcher::Event::Init),
                Ok(watcher::Event::InitApply(pod("a", "p1"))),
                Ok(watcher::Event::InitDone),
                Err(watcher::Error::WatchError(status(500, "InternalError"))),
            ]
        };
        let scripts = vec![
            failing(),
            failing(),
            failing(),
            vec![
                Ok(watcher::Event::Init),
                Ok(watcher::Event::InitApply(pod("a", "p1"))),
                Ok(watcher::Event::InitDone),
                Ok(watcher::Event::Apply(pod("a", "p2"))),
            ],
        ];
        let backoff = Recorded::default();
        let (items, started) = restarting(scripts, backoff.clone());
        assert_eq!(started, 4);
        assert_eq!(items.len(), 16);
        assert_eq!(
            backoff.calls(),
            ["next", "next", "next", "reset"],
            "one growing delay per failed watch, reset only once the watch brought an object"
        );
    }

    #[test]
    fn other_watch_errors_keep_the_watcher() {
        let errors = vec![
            watcher::Error::InitialListFailed(api_error(500)),
            watcher::Error::WatchStartFailed(api_error(401)),
            watcher::Error::WatchStartFailed(api_error(500)),
            watcher::Error::WatchFailed(kube::Error::LinesCodecMaxLineLengthExceeded),
            watcher::Error::NoResourceVersion,
        ];
        for error in errors {
            let text = error.to_string();
            assert!(!interrupted(&error), "{text}");
            let scripts = vec![
                vec![
                    Ok(watcher::Event::InitDone),
                    Err(error),
                    Ok(watcher::Event::Apply(pod("a", "p3"))),
                ],
                vec![Ok(watcher::Event::Init)],
            ];
            let backoff = Recorded::default();
            let (items, started) = restarting(scripts, backoff.clone());
            assert_eq!(started, 1, "{text}");
            assert_eq!(
                items.iter().map(label).collect::<Vec<_>>(),
                ["InitDone", "error", "Apply p3"],
                "{text}"
            );
            assert_eq!(backoff.calls(), ["next", "reset"], "{text}");
        }
    }

    #[test]
    fn a_namespace_that_keeps_refusing_backs_off_across_new_watchers() {
        // Every new watcher sends Init before its list is refused; Init must not reset the
        // delay, or a revoked namespace would be retried at the shortest delay forever. The list
        // that works does not reset it either: the first object the watch brings does.
        let refused = || {
            vec![
                Ok(watcher::Event::Init),
                Err(watcher::Error::InitialListFailed(api_error(403))),
            ]
        };
        let scripts = vec![
            refused(),
            refused(),
            refused(),
            vec![
                Ok(watcher::Event::Init),
                Ok(watcher::Event::InitApply(pod("a", "p1"))),
                Ok(watcher::Event::InitDone),
                Ok(watcher::Event::Apply(pod("a", "p2"))),
            ],
        ];
        let backoff = Recorded::default();
        let (items, started) = restarting(scripts, backoff.clone());
        assert_eq!(started, 4);
        assert_eq!(items.len(), 10);
        assert_eq!(
            backoff.calls(),
            ["next", "next", "next", "reset"],
            "one growing delay per refusal, reset only once the watch brought an object"
        );
    }

    #[test]
    fn other_watch_errors_keep_the_records() {
        let errors = vec![
            watcher::Error::InitialListFailed(api_error(500)),
            watcher::Error::WatchStartFailed(api_error(401)),
            watcher::Error::WatchStartFailed(api_error(404)),
            watcher::Error::WatchError(status(410, "Expired")),
            watcher::Error::WatchError(status(500, "InternalError")),
            // The code decides, not the reason (Status::is_forbidden would match this one).
            watcher::Error::WatchError(status(0, "Forbidden")),
            watcher::Error::WatchFailed(kube::Error::LinesCodecMaxLineLengthExceeded),
            watcher::Error::WatchFailed(api_error(500)),
            watcher::Error::NoResourceVersion,
        ];
        for error in errors {
            assert!(!forbidden(&error), "{error}");
            for kind in [Kind::Pods, Kind::Events] {
                for watch in [ns("a"), CLUSTER] {
                    let mut state = two_namespaces();
                    state.on_watch_error(kind, &watch, &error);
                    assert_eq!(
                        (state.pods.len(), state.events.len()),
                        (4, 4),
                        "{error} on {kind:?} {watch:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn a_forbidden_watch_leaves_the_open_relist_of_another_namespace() {
        let mut state = two_namespaces();
        on_pod(&mut state, &ns("a"), watcher::Event::Init);
        on_pod(&mut state, &ns("b"), watcher::Event::Init);
        on_pod(
            &mut state,
            &ns("b"),
            watcher::Event::InitApply(pod("b", "p1")),
        );
        state.on_watch_error(
            Kind::Pods,
            &ns("a"),
            &watcher::Error::InitialListFailed(api_error(403)),
        );
        on_pod(&mut state, &ns("b"), watcher::Event::InitDone);
        assert!(!has_pod(&state, "a", "p1") && !has_pod(&state, "a", "p2"));
        assert!(has_pod(&state, "b", "p1") && !has_pod(&state, "b", "p2"));

        on_event(&mut state, &ns("a"), watcher::Event::Init);
        on_event(&mut state, &ns("b"), watcher::Event::Init);
        on_event(
            &mut state,
            &ns("a"),
            watcher::Event::InitApply(event("a", "p2")),
        );
        state.on_watch_error(
            Kind::Events,
            &ns("b"),
            &watcher::Error::WatchError(status(403, "Forbidden")),
        );
        on_event(&mut state, &ns("a"), watcher::Event::InitDone);
        assert!(!has_event(&state, "b", "p1") && !has_event(&state, "b", "p2"));
        assert!(!has_event(&state, "a", "p1") && has_event(&state, "a", "p2"));
    }

    #[test]
    fn other_watch_errors_keep_the_open_relist() {
        let mut state = two_namespaces();
        on_pod(&mut state, &ns("a"), watcher::Event::Init);
        on_pod(
            &mut state,
            &ns("a"),
            watcher::Event::InitApply(pod("a", "p1")),
        );
        state.on_watch_error(
            Kind::Pods,
            &ns("a"),
            &watcher::Error::InitialListFailed(api_error(500)),
        );
        assert_eq!(state.pods.len(), 4, "the error keeps the records");
        on_pod(&mut state, &ns("a"), watcher::Event::InitDone);
        assert!(has_pod(&state, "a", "p1") && !has_pod(&state, "a", "p2"));

        on_event(&mut state, &ns("b"), watcher::Event::Init);
        on_event(
            &mut state,
            &ns("b"),
            watcher::Event::InitApply(event("b", "p1")),
        );
        state.on_watch_error(Kind::Events, &ns("b"), &watcher::Error::NoResourceVersion);
        assert_eq!(state.events.len(), 4, "the error keeps the records");
        on_event(&mut state, &ns("b"), watcher::Event::InitDone);
        assert!(has_event(&state, "b", "p1") && !has_event(&state, "b", "p2"));
    }

    #[test]
    fn no_watch_keeps_an_event_about_an_object_in_another_namespace() {
        // An Event in a about an object in elsewhere (docs/adr/0013-namespaced-install-mode.md):
        // EventRecord::from_event drops it, so no watch keeps it and no relist or refusal of
        // elsewhere could reach into a.
        let mut crossed = event("a", "p3");
        crossed
            .regarding
            .as_mut()
            .expect("the fixture has a regarding object")
            .namespace = Some("elsewhere".to_owned());
        for watch in [ns("a"), ns("elsewhere"), CLUSTER] {
            let mut state = two_namespaces();
            on_event(&mut state, &watch, watcher::Event::Apply(crossed.clone()));
            on_event(
                &mut state,
                &watch,
                watcher::Event::InitApply(crossed.clone()),
            );
            assert!(!has_event(&state, "a", "p3"), "{watch:?}");
            assert_eq!(state.events.len(), 4, "{watch:?}");
        }
    }

    #[test]
    fn the_cluster_wide_watch_relists_as_in_v0_1() {
        let mut state = whole_cluster();
        on_pod(&mut state, &CLUSTER, watcher::Event::Init);
        on_pod(
            &mut state,
            &CLUSTER,
            watcher::Event::InitApply(pod("a", "p1")),
        );
        on_pod(&mut state, &CLUSTER, watcher::Event::InitDone);
        assert!(has_pod(&state, "a", "p1"));
        assert_eq!(state.pods.len(), 1, "every unseen Pod is dropped");
        assert_eq!(state.events.len(), 4);

        on_event(&mut state, &CLUSTER, watcher::Event::Init);
        on_event(
            &mut state,
            &CLUSTER,
            watcher::Event::InitApply(event("b", "p2")),
        );
        on_event(&mut state, &CLUSTER, watcher::Event::InitDone);
        assert!(has_event(&state, "b", "p2"));
        assert_eq!(state.events.len(), 1, "every unseen Event is dropped");
        assert_eq!(state.pods.len(), 1);
    }

    #[test]
    fn a_forbidden_cluster_wide_watch_drops_every_record_of_its_kind() {
        for error in forbidden_errors() {
            let mut state = whole_cluster();
            state.on_watch_error(Kind::Pods, &CLUSTER, &error);
            assert_eq!(state.pods.len(), 0, "{error}");
            assert_eq!(state.events.len(), 4, "{error}");
            state.on_watch_error(Kind::Events, &CLUSTER, &error);
            assert_eq!(state.events.len(), 0, "{error}");
        }
    }

    #[test]
    fn deletes_still_remove_a_record_whatever_the_watch() {
        let mut state = two_namespaces();
        on_pod(&mut state, &ns("a"), watcher::Event::Delete(pod("a", "p1")));
        on_event(
            &mut state,
            &ns("b"),
            watcher::Event::Delete(event("b", "p1")),
        );
        assert!(!has_pod(&state, "a", "p1") && !has_event(&state, "b", "p1"));
        assert_eq!((state.pods.len(), state.events.len()), (3, 3));
    }

    #[test]
    fn readiness_waits_for_every_watch_of_every_namespace() {
        let namespaces = vec!["a".to_owned(), "b".to_owned()];
        let mut readiness = Readiness::new(&namespaces, false);
        assert!(!readiness.listed(Kind::Pods, &ns("a")));
        assert!(
            !readiness.listed(Kind::Pods, &ns("a")),
            "a repeated InitDone of one watch counts once"
        );
        assert!(!readiness.listed(Kind::Events, &ns("a")));
        assert!(!readiness.listed(Kind::Pods, &ns("b")));
        assert!(!readiness.listed(Kind::Pods, &ns("b")));
        assert!(
            readiness.listed(Kind::Events, &ns("b")),
            "ready once all 2 x 2 watches have listed"
        );
        // A later 403 drops records but not readiness: it never goes back.
        let mut state = two_namespaces();
        state.on_watch_error(
            Kind::Pods,
            &ns("a"),
            &watcher::Error::InitialListFailed(api_error(403)),
        );
        assert!(readiness.listed(Kind::Pods, &ns("a")));
        assert!(readiness.listed(Kind::Events, &ns("b")));
    }

    #[test]
    fn readiness_in_cluster_mode_waits_for_both_watches() {
        let mut readiness = Readiness::new(&[], false);
        assert!(!readiness.listed(Kind::Events, &CLUSTER));
        assert!(!readiness.listed(Kind::Events, &CLUSTER));
        assert!(readiness.listed(Kind::Pods, &CLUSTER));
        assert!(readiness.listed(Kind::Pods, &CLUSTER));
    }

    #[test]
    fn readiness_with_one_namespace_needs_its_two_watches() {
        let mut readiness = Readiness::new(&["shop".to_owned()], false);
        assert!(!readiness.listed(Kind::Pods, &ns("shop")));
        assert!(readiness.listed(Kind::Events, &ns("shop")));
    }

    #[test]
    fn a_repeated_watch_error_is_folded_for_a_period() {
        let mut errors = WatchErrors::default();
        let start = Instant::now();
        let at = |seconds| start + Duration::from_secs(seconds);
        let mut report = |kind, watch: &WatchKey, text, seconds| {
            errors.report(kind, watch, text, at(seconds)).line
        };
        // The first is logged, and a repeat is folded.
        assert_eq!(report(Kind::Pods, &None, "a", 0), Some(0));
        assert_eq!(report(Kind::Pods, &None, "a", 30), None);
        assert_eq!(report(Kind::Pods, &None, "a", 60), None);
        // Another watch, kind or namespace is its own error, logged at once.
        assert_eq!(report(Kind::Events, &None, "a", 60), Some(0));
        assert_eq!(report(Kind::Pods, &ns("shop"), "a", 60), Some(0));
        // A repeat a period after the last line is logged, with the repeats folded since.
        assert_eq!(report(Kind::Pods, &None, "a", 299), None);
        assert_eq!(report(Kind::Pods, &None, "a", 300), Some(3));
        assert_eq!(report(Kind::Pods, &None, "a", 330), None);
        // The next line counts only the repeats since the last one.
        assert_eq!(report(Kind::Pods, &None, "a", 600), Some(1));
        // A changed text is logged at once and starts a new count.
        assert_eq!(report(Kind::Pods, &None, "b", 631), Some(0));
        assert_eq!(report(Kind::Pods, &None, "b", 640), None);
        assert_eq!(report(Kind::Pods, &None, "a", 641), Some(0));
        // A repeat that comes after a quiet period has nothing folded.
        assert_eq!(report(Kind::Pods, &None, "a", 1300), Some(0));
    }

    #[test]
    fn the_repeats_folded_of_a_replaced_watch_error_are_reported() {
        let mut errors = WatchErrors::default();
        let start = Instant::now();
        let mut report = |text, seconds| {
            errors.report(
                Kind::Events,
                &None,
                text,
                start + Duration::from_secs(seconds),
            )
        };
        let reported = |superseded: Option<(&str, u64)>, line| Reported {
            superseded: superseded.map(|(text, folded)| (text.to_owned(), folded)),
            line,
        };
        assert_eq!(report("a", 0), reported(None, Some(0)));
        assert_eq!(report("a", 30), reported(None, None));
        assert_eq!(report("a", 60), reported(None, None));
        // A new text reports the two repeats of "a" that no line carried.
        assert_eq!(report("b", 90), reported(Some(("a", 2)), Some(0)));
        // A text that replaces one with nothing folded reports nothing before it.
        assert_eq!(report("c", 120), reported(None, Some(0)));
        // A line that carried the folded repeats leaves none to report when the text changes.
        assert_eq!(report("c", 150), reported(None, None));
        assert_eq!(report("c", 420), reported(None, Some(1)));
        assert_eq!(report("d", 450), reported(None, Some(0)));
    }

    #[test]
    fn an_ended_watch_is_a_failure_that_names_it() {
        let failure = |kind, watch: &WatchKey| match ended(kind, watch) {
            RunError::Failure(message) => message,
            RunError::Output(error) => panic!("not an output error: {error}"),
        };
        assert_eq!(
            failure(Kind::Pods, &ns("shop")),
            "the pod watch of namespace shop ended"
        );
        assert_eq!(
            failure(Kind::Events, &ns("shop")),
            "the event watch of namespace shop ended"
        );
        assert_eq!(failure(Kind::Pods, &CLUSTER), "the pod watch ended");
        assert_eq!(failure(Kind::Events, &CLUSTER), "the event watch ended");
    }

    #[test]
    fn started_names_the_watched_namespaces_sorted_or_null() {
        assert_eq!(watched(&[]), serde_json::Value::Null);
        let given = ["web".to_owned(), "api".to_owned(), "shop".to_owned()];
        assert_eq!(watched(&given), json!(["api", "shop", "web"]));
        assert_eq!(given, ["web", "api", "shop"]);
    }

    #[test]
    fn started_names_the_notification_format_and_host_only() {
        use crate::notification::ChatId;
        use crate::notify::{self, Format};

        assert_eq!(notifications(None), serde_json::Value::Null);
        // A visibly fake token, built to look like a Telegram bot token.
        let token = format!("123456789:{}", "FAKE-token-for-tests-only-000000000");
        let text = format!("https://api.example.com:8443/bot{token}/sendMessage?x=1");
        let format = Format::Telegram(ChatId::Id(-1001234567890));
        let url = notify::check_url(&text, &format, false).expect("a valid URL");
        let notifier = Notifier::new(url, format, None, false).expect("a client");
        let field = notifications(Some(&notifier));
        assert_eq!(
            field,
            json!({"format": "telegram", "host": "api.example.com"})
        );
        assert!(!field.to_string().contains(&token));

        let url = notify::check_url("https://hooks.example.com/a/b", &Format::Json, false)
            .expect("a valid URL");
        let bearer = Some("FAKE-bearer-for-tests-only".to_owned());
        let notifier = Notifier::new(url, Format::Json, bearer, false).expect("a client");
        let field = notifications(Some(&notifier));
        assert_eq!(
            field,
            json!({"format": "json", "host": "hooks.example.com"})
        );
        assert!(!field.to_string().contains("FAKE-bearer"));
    }

    // Acceptance tests for the history sweep (docs/adr/0014-explanation-history.md), written
    // before the code. They use this API, which run.rs does not have yet:
    //
    // - `fn sweep_due(last: Option<Instant>, now: Instant) -> bool`: true with no sweep yet, and
    //   once `history::SWEEP_INTERVAL` has passed since the last one began;
    // - `enum Slot { Sweep, Explain }` (`Clone`, `Copy`, `Debug`, `PartialEq`, `Eq`);
    // - `fn next_in_slot(busy: bool, history: bool, last_sweep: Option<Instant>, now: Instant,
    //   queued: bool) -> Option<Slot>`: what takes the explanation slot. Nothing while it is
    //   busy; with the history on, a due sweep before the queue; otherwise the next job, if any.

    #[test]
    fn a_sweep_is_due_at_start_and_once_the_interval_has_passed() {
        let start = Instant::now();
        let interval = crate::history::SWEEP_INTERVAL;
        assert!(sweep_due(None, start));
        assert!(!sweep_due(Some(start), start));
        assert!(!sweep_due(
            Some(start),
            start + interval - Duration::from_secs(1)
        ));
        assert!(sweep_due(Some(start), start + interval));
        assert!(sweep_due(Some(start), start + interval * 3));
    }

    #[test]
    fn a_due_sweep_takes_the_slot_before_a_waiting_job() {
        let start = Instant::now();
        let later = start + Duration::from_secs(60);
        // Due (never swept, or an hour ago): the sweep goes first, queue or not.
        assert_eq!(
            next_in_slot(false, true, None, start, true),
            Some(Slot::Sweep)
        );
        assert_eq!(
            next_in_slot(false, true, None, start, false),
            Some(Slot::Sweep)
        );
        let hour_ago = start;
        let now = start + crate::history::SWEEP_INTERVAL;
        assert_eq!(
            next_in_slot(false, true, Some(hour_ago), now, true),
            Some(Slot::Sweep)
        );
        // Not due: the queue, or nothing.
        assert_eq!(
            next_in_slot(false, true, Some(start), later, true),
            Some(Slot::Explain)
        );
        assert_eq!(next_in_slot(false, true, Some(start), later, false), None);
    }

    #[test]
    fn nothing_starts_while_the_slot_is_busy() {
        let start = Instant::now();
        for history in [true, false] {
            for last in [None, Some(start)] {
                for queued in [true, false] {
                    let now = start + crate::history::SWEEP_INTERVAL * 2;
                    assert_eq!(
                        next_in_slot(true, history, last, now, queued),
                        None,
                        "history {history}, last {last:?}, queued {queued}"
                    );
                }
            }
        }
    }

    #[test]
    fn there_is_no_sweep_without_the_history() {
        let start = Instant::now();
        assert_eq!(
            next_in_slot(false, false, None, start, true),
            Some(Slot::Explain)
        );
        assert_eq!(next_in_slot(false, false, None, start, false), None);
        let now = start + crate::history::SWEEP_INTERVAL * 5;
        assert_eq!(
            next_in_slot(false, false, Some(start), now, true),
            Some(Slot::Explain)
        );
        assert_eq!(next_in_slot(false, false, Some(start), now, false), None);
    }

    #[test]
    fn a_queue_that_never_empties_cannot_starve_the_sweep() {
        // Three hours of a slot that is never idle: each explanation holds it for 45 seconds and
        // the queue always has another; a sweep holds it for SWEEP_TIME. The loop records when a
        // sweep starts, as run does.
        let interval = crate::history::SWEEP_INTERVAL;
        let explanation = Duration::from_secs(45);
        let start = Instant::now();
        let mut elapsed = Duration::ZERO;
        let mut last_sweep: Option<Instant> = None;
        let mut sweeps: Vec<Duration> = Vec::new();
        let mut explained = 0;
        while elapsed < interval * 3 + Duration::from_secs(120) {
            let now = start + elapsed;
            match next_in_slot(false, true, last_sweep, now, true) {
                Some(Slot::Sweep) => {
                    sweeps.push(elapsed);
                    last_sweep = Some(now);
                    elapsed += crate::history::SWEEP_TIME;
                }
                Some(Slot::Explain) => {
                    explained += 1;
                    elapsed += explanation;
                }
                None => panic!("the slot stayed idle with a job waiting at {elapsed:?}"),
            }
        }
        assert_eq!(sweeps.first(), Some(&Duration::ZERO), "{sweeps:?}");
        assert!(sweeps.len() >= 4, "{sweeps:?}");
        for pair in sweeps.windows(2) {
            let gap = pair[1] - pair[0];
            assert!(
                gap >= interval && gap < interval + explanation,
                "{sweeps:?}"
            );
        }
        assert!(
            explained > 200,
            "the sweep took the slot from the queue: {explained}"
        );
    }

    #[test]
    fn watch_error_lines_name_the_namespace_or_null() {
        let field = |watch: &WatchKey| json!({"namespace": watch})["namespace"].clone();
        assert_eq!(field(&ns("shop")), json!("shop"));
        assert_eq!(field(&CLUSTER), serde_json::Value::Null);
    }

    // Acceptance tests for `D011`, `D012` and `D013`, written before the code: what `State` keeps
    // of an event about a workload controller, a claim or an autoscaler, and what it gathers for
    // the explanation. Only the two hops kausa may already follow are looked up (a ReplicaSet's
    // Deployment, a Job's CronJob); every other object is its own top-level owner, so the rules
    // need no new permission.

    /// Answers the two lookups kausa may make; any other lookup is an error.
    struct Parents;

    impl OwnerLookup for Parents {
        async fn controller_of(
            &self,
            hop: Hop,
            namespace: &str,
            name: &str,
        ) -> Result<Option<OwnerRef>, String> {
            let parent = |api_version: &str, kind: &str, name: &str| OwnerRef {
                api_version: api_version.into(),
                kind: kind.into(),
                name: name.into(),
                uid: format!("uid-{name}"),
            };
            match (hop, namespace, name) {
                (Hop::ReplicaSet, "shop", "checkout-7fffb9bf5c") => {
                    Ok(Some(parent("apps/v1", "Deployment", "checkout")))
                }
                (Hop::Job, "shop", "report-29000000") => {
                    Ok(Some(parent("batch/v1", "CronJob", "report")))
                }
                _ => Err(format!("unexpected owner lookup of {namespace}/{name}")),
            }
        }
    }

    /// A Warning Event about the object `(api_version, kind, name)` in `shop`, repeated for the
    /// last five minutes.
    fn event_about((api_version, kind, name): (&str, &str, &str), reason: &str) -> Event {
        let mut event: Event = serde_json::from_value(json!({
            "apiVersion": "events.k8s.io/v1",
            "kind": "Event",
            "metadata": {"name": format!("{name}.1"), "namespace": "shop",
                         "uid": format!("event-{name}")},
            "reason": reason,
            "note": "an invented note",
            "type": "Warning",
            "action": "Create",
            "reportingController": "example-controller",
            "reportingInstance": "example-controller-1",
            "regarding": {"apiVersion": api_version, "kind": kind, "namespace": "shop",
                          "name": name, "uid": format!("uid-{name}")}
        }))
        .expect("the fixture is a valid Event");
        let now = Timestamp::now();
        let first = now
            .checked_sub(SignedDuration::from_mins(5))
            .expect("a valid time");
        event.event_time = Some(MicroTime(first));
        event.series = Some(k8s_openapi::api::events::v1::EventSeries {
            count: 12,
            last_observed_time: MicroTime(now),
        });
        event
    }

    #[test]
    fn events_about_controllers_claims_and_autoscalers_are_incidents_about_their_owner() {
        let cases = [
            (
                ("apps/v1", "ReplicaSet", "checkout-7fffb9bf5c"),
                "FailedCreate",
                "D011",
                ("Deployment", "checkout"),
            ),
            (
                ("batch/v1", "Job", "report-29000000"),
                "FailedCreate",
                "D011",
                ("CronJob", "report"),
            ),
            (
                ("apps/v1", "StatefulSet", "db"),
                "FailedCreate",
                "D011",
                ("StatefulSet", "db"),
            ),
            (
                ("apps/v1", "DaemonSet", "node-agent"),
                "FailedCreate",
                "D011",
                ("DaemonSet", "node-agent"),
            ),
            (
                ("v1", "PersistentVolumeClaim", "orders-data"),
                "ProvisioningFailed",
                "D012",
                ("PersistentVolumeClaim", "orders-data"),
            ),
            (
                ("autoscaling/v2", "HorizontalPodAutoscaler", "checkout"),
                "FailedGetScale",
                "D013",
                ("HorizontalPodAutoscaler", "checkout"),
            ),
        ];
        for (about, reason, id, (kind, name)) in cases {
            let mut state = State::default();
            let event = event_about(about, reason);
            block_on(state.on_event(&CLUSTER, watcher::Event::Apply(event), &Parents))
                .expect("the log is written");
            let mut tracker = Tracker::new(SignedDuration::from_secs(60));
            let (incidents, _) = state.tick(&mut tracker, Timestamp::now());
            assert_eq!(incidents.len(), 1, "{about:?}");
            let incident = incidents.into_iter().next().expect("an incident");
            assert_eq!(incident.key.detection.id(), id, "{about:?}");
            assert_eq!(
                (incident.owner.kind.as_str(), incident.owner.name.as_str()),
                (kind, name),
                "{about:?}"
            );
            assert_eq!(incident.owner.uid, format!("uid-{name}"), "{about:?}");
            // The explanation gathers the event, no Pod, and reads no log.
            let work = state.job(incident);
            let events: Vec<_> = work.gathered.events.iter().map(|e| &e.uid).collect();
            assert_eq!(events, [&format!("event-{}", about.2)], "{about:?}");
            assert!(work.gathered.pods.is_empty(), "{about:?}");
            assert!(work.log.is_none(), "{about:?}");
        }
    }

    /// Records every owner lookup, and answers it as `Parents` does.
    #[derive(Default)]
    struct Lookups(std::cell::RefCell<Vec<(Hop, String)>>);

    impl OwnerLookup for Lookups {
        async fn controller_of(
            &self,
            hop: Hop,
            namespace: &str,
            name: &str,
        ) -> Result<Option<OwnerRef>, String> {
            self.0.borrow_mut().push((hop, name.to_owned()));
            Parents.controller_of(hop, namespace, name).await
        }
    }

    #[test]
    fn only_replicasets_and_jobs_are_looked_up_and_a_failed_lookup_keeps_the_controller() {
        // `D011` to `D013` need no new permission: kausa may `get` ReplicaSets and Jobs only, so
        // an event about a StatefulSet, a DaemonSet, a claim or an autoscaler, or a Deployment's
        // own event, makes no lookup at all.
        let lookups = Lookups::default();
        let mut state = State::default();
        for (about, reason) in [
            (("apps/v1", "StatefulSet", "db"), "FailedCreate"),
            (("apps/v1", "DaemonSet", "node-agent"), "FailedCreate"),
            (
                ("v1", "PersistentVolumeClaim", "orders-data"),
                "ProvisioningFailed",
            ),
            (
                ("autoscaling/v2", "HorizontalPodAutoscaler", "checkout"),
                "FailedGetScale",
            ),
            (("apps/v1", "Deployment", "storefront"), "FailedCreate"),
            (
                ("apps/v1", "ReplicaSet", "checkout-7fffb9bf5c"),
                "FailedDelete",
            ),
        ] {
            block_on(state.on_event(
                &CLUSTER,
                watcher::Event::Apply(event_about(about, reason)),
                &lookups,
            ))
            .expect("the log is written");
        }
        assert!(lookups.0.borrow().is_empty(), "{:?}", lookups.0.borrow());
        // The two events no detection matches are not kept.
        assert_eq!(state.events.len(), 4);
        // An event about a ReplicaSet is looked up; when the lookup fails, its incident names the
        // ReplicaSet itself until a lookup works (docs/reference/command-line.md).
        let orphan = ("apps/v1", "ReplicaSet", "orphan-5d4c3b2a1");
        let mut state = State::default();
        block_on(state.on_event(
            &CLUSTER,
            watcher::Event::Apply(event_about(orphan, "FailedCreate")),
            &lookups,
        ))
        .expect("the log is written");
        assert_eq!(
            *lookups.0.borrow(),
            [(Hop::ReplicaSet, "orphan-5d4c3b2a1".to_owned())]
        );
        let mut tracker = Tracker::new(SignedDuration::from_secs(60));
        let (incidents, _) = state.tick(&mut tracker, Timestamp::now());
        assert_eq!(incidents.len(), 1, "{incidents:?}");
        let incident = &incidents[0];
        assert_eq!(incident.key.detection.id(), "D011");
        assert_eq!(
            (incident.owner.kind.as_str(), incident.owner.name.as_str()),
            ("ReplicaSet", "orphan-5d4c3b2a1")
        );
        assert_eq!(incident.owner.uid, "uid-orphan-5d4c3b2a1");
    }

    /// A `KubeLookup` whose client points at a local listener that counts the connections it gets:
    /// a request would show as one.
    struct Spy {
        accepted: std::sync::Arc<std::sync::atomic::AtomicUsize>,
        lookup: KubeLookup,
        runtime: tokio::runtime::Runtime,
    }

    impl Spy {
        fn new() -> Spy {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("a listener");
            let addr = listener.local_addr().expect("an address");
            let accepted = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let count = accepted.clone();
            // Accept each connection and close it at once, so a request fails fast.
            std::thread::spawn(move || {
                // Count before the stream is closed: the client sees the connection fail only
                // after that, so a lookup that sent a request cannot return before it is counted.
                while let Ok((stream, _)) = listener.accept() {
                    count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    drop(stream);
                }
            });
            let url = format!("http://{}", addr);
            let config = kube::Config::new(url.parse().expect("a URL"));
            // The client spawns its worker on the runtime it is built in.
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("a runtime");
            let client = {
                let _guard = runtime.enter();
                Client::try_from(config).expect("a client")
            };
            Spy {
                accepted,
                lookup: KubeLookup {
                    client,
                    cache: RefCell::new(HashMap::new()),
                    keep_revision: true,
                },
                runtime,
            }
        }

        fn run<F: Future>(&self, future: F) -> F::Output {
            self.runtime.block_on(future)
        }

        /// The connections counted so far (each is counted, then closed, so a `get` that returned
        /// had its connection counted). No wait: for a lookup that did send a request.
        fn connections(&self) -> usize {
            self.accepted.load(std::sync::atomic::Ordering::SeqCst)
        }

        /// The connections counted after a short wait, for a test that asserts none arrived. A
        /// refused lookup returns without awaiting anything, so the wait only gives a stray
        /// connection a moment to show: it can show a request that was sent, not prove that
        /// none ever will be (the cache's count and the refusal's constant error are the proof).
        fn connections_after_a_wait(&self) -> usize {
            std::thread::sleep(Duration::from_millis(100));
            self.connections()
        }
    }

    #[test]
    fn the_owner_lookup_failed_line_cuts_the_namespace_and_the_name_it_prints() {
        let object = OwnerRef {
            api_version: "apps/v1".into(),
            kind: "ReplicaSet".into(),
            name: "n".repeat(300),
            uid: "uid".into(),
        };
        let fields = owner_lookup_failed_fields(&"s".repeat(300), &object, REFUSED);
        assert_eq!(fields["namespace"], "s".repeat(253));
        assert_eq!(fields["replicaset"], "n".repeat(253));
        assert_eq!(fields["error"], REFUSED);
        // A valid one is printed as it is.
        let object = OwnerRef {
            name: "web".into(),
            ..object
        };
        let fields = owner_lookup_failed_fields("shop", &object, "boom");
        assert_eq!(
            (&fields["namespace"], &fields["replicaset"]),
            (&json!("shop"), &json!("web"))
        );
    }

    #[test]
    fn the_owner_lookup_sends_no_request_and_keeps_nothing_for_a_name_that_is_not_a_subdomain() {
        let spy = Spy::new();
        let too_long = "a".repeat(254);
        for name in ["a/b", "../x", "a?x=1", "Web", "", "a\nb", too_long.as_str()] {
            for hop in [Hop::ReplicaSet, Hop::Job] {
                let answer = spy.run(spy.lookup.controller_of(hop, "shop", name));
                assert_eq!(answer, Err(REFUSED.to_owned()), "{name:?}");
            }
        }
        // A good name in a bad namespace is refused too.
        let long_namespace = "a".repeat(64);
        for namespace in [
            "a/b",
            "..",
            ".",
            "",
            "Shop",
            "a\nb",
            long_namespace.as_str(),
        ] {
            let answer = spy.run(spy.lookup.controller_of(Hop::Job, namespace, "web"));
            assert_eq!(answer, Err(REFUSED.to_owned()), "{namespace:?}");
        }
        assert_eq!(spy.lookup.cached(), 0);
        assert_eq!(spy.connections_after_a_wait(), 0);
        // The shortest and the longest valid names are sent, and kept (the failure too).
        let longest = "a".repeat(253);
        for name in ["a", longest.as_str()] {
            let answer = spy.run(spy.lookup.controller_of(Hop::ReplicaSet, "shop", name));
            assert!(answer.is_err_and(|e| e != REFUSED), "{name:?}");
        }
        // The longest namespace too.
        let answer = spy.run(spy.lookup.controller_of(Hop::Job, &"a".repeat(63), "web"));
        assert!(answer.is_err_and(|e| e != REFUSED));
        assert_eq!(spy.lookup.cached(), 3);
        assert_eq!(spy.connections(), 3);
    }

    /// A `KubeLookup` whose client points at a local API server that answers each connection, in
    /// order, with one of `answers` (a status and a body) and counts the requests it reads.
    struct Served {
        requests: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
        lookup: KubeLookup,
        runtime: tokio::runtime::Runtime,
    }

    impl Served {
        /// With `incidents`, the lookup of a process whose options have them on, built as `run`
        /// builds it.
        fn new(on: bool, answers: Vec<(&'static str, serde_json::Value)>) -> Served {
            use std::io::{Read, Write};
            let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("a listener");
            let addr = listener.local_addr().expect("an address");
            let requests = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
            let seen = requests.clone();
            std::thread::spawn(move || {
                for (status, body) in answers {
                    let Ok((mut stream, _)) = listener.accept() else {
                        return;
                    };
                    let mut request = Vec::new();
                    let mut buffer = [0; 4096];
                    while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                        match stream.read(&mut buffer) {
                            Ok(0) | Err(_) => break,
                            Ok(n) => request.extend_from_slice(&buffer[..n]),
                        }
                    }
                    let text = String::from_utf8_lossy(&request).into_owned();
                    let line = text.lines().next().unwrap_or_default().to_owned();
                    seen.lock().expect("the requests").push(line);
                    let body = body.to_string();
                    let answer = format!(
                        "HTTP/1.1 {status}\r\ncontent-type: application/json\r\n\
                         content-length: {}\r\nconnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(answer.as_bytes());
                }
            });
            let config = kube::Config::new(format!("http://{addr}").parse().expect("a URL"));
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("a runtime");
            let client = {
                let _guard = runtime.enter();
                Client::try_from(config).expect("a client")
            };
            let options = Options {
                incidents: on.then_some(INCIDENTS),
                ..options(false, 10)
            };
            Served {
                requests,
                lookup: KubeCluster::new(client, &options).lookup(),
                runtime,
            }
        }

        fn run<F: Future>(&self, future: F) -> F::Output {
            self.runtime.block_on(future)
        }

        /// The request lines read so far; a lookup that returned had its request read.
        fn requests(&self) -> Vec<String> {
            self.requests.lock().expect("the requests").clone()
        }

        /// Moves every cache entry `by` into the past.
        fn age(&self, by: Duration) {
            for (_, at, _) in self.lookup.cache.borrow_mut().values_mut() {
                *at = at.checked_sub(by).expect("an earlier instant");
            }
        }

        /// The read kept in the entry of the ReplicaSet `name` of `shop`.
        fn kept(&self, name: &str) -> Option<ReplicaSetRead> {
            let key = (Hop::ReplicaSet, "shop".to_owned(), name.to_owned());
            let cache = self.lookup.cache.borrow();
            cache
                .get(&key)
                .and_then(|(_, _, read)| read.as_deref().copied())
        }
    }

    const RS_UID: &str = "3f2a1b4c-5d6e-4f70-8a9b-0c1d2e3f4a5b";

    /// The metadata of the ReplicaSet `web-7d4b9c6f5d`, owned by the Deployment `web`, with
    /// `uid` and, when given, `revision` as its annotation.
    fn replica_set_metadata(uid: Option<&str>, revision: Option<&str>) -> serde_json::Value {
        let mut metadata = json!({
            "name": "web-7d4b9c6f5d",
            "namespace": "shop",
            "ownerReferences": [{
                "apiVersion": "apps/v1", "kind": "Deployment", "name": "web",
                "uid": "uid-web", "controller": true
            }],
        });
        if let Some(uid) = uid {
            metadata["uid"] = json!(uid);
        }
        if let Some(revision) = revision {
            metadata["annotations"] = json!({ REVISION_ANNOTATION: revision, "other": "x" });
        }
        json!({
            "apiVersion": "meta.k8s.io/v1",
            "kind": "PartialObjectMetadata",
            "metadata": metadata,
        })
    }

    fn rs_uid() -> Uid {
        Uid::parse(RS_UID).expect("a UID")
    }

    /// One fact through the reporter and the lookup `run` builds from `options`, against a fake
    /// API server that echoes each Event, answers a ReplicaSet's `get` with its revision and
    /// creates the Incident: the requests, as method and path.
    fn report_through_run(options: &Options) -> Vec<(String, String)> {
        use crate::incident_resource::tests::{UID_RS, sample_fact};
        use crate::incidents::tests::{Answer, api_server, client, created, reply, runtime, sent};
        let (url, requests) = api_server(|request| match request.method.as_str() {
            "POST" if request.path.contains("/events") => Answer::Reply(201, request.body.clone()),
            "GET" => reply(200, replica_set_metadata(Some(UID_RS), Some("7"))),
            _ => created(),
        });
        let rt = runtime();
        let metrics = Metrics::default();
        let term = Term::unbounded();
        rt.block_on(async {
            let client = client(&url);
            let incidents = incidents_of(&client, options, &metrics);
            if let Some(incidents) = &incidents {
                incidents.table_mut().start_sweep_ended();
            }
            let reporter = reporter(&client, options, None, incidents.as_ref(), &metrics, &term)
                .expect("a reporter");
            let lookup = KubeCluster::new(client, options).lookup();
            reporter
                .report(sample_fact(), &lookup)
                .await
                .expect("a log");
        });
        sent(&requests)
            .into_iter()
            .map(|request| (request.method, request.path))
            .collect()
    }

    #[test]
    fn a_fact_is_written_as_its_event_then_its_replica_set_is_read_then_its_incident_created() {
        let on = Options {
            detected: Some(ME.into()),
            incidents: Some(INCIDENTS),
            ..options(false, 10)
        };
        let requests = report_through_run(&on);
        let methods: Vec<&str> = requests.iter().map(|(m, _)| m.as_str()).collect();
        assert_eq!(methods, ["POST", "GET", "POST"], "{requests:?}");
        assert!(
            requests[0]
                .1
                .starts_with("/apis/events.k8s.io/v1/namespaces/shop/events")
        );
        assert_eq!(
            requests[1].1,
            "/apis/apps/v1/namespaces/shop/replicasets/web-7d4b9c6f5d"
        );
        assert_eq!(requests[2].1, crate::incidents::tests::PATH);
        // Off, the same fact sends only its Event: no read and no create.
        let off = Options {
            detected: Some(ME.into()),
            ..options(false, 10)
        };
        let requests = report_through_run(&off);
        assert_eq!(requests.len(), 1, "{requests:?}");
        assert!(
            requests[0]
                .1
                .starts_with("/apis/events.k8s.io/v1/namespaces/shop/events")
        );
    }

    #[test]
    fn with_no_events_and_no_webhook_an_incident_is_still_created() {
        // `--incidents --no-events` and no webhook: the Incidents alone make the fact path.
        let only_incidents = Options {
            detected: None,
            notify: None,
            incidents: Some(INCIDENTS),
            ..options(false, 10)
        };
        let requests = report_through_run(&only_incidents);
        assert_eq!(
            requests,
            [
                (
                    "GET".to_owned(),
                    "/apis/apps/v1/namespaces/shop/replicasets/web-7d4b9c6f5d".to_owned()
                ),
                ("POST".to_owned(), crate::incidents::tests::PATH.to_owned()),
            ]
        );
        // With none of the three, there is no fact path at all.
        let none = Options {
            detected: None,
            notify: None,
            ..options(false, 10)
        };
        let metrics = Metrics::default();
        let term = Term::unbounded();
        let rt = crate::incidents::tests::runtime();
        let _guard = rt.enter();
        let client = crate::incidents::tests::client("http://127.0.0.1:9");
        assert!(incidents_of(&client, &none, &metrics).is_none());
        assert!(reporter(&client, &none, None, None, &metrics, &term).is_none());
    }

    #[test]
    fn a_term_that_ends_during_the_replica_set_read_sends_no_create() {
        use crate::incident_resource::tests::{UID_RS, sample_fact};
        use crate::incidents::tests::{api_server, client, created, reply, runtime, sent};
        let (held, hold) = crate::leader::hold::new();
        let held = std::sync::Mutex::new(Some(held));
        let (url, requests) = api_server(move |request| match request.method.as_str() {
            "GET" => {
                if let Some(held) = held.lock().expect("the hold").take() {
                    held.wait();
                }
                reply(200, replica_set_metadata(Some(UID_RS), Some("7")))
            }
            _ => created(),
        });
        let on = Options {
            detected: Some(ME.into()),
            incidents: Some(INCIDENTS),
            ..options(false, 10)
        };
        let (metrics, term) = (Metrics::default(), Term::unbounded());
        let write_errors = runtime().block_on(async {
            let client = client(&url);
            let incidents = incidents_of(&client, &on, &metrics).expect("the incidents");
            incidents.table_mut().start_sweep_ended();
            let lookup = KubeCluster::new(client, &on).lookup();
            let fact = sample_fact();
            let (created, ()) =
                futures::join!(incidents.create(&fact, &lookup, &term), hold.end(&term));
            created.expect("a log");
            assert_eq!(incidents.table().len(), 0);
            incidents.write_errors()
        });
        let requests = sent(&requests);
        let methods: Vec<&str> = requests.iter().map(|r| r.method.as_str()).collect();
        assert_eq!(methods, ["GET"], "{requests:?}");
        assert_eq!(write_errors, 1);
    }

    /// One term of `lead` with the fact path of `options` and an outbox, over a crashing Pod,
    /// against a fake API server that echoes each Event and never answers a list of Incidents,
    /// until the Pod's `Detected` Event was written and its `detected` message queued: the
    /// requests, as method and path, how long that took, and the `starting` refusals.
    fn lead_with_a_hung_sweep(options: &Options) -> (Vec<(String, String)>, Duration, u64) {
        use crate::incidents::tests::{Answer, api_server, client, sent};
        let (url, requests) = api_server(|request| match request.method.as_str() {
            "POST" if request.path.contains("/events") => Answer::Reply(201, request.body.clone()),
            _ => Answer::Hang,
        });
        let cluster = ScriptedCluster::new(list(&CLUSTER, vec![crashing("api-1")]), vec![], vec![]);
        let (metrics, term) = (Metrics::default(), Term::unbounded());
        // A webhook that is never reached: the message is only queued.
        let notifier = crate::notify::Notifier::new(
            "http://192.0.2.1/hook".parse().expect("a URL"),
            crate::notify::Format::Json,
            None,
            true,
        )
        .expect("a notifier");
        let outbox = Outbox::new(&notifier, Duration::ZERO, 30, &metrics, &term);
        let events = || {
            sent(&requests)
                .iter()
                .filter(|r| r.path.contains("/events"))
                .count()
        };
        let (took, refused) = runtime().block_on(async {
            let client = client(&url);
            let incidents = incidents_of(&client, options, &metrics);
            let reporter = reporter(
                &client,
                options,
                Some(&outbox),
                incidents.as_ref(),
                &metrics,
                &term,
            )
            .expect("a reporter");
            let start = Instant::now();
            let leading = lead(
                options,
                &cluster,
                None,
                Some(&reporter),
                None,
                &metrics,
                TEST_TICK,
            );
            tokio::select! {
                result = leading => {
                    let Err(error) = result;
                    match error {
                        RunError::Failure(error) => panic!("the term ended: {error}"),
                        RunError::Output(error) => panic!("the log failed: {error}"),
                    }
                }
                done = until(WAIT, || events() == 1 && outbox.queue().len() == 1) => {
                    assert!(done, "no Event or no message within {WAIT:?}");
                }
            }
            let refused = incidents.map_or(0, |i| i.refused(Refusal::Starting));
            (start.elapsed(), refused)
        });
        let requests = sent(&requests)
            .into_iter()
            .map(|request| (request.method, request.path))
            .collect();
        (requests, took, refused)
    }

    #[test]
    fn a_hung_incident_sweep_delays_neither_an_event_nor_a_detected_message() {
        let on = Options {
            detected: Some(ME.into()),
            incidents: Some(INCIDENTS),
            ..watching(&[], false)
        };
        let (requests, took, refused) = lead_with_a_hung_sweep(&on);
        // The sweep began with the term and its list is still unanswered; the Event and the
        // message came well before the list's own bound, which is the write's.
        assert!(took < crate::leader::pure::WRITE_BOUND / 2, "{took:?}");
        let lists: Vec<&(String, String)> = requests
            .iter()
            .filter(|(m, p)| m == "GET" && p.starts_with("/apis/kausa.fedeam.com/"))
            .collect();
        assert_eq!(lists.len(), 1, "{requests:?}");
        assert!(
            lists[0]
                .1
                .starts_with("/apis/kausa.fedeam.com/v1alpha1/incidents?")
        );
        // The create arrived before the sweep ended: refused, and nothing sent for it.
        assert_eq!(refused, 1);
        assert_eq!(
            requests.iter().filter(|(m, _)| m == "POST").count(),
            1,
            "only the Event: {requests:?}"
        );
        // Off, no list of Incidents is ever sent: the same term sends only the Event.
        let off = Options {
            detected: Some(ME.into()),
            ..watching(&[], false)
        };
        let (requests, _, refused) = lead_with_a_hung_sweep(&off);
        assert_eq!(refused, 0);
        assert_eq!(requests.len(), 1, "{requests:?}");
        assert!(
            requests[0]
                .1
                .starts_with("/apis/events.k8s.io/v1/namespaces/shop/events")
        );
    }

    #[test]
    fn an_incident_sweep_that_completes_is_not_run_again_within_its_interval() {
        use crate::incidents::tests::{Answer, api_server, client, created, failure, reply, sent};
        // Each list of Incidents is answered at once, with none: the sweep completes in a tick.
        let (url, requests) = api_server(|request| match request.method.as_str() {
            "POST" if request.path.contains("/events") => Answer::Reply(201, request.body.clone()),
            "POST" => created(),
            "GET" if request.path.starts_with("/apis/kausa.fedeam.com/") => reply(
                200,
                json!({
                    "apiVersion": "kausa.fedeam.com/v1alpha1",
                    "kind": "IncidentList",
                    "metadata": {"resourceVersion": "1"},
                    "items": [],
                }),
            ),
            _ => failure(404),
        });
        let on = Options {
            detected: Some(ME.into()),
            incidents: Some(INCIDENTS),
            ..watching(&[], false)
        };
        let cluster = ScriptedCluster::new(list(&CLUSTER, vec![crashing("api-1")]), vec![], vec![]);
        let (metrics, term) = (Metrics::default(), Term::unbounded());
        let lists = || {
            sent(&requests)
                .iter()
                .filter(|r| r.method == "GET" && r.path.starts_with("/apis/kausa.fedeam.com/"))
                .count()
        };
        runtime().block_on(async {
            let client = client(&url);
            let incidents = incidents_of(&client, &on, &metrics);
            let reporter = reporter(&client, &on, None, incidents.as_ref(), &metrics, &term)
                .expect("a reporter");
            let leading = lead(
                &on,
                &cluster,
                None,
                Some(&reporter),
                None,
                &metrics,
                TEST_TICK,
            );
            // Twenty ticks, far less than the interval: the slot is free on each of them.
            tokio::select! {
                result = leading => {
                    let Err(error) = result;
                    match error {
                        RunError::Failure(error) => panic!("the term ended: {error}"),
                        RunError::Output(error) => panic!("the log failed: {error}"),
                    }
                }
                () = tokio::time::sleep(TEST_TICK * 20) => {}
            }
            let incidents = incidents.expect("the incidents");
            assert!(incidents.table().sweep_ended(), "the sweep did not end");
        });
        assert_eq!(lists(), 1, "{:?}", sent(&requests));
    }

    #[test]
    fn the_replica_set_read_shares_the_owner_lookup_s_get_and_cache() {
        let ok = || ("200 OK", replica_set_metadata(Some(RS_UID), Some("7")));
        let served = Served::new(true, vec![ok(), ok()]);
        let lookup = &served.lookup;
        assert_eq!(
            served.run(lookup.replica_set("shop", "web-7d4b9c6f5d")),
            Ok((rs_uid(), 7))
        );
        assert_eq!(
            served.requests(),
            ["GET /apis/apps/v1/namespaces/shop/replicasets/web-7d4b9c6f5d HTTP/1.1"]
        );
        // A fresh entry answers both calls with no request.
        assert_eq!(
            served.run(lookup.replica_set("shop", "web-7d4b9c6f5d")),
            Ok((rs_uid(), 7))
        );
        let owner = served.run(lookup.controller_of(Hop::ReplicaSet, "shop", "web-7d4b9c6f5d"));
        assert_eq!(owner.expect("an answer").expect("an owner").name, "web");
        assert_eq!(served.requests().len(), 1);
        assert_eq!(lookup.cached(), 1);
        // Still fresh at 599 seconds.
        served.age(Duration::from_secs(599));
        assert_eq!(
            served.run(lookup.replica_set("shop", "web-7d4b9c6f5d")),
            Ok((rs_uid(), 7))
        );
        assert_eq!(served.requests().len(), 1);
        // An expired entry costs one `get`, and is replaced.
        served.age(Duration::from_secs(1));
        assert_eq!(
            served.run(lookup.replica_set("shop", "web-7d4b9c6f5d")),
            Ok((rs_uid(), 7))
        );
        assert_eq!(served.requests().len(), 2);
        assert_eq!(lookup.cached(), 1);
    }

    #[test]
    fn a_failed_replica_set_read_is_answered_from_the_cache_for_30_seconds() {
        let ok = ("200 OK", replica_set_metadata(Some(RS_UID), Some("3")));
        let error = ("500 Internal Server Error", json!({"kind": "Status"}));
        let served = Served::new(true, vec![error, ok]);
        let lookup = &served.lookup;
        assert_eq!(served.run(lookup.replica_set("shop", "web")), Err(()));
        assert_eq!(served.requests().len(), 1);
        served.age(Duration::from_secs(29));
        assert_eq!(served.run(lookup.replica_set("shop", "web")), Err(()));
        assert_eq!(served.requests().len(), 1);
        served.age(Duration::from_secs(1));
        assert_eq!(
            served.run(lookup.replica_set("shop", "web")),
            Ok((rs_uid(), 3))
        );
        assert_eq!(served.requests().len(), 2);
    }

    #[test]
    fn a_replica_set_read_fails_for_a_revision_or_a_uid_that_does_not_parse() {
        let too_high = (crate::record::MAX_REVISION + 1).to_string();
        let revisions = [
            None,
            Some("0"),
            Some(too_high.as_str()),
            Some("x"),
            Some("+7"),
            Some("-7"),
            Some(" 7"),
            Some("7 "),
            Some("07"),
            Some(""),
            Some("18446744073709551616"),
        ];
        let mut answers: Vec<_> = revisions
            .iter()
            .map(|r| ("200 OK", replica_set_metadata(Some(RS_UID), *r)))
            .collect();
        for uid in [
            None,
            Some("uid-web-7d4b9c6f5d"),
            Some(&RS_UID.to_uppercase()[..]),
        ] {
            answers.push(("200 OK", replica_set_metadata(uid, Some("7"))));
        }
        let count = answers.len();
        let served = Served::new(true, answers);
        for i in 0..count {
            let name = format!("web-{i}");
            assert_eq!(
                served.run(served.lookup.replica_set("shop", &name)),
                Err(()),
                "{i}"
            );
            // The owner lookup itself worked, and its entry keeps no read.
            assert!(
                served
                    .lookup
                    .cache
                    .borrow()
                    .values()
                    .all(|(a, _, _)| a.is_ok())
            );
            assert_eq!(served.kept(&name), None, "{i}");
        }
        assert_eq!(served.requests().len(), count);
        // The highest revision is kept.
        let highest = crate::record::MAX_REVISION.to_string();
        let served = Served::new(
            true,
            vec![("200 OK", replica_set_metadata(Some(RS_UID), Some(&highest)))],
        );
        assert_eq!(
            served.run(served.lookup.replica_set("shop", "web")),
            Ok((rs_uid(), crate::record::MAX_REVISION))
        );
    }

    #[test]
    fn with_incidents_off_the_owner_cache_reads_no_revision_and_sends_no_request_for_one() {
        let ok = || ("200 OK", replica_set_metadata(Some(RS_UID), Some("7")));
        let served = Served::new(false, vec![ok(), ok()]);
        let lookup = &served.lookup;
        // Off, the read answers failed with no request and no entry.
        assert_eq!(
            served.run(lookup.replica_set("shop", "web-7d4b9c6f5d")),
            Err(())
        );
        assert_eq!(lookup.cached(), 0);
        // The owner lookup's entry keeps no read.
        let owner = served.run(lookup.controller_of(Hop::ReplicaSet, "shop", "web-7d4b9c6f5d"));
        assert!(owner.is_ok_and(|o| o.is_some()));
        assert_eq!(served.kept("web-7d4b9c6f5d"), None);
        assert_eq!(
            served.run(lookup.replica_set("shop", "web-7d4b9c6f5d")),
            Err(())
        );
        assert_eq!(served.requests().len(), 1);
        // On, a Job's entry keeps none either.
        let job = json!({"apiVersion": "meta.k8s.io/v1", "kind": "PartialObjectMetadata",
            "metadata": replica_set_metadata(Some(RS_UID), Some("7"))["metadata"].clone()});
        let served = Served::new(true, vec![("200 OK", job)]);
        let owner = served.run(
            served
                .lookup
                .controller_of(Hop::Job, "shop", "web-7d4b9c6f5d"),
        );
        assert!(owner.is_ok());
        let cache = served.lookup.cache.borrow();
        assert!(cache.values().all(|(_, _, read)| read.is_none()));
        // The entry gains one pointer, 8 bytes, whether incidents are on or off; with them on, a
        // ReplicaSet entry whose read parsed points to 24 more (16 of UID and 8 of revision).
        let today = std::mem::size_of::<(Result<Option<OwnerRef>, String>, Instant)>();
        assert_eq!(std::mem::size_of::<CachedLookup>(), today + 8);
        assert_eq!(std::mem::size_of::<ReplicaSetRead>(), 24);
        // The table of Events: the flag of a failed lookup takes an entry from 368 to 376 bytes,
        // with incidents off too.
        let today = std::mem::size_of::<(EventRecord, Option<OwnerRef>)>();
        assert_eq!((today, std::mem::size_of::<EventEntry>()), (368, 376));
    }

    #[test]
    fn the_replica_set_read_refuses_a_name_or_namespace_before_any_request() {
        let spy = Spy::new();
        let too_long = "a".repeat(254);
        for name in ["a/b", "../x", "a?x=1", "Web", "", "a\nb", too_long.as_str()] {
            assert_eq!(
                spy.run(spy.lookup.replica_set("shop", name)),
                Err(()),
                "{name:?}"
            );
        }
        let long_namespace = "a".repeat(64);
        for namespace in ["a/b", "..", "", "Shop", "a\nb", long_namespace.as_str()] {
            let answer = spy.run(spy.lookup.replica_set(namespace, "web"));
            assert_eq!(answer, Err(()), "{namespace:?}");
        }
        assert_eq!(spy.lookup.cached(), 0);
        assert_eq!(spy.connections_after_a_wait(), 0);
        // A valid one is sent.
        assert_eq!(spy.run(spy.lookup.replica_set("shop", "web")), Err(()));
        assert_eq!((spy.lookup.cached(), spy.connections()), (1, 1));
    }

    #[test]
    fn a_pod_whose_owner_has_a_bad_name_is_grouped_under_the_owner_as_given() {
        let spy = Spy::new();
        let mut state = State::default();
        let mut first = pod("shop", "web-1");
        first.metadata.owner_references = Some(vec![
            serde_json::from_value(json!({
                "apiVersion": "apps/v1", "kind": "ReplicaSet", "name": "../secrets?x=1",
                "uid": "uid-rs", "controller": true
            }))
            .expect("an owner reference"),
        ]);
        spy.run(state.on_pod(&CLUSTER, watcher::Event::Apply(first), &spy.lookup))
            .expect("the log is written");
        let (_, owner, resolved) = state.pods.values().next().expect("the Pod is kept");
        assert_eq!(
            (owner.kind.as_str(), owner.name.as_str(), *resolved),
            ("ReplicaSet", "../secrets?x=1", false)
        );
        assert_eq!(
            (spy.lookup.cached(), spy.connections_after_a_wait()),
            (0, 0)
        );

        // A Pod's namespace is its own, set by the API server, and nothing in kausa ties it to
        // a shape; the lookup refuses a bad one all the same.
        let mut other = pod("a/b", "web-2");
        other.metadata.owner_references = Some(vec![
            serde_json::from_value(json!({
                "apiVersion": "apps/v1", "kind": "ReplicaSet", "name": "web-7d9c8b6f4d",
                "uid": "uid-rs2", "controller": true
            }))
            .expect("an owner reference"),
        ]);
        spy.run(state.on_pod(&CLUSTER, watcher::Event::Apply(other), &spy.lookup))
            .expect("the log is written");
        let (_, owner, resolved) = state
            .pods
            .get(&pod_uid("a/b", "web-2"))
            .expect("the Pod is kept");
        assert_eq!((owner.name.as_str(), *resolved), ("web-7d9c8b6f4d", false));
        assert_eq!(
            (spy.lookup.cached(), spy.connections_after_a_wait()),
            (0, 0)
        );
    }

    #[test]
    fn an_event_about_an_object_with_a_bad_name_is_about_the_object_as_given() {
        let spy = Spy::new();
        let mut state = State::default();
        let about = ("apps/v1", "ReplicaSet", "a/b");
        spy.run(state.on_event(
            &CLUSTER,
            watcher::Event::Apply(event_about(about, "FailedCreate")),
            &spy.lookup,
        ))
        .expect("the log is written");
        let (_, owner, _) = state.events.values().next().expect("the Event is kept");
        let owner = owner.as_ref().expect("an owner");
        assert_eq!(
            (owner.kind.as_str(), owner.name.as_str()),
            ("ReplicaSet", "a/b")
        );
        assert_eq!(
            (spy.lookup.cached(), spy.connections_after_a_wait()),
            (0, 0)
        );

        // A good name in a bad namespace. `record.rs` keeps an Event only when its own namespace
        // equals `regarding.namespace`, so both carry it.
        let mut event = event_about(("apps/v1", "ReplicaSet", "web-7d9c8b6f4d"), "FailedCreate");
        event.metadata.namespace = Some("a/b".into());
        event.regarding.as_mut().expect("regarding").namespace = Some("a/b".into());
        spy.run(state.on_event(&CLUSTER, watcher::Event::Apply(event), &spy.lookup))
            .expect("the log is written");
        let owners: Vec<_> = state
            .events
            .values()
            .filter(|(record, _, _)| record.regarding.namespace == "a/b")
            .collect();
        assert_eq!(owners.len(), 1);
        let owner = owners[0].1.as_ref().expect("an owner");
        assert_eq!(owner.name, "web-7d9c8b6f4d");
        assert_eq!(
            (spy.lookup.cached(), spy.connections_after_a_wait()),
            (0, 0)
        );
    }

    // Acceptance tests for `D014` (docs/adr/0018-stuck-rollouts.md), written before the code: the
    // Deployment watch, on unless `--no-rollouts`. `State` keeps a Deployment's record only while
    // `detect_rollout` matches it, by UID; relists and `403`s work per watch as for Pods and
    // events (docs/adr/0013-namespaced-install-mode.md), and readiness counts the third watch.

    fn deployment_uid(namespace: &str, name: &str) -> String {
        format!("deployment-{namespace}-{name}")
    }

    /// A Deployment past its progress deadline (`stalled`), or one whose rollout completed.
    // Invented values only: no real cluster output (AGENTS.md, Security rules).
    fn deployment(
        namespace: &str,
        name: &str,
        stalled: bool,
    ) -> k8s_openapi::api::apps::v1::Deployment {
        let (status, reason) = if stalled {
            ("False", "ProgressDeadlineExceeded")
        } else {
            ("True", "NewReplicaSetAvailable")
        };
        serde_json::from_value(json!({
            "apiVersion": "apps/v1",
            "kind": "Deployment",
            "metadata": {"name": name, "namespace": namespace,
                         "uid": deployment_uid(namespace, name), "generation": 2,
                         "annotations": {"deployment.kubernetes.io/revision": "3"}},
            "spec": {
                "replicas": 2,
                "progressDeadlineSeconds": 20,
                "selector": {"matchLabels": {"app": name}},
                "template": {
                    "metadata": {"labels": {"app": name}},
                    "spec": {"containers": [{"name": "app",
                                             "image": "registry.example.com/app:1"}]}
                }
            },
            "status": {
                "observedGeneration": 2,
                "replicas": 2,
                "updatedReplicas": 1,
                "readyReplicas": 1,
                "availableReplicas": 1,
                "unavailableReplicas": 1,
                "conditions": [{"type": "Progressing", "status": status, "reason": reason}]
            }
        }))
        .expect("the fixture is a valid Deployment")
    }

    fn on_deployment(
        state: &mut State,
        watch: &WatchKey,
        event: watcher::Event<k8s_openapi::api::apps::v1::Deployment>,
    ) {
        state.on_deployment(watch, event);
    }

    fn has_deployment(state: &State, namespace: &str, name: &str) -> bool {
        state
            .deployments
            .contains_key(&deployment_uid(namespace, name))
    }

    /// `two_namespaces`, plus stalled Deployments `d1` and `d2` in `a` and `b`, each applied by
    /// the watch of its namespace.
    fn two_namespaces_with_rollouts() -> State {
        let mut state = two_namespaces();
        for namespace in ["a", "b"] {
            for name in ["d1", "d2"] {
                on_deployment(
                    &mut state,
                    &ns(namespace),
                    watcher::Event::Apply(deployment(namespace, name, true)),
                );
            }
        }
        assert_eq!(state.deployments.len(), 4);
        state
    }

    /// The same records, applied by the cluster-wide watches.
    fn whole_cluster_with_rollouts() -> State {
        let mut state = whole_cluster();
        for namespace in ["a", "b"] {
            for name in ["d1", "d2"] {
                on_deployment(
                    &mut state,
                    &CLUSTER,
                    watcher::Event::Apply(deployment(namespace, name, true)),
                );
            }
        }
        assert_eq!(state.deployments.len(), 4);
        state
    }

    #[test]
    fn a_stalled_deployment_is_kept_as_its_record_by_uid() {
        let mut state = State::default();
        let stalled = deployment("shop", "checkout", true);
        on_deployment(&mut state, &CLUSTER, watcher::Event::Apply(stalled.clone()));
        let expected = crate::record::DeploymentRecord::from_deployment(&stalled)
            .expect("a complete Deployment");
        assert_eq!(
            state.deployments.get(&deployment_uid("shop", "checkout")),
            Some(&expected)
        );
        assert_eq!(state.deployments.len(), 1);
    }

    #[test]
    fn a_deployment_relist_of_one_namespace_drops_only_its_unseen_records() {
        let mut state = two_namespaces_with_rollouts();
        on_deployment(&mut state, &ns("a"), watcher::Event::Init);
        on_deployment(
            &mut state,
            &ns("a"),
            watcher::Event::InitApply(deployment("a", "d1", true)),
        );
        on_deployment(&mut state, &ns("a"), watcher::Event::InitDone);
        assert!(has_deployment(&state, "a", "d1"));
        assert!(!has_deployment(&state, "a", "d2"), "unseen by a's relist");
        assert!(has_deployment(&state, "b", "d1") && has_deployment(&state, "b", "d2"));
        assert_eq!(
            (state.pods.len(), state.events.len()),
            (4, 4),
            "a Deployment relist leaves the Pods and the Events"
        );
        // And a Pod relist leaves the Deployments.
        on_pod(&mut state, &ns("b"), watcher::Event::Init);
        on_pod(&mut state, &ns("b"), watcher::Event::InitDone);
        assert_eq!(state.deployments.len(), 3);
    }

    #[test]
    fn deployment_relists_of_two_namespaces_at_once_do_not_mix() {
        let mut state = two_namespaces_with_rollouts();
        // Both watches restart; b finishes first, while a's relist is still open.
        on_deployment(&mut state, &ns("a"), watcher::Event::Init);
        on_deployment(&mut state, &ns("b"), watcher::Event::Init);
        on_deployment(
            &mut state,
            &ns("a"),
            watcher::Event::InitApply(deployment("a", "d1", true)),
        );
        on_deployment(
            &mut state,
            &ns("b"),
            watcher::Event::InitApply(deployment("b", "d2", true)),
        );
        on_deployment(&mut state, &ns("b"), watcher::Event::InitDone);
        assert!(has_deployment(&state, "a", "d1") && has_deployment(&state, "a", "d2"));
        assert!(!has_deployment(&state, "b", "d1") && has_deployment(&state, "b", "d2"));
        on_deployment(
            &mut state,
            &ns("a"),
            watcher::Event::InitApply(deployment("a", "d2", true)),
        );
        on_deployment(&mut state, &ns("a"), watcher::Event::InitDone);
        assert!(has_deployment(&state, "a", "d1") && has_deployment(&state, "a", "d2"));
        assert_eq!(state.deployments.len(), 3);
    }

    #[test]
    fn the_cluster_wide_deployment_watch_relists_every_namespace() {
        let mut state = whole_cluster_with_rollouts();
        on_deployment(&mut state, &CLUSTER, watcher::Event::Init);
        on_deployment(
            &mut state,
            &CLUSTER,
            watcher::Event::InitApply(deployment("b", "d2", true)),
        );
        on_deployment(&mut state, &CLUSTER, watcher::Event::InitDone);
        assert!(has_deployment(&state, "b", "d2"));
        assert_eq!(
            state.deployments.len(),
            1,
            "every unseen Deployment is dropped"
        );
        assert_eq!((state.pods.len(), state.events.len()), (4, 4));
    }

    #[test]
    fn a_forbidden_deployment_watch_drops_only_the_deployments_of_its_namespace() {
        for error in forbidden_errors() {
            let mut state = two_namespaces_with_rollouts();
            state.on_watch_error(Kind::Deployments, &ns("a"), &error);
            assert!(
                !has_deployment(&state, "a", "d1") && !has_deployment(&state, "a", "d2"),
                "{error}"
            );
            assert!(
                has_deployment(&state, "b", "d1") && has_deployment(&state, "b", "d2"),
                "{error}"
            );
            assert_eq!(
                (state.pods.len(), state.events.len()),
                (4, 4),
                "{error}: the Pods and the Events stay"
            );
            // A refused Pod or event watch leaves the Deployments.
            state.on_watch_error(Kind::Pods, &ns("b"), &error);
            state.on_watch_error(Kind::Events, &ns("b"), &error);
            assert_eq!(state.deployments.len(), 2, "{error}");
        }
        for error in forbidden_errors() {
            let mut state = whole_cluster_with_rollouts();
            state.on_watch_error(Kind::Deployments, &CLUSTER, &error);
            assert!(state.deployments.is_empty(), "{error}");
            assert_eq!((state.pods.len(), state.events.len()), (4, 4), "{error}");
        }
    }

    #[test]
    fn a_forbidden_deployment_watch_drops_its_open_relist_only() {
        for error in forbidden_errors() {
            let mut state = two_namespaces_with_rollouts();
            on_deployment(&mut state, &ns("a"), watcher::Event::Init);
            on_deployment(&mut state, &ns("b"), watcher::Event::Init);
            on_deployment(
                &mut state,
                &ns("b"),
                watcher::Event::InitApply(deployment("b", "d1", true)),
            );
            state.on_watch_error(Kind::Deployments, &ns("a"), &error);
            assert!(!state.deployment_relist.contains_key(&ns("a")), "{error}");
            assert!(state.deployment_relist.contains_key(&ns("b")), "{error}");
            on_deployment(&mut state, &ns("b"), watcher::Event::InitDone);
            assert!(
                !has_deployment(&state, "a", "d1") && !has_deployment(&state, "a", "d2"),
                "{error}"
            );
            assert!(
                has_deployment(&state, "b", "d1") && !has_deployment(&state, "b", "d2"),
                "{error}"
            );
        }
    }

    #[test]
    fn other_deployment_watch_errors_keep_the_records_and_the_open_relist() {
        let errors = vec![
            watcher::Error::InitialListFailed(api_error(500)),
            watcher::Error::WatchStartFailed(api_error(401)),
            watcher::Error::WatchStartFailed(api_error(404)),
            watcher::Error::WatchError(status(410, "Expired")),
            watcher::Error::WatchError(status(500, "InternalError")),
            watcher::Error::WatchError(status(0, "Forbidden")),
            watcher::Error::WatchFailed(kube::Error::LinesCodecMaxLineLengthExceeded),
            watcher::Error::NoResourceVersion,
        ];
        for error in errors {
            for watch in [ns("a"), CLUSTER] {
                let mut state = two_namespaces_with_rollouts();
                state.on_watch_error(Kind::Deployments, &watch, &error);
                assert_eq!(state.deployments.len(), 4, "{error} on {watch:?}");
            }
            let mut state = two_namespaces_with_rollouts();
            on_deployment(&mut state, &ns("a"), watcher::Event::Init);
            on_deployment(
                &mut state,
                &ns("a"),
                watcher::Event::InitApply(deployment("a", "d1", true)),
            );
            state.on_watch_error(Kind::Deployments, &ns("a"), &error);
            assert_eq!(state.deployments.len(), 4, "{error}: the records stay");
            on_deployment(&mut state, &ns("a"), watcher::Event::InitDone);
            assert!(
                has_deployment(&state, "a", "d1") && !has_deployment(&state, "a", "d2"),
                "{error}: the relist went on"
            );
        }
    }

    #[test]
    fn only_a_matching_deployment_is_kept() {
        let mut state = two_namespaces_with_rollouts();
        // Progress, a completed rollout or a new one: the next update no longer matches.
        on_deployment(
            &mut state,
            &ns("a"),
            watcher::Event::Apply(deployment("a", "d1", false)),
        );
        assert!(!has_deployment(&state, "a", "d1"));
        on_deployment(
            &mut state,
            &ns("b"),
            watcher::Event::InitApply(deployment("b", "d1", false)),
        );
        assert!(!has_deployment(&state, "b", "d1"));
        // A delete removes it whatever it says.
        on_deployment(
            &mut state,
            &ns("a"),
            watcher::Event::Delete(deployment("a", "d2", true)),
        );
        assert!(!has_deployment(&state, "a", "d2"));
        assert_eq!(state.deployments.len(), 1);

        // A Deployment that does not match is never kept.
        let mut state = State::default();
        for event in [
            watcher::Event::Apply(deployment("a", "d1", false)),
            watcher::Event::InitApply(deployment("a", "d2", false)),
        ] {
            on_deployment(&mut state, &ns("a"), event);
        }
        // Nor is a stalled one paused, or one whose status is older than its spec.
        let mut paused = deployment("a", "d3", true);
        paused.spec.as_mut().expect("a spec").paused = Some(true);
        let mut edited = deployment("a", "d4", true);
        edited.metadata.generation = Some(3);
        for event in [watcher::Event::Apply(paused), watcher::Event::Apply(edited)] {
            on_deployment(&mut state, &ns("a"), event);
        }
        assert!(state.deployments.is_empty());

        // A Deployment without a UID is ignored, and removes nothing.
        let mut state = two_namespaces_with_rollouts();
        let mut anonymous = deployment("a", "d1", false);
        anonymous.metadata.uid = None;
        on_deployment(
            &mut state,
            &ns("a"),
            watcher::Event::Apply(anonymous.clone()),
        );
        on_deployment(&mut state, &ns("a"), watcher::Event::Delete(anonymous));
        let mut anonymous = deployment("a", "d5", true);
        anonymous.metadata.uid = None;
        on_deployment(&mut state, &ns("a"), watcher::Event::Apply(anonymous));
        assert_eq!(state.deployments.len(), 4);
    }

    #[test]
    fn readiness_counts_the_deployment_watches() {
        // Whole cluster: 3 watches.
        let mut readiness = Readiness::new(&[], true);
        assert!(!readiness.listed(Kind::Pods, &CLUSTER));
        assert!(!readiness.listed(Kind::Events, &CLUSTER));
        assert!(
            !readiness.listed(Kind::Events, &CLUSTER),
            "a repeated InitDone of one watch counts once"
        );
        assert!(readiness.listed(Kind::Deployments, &CLUSTER));

        // 3 per namespace.
        let namespaces = vec!["a".to_owned(), "b".to_owned()];
        let mut readiness = Readiness::new(&namespaces, true);
        for (kind, watch) in [
            (Kind::Pods, ns("a")),
            (Kind::Events, ns("a")),
            (Kind::Deployments, ns("a")),
            (Kind::Deployments, ns("a")),
            (Kind::Pods, ns("b")),
            (Kind::Events, ns("b")),
        ] {
            assert!(!readiness.listed(kind, &watch), "{kind:?} {watch:?}");
        }
        assert!(readiness.listed(Kind::Deployments, &ns("b")));

        // With `--no-rollouts`: 2, or 2 per namespace.
        let mut readiness = Readiness::new(&[], false);
        assert!(!readiness.listed(Kind::Pods, &CLUSTER));
        assert!(readiness.listed(Kind::Events, &CLUSTER));
        let mut readiness = Readiness::new(&namespaces, false);
        assert!(!readiness.listed(Kind::Pods, &ns("a")));
        assert!(!readiness.listed(Kind::Events, &ns("a")));
        assert!(!readiness.listed(Kind::Pods, &ns("b")));
        assert!(readiness.listed(Kind::Events, &ns("b")));
    }

    #[test]
    fn an_ended_deployment_watch_is_a_failure_that_names_it() {
        let failure = |watch: &WatchKey| match ended(Kind::Deployments, watch) {
            RunError::Failure(message) => message,
            RunError::Output(error) => panic!("not an output error: {error}"),
        };
        assert_eq!(failure(&CLUSTER), "the deployment watch ended");
        assert_eq!(
            failure(&ns("shop")),
            "the deployment watch of namespace shop ended"
        );
    }

    /// A Pod of the Deployment `checkout` in `shop`, through its ReplicaSet (which `Parents`
    /// resolves), running and healthy.
    fn checkout_pod(name: &str) -> Pod {
        let mut pod = pod("shop", name);
        pod.metadata.owner_references = Some(vec![
            serde_json::from_value(json!({
                "apiVersion": "apps/v1", "kind": "ReplicaSet", "name": "checkout-7fffb9bf5c",
                "uid": "uid-checkout-7fffb9bf5c", "controller": true
            }))
            .expect("an owner reference"),
        ]);
        pod
    }

    #[test]
    fn pods_now_counts_only_the_pods_of_the_owners_namespace() {
        // A controller reference kausa does not follow is kept as the Pod carries it, so a Pod of
        // another namespace can name the owner's UID.
        let owned = |namespace: &str, name: &str| {
            let mut pod = pod(namespace, name);
            pod.metadata.owner_references = Some(vec![
                serde_json::from_value(json!({
                    "apiVersion": "apps/v1", "kind": "StatefulSet", "name": "db",
                    "uid": "uid-db", "controller": true
                }))
                .expect("an owner reference"),
            ]);
            pod
        };
        let mut state = State::default();
        for (namespace, name) in [("a", "db-0"), ("a", "db-1"), ("b", "db-0")] {
            on_pod(
                &mut state,
                &CLUSTER,
                watcher::Event::Apply(owned(namespace, name)),
            );
        }
        let owner = OwnerRef {
            api_version: "apps/v1".into(),
            kind: "StatefulSet".into(),
            name: "db".into(),
            uid: "uid-db".into(),
        };
        assert_eq!(state.pods_of("a", &owner), 2);
        assert_eq!(state.pods_of("b", &owner), 1);
        assert_eq!(state.pods_of("c", &owner), 0);
    }

    #[test]
    fn a_stalled_rollout_is_an_incident_whose_job_carries_the_record_and_no_pod() {
        let mut state = State::default();
        for name in ["checkout-7fffb9bf5c-d98v6", "checkout-7fffb9bf5c-7frqt"] {
            block_on(state.on_pod(
                &CLUSTER,
                watcher::Event::Apply(checkout_pod(name)),
                &Parents,
            ))
            .expect("the log is written");
        }
        // Another workload's Pod in the same namespace is not counted.
        on_pod(
            &mut state,
            &CLUSTER,
            watcher::Event::Apply(pod("shop", "web-1")),
        );
        let mut stalled = deployment("shop", "checkout", true);
        stalled.metadata.uid = Some("uid-checkout".into());
        on_deployment(&mut state, &CLUSTER, watcher::Event::Apply(stalled.clone()));
        let record = crate::record::DeploymentRecord::from_deployment(&stalled)
            .expect("a complete Deployment");

        let mut tracker = Tracker::new(SignedDuration::from_secs(60));
        let now = Timestamp::now();
        assert!(state.tick(&mut tracker, now).0.is_empty());
        let later = now
            .checked_add(SignedDuration::from_secs(60))
            .expect("a valid time");
        let (incidents, _) = state.tick(&mut tracker, later);
        assert_eq!(incidents.len(), 1, "{incidents:?}");
        let incident = incidents.into_iter().next().expect("an incident");
        assert_eq!(
            incident.key.detection,
            crate::detect::Detection::RolloutStalled
        );
        assert_eq!(
            (
                incident.owner.api_version.as_str(),
                incident.owner.kind.as_str(),
                incident.owner.name.as_str(),
                incident.owner.uid.as_str()
            ),
            ("apps/v1", "Deployment", "checkout", "uid-checkout")
        );
        assert!(incident.pods.is_empty());

        let work = state.job(incident.clone());
        assert_eq!(work.gathered.rollout, Some(record));
        assert!(work.gathered.pods.is_empty());
        assert!(work.gathered.events.is_empty());
        assert_eq!(work.gathered.pods_total, 2);
        assert!(work.log.is_none());

        // Another incident of the same Deployment carries no rollout.
        let mut crash = incident.clone();
        crash.key.detection = crate::detect::Detection::CrashLoop;
        assert_eq!(state.job(crash).gathered.rollout, None);

        // The record is gone (the rollout progressed): the job says so.
        on_deployment(&mut state, &CLUSTER, watcher::Event::Delete(stalled));
        assert_eq!(state.job(incident).gathered.rollout, None);
    }

    // Tests of the standby and leading phases (docs/adr/0019-high-availability.md), without a
    // cluster: `Serving::serve` over a fake Lease that behaves as the API server does (a merge
    // patch under a `resourceVersion` precondition), scripted watches and scripted explanations,
    // with short timings and real time on a current-thread runtime. The stop is a script, not a
    // signal. Values are invented, and no failure message prints a value read from a Lease.

    use std::cell::Cell;
    use std::io::{Read, Write};
    use std::net::SocketAddr;
    use std::rc::Rc;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use k8s_openapi::api::coordination::v1::{Lease, LeaseSpec};
    use k8s_openapi::apimachinery::pkg::apis::meta::v1::ObjectMeta;
    use serde_json::Value;

    use crate::leader::LeaseError;
    use crate::prompt::{Explanation, OutputMode};

    const ME: &str = "kausa-7d9c8b6f4d-2xkqp";
    const OTHER: &str = "kausa-7d9c8b6f4d-9wzzt";

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    /// The production ratios, much faster, with room for a busy test machine.
    const T: Timings = Timings {
        lease_duration: Duration::from_millis(900),
        renew_deadline: Duration::from_millis(600),
        retry_period: Duration::from_millis(100),
        call_timeout: Duration::from_millis(100),
        release_timeout: Duration::from_millis(100),
    };

    /// The tick of these tests.
    const TEST_TICK: Duration = Duration::from_millis(50);

    const LEADER: &str = "kausa_leader";
    const TO_LEADER: &str = "kausa_leadership_changes_total{to=\"leader\"}";
    const TO_STANDBY: &str = "kausa_leadership_changes_total{to=\"standby\"}";
    const DROPPED: &str = "kausa_notifications_total{outcome=\"dropped\"}";

    /// The value of one series in `/metrics`, 0 when it was never incremented.
    fn counter(metrics: &Metrics, series: &str) -> u64 {
        metrics
            .render()
            .lines()
            .find_map(|line| line.strip_prefix(series)?.strip_prefix(' '))
            .map_or(0, |value| value.parse().expect("a count"))
    }

    fn readyz(metrics: &Metrics) -> String {
        metrics::respond("GET /readyz HTTP/1.1", metrics).2
    }

    /// A Lease that answers as the API server does: `get` returns it, and a merge patch applies
    /// only with the current `resourceVersion` (otherwise `409`), writes the holder and moves the
    /// version. It records every call.
    struct FakeLease {
        version: Cell<u64>,
        holder: RefCell<Option<String>>,
        /// Another replica renews it: every read finds a new version.
        renewing: Cell<bool>,
        gets: Cell<usize>,
        patches: RefCell<Vec<Value>>,
    }

    impl FakeLease {
        fn new(holder: Option<&str>) -> Self {
            Self {
                version: Cell::new(1),
                holder: RefCell::new(holder.map(str::to_owned)),
                renewing: Cell::new(false),
                gets: Cell::new(0),
                patches: RefCell::new(Vec::new()),
            }
        }

        fn lease(&self) -> Lease {
            Lease {
                metadata: ObjectMeta {
                    name: Some("kausa-leader".into()),
                    namespace: Some("kausa".into()),
                    resource_version: Some(self.version.get().to_string()),
                    ..ObjectMeta::default()
                },
                spec: Some(LeaseSpec {
                    holder_identity: self.holder.borrow().clone(),
                    ..LeaseSpec::default()
                }),
            }
        }

        /// Another replica writes the Lease, naming `holder`.
        fn write(&self, holder: Option<&str>) {
            self.version.set(self.version.get() + 1);
            self.holder.replace(holder.map(str::to_owned));
        }

        fn held_by_me(&self) -> bool {
            self.holder.borrow().as_deref() == Some(ME)
        }

        fn is_free(&self) -> bool {
            self.holder.borrow().is_none()
        }

        fn calls(&self) -> usize {
            self.gets.get() + self.patches.borrow().len()
        }

        fn count(&self, kind: fn(&Value) -> bool) -> usize {
            self.patches.borrow().iter().filter(|b| kind(b)).count()
        }
    }

    fn is_acquire(body: &Value) -> bool {
        body["spec"].get("acquireTime").is_some()
    }

    fn is_renewal(body: &Value) -> bool {
        body["spec"]["holderIdentity"] == json!(ME) && !is_acquire(body)
    }

    fn is_release(body: &Value) -> bool {
        body["spec"]["holderIdentity"] == json!("")
    }

    impl LeaseApi for FakeLease {
        async fn get(&self) -> Result<Lease, LeaseError> {
            self.gets.set(self.gets.get() + 1);
            if self.renewing.get() {
                self.version.set(self.version.get() + 1);
            }
            Ok(self.lease())
        }

        async fn patch(&self, body: &Value) -> Result<Lease, LeaseError> {
            self.patches.borrow_mut().push(body.clone());
            if body["metadata"]["resourceVersion"] != json!(self.version.get().to_string()) {
                return Err(LeaseError::Conflict);
            }
            if let Some(holder) = body["spec"]["holderIdentity"].as_str() {
                self.holder
                    .replace((!holder.is_empty()).then(|| holder.to_owned()));
            }
            self.version.set(self.version.get() + 1);
            Ok(self.lease())
        }
    }

    /// What a scripted explanation does.
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Explains {
        /// Ends at once.
        Done,
        /// Queues three notifications when there is an outbox, then never ends.
        Hang,
        /// Takes a call from the budget and caches its incident, after noting whether a call was
        /// left and whether the incident was cached already.
        Remember,
        /// Takes a call from the budget, as `explain::run` does, and notes whether one was left
        /// (and `false` for cached); caches nothing.
        Take,
        /// Runs the real `explain::run` (docs/adr/0020-check-the-endpoint.md): with the options'
        /// model, logs and Events off, so the Kubernetes client is never used.
        Real,
    }

    /// Counts the explanations dropped while in flight.
    struct Dropped(Rc<Cell<usize>>);

    impl Drop for Dropped {
        fn drop(&mut self) {
            self.0.set(self.0.get() + 1);
        }
    }

    /// Counts its calls; every lookup fails (the Pods of these tests have no owner).
    struct CountingLookup(Rc<Cell<usize>>);

    /// What `CountingLookup` says its cache holds: a fixed size, so that a test can tell that
    /// `kausa_owner_cache_entries` reads the term's lookup.
    const FAKE_CACHED: usize = 5;

    impl OwnerLookup for CountingLookup {
        async fn controller_of(
            &self,
            _hop: Hop,
            _namespace: &str,
            _name: &str,
        ) -> Result<Option<OwnerRef>, String> {
            self.0.set(self.0.get() + 1);
            Err("no lookup in these tests".into())
        }

        fn cached(&self) -> usize {
            FAKE_CACHED
        }
    }

    /// Scripted watches and explanations. Each term's Pod watch lists `pods`, then, once `gate`
    /// is open, applies `later`, then waits or, with `ends`, ends. The event and Deployment watches
    /// list nothing.
    struct FakeCluster {
        pods: Vec<Pod>,
        later: Vec<Pod>,
        gate: Arc<AtomicBool>,
        ends: bool,
        explains: Explains,
        /// The terms started (calls of `watch`), and what the last asked about rollouts.
        watches: Cell<usize>,
        rollouts: Cell<Option<bool>>,
        /// The owner lookups made (one per term), and their calls.
        lookups: Cell<usize>,
        lookup_calls: Rc<Cell<usize>>,
        /// Each explanation started: its term and its fingerprint.
        jobs: RefCell<Vec<(usize, String)>>,
        dropped: Rc<Cell<usize>>,
        /// What each `Remember` or `Take` explanation found: a call left, the incident cached.
        found: RefCell<Vec<(bool, bool)>>,
        /// When each explanation started.
        started: RefCell<Vec<Instant>>,
        /// The watch items the controller took.
        yielded: Arc<AtomicUsize>,
    }

    impl FakeCluster {
        fn new(pods: Vec<Pod>, explains: Explains) -> Self {
            Self {
                pods,
                later: Vec::new(),
                gate: Arc::new(AtomicBool::new(true)),
                ends: false,
                explains,
                watches: Cell::new(0),
                rollouts: Cell::new(None),
                lookups: Cell::new(0),
                lookup_calls: Rc::new(Cell::new(0)),
                jobs: RefCell::new(Vec::new()),
                dropped: Rc::new(Cell::new(0)),
                found: RefCell::new(Vec::new()),
                started: RefCell::new(Vec::new()),
                yielded: Arc::new(AtomicUsize::new(0)),
            }
        }

        fn jobs(&self) -> usize {
            self.jobs.borrow().len()
        }
    }

    /// A watch on the whole cluster that lists `objects`, applies `later` once `gate` is open,
    /// and then waits or ends. Each item counts in `yielded`.
    fn scripted<K: Send + 'static>(
        objects: Vec<K>,
        later: Vec<K>,
        gate: &Arc<AtomicBool>,
        ends: bool,
        yielded: &Arc<AtomicUsize>,
    ) -> Watches<K> {
        let gate = Arc::clone(gate);
        let yielded = Arc::clone(yielded);
        let listed: Vec<watcher::Event<K>> = std::iter::once(watcher::Event::Init)
            .chain(objects.into_iter().map(watcher::Event::InitApply))
            .chain(std::iter::once(watcher::Event::InitDone))
            .collect();
        let later = stream::once(async move {
            while !gate.load(Ordering::SeqCst) {
                tokio::time::sleep(ms(5)).await;
            }
            stream::iter(later.into_iter().map(watcher::Event::Apply))
        })
        .flatten();
        let tail: BoxStream<'static, Tagged<K>> = if ends {
            stream::once(async { (None, None) }).boxed()
        } else {
            stream::pending().boxed()
        };
        let items = stream::iter(listed).chain(later).map(move |event| {
            yielded.fetch_add(1, Ordering::SeqCst);
            (None, Some(Ok(event)))
        });
        stream::select_all([items.chain(tail).boxed()])
    }

    fn explanation() -> Explanation {
        Explanation {
            summary: "an invented summary".into(),
            cause: "an invented cause".into(),
            steps: vec!["an invented step".into()],
            confidence: "low".into(),
        }
    }

    impl Cluster for FakeCluster {
        type Lookup = CountingLookup;

        fn watch(&self, namespaces: &[String], rollouts: bool) -> Watched {
            assert!(namespaces.is_empty(), "these tests watch the whole cluster");
            self.watches.set(self.watches.get() + 1);
            self.rollouts.set(Some(rollouts));
            let none = Arc::new(AtomicBool::new(true));
            Watched {
                pods: scripted(
                    self.pods.clone(),
                    self.later.clone(),
                    &self.gate,
                    self.ends,
                    &self.yielded,
                ),
                events: scripted(Vec::<Event>::new(), Vec::new(), &none, false, &self.yielded),
                deployments: rollouts.then(|| {
                    scripted(
                        Vec::<Deployment>::new(),
                        Vec::new(),
                        &none,
                        false,
                        &self.yielded,
                    )
                }),
            }
        }

        fn lookup(&self) -> CountingLookup {
            self.lookups.set(self.lookups.get() + 1);
            CountingLookup(Rc::clone(&self.lookup_calls))
        }

        fn explain<'a>(
            &'a self,
            job: Work,
            settings: &'a Settings,
            shared: &'a Shared<'_>,
        ) -> Explaining<'a> {
            self.jobs.borrow_mut().push((
                self.watches.get(),
                job.gathered.incident.fingerprint.clone(),
            ));
            self.started.borrow_mut().push(Instant::now());
            if self.explains == Explains::Real {
                assert!(
                    !settings.logs && !settings.events,
                    "a real explanation reads no log"
                );
                let config = kube::Config::new("http://127.0.0.1:9".parse().expect("a URL"));
                let client = Client::try_from(config).expect("a client");
                return Box::pin(explain::run(job, client, settings, shared));
            }
            let incident = job.gathered.incident;
            Box::pin(async move {
                match self.explains {
                    Explains::Real => unreachable!("run above"),
                    Explains::Done => {}
                    Explains::Hang => {
                        let _dropped = Dropped(Rc::clone(&self.dropped));
                        if let Some(outbox) = shared.outbox {
                            for _ in 0..3 {
                                outbox.enqueue(crate::notify::queued(
                                    &incident,
                                    1,
                                    explanation(),
                                ))?;
                            }
                        }
                        std::future::pending::<()>().await;
                    }
                    Explains::Remember => {
                        let now = Instant::now();
                        let left = shared.budget.borrow_mut().take(now).is_ok();
                        let cached = shared.dedup.borrow().peek(&incident.fingerprint).is_some();
                        self.found.borrow_mut().push((left, cached));
                        shared.dedup.borrow_mut().put(
                            &incident.fingerprint,
                            explanation(),
                            None,
                            now,
                        );
                    }
                    Explains::Take => {
                        let left = shared.budget.borrow_mut().take(Instant::now()).is_ok();
                        self.found.borrow_mut().push((left, false));
                    }
                }
                Ok(explain::Next::Done)
            })
        }
    }

    // Invented values only: no real cluster output (AGENTS.md, Security rules).
    fn crashing(name: &str) -> Pod {
        serde_json::from_value(json!({
            "apiVersion": "v1",
            "kind": "Pod",
            "metadata": {"name": name, "namespace": "shop", "uid": pod_uid("shop", name)},
            "spec": {"containers": [{"name": "app", "image": "registry.example.com/app:1"}]},
            "status": {
                "phase": "Running",
                "containerStatuses": [{
                    "name": "app", "image": "registry.example.com/app:1", "imageID": "",
                    "ready": false, "restartCount": 6,
                    "state": {"waiting": {"reason": "CrashLoopBackOff",
                                          "message": "back-off 2m40s restarting failed container"}},
                    "lastState": {"terminated": {"reason": "Error", "exitCode": 1}}
                }]
            }
        }))
        .expect("the fixture is a valid Pod")
    }

    fn options(lease: bool, calls_per_hour: usize) -> Options {
        Options {
            settle: SignedDuration::ZERO,
            explain: Some(Settings {
                model: None,
                model_name: "m".into(),
                logs: false,
                mode: OutputMode::JsonSchema,
                max_tokens: 800,
                max_input_tokens: 6000,
                events: false,
                history_days: None,
                calls_per_hour,
                calls_per_day: 200,
                dedup_ttl: Duration::from_secs(3600),
                instance: ME.into(),
            }),
            metrics_address: None,
            namespaces: Vec::new(),
            rollouts: true,
            leader_lease: lease.then(|| LeaderLease {
                namespace: "kausa".into(),
                name: "kausa-leader".into(),
                identity: ME.into(),
            }),
            detected: None,
            notify: None,
            incidents: None,
        }
    }

    fn shared_of<'a>(options: &Options, metrics: &'a Metrics, term: &'a Term) -> Shared<'a> {
        let settings = options.explain.as_ref().expect("settings");
        Shared {
            budget: RefCell::new(Budget::new(
                settings.calls_per_hour,
                settings.calls_per_day,
                Instant::now(),
            )),
            dedup: RefCell::new(Dedup::new(settings.dedup_ttl, DEDUP_CAPACITY)),
            breaker: RefCell::new(crate::breaker::Breaker::new()),
            writer: None,
            history: None,
            metrics,
            outbox: None,
            term,
        }
    }

    fn runtime() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("a runtime")
    }

    /// Serves until `script` ends, as `run` does after it has connected.
    async fn serve(
        options: &Options,
        lease: &FakeLease,
        cluster: &FakeCluster,
        shared: &Shared<'_>,
        listener: Option<&TcpListener>,
        script: impl Future<Output = ()>,
    ) -> Result<(), RunError> {
        Serving {
            options,
            lease: Some(lease),
            cluster,
            shared: Some(shared),
            reporter: None,
            outbox: shared.outbox,
            metrics: shared.metrics,
            term: shared.term,
            listener,
            timings: T,
            tick: TEST_TICK,
        }
        .serve(script)
        .await
    }

    /// Waits until `done`, at most `limit`; says whether it happened.
    async fn until(limit: Duration, done: impl Fn() -> bool) -> bool {
        let start = Instant::now();
        while !done() {
            if start.elapsed() > limit {
                return false;
            }
            tokio::time::sleep(ms(5)).await;
        }
        true
    }

    fn served(result: Result<(), RunError>) {
        match result {
            Ok(()) => {}
            Err(RunError::Failure(error)) => panic!("stopped on an error: {error}"),
            Err(RunError::Output(error)) => panic!("the log failed: {error}"),
        }
    }

    const WAIT: Duration = Duration::from_secs(5);

    #[test]
    fn a_standby_starts_no_watch_and_no_owner_lookup() {
        let options = options(true, 10);
        let (metrics, term) = (Metrics::default(), Term::closed());
        let shared = shared_of(&options, &metrics, &term);
        let lease = FakeLease::new(Some(OTHER));
        lease.renewing.set(true);
        let cluster = FakeCluster::new(vec![crashing("api-1")], Explains::Done);
        let result = runtime().block_on(serve(&options, &lease, &cluster, &shared, None, async {
            assert!(until(WAIT, || lease.gets.get() >= 4).await, "four reads");
        }));
        served(result);
        assert_eq!(cluster.watches.get(), 0, "no watch");
        assert_eq!(cluster.lookups.get(), 0, "no owner lookup");
        assert_eq!(cluster.jobs(), 0, "no explanation");
        assert!(
            lease.patches.borrow().is_empty(),
            "no acquire and no release"
        );
        assert!(!term.holds());
        assert!(metrics.is_ready() && !metrics.is_leading());
        assert_eq!(readyz(&metrics), "standby\n");
        assert_eq!(counter(&metrics, LEADER), 0);
        assert_eq!(counter(&metrics, TO_LEADER), 0);
    }

    #[test]
    fn acquiring_the_lease_starts_the_watches_of_a_term() {
        let options = options(true, 10);
        let (metrics, term) = (Metrics::default(), Term::closed());
        let shared = shared_of(&options, &metrics, &term);
        let lease = FakeLease::new(None);
        let cluster = FakeCluster::new(vec![pod("shop", "web-1")], Explains::Done);
        let result = runtime().block_on(serve(&options, &lease, &cluster, &shared, None, async {
            assert!(
                until(WAIT, || metrics.is_ready() && lease.count(is_renewal) >= 2).await,
                "listed and renewed"
            );
            assert_eq!(cluster.watches.get(), 1, "one term's watches");
            assert_eq!(
                cluster.rollouts.get(),
                Some(true),
                "with the Deployment watch"
            );
            assert_eq!(cluster.lookups.get(), 1, "a fresh owner lookup");
            assert!(lease.held_by_me() && term.holds());
            assert!(metrics.is_leading());
            assert_eq!(readyz(&metrics), "ready\n");
            assert_eq!(counter(&metrics, LEADER), 1);
            assert_eq!(counter(&metrics, TO_LEADER), 1);
        }));
        served(result);
        assert_eq!(lease.count(is_acquire), 1, "acquired at the first read");
        assert_eq!(counter(&metrics, TO_STANDBY), 0);
    }

    #[test]
    fn a_stop_while_leading_releases_the_lease_exactly_once() {
        let options = options(true, 10);
        let (metrics, term) = (Metrics::default(), Term::closed());
        let shared = shared_of(&options, &metrics, &term);
        let lease = FakeLease::new(None);
        let cluster = FakeCluster::new(vec![pod("shop", "web-1")], Explains::Done);
        let result = runtime().block_on(serve(&options, &lease, &cluster, &shared, None, async {
            assert!(
                until(WAIT, || lease.count(is_renewal) >= 3).await,
                "renewed three times"
            );
        }));
        served(result);
        assert_eq!(lease.count(is_release), 1, "one release");
        let last = lease.patches.borrow().last().cloned().expect("a patch");
        assert!(is_release(&last), "nothing is sent after the release");
        // The fake applies a patch only with the current version: the release used the last one.
        assert!(lease.is_free(), "the release was applied");
        assert!(!term.holds(), "nothing writes after the release");
    }

    #[test]
    fn the_end_of_a_term_counts_its_open_closings_lost_once() {
        let options = options(true, 10);
        let lost = |metrics: &Metrics| metrics.counter(end::LOST, &[("kind", "closed")]);
        // Lost (the Lease taken by another), then stopped as a standby; or stopped while leading.
        for taken in [true, false] {
            let (metrics, term) = (Metrics::default(), Term::closed());
            let shared = shared_of(&options, &metrics, &term);
            // The client's buffer runs on the runtime that serves.
            let rt = runtime();
            let _guard = rt.enter();
            let incidents = Incidents::new(
                crate::incidents::tests::client("http://127.0.0.1:9"),
                crate::incidents::Settings {
                    report_end: true,
                    outcome_window: crate::outcome::DEFAULT_WINDOW,
                    ..INCIDENTS
                },
                &metrics,
            );
            let reporter = Reporter {
                writer: None,
                outbox: None,
                incidents: Some(&incidents),
                metrics: &metrics,
                term: &term,
            };
            let lease = FakeLease::new(None);
            let cluster = FakeCluster::new(vec![pod("shop", "web-1")], Explains::Done);
            let serving = Serving {
                options: &options,
                lease: Some(&lease),
                cluster: &cluster,
                shared: Some(&shared),
                reporter: Some(&reporter),
                outbox: None,
                metrics: &metrics,
                term: &term,
                listener: None,
                timings: T,
                tick: TEST_TICK,
            };
            let result = rt.block_on(serving.serve(async {
                assert!(
                    until(WAIT, || metrics.is_ready() && cluster.watches.get() == 1).await,
                    "a term started"
                );
                // An Incident of this term whose closing never came.
                incidents
                    .table_mut()
                    .insert(
                        crate::remediation::example_entry(Detection::CrashLoop, "5d0c2b7e9a1f4c38"),
                        Instant::now(),
                    )
                    .expect("room in the table");
                if taken {
                    lease.renewing.set(true);
                    lease.write(Some(OTHER));
                    assert!(
                        until(WAIT, || counter(&metrics, TO_STANDBY) == 1).await,
                        "stepped down"
                    );
                    assert_eq!(lost(&metrics), 1, "counted at the step-down");
                }
            }));
            served(result);
            // The stop of a standby loses nothing more.
            assert_eq!(lost(&metrics), 1, "taken: {taken}");
        }
    }

    /// The exposition after at least one tick that held the fake cluster's one Pod, with
    /// incidents on and the end report as `report_end` says.
    fn exposition_after_a_tick(report_end: bool) -> (String, f64, f64) {
        let options = options(true, 10);
        let (metrics, term) = (Metrics::default(), Term::closed());
        let shared = shared_of(&options, &metrics, &term);
        // The client's buffer runs on the runtime that serves.
        let rt = runtime();
        let _guard = rt.enter();
        let incidents = Incidents::new(
            crate::incidents::tests::client("http://127.0.0.1:9"),
            crate::incidents::Settings {
                report_end,
                outcome_window: crate::outcome::DEFAULT_WINDOW,
                ..INCIDENTS
            },
            &metrics,
        );
        let reporter = Reporter {
            writer: None,
            outbox: None,
            incidents: Some(&incidents),
            metrics: &metrics,
            term: &term,
        };
        let cluster = FakeCluster::new(vec![pod("shop", "web-1")], Explains::Done);
        let serving = Serving {
            options: &options,
            lease: None::<&FakeLease>,
            cluster: &cluster,
            shared: Some(&shared),
            reporter: Some(&reporter),
            outbox: None,
            metrics: &metrics,
            term: &term,
            listener: None,
            timings: T,
            tick: TEST_TICK,
        };
        let unix = || {
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("after 1970")
                .as_secs_f64()
        };
        let before = unix();
        let result = rt.block_on(serving.serve(async {
            // A tick ran once the Pod is counted: the start shows 0 records.
            assert!(
                until(WAIT, || metrics
                    .render()
                    .contains("\nkausa_records{kind=\"pods\"} 1\n"))
                .await,
                "a tick held the Pod"
            );
        }));
        served(result);
        (metrics.render(), before, unix())
    }

    #[test]
    fn the_tick_gauges_are_shown_only_with_the_end_report() {
        let value = |text: &str, name: &str| -> Option<f64> {
            text.lines()
                .find_map(|line| line.strip_prefix(&format!("{name} ")))
                .map(|v| v.parse().expect("a number"))
        };
        let [(start_name, start_help), (took_name, took_help)] = crate::metrics::TICK_GAUGES;
        let (on, before, after) = exposition_after_a_tick(true);
        for (name, help) in [(start_name, start_help), (took_name, took_help)] {
            assert!(
                on.contains(&format!(
                    "# HELP {name} {help}\n# TYPE {name} gauge\n{name} "
                )),
                "{on}"
            );
        }
        let start = value(&on, start_name).expect("the start");
        let took = value(&on, took_name).expect("the duration");
        assert!(
            before <= start && start <= after,
            "{before} {start} {after}"
        );
        assert!((0.0..=after - before).contains(&took), "{took}");
        // Off, neither is ever set: the exposition shows nothing of the tick.
        let (off, _, _) = exposition_after_a_tick(false);
        assert!(!off.contains("kausa_tick_"), "{off}");
    }

    #[test]
    fn a_step_down_clears_the_tick_gauges() {
        let options = options(true, 10);
        let (metrics, term) = (Metrics::default(), Term::closed());
        let shared = shared_of(&options, &metrics, &term);
        // The client's buffer runs on the runtime that serves.
        let rt = runtime();
        let _guard = rt.enter();
        let incidents = Incidents::new(
            crate::incidents::tests::client("http://127.0.0.1:9"),
            crate::incidents::Settings {
                report_end: true,
                outcome_window: crate::outcome::DEFAULT_WINDOW,
                ..INCIDENTS
            },
            &metrics,
        );
        let reporter = Reporter {
            writer: None,
            outbox: None,
            incidents: Some(&incidents),
            metrics: &metrics,
            term: &term,
        };
        let lease = FakeLease::new(None);
        let cluster = FakeCluster::new(vec![pod("shop", "web-1")], Explains::Done);
        let serving = Serving {
            options: &options,
            lease: Some(&lease),
            cluster: &cluster,
            shared: Some(&shared),
            reporter: Some(&reporter),
            outbox: None,
            metrics: &metrics,
            term: &term,
            listener: None,
            timings: T,
            tick: TEST_TICK,
        };
        let result = rt.block_on(serving.serve(async {
            assert!(
                until(WAIT, || metrics
                    .render()
                    .contains("\nkausa_tick_last_start_timestamp_seconds "))
                .await,
                "a tick of the term set the gauges"
            );
            lease.renewing.set(true);
            lease.write(Some(OTHER));
            assert!(
                until(WAIT, || counter(&metrics, TO_STANDBY) == 1).await,
                "stepped down"
            );
            let text = metrics.render();
            assert!(!text.contains("kausa_tick_"), "{text}");
        }));
        served(result);
    }

    #[test]
    fn a_lost_lease_drops_the_explanation_in_flight_and_the_queued_notifications() {
        let options = options(true, 10);
        let (metrics, term) = (Metrics::default(), Term::closed());
        // A webhook that takes the connection and never answers: the first notification stays in
        // flight, the other two queued.
        let webhook = std::net::TcpListener::bind("127.0.0.1:0").expect("a local port");
        let hook = format!("http://{}/hook", webhook.local_addr().expect("an address"));
        let notifier = Notifier::new(
            hook.parse().expect("a URL"),
            crate::notify::Format::Json,
            None,
            true,
        )
        .expect("a notifier");
        let outbox = Outbox::new(&notifier, Duration::from_secs(3600), 30, &metrics, &term);
        let shared = Shared {
            outbox: Some(&outbox),
            ..shared_of(&options, &metrics, &term)
        };
        let lease = FakeLease::new(None);
        let cluster = FakeCluster::new(vec![crashing("api-1")], Explains::Hang);
        let dropped_at_step_down = Cell::new(None);
        let result = runtime().block_on(serve(&options, &lease, &cluster, &shared, None, async {
            assert!(
                until(WAIT, || outbox.queue().len() == 2).await,
                "an explanation in flight, a notification in flight, two queued"
            );
            // Another replica takes the Lease and keeps renewing it.
            lease.renewing.set(true);
            lease.write(Some(OTHER));
            assert!(
                until(WAIT, || counter(&metrics, TO_STANDBY) == 1).await,
                "stepped down"
            );
            dropped_at_step_down.set(Some(cluster.dropped.get()));
            let reads = lease.gets.get();
            assert!(
                until(WAIT, || lease.gets.get() >= reads + 2).await,
                "reads as a standby"
            );
        }));
        served(result);
        assert_eq!(
            dropped_at_step_down.get(),
            Some(1),
            "dropped at the step-down"
        );
        assert_eq!(cluster.jobs(), 1, "never started again");
        assert!(outbox.queue().is_empty());
        // The two queued; the one in flight is dropped with its term, uncounted.
        assert_eq!(counter(&metrics, DROPPED), 2);
        drop(webhook);
        assert_eq!(cluster.watches.get(), 1, "a standby starts no watch");
        assert!(!term.holds() && !metrics.is_leading());
        assert_eq!(counter(&metrics, LEADER), 0);
        assert_eq!(readyz(&metrics), "standby\n");
        assert_eq!(lease.count(is_release), 0, "a lost Lease is not released");
    }

    #[test]
    fn a_second_term_keeps_the_budget_and_the_dedup_entry() {
        // One call an hour: the second term finds it spent, and the incident cached. With an
        // endpoint, the budget gates the slot (docs/adr/0021-refill-the-call-budget.md): the
        // cached job is still admitted while the budget waits.
        let options = with_endpoint(options(true, 1));
        let (metrics, term) = (Metrics::default(), Term::closed());
        let shared = shared_of(&options, &metrics, &term);
        let lease = FakeLease::new(None);
        let cluster = FakeCluster::new(vec![crashing("api-1")], Explains::Remember);
        let result = runtime().block_on(serve(&options, &lease, &cluster, &shared, None, async {
            assert!(
                until(WAIT, || cluster.found.borrow().len() == 1).await,
                "explained in the first term"
            );
            // Another replica takes the Lease and dies: it is taken back after lease_duration.
            lease.write(Some(OTHER));
            assert!(
                until(WAIT, || cluster.found.borrow().len() == 2).await,
                "explained again in the second term"
            );
        }));
        served(result);
        assert_eq!(
            *cluster.found.borrow(),
            vec![(true, false), (false, true)],
            "the second term saw the spent call and the cached incident"
        );
        let jobs = cluster.jobs.borrow();
        assert_eq!((jobs[0].0, jobs[1].0), (1, 2), "one explanation per term");
        assert_eq!(jobs[0].1, jobs[1].1, "of the same incident");
        assert_eq!(cluster.lookups.get(), 2, "a fresh owner lookup per term");
        assert_eq!(counter(&metrics, TO_LEADER), 2);
        assert_eq!(counter(&metrics, TO_STANDBY), 1);
    }

    #[test]
    fn an_ended_watch_while_leading_releases_the_lease_and_fails() {
        let options = options(true, 10);
        let (metrics, term) = (Metrics::default(), Term::closed());
        let shared = shared_of(&options, &metrics, &term);
        let lease = FakeLease::new(None);
        let mut cluster = FakeCluster::new(vec![pod("shop", "web-1")], Explains::Done);
        cluster.ends = true;
        let result = runtime().block_on(serve(&options, &lease, &cluster, &shared, None, async {
            until(WAIT, || false).await;
        }));
        match result {
            Err(RunError::Failure(error)) => assert_eq!(error, "the pod watch ended"),
            Err(RunError::Output(error)) => panic!("the log failed: {error}"),
            Ok(()) => panic!("the ended watch did not stop kausa"),
        }
        assert_eq!(lease.count(is_acquire), 1);
        assert_eq!(lease.count(is_release), 1, "released once");
        assert!(lease.is_free(), "the release was applied");
        assert!(!term.holds());
    }

    #[test]
    fn without_a_leader_lease_no_lease_call_is_made() {
        let options = options(false, 10);
        let (metrics, term) = (Metrics::default(), Term::unbounded());
        let shared = shared_of(&options, &metrics, &term);
        let lease = FakeLease::new(None);
        let cluster = FakeCluster::new(vec![crashing("api-1")], Explains::Done);
        let result = runtime().block_on(serve(&options, &lease, &cluster, &shared, None, async {
            assert!(
                until(WAIT, || metrics.is_ready() && cluster.jobs() == 1).await,
                "listed and explained"
            );
        }));
        served(result);
        assert_eq!(lease.calls(), 0, "no Lease call");
        assert!(term.holds(), "the term never ends");
        assert!(metrics.is_leading());
        assert_eq!(readyz(&metrics), "ready\n");
        assert_eq!(counter(&metrics, LEADER), 1);
        assert_eq!(counter(&metrics, TO_LEADER), 0);
        assert_eq!(cluster.watches.get(), 1);
    }

    /// Asks for `/metrics` over and over until `stop`, counting the answers.
    fn flood(address: SocketAddr, stop: &AtomicBool, answered: &AtomicUsize) {
        while !stop.load(Ordering::SeqCst) {
            let Ok(mut stream) = std::net::TcpStream::connect_timeout(&address, ms(200)) else {
                continue;
            };
            let _ = stream.set_read_timeout(Some(ms(200)));
            let _ = stream.set_write_timeout(Some(ms(200)));
            if stream.write_all(b"GET /metrics HTTP/1.1\r\n\r\n").is_err() {
                continue;
            }
            let mut answer = Vec::new();
            if stream.read_to_end(&mut answer).is_ok() && answer.starts_with(b"HTTP/1.1 200") {
                answered.fetch_add(1, Ordering::SeqCst);
            }
        }
    }

    #[test]
    fn a_metrics_flood_stops_neither_the_controller_nor_the_keeper() {
        let options = options(true, 10);
        let (metrics, term) = (Metrics::default(), Term::closed());
        let shared = shared_of(&options, &metrics, &term);
        let lease = FakeLease::new(None);
        let listed: Vec<Pod> = (0..200).map(|n| pod("shop", &format!("web-{n}"))).collect();
        let mut cluster = FakeCluster::new(listed, Explains::Done);
        // After the flood has begun: 100 updates and one crashing Pod.
        cluster.later = (0..100).map(|n| pod("shop", &format!("web-{n}"))).collect();
        cluster.later.push(crashing("api-1"));
        cluster.gate = Arc::new(AtomicBool::new(false));
        let items = 1 + 200 + 1 + 101 + 2 + 2;
        let stop = Arc::new(AtomicBool::new(false));
        let answered = Arc::new(AtomicUsize::new(0));
        let runtime = runtime();
        let (result, explained_after) = runtime.block_on(async {
            let listener = TcpListener::bind("127.0.0.1:0").await.expect("a port");
            let address = listener.local_addr().expect("an address");
            let clients: Vec<_> = (0..8)
                .map(|_| {
                    let (stop, answered) = (Arc::clone(&stop), Arc::clone(&answered));
                    std::thread::spawn(move || flood(address, &stop, &answered))
                })
                .collect();
            let explained_after = Cell::new(None);
            let result = serve(
                &options,
                &lease,
                &cluster,
                &shared,
                Some(&listener),
                async {
                    assert!(
                        until(WAIT, || answered.load(Ordering::SeqCst) >= 50).await,
                        "the flood is on"
                    );
                    assert!(metrics.is_leading(), "leading under the flood");
                    let renewals = lease.count(is_renewal);
                    let opened = Instant::now();
                    cluster.gate.store(true, Ordering::SeqCst);
                    assert!(until(WAIT, || cluster.jobs() == 1).await, "explained");
                    explained_after.set(Some(opened.elapsed()));
                    assert!(
                        until(WAIT, || lease.count(is_renewal) >= renewals + 3).await,
                        "renewed under the flood"
                    );
                },
            )
            .await;
            stop.store(true, Ordering::SeqCst);
            drop(listener);
            for client in clients {
                client.join().expect("the client thread");
            }
            (result, explained_after.get())
        });
        served(result);
        assert_eq!(
            cluster.yielded.load(Ordering::SeqCst),
            items,
            "every watch item was handled"
        );
        let explained_after = explained_after.expect("explained");
        assert!(
            explained_after <= TEST_TICK * 10,
            "explained {explained_after:?} after the incident appeared"
        );
        assert_eq!(
            counter(&metrics, TO_STANDBY),
            0,
            "the keeper never lost the Lease"
        );
        assert!(answered.load(Ordering::SeqCst) >= 50);
    }

    // Acceptance tests for the refill budget (docs/adr/0021-refill-the-call-budget.md), written
    // before the code. They use this API, which run.rs does not have yet:
    //
    // - `fn allowance(settings: &Settings, shared: &Shared<'_>, now: Instant) -> Allowance`:
    //   `Allowance::Now` without a model (dry-run), the budget's `check(now)` otherwise;
    // - `fn admit(queue: &mut VecDeque<Work>, allowance: &Allowance, dedup: &Dedup, now:
    //   Instant) -> Option<Work>`: the front for `Now` and `Never`; for `Wait`, the first job
    //   whose fingerprint `dedup.is_fresh`, out of order, else the front once the queue holds
    //   `QUEUE_LIMIT`, else nothing;
    // - `fn enqueue(queue: &mut VecDeque<Work>, job: Work, metrics: &Metrics, waiting: bool) ->
    //   io::Result<()>`: at `QUEUE_LIMIT` it drops the oldest, counted in
    //   `kausa_explanations_dropped_total` and logged, then pushes `job` at the back; for new
    //   incidents and delayed retries alike;
    // - `fn announce(announced: &mut bool, queue_empty: bool, held: bool) -> bool`: whether to log
    //   `explanations waiting` on this pass (`held`: the budget waits and no job was admitted);
    //   once per waiting period, which an empty queue ends;
    // - `lead` admits through `allowance` and `admit`, and sets
    //   `kausa_explanation_queue_length` once per pass; `serve` calls `Budget::start_term` when
    //   it takes the Lease, refreshes `kausa_budget_calls_remaining` (with a model) before it
    //   answers a metrics connection, and `step_down` sets the queue gauge to 0;
    // - the budget API of budget.rs (`Allowance`, `START_BURST`, `Budget::new(.., now)`,
    //   `remaining`).

    use crate::budget::{Allowance, START_BURST};
    use crate::model::ModelClient;

    const QUEUE_LENGTH: &str = "kausa_explanation_queue_length";
    const DROPPED_JOBS: &str = "kausa_explanations_dropped_total";

    /// The same options with an endpoint, so the budget gates the slot; the fake cluster's
    /// explanations never call it.
    fn with_endpoint(mut options: Options) -> Options {
        options.explain.as_mut().expect("settings").model = Some(
            ModelClient::new("http://127.0.0.1:9", None, true, Duration::from_secs(120))
                .expect("a model client"),
        );
        options
    }

    /// The jobs of `pods`, in the order one tick queues them (by owner: the Pods' names here).
    fn jobs_of(pods: &[Pod]) -> Vec<Work> {
        let mut state = State::default();
        for pod in pods {
            on_pod(&mut state, &CLUSTER, watcher::Event::Apply(pod.clone()));
        }
        let mut tracker = Tracker::new(SignedDuration::ZERO);
        let (incidents, _) = state.tick(&mut tracker, Timestamp::now());
        assert_eq!(incidents.len(), pods.len(), "one incident per Pod");
        incidents.into_iter().map(|i| state.job(i)).collect()
    }

    fn crashing_pods(names: &[&str]) -> Vec<Pod> {
        names.iter().map(|name| crashing(name)).collect()
    }

    fn fingerprint(job: &Work) -> String {
        job.gathered.incident.fingerprint.clone()
    }

    fn fingerprints<'a>(jobs: impl IntoIterator<Item = &'a Work>) -> Vec<String> {
        jobs.into_iter().map(fingerprint).collect()
    }

    /// The fingerprints of the explanations the fake cluster started, in order.
    fn started_jobs(cluster: &FakeCluster) -> Vec<String> {
        cluster
            .jobs
            .borrow()
            .iter()
            .map(|(_, f)| f.clone())
            .collect()
    }

    /// The jobs of `count` invented crashing Pods, `api-00` first.
    fn many_jobs(count: usize) -> Vec<Work> {
        let names: Vec<String> = (0..count).map(|n| format!("api-{n:02}")).collect();
        let pods: Vec<Pod> = names.iter().map(|name| crashing(name)).collect();
        jobs_of(&pods)
    }

    #[test]
    fn admit_takes_the_front_while_a_call_may_start_or_never_will() {
        let jobs = many_jobs(3);
        let dedup = Dedup::new(Duration::from_secs(3600), 1024);
        let now = Instant::now();
        for allowance in [
            Allowance::Now,
            Allowance::Never("the daily call budget is spent"),
        ] {
            let mut queue: VecDeque<Work> = jobs.iter().cloned().collect();
            let job = admit(&mut queue, &allowance, &dedup, now).expect("a job");
            assert_eq!(fingerprint(&job), fingerprint(&jobs[0]), "{allowance:?}");
            assert_eq!(
                fingerprints(&queue),
                fingerprints(&jobs[1..]),
                "{allowance:?}"
            );
        }
        let mut queue = VecDeque::new();
        assert!(admit(&mut queue, &Allowance::Now, &dedup, now).is_none());
    }

    #[test]
    fn while_the_budget_waits_admit_takes_the_first_cached_job_out_of_order() {
        let jobs = many_jobs(4);
        let now = Instant::now();
        let wait = Allowance::Wait {
            until: now + Duration::from_secs(60),
        };
        let mut dedup = Dedup::new(Duration::from_secs(3600), 1024);
        // The third and fourth are cached; the first is too, but its entry expired.
        dedup.put(&fingerprint(&jobs[2]), explanation(), None, now);
        dedup.put(&fingerprint(&jobs[3]), explanation(), None, now);
        let expired = now
            .checked_sub(Duration::from_secs(7200))
            .expect("an earlier instant");
        dedup.put(&fingerprint(&jobs[0]), explanation(), None, expired);
        let mut queue: VecDeque<Work> = jobs.iter().cloned().collect();
        let job = admit(&mut queue, &wait, &dedup, now).expect("the cached job");
        assert_eq!(fingerprint(&job), fingerprint(&jobs[2]));
        assert_eq!(
            fingerprints(&queue),
            fingerprints([&jobs[0], &jobs[1], &jobs[3]])
        );
        let job = admit(&mut queue, &wait, &dedup, now).expect("the other cached job");
        assert_eq!(fingerprint(&job), fingerprint(&jobs[3]));
        // No cached job left, and fewer than 16 queued: nothing, and the queue is unchanged.
        assert!(admit(&mut queue, &wait, &dedup, now).is_none());
        assert_eq!(fingerprints(&queue), fingerprints([&jobs[0], &jobs[1]]));
        // admit removed no entry: the expired one is still there.
        assert!(dedup.peek(&fingerprint(&jobs[0])).is_some());
    }

    #[test]
    fn while_the_budget_waits_a_full_queue_lets_its_oldest_job_out() {
        let jobs = many_jobs(QUEUE_LIMIT);
        let now = Instant::now();
        let wait = Allowance::Wait {
            until: now + Duration::from_secs(60),
        };
        let dedup = Dedup::new(Duration::from_secs(3600), 1024);
        let mut queue: VecDeque<Work> = jobs.iter().cloned().collect();
        let job = admit(&mut queue, &wait, &dedup, now).expect("the oldest job");
        assert_eq!(fingerprint(&job), fingerprint(&jobs[0]));
        assert_eq!(fingerprints(&queue), fingerprints(&jobs[1..]));
        // At 15 the rest wait.
        assert!(admit(&mut queue, &wait, &dedup, now).is_none());
        assert_eq!(queue.len(), QUEUE_LIMIT - 1);
    }

    #[test]
    fn enqueue_keeps_the_queue_within_its_limit_for_new_incidents_and_retries() {
        let jobs = many_jobs(QUEUE_LIMIT + 4);
        let metrics = Metrics::default();
        let mut queue = VecDeque::new();
        for job in &jobs[..QUEUE_LIMIT] {
            enqueue(&mut queue, job.clone(), &metrics, false).expect("the log");
        }
        assert_eq!(queue.len(), QUEUE_LIMIT);
        assert_eq!(counter(&metrics, DROPPED_JOBS), 0);
        // A new incident at 16 drops the oldest.
        enqueue(&mut queue, jobs[QUEUE_LIMIT].clone(), &metrics, true).expect("the log");
        assert_eq!(queue.len(), QUEUE_LIMIT);
        assert_eq!(counter(&metrics, DROPPED_JOBS), 1);
        assert_eq!(fingerprints(&queue), fingerprints(&jobs[1..=QUEUE_LIMIT]));
        // So does a delayed retry: the queue never holds more than 16.
        for job in &jobs[QUEUE_LIMIT + 1..] {
            let retry = Work {
                attempt: 1,
                ..job.clone()
            };
            enqueue(&mut queue, retry, &metrics, false).expect("the log");
            assert_eq!(queue.len(), QUEUE_LIMIT);
        }
        assert_eq!(counter(&metrics, DROPPED_JOBS), 4);
        assert_eq!(fingerprints(&queue), fingerprints(&jobs[4..]));
        assert_eq!(queue.back().map(|job| job.attempt), Some(1));
    }

    #[test]
    fn explanations_waiting_is_announced_once_per_waiting_period() {
        let mut announced = false;
        // A pass that admits a job, or finds nothing to hold, announces nothing.
        assert!(!announce(&mut announced, false, false));
        // The first pass that holds the queue announces it, the next ones do not.
        assert!(announce(&mut announced, false, true));
        assert!(!announce(&mut announced, false, true));
        // A job admitted meanwhile (cached, or its call due) does not end the period.
        assert!(!announce(&mut announced, false, false));
        assert!(!announce(&mut announced, false, true));
        // An empty queue ends it; the next hold is announced again.
        assert!(!announce(&mut announced, true, false));
        assert!(announce(&mut announced, false, true));
        assert!(!announce(&mut announced, true, true), "nothing is held");
        assert!(announce(&mut announced, false, true));
    }

    #[test]
    fn the_budget_gates_the_slot_only_with_an_endpoint() {
        let (metrics, term) = (Metrics::default(), Term::unbounded());
        // Dry-run: no budget, whatever the caps.
        let mut dry = options(false, 0);
        dry.explain.as_mut().expect("settings").calls_per_day = 0;
        let shared = shared_of(&dry, &metrics, &term);
        let settings = dry.explain.as_ref().expect("settings");
        assert_eq!(allowance(settings, &shared, Instant::now()), Allowance::Now);
        // With an endpoint, the budget's own answer.
        let gated = with_endpoint(options(false, 30));
        let settings = gated.explain.as_ref().expect("settings");
        let shared = shared_of(&gated, &metrics, &term);
        let now = Instant::now();
        for calls in 0..=START_BURST {
            let answer = allowance(settings, &shared, now);
            assert_eq!(
                answer,
                shared.budget.borrow().check(now),
                "after {calls} calls"
            );
            assert_eq!(
                matches!(answer, Allowance::Wait { .. }),
                calls == START_BURST,
                "after {calls} calls"
            );
            if calls < START_BURST {
                shared
                    .budget
                    .borrow_mut()
                    .take(now)
                    .expect("a call of the burst");
            }
        }
    }

    /// The value of a series in a metrics text, `None` when it is not rendered.
    fn gauge(text: &str, series: &str) -> Option<u64> {
        text.lines()
            .find_map(|line| line.strip_prefix(series)?.strip_prefix(' '))
            .map(|value| value.parse().expect("a value"))
    }

    const HOUR_LEFT: &str = "kausa_budget_calls_remaining{window=\"hour\"}";
    const DAY_LEFT: &str = "kausa_budget_calls_remaining{window=\"day\"}";

    /// Asks for `/metrics` once and returns the whole answer.
    fn scrape(address: SocketAddr) -> String {
        let mut stream =
            std::net::TcpStream::connect_timeout(&address, ms(1000)).expect("a connection");
        stream
            .set_read_timeout(Some(ms(3000)))
            .expect("a read timeout");
        stream
            .write_all(b"GET /metrics HTTP/1.1\r\n\r\n")
            .expect("the request");
        let mut answer = Vec::new();
        stream.read_to_end(&mut answer).expect("the answer");
        String::from_utf8(answer).expect("UTF-8")
    }

    /// Scrapes from another thread while the controller runs.
    async fn scraped(address: SocketAddr) -> String {
        let client = std::thread::spawn(move || scrape(address));
        assert!(until(WAIT, || client.is_finished()).await, "answered");
        client.join().expect("the client thread")
    }

    /// The whole calls the budget would let a leader start now.
    fn hour_left(shared: &Shared<'_>) -> u64 {
        shared.budget.borrow().remaining(Instant::now(), true).0
    }

    /// How long after `start` each explanation started.
    fn started_after(cluster: &FakeCluster, start: Instant) -> Vec<Duration> {
        cluster
            .started
            .borrow()
            .iter()
            .map(|at| at.duration_since(start))
            .collect()
    }

    #[test]
    fn a_waiting_job_starts_when_its_call_is_due() {
        // 3600 calls an hour: a start allows 3 at once, then one a second.
        let options = with_endpoint(options(false, 3600));
        let (metrics, term) = (Metrics::default(), Term::unbounded());
        let built = Instant::now();
        let shared = shared_of(&options, &metrics, &term);
        let lease = FakeLease::new(None);
        let pods = crashing_pods(&["api-1", "api-2", "api-3", "api-4"]);
        let order = fingerprints(&jobs_of(&pods));
        let cluster = FakeCluster::new(pods, Explains::Take);
        let result = runtime().block_on(serve(&options, &lease, &cluster, &shared, None, async {
            assert!(
                until(WAIT, || cluster.jobs() == 4).await,
                "four explanations"
            );
        }));
        served(result);
        assert_eq!(started_jobs(&cluster), order, "in the order they settled");
        let after = started_after(&cluster, built);
        assert!(
            after[2] < ms(900),
            "the first three did not start at once: {after:?}"
        );
        assert!(
            after[3] >= Duration::from_secs(1),
            "the fourth did not wait for its call: {after:?}"
        );
        assert!(
            after[3] < Duration::from_secs(3),
            "the fourth waited too long: {after:?}"
        );
        assert_eq!(
            *cluster.found.borrow(),
            vec![(true, false); 4],
            "a job reached the slot without a call left"
        );
        assert_eq!(counter(&metrics, DROPPED_JOBS), 0);
        assert_eq!(gauge(&metrics.render(), QUEUE_LENGTH), Some(0));
    }

    #[test]
    fn a_cached_job_passes_the_waiting_ones() {
        let options = with_endpoint(options(false, 3600));
        let (metrics, term) = (Metrics::default(), Term::unbounded());
        let built = Instant::now();
        let shared = shared_of(&options, &metrics, &term);
        // The start burst is spent: the next call is due a second after the start.
        for _ in 0..START_BURST {
            shared
                .budget
                .borrow_mut()
                .take(Instant::now())
                .expect("a call of the burst");
        }
        let pods = crashing_pods(&["api-1", "api-2", "api-3"]);
        let order = fingerprints(&jobs_of(&pods));
        // The last to settle was explained recently.
        shared
            .dedup
            .borrow_mut()
            .put(&order[2], explanation(), None, Instant::now());
        let lease = FakeLease::new(None);
        let cluster = FakeCluster::new(pods, Explains::Done);
        let result = runtime().block_on(serve(&options, &lease, &cluster, &shared, None, async {
            assert!(
                until(WAIT, || cluster.jobs() == 3).await,
                "three explanations"
            );
        }));
        served(result);
        assert_eq!(
            started_jobs(&cluster),
            [order[2].clone(), order[0].clone(), order[1].clone()],
            "the cached job first, then the others in their order"
        );
        let after = started_after(&cluster, built);
        assert!(after[0] < ms(900), "the cached job waited: {after:?}");
        assert!(
            after[1] >= Duration::from_secs(1),
            "a job started without a call: {after:?}"
        );
    }

    #[test]
    fn a_full_waiting_queue_lets_the_oldest_out_through_the_slot() {
        // One call an hour, already spent: the budget waits for an hour.
        let options = with_endpoint(options(false, 1));
        let (metrics, term) = (Metrics::default(), Term::unbounded());
        let shared = shared_of(&options, &metrics, &term);
        shared
            .budget
            .borrow_mut()
            .take(Instant::now())
            .expect("the call of the hour");
        let names: Vec<String> = (0..QUEUE_LIMIT).map(|n| format!("api-{n:02}")).collect();
        let pods: Vec<Pod> = names.iter().map(|name| crashing(name)).collect();
        let order = fingerprints(&jobs_of(&pods));
        let lease = FakeLease::new(None);
        let cluster = FakeCluster::new(pods, Explains::Done);
        let result = runtime().block_on(serve(&options, &lease, &cluster, &shared, None, async {
            assert!(until(WAIT, || cluster.jobs() == 1).await, "one explanation");
            // Ten more passes of the tick: the other fifteen keep waiting.
            until(TEST_TICK * 10, || false).await;
        }));
        served(result);
        assert_eq!(
            started_jobs(&cluster),
            [order[0].clone()],
            "only the oldest goes out, to be skipped by the slot"
        );
        assert_eq!(gauge(&metrics.render(), QUEUE_LENGTH), Some(15));
        assert_eq!(
            counter(&metrics, DROPPED_JOBS),
            0,
            "no job was dropped at the tick"
        );
    }

    #[test]
    fn a_spent_daily_cap_takes_the_front_at_once() {
        let mut options = with_endpoint(options(false, 30));
        options.explain.as_mut().expect("settings").calls_per_day = 2;
        let (metrics, term) = (Metrics::default(), Term::unbounded());
        let built = Instant::now();
        let shared = shared_of(&options, &metrics, &term);
        for _ in 0..2 {
            shared
                .budget
                .borrow_mut()
                .take(Instant::now())
                .expect("a call of the day");
        }
        let pods = crashing_pods(&["api-1", "api-2", "api-3"]);
        let order = fingerprints(&jobs_of(&pods));
        let lease = FakeLease::new(None);
        let cluster = FakeCluster::new(pods, Explains::Take);
        let result = runtime().block_on(serve(&options, &lease, &cluster, &shared, None, async {
            assert!(
                until(WAIT, || cluster.jobs() == 3).await,
                "three explanations"
            );
        }));
        served(result);
        assert_eq!(started_jobs(&cluster), order, "in their order");
        let after = started_after(&cluster, built);
        assert!(
            after[2] < ms(900),
            "a job waited for a spent day: {after:?}"
        );
        assert_eq!(
            *cluster.found.borrow(),
            vec![(false, false); 3],
            "the budget refuses each one, to be skipped at once"
        );
    }

    #[test]
    fn a_step_down_sets_the_queue_gauge_to_zero() {
        let options = with_endpoint(options(true, 30));
        let (metrics, term) = (Metrics::default(), Term::closed());
        let shared = shared_of(&options, &metrics, &term);
        let lease = FakeLease::new(None);
        // The first job hangs in the slot, the second waits in the queue.
        let cluster = FakeCluster::new(crashing_pods(&["api-1", "api-2"]), Explains::Hang);
        let result = runtime().block_on(serve(&options, &lease, &cluster, &shared, None, async {
            assert!(
                until(WAIT, || gauge(&metrics.render(), QUEUE_LENGTH) == Some(1)).await,
                "one job queued behind the slot"
            );
            lease.renewing.set(true);
            lease.write(Some(OTHER));
            assert!(
                until(WAIT, || counter(&metrics, TO_STANDBY) == 1).await,
                "stepped down"
            );
            assert_eq!(gauge(&metrics.render(), QUEUE_LENGTH), Some(0));
        }));
        served(result);
        assert_eq!(gauge(&metrics.render(), QUEUE_LENGTH), Some(0));
        assert_eq!(cluster.jobs(), 1);
    }

    #[test]
    fn a_takeover_cuts_the_credit_to_the_burst() {
        // 3600 calls an hour, one a second: ten minutes as a process left 603 calls of credit.
        let options = with_endpoint(options(true, 3600));
        let (metrics, term) = (Metrics::default(), Term::closed());
        let shared = shared_of(&options, &metrics, &term);
        let earlier = Instant::now()
            .checked_sub(Duration::from_secs(600))
            .expect("an earlier instant");
        *shared.budget.borrow_mut() = Budget::new(3600, 200, earlier);
        assert!(hour_left(&shared) > 600, "the credit grew");
        let lease = FakeLease::new(None);
        let cluster = FakeCluster::new(Vec::new(), Explains::Done);
        let first_term = Cell::new(None);
        let standby = Cell::new(None);
        let second_term = Cell::new(None);
        let result = runtime().block_on(serve(&options, &lease, &cluster, &shared, None, async {
            assert!(
                until(WAIT, || counter(&metrics, TO_LEADER) == 1).await,
                "leading"
            );
            first_term.set(Some(hour_left(&shared)));
            // Another replica takes the Lease and keeps it while the credit grows again.
            lease.renewing.set(true);
            lease.write(Some(OTHER));
            assert!(
                until(WAIT, || counter(&metrics, TO_STANDBY) == 1).await,
                "stepped down"
            );
            assert!(until(WAIT, || hour_left(&shared) >= 5).await, "accrued");
            standby.set(Some(hour_left(&shared)));
            // It lets the Lease go, and this replica takes it over.
            lease.renewing.set(false);
            lease.write(None);
            assert!(
                until(WAIT, || counter(&metrics, TO_LEADER) == 2).await,
                "leading again"
            );
            second_term.set(Some(hour_left(&shared)));
        }));
        served(result);
        let (first, standby, second) = (first_term.get(), standby.get(), second_term.get());
        assert!(
            first.is_some_and(|calls| calls <= 3),
            "the first term start kept {first:?} calls"
        );
        assert!(standby.is_some_and(|calls| calls >= 5), "{standby:?}");
        assert!(
            second.is_some_and(|calls| calls <= 3),
            "the takeover kept {second:?} calls"
        );
    }

    #[test]
    fn a_standby_scrape_shows_at_most_the_burst_and_the_day_left() {
        let options = with_endpoint(options(true, 3600));
        let (metrics, term) = (Metrics::default(), Term::closed());
        let shared = shared_of(&options, &metrics, &term);
        // Ten minutes of credit, and two calls of the day spent.
        let earlier = Instant::now()
            .checked_sub(Duration::from_secs(600))
            .expect("an earlier instant");
        *shared.budget.borrow_mut() = Budget::new(3600, 200, earlier);
        for _ in 0..2 {
            shared
                .budget
                .borrow_mut()
                .take(Instant::now())
                .expect("a call");
        }
        let lease = FakeLease::new(Some(OTHER));
        lease.renewing.set(true);
        let cluster = FakeCluster::new(Vec::new(), Explains::Done);
        let text = RefCell::new(String::new());
        let result = runtime().block_on(async {
            let listener = TcpListener::bind("127.0.0.1:0").await.expect("a port");
            let address = listener.local_addr().expect("an address");
            serve(
                &options,
                &lease,
                &cluster,
                &shared,
                Some(&listener),
                async {
                    assert!(until(WAIT, || lease.gets.get() >= 2).await, "a standby");
                    text.replace(scraped(address).await);
                },
            )
            .await
        });
        served(result);
        let text = text.into_inner();
        assert!(!metrics.is_leading());
        assert_eq!(gauge(&text, HOUR_LEFT), Some(3), "{text}");
        assert_eq!(gauge(&text, DAY_LEFT), Some(198), "{text}");
        assert_eq!(cluster.watches.get(), 0, "a standby starts no watch");
    }

    #[test]
    fn a_leader_scrape_shows_the_whole_bucket_and_the_queue() {
        let options = with_endpoint(options(false, 3600));
        let (metrics, term) = (Metrics::default(), Term::unbounded());
        let shared = shared_of(&options, &metrics, &term);
        let earlier = Instant::now()
            .checked_sub(Duration::from_secs(600))
            .expect("an earlier instant");
        *shared.budget.borrow_mut() = Budget::new(3600, 200, earlier);
        let lease = FakeLease::new(None);
        let cluster = FakeCluster::new(Vec::new(), Explains::Done);
        let text = RefCell::new(String::new());
        let result = runtime().block_on(async {
            let listener = TcpListener::bind("127.0.0.1:0").await.expect("a port");
            let address = listener.local_addr().expect("an address");
            serve(
                &options,
                &lease,
                &cluster,
                &shared,
                Some(&listener),
                async {
                    assert!(until(WAIT, || metrics.is_ready()).await, "listed");
                    text.replace(scraped(address).await);
                },
            )
            .await
        });
        served(result);
        let text = text.into_inner();
        assert!(
            gauge(&text, HOUR_LEFT).is_some_and(|calls| calls >= 603),
            "{text}"
        );
        assert_eq!(gauge(&text, DAY_LEFT), Some(200), "{text}");
        assert_eq!(gauge(&text, QUEUE_LENGTH), Some(0), "{text}");
    }

    #[test]
    fn a_dry_run_shows_the_queue_and_no_budget() {
        // No endpoint: the request is logged, and there is no budget to show.
        let options = options(false, 30);
        let (metrics, term) = (Metrics::default(), Term::unbounded());
        let shared = shared_of(&options, &metrics, &term);
        let lease = FakeLease::new(None);
        let cluster = FakeCluster::new(crashing_pods(&["api-1"]), Explains::Done);
        let text = RefCell::new(String::new());
        let result = runtime().block_on(async {
            let listener = TcpListener::bind("127.0.0.1:0").await.expect("a port");
            let address = listener.local_addr().expect("an address");
            serve(
                &options,
                &lease,
                &cluster,
                &shared,
                Some(&listener),
                async {
                    assert!(until(WAIT, || cluster.jobs() == 1).await, "explained");
                    text.replace(scraped(address).await);
                },
            )
            .await
        });
        served(result);
        let text = text.into_inner();
        assert_eq!(gauge(&text, QUEUE_LENGTH), Some(0), "{text}");
        assert!(!text.contains("kausa_budget_calls_remaining"), "{text}");
    }

    /// Every watch lists in the pages of the research note, and the Event watch keeps its field
    /// selector on top (docs/research/2026-11-02-list-pages.md).
    #[test]
    fn every_watch_lists_in_small_pages() {
        assert_eq!(watcher_config().page_size, Some(LIST_PAGE_SIZE));
        let events = watcher_config().fields("type=Warning");
        assert_eq!(events.page_size, Some(LIST_PAGE_SIZE));
        assert_eq!(events.field_selector.as_deref(), Some("type=Warning"));
        assert!(LIST_PAGE_SIZE < watcher::Config::default().page_size.unwrap_or(u32::MAX));
    }

    // Acceptance tests for the breaker of docs/adr/0020-check-the-endpoint.md in the slot, written
    // before the code. They use, beside the API of explain.rs's own tests (`Shared::breaker`,
    // `explain::Next`, `explain::run` recording each call into the breaker):
    //
    // - `allowance` answers `Allowance::Wait { until: open_until }` while the breaker is open,
    //   before the budget; `admit` is unchanged, so a full queue lets its oldest job out, which
    //   `explain::run` skips as `endpoint_unavailable`;
    // - `lead` puts a `Next::Retry` in the delayed list and a `Next::Requeue` at the back of the
    //   queue through `enqueue` (at most `QUEUE_LIMIT`, the oldest dropped);
    // - the gauge `kausa_endpoint_state{state}`, set from the breaker at the top of each pass of
    //   `lead` with a model, and to `closed` on a standby and on a step-down.
    //
    // The fake cluster runs the real `explain::run` (`Explains::Real`) against a counting fake
    // model on localhost. The breaker is put in a state by recording calls at injected instants;
    // the script of a test may replace it between two calls, as a hold that ended would.

    use std::sync::Mutex;

    use crate::breaker::{Breaker, Call, State as BreakerState};

    const OPEN: &str = "kausa_endpoint_state{state=\"open\"}";
    const HALF_OPEN: &str = "kausa_endpoint_state{state=\"half_open\"}";
    const CLOSED: &str = "kausa_endpoint_state{state=\"closed\"}";
    const UNAVAILABLE: &str = "kausa_explanations_skipped_total{reason=\"endpoint_unavailable\"}";
    const ENDPOINT_SKIPS: &str = "kausa_explanations_skipped_total{reason=\"endpoint\"}";
    const RETRIED: &str = "kausa_explanations_retried_total";
    const CACHED: &str = "kausa_explanations_cached_total";

    /// A fake model that answers every request with `response` after `wait`, and counts them.
    /// Returns its base URL.
    fn fake_model(response: String, wait: Duration) -> (String, Arc<AtomicUsize>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("a local port");
        let url = format!("http://{}/v1", listener.local_addr().expect("an address"));
        let calls = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&calls);
        std::thread::spawn(move || {
            while let Ok((mut stream, _)) = listener.accept() {
                counted.fetch_add(1, Ordering::SeqCst);
                let mut request = Vec::new();
                let mut buffer = vec![0; 65536];
                loop {
                    let n = stream.read(&mut buffer).unwrap_or(0);
                    request.extend_from_slice(&buffer[..n]);
                    let text = String::from_utf8_lossy(&request);
                    if let Some(end) = text.find("\r\n\r\n") {
                        let length = text[..end]
                            .lines()
                            .find_map(|l| {
                                l.to_ascii_lowercase()
                                    .strip_prefix("content-length: ")
                                    .map(str::to_owned)
                            })
                            .and_then(|v| v.trim().parse::<usize>().ok())
                            .unwrap_or(0);
                        if request.len() >= end + 4 + length {
                            break;
                        }
                    }
                    if n == 0 {
                        break;
                    }
                }
                std::thread::sleep(wait);
                let _ = stream.write_all(response.as_bytes());
            }
        });
        (url, calls)
    }

    fn reply(status: &str, body: &str) -> String {
        format!(
            "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\
             connection: close\r\n\r\n{body}",
            body.len()
        )
    }

    /// A valid explanation, as the model would send it.
    fn answered() -> String {
        let content = json!({
            "summary": "deployment-1 crashes.",
            "cause": "container-1 exits.",
            "steps": ["Check the arguments."],
            "confidence": "low",
        })
        .to_string();
        let body = json!({"choices": [{"message": {"content": content}}]});
        reply("200 OK", &body.to_string())
    }

    fn unavailable_503() -> String {
        reply("503 Service Unavailable", "")
    }

    fn refused_401() -> String {
        reply("401 Unauthorized", "{}")
    }

    /// A chat completion with no content: the model refused.
    fn empty_completion() -> String {
        let body = json!({"choices": [{"message": {"content": null, "refusal": "no"}}]});
        reply("200 OK", &body.to_string())
    }

    /// The options with the fake model at `url`, logs and Events off.
    fn with_model(mut options: Options, url: &str) -> Options {
        let settings = options.explain.as_mut().expect("settings");
        settings.model = Some(
            ModelClient::new(url, None, true, Duration::from_secs(120)).expect("a model client"),
        );
        assert!(!settings.logs && !settings.events);
        options
    }

    fn earlier(seconds: u64) -> Instant {
        Instant::now()
            .checked_sub(Duration::from_secs(seconds))
            .expect("an earlier instant")
    }

    /// A breaker opened now by a configuration error: held for 60 s.
    fn held() -> Breaker {
        let mut breaker = Breaker::new();
        breaker.record(Call::Configuration { retry_after: None }, Instant::now());
        breaker
    }

    /// A breaker whose first hold ended a second ago: the next admitted job is the probe.
    fn probing() -> Breaker {
        let mut breaker = Breaker::new();
        breaker.record(Call::Configuration { retry_after: None }, earlier(61));
        breaker
    }

    /// A closed breaker after `n` transient failures.
    fn failing(n: usize) -> Breaker {
        let mut breaker = Breaker::new();
        for _ in 0..n {
            breaker.record(Call::Transient { retry_after: None }, Instant::now());
        }
        breaker
    }

    fn breaker_state(shared: &Shared<'_>) -> BreakerState {
        shared.breaker.borrow().state(Instant::now())
    }

    /// The three series of the endpoint gauge, in the order closed, half-open, open.
    fn endpoint_state(metrics: &Metrics) -> (Option<u64>, Option<u64>, Option<u64>) {
        let text = metrics.render();
        (
            gauge(&text, CLOSED),
            gauge(&text, HALF_OPEN),
            gauge(&text, OPEN),
        )
    }

    #[test]
    fn allowance_puts_the_breaker_before_the_budget() {
        let (metrics, term) = (Metrics::default(), Term::unbounded());
        let gated = with_endpoint(options(false, 30));
        let settings = gated.explain.as_ref().expect("settings");
        // Open: the gate holds until the probe is due, whatever the budget has left.
        let shared = shared_of(&gated, &metrics, &term);
        let now = Instant::now();
        shared.breaker.replace(held());
        let until = shared.breaker.borrow().open_until().expect("open");
        assert_eq!(allowance(settings, &shared, now), Allowance::Wait { until });
        for _ in 0..START_BURST {
            shared.budget.borrow_mut().take(now).expect("a call");
        }
        assert_eq!(allowance(settings, &shared, now), Allowance::Wait { until });
        // Half-open and closed: the budget's answer, Now, Wait or Never.
        for breaker in [probing(), failing(2)] {
            let shared = shared_of(&gated, &metrics, &term);
            let now = Instant::now();
            shared.breaker.replace(breaker);
            assert_eq!(allowance(settings, &shared, now), Allowance::Now);
            for _ in 0..START_BURST {
                shared.budget.borrow_mut().take(now).expect("a call");
            }
            assert_eq!(
                allowance(settings, &shared, now),
                shared.budget.borrow().check(now)
            );
            assert!(matches!(
                allowance(settings, &shared, now),
                Allowance::Wait { .. }
            ));
        }
        let mut day_spent = with_endpoint(options(false, 30));
        day_spent.explain.as_mut().expect("settings").calls_per_day = 0;
        let shared = shared_of(&day_spent, &metrics, &term);
        shared.breaker.replace(probing());
        assert!(matches!(
            allowance(day_spent.explain.as_ref().expect("settings"), &shared, now),
            Allowance::Never(_)
        ));
        // Without a model, no gate: dry-run makes no call.
        let dry = options(false, 30);
        let shared = shared_of(&dry, &metrics, &term);
        shared.breaker.replace(held());
        assert_eq!(
            allowance(dry.explain.as_ref().expect("settings"), &shared, now),
            Allowance::Now
        );
    }

    #[test]
    fn while_the_breaker_holds_a_full_queue_skips_its_oldest_once_per_pass_and_calls_nothing() {
        let (url, calls) = fake_model(answered(), Duration::ZERO);
        // 30 calls an hour: no call refills during the test, so any take would show.
        let options = with_model(options(false, 30), &url);
        let (metrics, term) = (Metrics::default(), Term::unbounded());
        let shared = shared_of(&options, &metrics, &term);
        shared.breaker.replace(held());
        // 17 at the first tick: one is dropped there, silently, and the slot skips the next.
        let names: Vec<String> = (0..=QUEUE_LIMIT).map(|n| format!("api-{n:02}")).collect();
        let pods: Vec<Pod> = names.iter().map(|name| crashing(name)).collect();
        let order = fingerprints(&jobs_of(&pods));
        let lease = FakeLease::new(None);
        let mut cluster = FakeCluster::new(pods, Explains::Real);
        cluster.gate = Arc::new(AtomicBool::new(false));
        cluster.later = vec![crashing("web-99")];
        let result = runtime().block_on(serve(&options, &lease, &cluster, &shared, None, async {
            assert!(
                until(WAIT, || counter(&metrics, UNAVAILABLE) == 1).await,
                "one skip"
            );
            // Ten more passes: 15 queued, nothing more is skipped.
            until(TEST_TICK * 10, || false).await;
            assert_eq!(counter(&metrics, UNAVAILABLE), 1, "a skip below 16");
            assert_eq!(gauge(&metrics.render(), QUEUE_LENGTH), Some(15));
            // One more incident fills the queue again: one more skip.
            cluster.gate.store(true, Ordering::SeqCst);
            assert!(
                until(WAIT, || counter(&metrics, UNAVAILABLE) == 2).await,
                "a second skip"
            );
            until(TEST_TICK * 10, || false).await;
        }));
        served(result);
        assert_eq!(counter(&metrics, UNAVAILABLE), 2);
        assert_eq!(counter(&metrics, DROPPED_JOBS), 1, "the tick dropped one");
        assert_eq!(
            started_jobs(&cluster),
            [order[1].clone(), order[2].clone()],
            "the slot skips the oldest each time"
        );
        assert_eq!(calls.load(Ordering::SeqCst), 0, "the model was called");
        assert_eq!(
            hour_left(&shared),
            START_BURST as u64,
            "the budget was taken"
        );
        assert_eq!(gauge(&metrics.render(), QUEUE_LENGTH), Some(15));
        assert_eq!(endpoint_state(&metrics), (Some(0), Some(0), Some(1)));
        assert_eq!(counter(&metrics, "kausa_model_calls_total"), 0);
    }

    #[test]
    fn while_the_breaker_holds_cached_jobs_are_served_out_of_order() {
        let (url, calls) = fake_model(answered(), Duration::ZERO);
        let options = with_model(options(false, 3600), &url);
        let (metrics, term) = (Metrics::default(), Term::unbounded());
        let shared = shared_of(&options, &metrics, &term);
        shared.breaker.replace(held());
        let pods = crashing_pods(&["api-1", "api-2", "api-3"]);
        let order = fingerprints(&jobs_of(&pods));
        shared
            .dedup
            .borrow_mut()
            .put(&order[2], explanation(), None, Instant::now());
        let lease = FakeLease::new(None);
        let cluster = FakeCluster::new(pods, Explains::Real);
        let result = runtime().block_on(serve(&options, &lease, &cluster, &shared, None, async {
            assert!(until(WAIT, || cluster.jobs() == 1).await, "one explanation");
            until(TEST_TICK * 10, || false).await;
        }));
        served(result);
        assert_eq!(started_jobs(&cluster), [order[2].clone()]);
        assert_eq!(counter(&metrics, CACHED), 1);
        assert_eq!(counter(&metrics, UNAVAILABLE), 0);
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        assert_eq!(gauge(&metrics.render(), QUEUE_LENGTH), Some(2));
        assert_eq!(breaker_state(&shared), BreakerState::Open);
    }

    #[test]
    fn a_configuration_error_skips_its_job_and_holds_the_others() {
        let (url, calls) = fake_model(refused_401(), Duration::ZERO);
        let options = with_model(options(false, 3600), &url);
        let (metrics, term) = (Metrics::default(), Term::unbounded());
        let shared = shared_of(&options, &metrics, &term);
        let pods = crashing_pods(&["api-1", "api-2", "api-3"]);
        let order = fingerprints(&jobs_of(&pods));
        let lease = FakeLease::new(None);
        let cluster = FakeCluster::new(pods, Explains::Real);
        let result = runtime().block_on(serve(&options, &lease, &cluster, &shared, None, async {
            assert!(
                until(WAIT, || counter(&metrics, ENDPOINT_SKIPS) == 1).await,
                "a skip"
            );
            until(TEST_TICK * 10, || false).await;
        }));
        served(result);
        assert_eq!(started_jobs(&cluster), [order[0].clone()]);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(
            counter(&metrics, RETRIED),
            0,
            "a configuration error was retried"
        );
        assert_eq!(breaker_state(&shared), BreakerState::Open);
        assert_eq!(endpoint_state(&metrics), (Some(0), Some(0), Some(1)));
        assert_eq!(gauge(&metrics.render(), QUEUE_LENGTH), Some(2));
    }

    #[test]
    fn probes_rotate_and_a_job_is_called_at_most_twice() {
        let (url, calls) = fake_model(unavailable_503(), Duration::ZERO);
        let options = with_model(options(false, 3600), &url);
        let (metrics, term) = (Metrics::default(), Term::unbounded());
        let shared = shared_of(&options, &metrics, &term);
        // Two transient failures already: the next one opens it.
        shared.breaker.replace(failing(2));
        let pods = crashing_pods(&["api-1", "api-2", "api-3"]);
        let order = fingerprints(&jobs_of(&pods));
        let lease = FakeLease::new(None);
        let cluster = FakeCluster::new(pods, Explains::Real);
        let states = Mutex::new(Vec::new());
        let result = runtime().block_on(serve(&options, &lease, &cluster, &shared, None, async {
            for requeued in 1..=3 {
                assert!(
                    until(WAIT, || counter(&metrics, RETRIED) == requeued).await,
                    "requeue {requeued}"
                );
                states
                    .lock()
                    .expect("the states")
                    .push(breaker_state(&shared));
                // The hold ends: the next admitted job is the probe.
                shared.breaker.replace(probing());
            }
            assert!(
                until(WAIT, || counter(&metrics, ENDPOINT_SKIPS) == 1).await,
                "the second failure of the first job"
            );
            until(TEST_TICK * 10, || false).await;
        }));
        served(result);
        assert_eq!(
            *states.lock().expect("the states"),
            [BreakerState::Open; 3],
            "a failed probe did not reopen it"
        );
        assert_eq!(
            started_jobs(&cluster),
            [
                order[0].clone(),
                order[1].clone(),
                order[2].clone(),
                order[0].clone()
            ],
            "three probes, three jobs; the first comes back from the back of the queue"
        );
        assert_eq!(calls.load(Ordering::SeqCst), 4);
        assert_eq!(counter(&metrics, RETRIED), 3);
        assert_eq!(counter(&metrics, ENDPOINT_SKIPS), 1);
        assert_eq!(gauge(&metrics.render(), QUEUE_LENGTH), Some(2));
    }

    #[test]
    fn a_closing_probe_drains_the_queue_in_order() {
        let (url, calls) = fake_model(answered(), Duration::ZERO);
        let options = with_model(options(false, 3600), &url);
        let (metrics, term) = (Metrics::default(), Term::unbounded());
        let shared = shared_of(&options, &metrics, &term);
        shared.breaker.replace(probing());
        let pods = crashing_pods(&["api-1", "api-2", "api-3"]);
        let order = fingerprints(&jobs_of(&pods));
        let lease = FakeLease::new(None);
        let cluster = FakeCluster::new(pods, Explains::Real);
        let result = runtime().block_on(serve(&options, &lease, &cluster, &shared, None, async {
            assert!(
                until(WAIT, || counter(
                    &metrics,
                    "kausa_model_calls_total{outcome=\"ok\"}"
                ) == 3)
                .await,
                "three explanations"
            );
            until(TEST_TICK * 2, || false).await;
        }));
        served(result);
        assert_eq!(started_jobs(&cluster), order, "in their order");
        assert_eq!(calls.load(Ordering::SeqCst), 3);
        assert_eq!(breaker_state(&shared), BreakerState::Closed);
        assert_eq!(endpoint_state(&metrics), (Some(1), Some(0), Some(0)));
        assert_eq!(gauge(&metrics.render(), QUEUE_LENGTH), Some(0));
        assert!(
            gauge(
                &metrics.render(),
                "kausa_model_last_success_timestamp_seconds"
            )
            .is_some_and(|t| t > 0)
        );
    }

    #[test]
    fn empty_completions_while_half_open_probe_each_job_and_never_open_it() {
        let (url, calls) = fake_model(empty_completion(), Duration::ZERO);
        let options = with_model(options(false, 3600), &url);
        let (metrics, term) = (Metrics::default(), Term::unbounded());
        let shared = shared_of(&options, &metrics, &term);
        shared.breaker.replace(probing());
        let pods = crashing_pods(&["api-1", "api-2", "api-3"]);
        let order = fingerprints(&jobs_of(&pods));
        let lease = FakeLease::new(None);
        let cluster = FakeCluster::new(pods, Explains::Real);
        let result = runtime().block_on(serve(&options, &lease, &cluster, &shared, None, async {
            assert!(
                until(WAIT, || counter(&metrics, ENDPOINT_SKIPS) == 3).await,
                "three skips"
            );
            until(TEST_TICK * 2, || false).await;
        }));
        served(result);
        assert_eq!(started_jobs(&cluster), order);
        assert_eq!(calls.load(Ordering::SeqCst), 3);
        assert_eq!(counter(&metrics, RETRIED), 0);
        assert_eq!(breaker_state(&shared), BreakerState::HalfOpen);
        assert_eq!(endpoint_state(&metrics), (Some(0), Some(1), Some(0)));
    }

    #[test]
    fn a_requeue_on_a_full_queue_drops_the_oldest_and_the_queue_never_exceeds_16() {
        // The probe is slow, so one more incident fills the queue while it runs.
        let (url, calls) = fake_model(unavailable_503(), Duration::from_millis(300));
        let options = with_model(options(false, 3600), &url);
        let (metrics, term) = (Metrics::default(), Term::unbounded());
        let shared = shared_of(&options, &metrics, &term);
        shared.breaker.replace(probing());
        let names: Vec<String> = (0..QUEUE_LIMIT).map(|n| format!("api-{n:02}")).collect();
        let pods: Vec<Pod> = names.iter().map(|name| crashing(name)).collect();
        let order = fingerprints(&jobs_of(&pods));
        let lease = FakeLease::new(None);
        let mut cluster = FakeCluster::new(pods, Explains::Real);
        cluster.gate = Arc::new(AtomicBool::new(false));
        cluster.later = vec![crashing("web-99")];
        let longest = Cell::new(0);
        let result = runtime().block_on(serve(&options, &lease, &cluster, &shared, None, async {
            assert!(
                until(WAIT, || calls.load(Ordering::SeqCst) == 1).await,
                "the probe started"
            );
            cluster.gate.store(true, Ordering::SeqCst);
            assert!(
                until(WAIT, || {
                    let length = gauge(&metrics.render(), QUEUE_LENGTH).unwrap_or(0);
                    longest.set(longest.get().max(length));
                    counter(&metrics, UNAVAILABLE) == 1
                })
                .await,
                "the full queue let its oldest out"
            );
            until(TEST_TICK * 10, || {
                let length = gauge(&metrics.render(), QUEUE_LENGTH).unwrap_or(0);
                longest.set(longest.get().max(length));
                false
            })
            .await;
        }));
        served(result);
        assert!(longest.get() <= QUEUE_LIMIT as u64, "{}", longest.get());
        assert_eq!(counter(&metrics, RETRIED), 1, "the probe was requeued");
        assert_eq!(
            counter(&metrics, DROPPED_JOBS),
            1,
            "the requeue dropped one"
        );
        assert_eq!(
            started_jobs(&cluster),
            [order[0].clone(), order[2].clone()],
            "the probe, then the oldest left after the drop of the second"
        );
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(gauge(&metrics.render(), QUEUE_LENGTH), Some(15));
    }

    #[test]
    fn the_breaker_survives_a_step_down_and_the_gauge_reads_closed_on_a_standby() {
        let (url, calls) = fake_model(answered(), Duration::ZERO);
        let options = with_model(options(true, 3600), &url);
        let (metrics, term) = (Metrics::default(), Term::closed());
        let shared = shared_of(&options, &metrics, &term);
        shared.breaker.replace(held());
        let lease = FakeLease::new(None);
        let cluster = FakeCluster::new(vec![crashing("api-1")], Explains::Real);
        let on_standby = Cell::new(None);
        let result = runtime().block_on(serve(&options, &lease, &cluster, &shared, None, async {
            assert!(
                until(WAIT, || counter(&metrics, OPEN) == 1).await,
                "the leader shows the breaker open"
            );
            // Another replica takes the Lease and dies: it is taken back after lease_duration.
            lease.write(Some(OTHER));
            assert!(
                until(WAIT, || counter(&metrics, TO_STANDBY) == 1).await,
                "stepped down"
            );
            on_standby.set(Some(endpoint_state(&metrics)));
            assert!(
                until(WAIT, || counter(&metrics, TO_LEADER) == 2).await,
                "a second term"
            );
            assert!(
                until(WAIT, || counter(&metrics, OPEN) == 1).await,
                "the second term shows the kept breaker"
            );
        }));
        served(result);
        assert_eq!(on_standby.get(), Some((Some(1), Some(0), Some(0))));
        assert_eq!(
            breaker_state(&shared),
            BreakerState::Open,
            "the breaker was reset"
        );
        assert_eq!(calls.load(Ordering::SeqCst), 0, "a term reset the breaker");
    }

    #[test]
    fn a_standby_shows_the_endpoint_closed() {
        let (url, _calls) = fake_model(answered(), Duration::ZERO);
        let options = with_model(options(true, 3600), &url);
        let (metrics, term) = (Metrics::default(), Term::closed());
        let shared = shared_of(&options, &metrics, &term);
        shared.breaker.replace(held());
        let lease = FakeLease::new(Some(OTHER));
        lease.renewing.set(true);
        let cluster = FakeCluster::new(vec![crashing("api-1")], Explains::Real);
        let result = runtime().block_on(serve(&options, &lease, &cluster, &shared, None, async {
            assert!(until(WAIT, || lease.gets.get() >= 4).await, "four reads");
        }));
        served(result);
        assert_eq!(cluster.jobs(), 0);
        assert_eq!(endpoint_state(&metrics), (Some(1), Some(0), Some(0)));
    }

    #[test]
    fn the_start_shows_the_endpoint_closed_and_its_last_success_only_with_a_model() {
        const LAST_SUCCESS: &str = "kausa_model_last_success_timestamp_seconds";
        let term = Term::unbounded();
        // Not explaining at all (no --endpoint and no --dry-run): the state alone, closed.
        let metrics = Metrics::default();
        let mut quiet = options(false, 30);
        quiet.explain = None;
        show_start(&metrics, &quiet, None, Instant::now());
        let text = metrics.render();
        assert_eq!(endpoint_state(&metrics), (Some(1), Some(0), Some(0)));
        assert_eq!(gauge(&text, QUEUE_LENGTH), None, "{text}");
        assert_eq!(gauge(&text, LAST_SUCCESS), None, "{text}");
        // A dry run: closed and the queue, no budget and no last success.
        let metrics = Metrics::default();
        let dry = options(false, 30);
        let shared = shared_of(&dry, &metrics, &term);
        show_start(&metrics, &dry, Some(&shared), Instant::now());
        let text = metrics.render();
        assert_eq!(endpoint_state(&metrics), (Some(1), Some(0), Some(0)));
        assert_eq!(gauge(&text, QUEUE_LENGTH), Some(0), "{text}");
        assert_eq!(gauge(&text, DAY_LEFT), None, "{text}");
        assert_eq!(gauge(&text, LAST_SUCCESS), None, "{text}");
        // With a model: closed, and the last success 0 before the first chat completion.
        let metrics = Metrics::default();
        let gated = with_endpoint(options(false, 30));
        let shared = shared_of(&gated, &metrics, &term);
        show_start(&metrics, &gated, Some(&shared), Instant::now());
        let text = metrics.render();
        assert_eq!(endpoint_state(&metrics), (Some(1), Some(0), Some(0)));
        assert_eq!(gauge(&text, QUEUE_LENGTH), Some(0), "{text}");
        assert_eq!(gauge(&text, DAY_LEFT), Some(200), "{text}");
        assert_eq!(gauge(&text, LAST_SUCCESS), Some(0), "{text}");
    }

    /// The options of `kausa run` with no flag: no model and no dry run, the `Detected` Events,
    /// the Deployment watch, no webhook, no Lease and no incidents.
    fn default_options() -> Options {
        let mut defaults = options(false, 30);
        defaults.explain = None;
        defaults.detected = Some("kausa".to_owned());
        defaults
    }

    #[test]
    fn the_start_shows_the_incident_counters_at_0_only_with_incidents_on() {
        let off = Metrics::default();
        show_start(&off, &default_options(), None, Instant::now());
        let on = Metrics::default();
        let with_incidents = Options {
            incidents: Some(INCIDENTS),
            ..default_options()
        };
        show_start(&on, &with_incidents, None, Instant::now());
        let (off, on) = (off.render(), on.render());
        // `kausa_incidents_total`, the settled incidents, is an older counter and stays.
        let names = metrics::INCIDENT_COUNTERS.map(|(name, _)| name);
        let of_incidents = |line: &str| names.iter().any(|name| line.contains(name));
        assert!(!off.lines().any(of_incidents), "{off}");
        let series: Vec<&str> = on
            .lines()
            .filter(|l| of_incidents(l) && !l.starts_with('#'))
            .collect();
        assert_eq!(
            series,
            [
                "kausa_incidents_refused_total{reason=\"schema\"} 0",
                "kausa_incidents_refused_total{reason=\"starting\"} 0",
                "kausa_incidents_refused_total{reason=\"table-full\"} 0",
                "kausa_incident_write_errors_total 0",
                "kausa_incidents_deleted_total{reason=\"age\"} 0",
                "kausa_incidents_deleted_total{reason=\"cap\"} 0",
                "kausa_incident_sweep_errors_total 0",
            ]
        );
        // Nothing else differs.
        let rest: Vec<&str> = on.lines().filter(|l| !of_incidents(l)).collect();
        assert_eq!(rest, off.lines().collect::<Vec<_>>());
    }

    #[test]
    fn the_start_shows_the_end_counters_at_0_only_with_the_end_report() {
        let render = |settings| {
            let metrics = Metrics::default();
            let options = Options {
                incidents: Some(settings),
                ..default_options()
            };
            show_start(&metrics, &options, None, Instant::now());
            metrics.render()
        };
        let off = render(INCIDENTS);
        let on = render(crate::incidents::Settings {
            report_end: true,
            outcome_window: crate::outcome::DEFAULT_WINDOW,
            ..INCIDENTS
        });
        let of_ends = |line: &str| {
            [end::ENDS, end::NOTIFICATIONS, end::LOST]
                .iter()
                .any(|name| line.contains(name))
        };
        assert!(!off.lines().any(of_ends), "{off}");
        let series = on.lines().filter(|l| of_ends(l) && !l.starts_with('#'));
        // 0029's point 6: 8 results, 2 × 4 outcomes and 2 kinds lost, each at 0.
        assert_eq!(series.clone().count(), 18, "{on}");
        assert!(series.clone().all(|l| l.ends_with(" 0")), "{on}");
        // Nothing else differs.
        let rest: Vec<&str> = on.lines().filter(|l| !of_ends(l)).collect();
        assert_eq!(rest, off.lines().collect::<Vec<_>>());
    }

    #[test]
    fn the_start_exposition_with_the_defaults_is_the_golden_file() {
        // Rendered by the code before incidents could be turned on, and kept byte for byte: a
        // feature that is off by default shows nothing new (tests/golden/metrics-start.prom).
        let golden = include_str!("../tests/golden/metrics-start.prom");
        let metrics = Metrics::default();
        show_start(&metrics, &default_options(), None, Instant::now());
        // A fixed version and prompt version, so that a release does not change the file.
        let version = concat!("version=\"", env!("CARGO_PKG_VERSION"), "\"");
        let prompt = format!("prompt_version=\"{}\"", prompt::PROMPT_VERSION);
        let text = metrics
            .render()
            .replace(version, "version=\"0.0.0-golden\"")
            .replace(&prompt, "prompt_version=\"0\"");
        if text != golden {
            panic!("the start exposition differs from tests/golden/metrics-start.prom:\n{text}");
        }
    }

    #[test]
    fn the_gate_that_holds_names_the_wait_and_only_the_budget_waits_for_budget() {
        let until = Instant::now() + Duration::from_secs(60);
        let wait = Allowance::Wait { until };
        let never = Allowance::Never("the daily call budget is spent");
        for (allowance, breaker, gate) in [
            (
                &wait,
                BreakerState::Open,
                Some(explain::ENDPOINT_UNAVAILABLE),
            ),
            (&wait, BreakerState::HalfOpen, Some(HOURLY_SPENT)),
            (&wait, BreakerState::Closed, Some(HOURLY_SPENT)),
            (&Allowance::Now, BreakerState::Closed, None),
            (&Allowance::Now, BreakerState::HalfOpen, None),
            (&never, BreakerState::Closed, None),
            (&never, BreakerState::HalfOpen, None),
        ] {
            assert_eq!(
                holding_gate(allowance, breaker),
                gate,
                "{allowance:?} {breaker:?}"
            );
        }
        assert_eq!(
            explain::ENDPOINT_UNAVAILABLE,
            "the model endpoint is unavailable"
        );
        assert_eq!(HOURLY_SPENT, "the hourly call budget is spent");
    }

    // Acceptance tests for v0.6's self-observability (no ADR), written before the code. They use:
    // - `Readiness::has_listed(&self, kind: Kind, watch: &WatchKey) -> bool`: whether `watch` of
    //   `kind` has sent `InitDone` in this term; it changes nothing;
    // - in `lead`, `kausa_watch_relists_total{watch}` counted on an `Init` of a watch that has
    //   listed in this term, and `kausa_watch_restarts_total{watch}` on an error that `forbidden`
    //   holds for, beside `kausa_watch_errors_total`;
    // - `OwnerLookup::cached(&self) -> usize` (src/owner.rs, 0 by default; `KubeLookup` returns
    //   the size of its cache) and `Dedup::count(&self) -> usize` (src/budget.rs);
    // - `explain::SKIP_REASONS: [&str; 5]`;
    // - `show_start` setting `kausa_build_info{version, prompt_version}` to 1 in every mode,
    //   `kausa_records{kind}` (pods, events and, unless --no-rollouts, deployments) and
    //   `kausa_owner_cache_entries` to 0, `kausa_dedup_cache_entries` to 0 with a model, and
    //   each counter with fixed labels to 0 for each value in the modes that can count it; the
    //   tick setting the records and the owner cache from the term, and the dedup gauge with a
    //   model; and `step_down` setting the records and the owner cache to 0, the dedup gauge
    //   left as it is.

    const RECORDS_OF_PODS: &str = "kausa_records{kind=\"pods\"}";
    const RECORDS_OF_EVENTS: &str = "kausa_records{kind=\"events\"}";
    const RECORDS_OF_DEPLOYMENTS: &str = "kausa_records{kind=\"deployments\"}";
    const OWNER_CACHE: &str = "kausa_owner_cache_entries";
    const DEDUP_ENTRIES: &str = "kausa_dedup_cache_entries";

    fn relists(metrics: &Metrics, watch: &str) -> u64 {
        counter(
            metrics,
            &format!("kausa_watch_relists_total{{watch=\"{watch}\"}}"),
        )
    }

    fn restarts(metrics: &Metrics, watch: &str) -> u64 {
        counter(
            metrics,
            &format!("kausa_watch_restarts_total{{watch=\"{watch}\"}}"),
        )
    }

    fn watch_errors(metrics: &Metrics, watch: &str) -> u64 {
        counter(
            metrics,
            &format!("kausa_watch_errors_total{{watch=\"{watch}\"}}"),
        )
    }

    #[test]
    fn has_listed_reads_which_watches_listed_and_changes_nothing() {
        let namespaces = ["a".to_owned(), "b".to_owned()];
        let mut readiness = Readiness::new(&namespaces, false);
        assert!(!readiness.has_listed(Kind::Pods, &ns("a")));
        assert!(
            !readiness.has_listed(Kind::Pods, &ns("a")),
            "asking listed it"
        );
        assert!(!readiness.listed(Kind::Pods, &ns("a")));
        assert!(readiness.has_listed(Kind::Pods, &ns("a")));
        assert!(!readiness.has_listed(Kind::Pods, &ns("b")));
        assert!(!readiness.has_listed(Kind::Events, &ns("a")));
        assert!(!readiness.has_listed(Kind::Pods, &CLUSTER));
        // Asking never makes kausa ready: three more watches must list.
        for (kind, watch) in [
            (Kind::Pods, ns("b")),
            (Kind::Events, ns("a")),
            (Kind::Events, ns("b")),
        ] {
            assert!(!readiness.has_listed(kind, &watch));
        }
        assert!(!readiness.listed(Kind::Pods, &ns("b")));
        assert!(!readiness.listed(Kind::Events, &ns("a")));
        assert!(readiness.listed(Kind::Events, &ns("b")));
    }

    /// The items of one kind's watches, each tagged with its watch; then they wait.
    type Script<K> = Vec<(WatchKey, Result<watcher::Event<K>, watcher::Error>)>;

    /// Watches that send scripted items and then wait, for one term. Counts the items taken.
    struct ScriptedCluster {
        pods: RefCell<Script<Pod>>,
        events: RefCell<Script<Event>>,
        deployments: RefCell<Script<Deployment>>,
        yielded: Arc<AtomicUsize>,
    }

    impl ScriptedCluster {
        fn new(pods: Script<Pod>, events: Script<Event>, deployments: Script<Deployment>) -> Self {
            Self {
                pods: RefCell::new(pods),
                events: RefCell::new(events),
                deployments: RefCell::new(deployments),
                yielded: Arc::new(AtomicUsize::new(0)),
            }
        }

        fn items(&self) -> usize {
            self.pods.borrow().len() + self.events.borrow().len() + self.deployments.borrow().len()
        }
    }

    fn script_watch<K: Send + 'static>(items: Script<K>, yielded: &Arc<AtomicUsize>) -> Watches<K> {
        let yielded = Arc::clone(yielded);
        let items = stream::iter(items).map(move |(watch, item)| {
            yielded.fetch_add(1, Ordering::SeqCst);
            (watch, Some(item))
        });
        stream::select_all([items.chain(stream::pending()).boxed()])
    }

    impl Cluster for ScriptedCluster {
        type Lookup = NoLookup;

        fn watch(&self, _namespaces: &[String], rollouts: bool) -> Watched {
            Watched {
                pods: script_watch(self.pods.take(), &self.yielded),
                events: script_watch(self.events.take(), &self.yielded),
                deployments: rollouts.then(|| script_watch(self.deployments.take(), &self.yielded)),
            }
        }

        fn lookup(&self) -> NoLookup {
            NoLookup
        }

        fn explain<'a>(
            &'a self,
            _job: Work,
            _settings: &'a Settings,
            _shared: &'a Shared<'_>,
        ) -> Explaining<'a> {
            unreachable!("these tests explain nothing")
        }
    }

    /// The scripts one after the other.
    fn chain<K>(scripts: Vec<Script<K>>) -> Script<K> {
        scripts.into_iter().flatten().collect()
    }

    /// A list of `objects` by `watch`: `Init`, one `InitApply` each, `InitDone`.
    fn list<K>(watch: &WatchKey, objects: Vec<K>) -> Script<K> {
        std::iter::once(watcher::Event::Init)
            .chain(objects.into_iter().map(watcher::Event::InitApply))
            .chain(std::iter::once(watcher::Event::InitDone))
            .map(|event| (watch.clone(), Ok(event)))
            .collect()
    }

    /// Options that only watch: no explanation, no Lease.
    fn watching(namespaces: &[&str], rollouts: bool) -> Options {
        let mut options = options(false, 30);
        options.explain = None;
        options.namespaces = namespaces.iter().map(|n| (*n).to_owned()).collect();
        options.rollouts = rollouts;
        options
    }

    /// Runs one term of the controller over `cluster` until it has taken every scripted item,
    /// and a few ticks more; fails if the term ends.
    fn lead_through(options: &Options, cluster: &ScriptedCluster, metrics: &Metrics) {
        let total = cluster.items();
        runtime().block_on(async {
            tokio::select! {
                result = lead(options, cluster, None, None, None, metrics, TEST_TICK) => {
                    let Err(error) = result;
                    match error {
                        RunError::Failure(error) => panic!("the term ended: {error}"),
                        RunError::Output(error) => panic!("the log failed: {error}"),
                    }
                }
                taken = async {
                    let taken = until(WAIT, || {
                        cluster.yielded.load(Ordering::SeqCst) >= total
                    })
                    .await;
                    tokio::time::sleep(TEST_TICK * 3).await;
                    taken
                } => assert!(taken, "the scripted items were not taken"),
            }
        });
    }

    #[test]
    fn a_list_after_the_first_of_its_watch_in_a_term_counts_as_a_relist() {
        let p1 = || vec![pod("shop", "p1")];
        let error = || {
            (
                CLUSTER,
                Err::<watcher::Event<Pod>, _>(watcher::Error::InitialListFailed(api_error(500))),
            )
        };
        // The Pod watches: the namespaces, the script and the relists expected.
        let cases: Vec<(&str, Vec<&str>, Script<Pod>, u64)> = vec![
            ("one list", vec![], list(&CLUSTER, p1()), 0),
            (
                "a second list",
                vec![],
                chain(vec![list(&CLUSTER, p1()), list(&CLUSTER, p1())]),
                1,
            ),
            (
                "three lists",
                vec![],
                chain(vec![
                    list(&CLUSTER, p1()),
                    list(&CLUSTER, vec![]),
                    list(&CLUSTER, p1()),
                ]),
                2,
            ),
            (
                "the first list of each namespace",
                vec!["a", "b"],
                chain(vec![list(&ns("a"), vec![]), list(&ns("b"), vec![])]),
                0,
            ),
            (
                "a second list of one namespace",
                vec!["a", "b"],
                chain(vec![
                    list(&ns("a"), vec![]),
                    list(&ns("b"), vec![]),
                    list(&ns("a"), vec![]),
                ]),
                1,
            ),
            (
                "a first list that failed before its end",
                vec![],
                chain(vec![
                    vec![(CLUSTER, Ok(watcher::Event::Init)), error()],
                    list(&CLUSTER, p1()),
                ]),
                0,
            ),
        ];
        for (case, namespaces, pods, expected) in cases {
            let options = watching(&namespaces, true);
            let watches = |n: &[&str]| -> Vec<WatchKey> {
                if n.is_empty() {
                    vec![CLUSTER]
                } else {
                    n.iter().map(|n| ns(n)).collect()
                }
            };
            let events = watches(&namespaces)
                .iter()
                .flat_map(|w| list(w, Vec::<Event>::new()))
                .collect();
            let deployments = watches(&namespaces)
                .iter()
                .flat_map(|w| list(w, Vec::<Deployment>::new()))
                .collect();
            let cluster = ScriptedCluster::new(pods, events, deployments);
            let metrics = Metrics::default();
            lead_through(&options, &cluster, &metrics);
            assert_eq!(relists(&metrics, "pods"), expected, "{case}");
            assert_eq!(relists(&metrics, "events"), 0, "{case}");
            assert_eq!(relists(&metrics, "deployments"), 0, "{case}");
            assert!(metrics.is_ready(), "{case}: every watch listed");
        }
        // The event and Deployment watches count theirs under their own label.
        let cluster = ScriptedCluster::new(
            list(&CLUSTER, Vec::<Pod>::new()),
            chain(vec![
                list(&CLUSTER, Vec::<Event>::new()),
                list(&CLUSTER, vec![]),
            ]),
            chain(vec![
                list(&CLUSTER, Vec::<Deployment>::new()),
                list(&CLUSTER, vec![]),
                list(&CLUSTER, vec![]),
            ]),
        );
        let metrics = Metrics::default();
        lead_through(&watching(&[], true), &cluster, &metrics);
        assert_eq!(relists(&metrics, "pods"), 0);
        assert_eq!(relists(&metrics, "events"), 1);
        assert_eq!(relists(&metrics, "deployments"), 2);
    }

    #[test]
    fn an_expired_watch_counts_a_relist_and_no_error() {
        fn gone<K>() -> (WatchKey, Result<watcher::Event<K>, watcher::Error>) {
            (
                CLUSTER,
                Err(watcher::Error::WatchError(status(410, "Expired"))),
            )
        }
        // Each watch lists, its resource version expires, and it lists again.
        let cluster = ScriptedCluster::new(
            chain(vec![
                list(&CLUSTER, vec![]),
                vec![gone()],
                list(&CLUSTER, vec![]),
            ]),
            chain(vec![
                list(&CLUSTER, vec![]),
                vec![gone()],
                list(&CLUSTER, vec![]),
            ]),
            chain(vec![
                list(&CLUSTER, vec![]),
                vec![gone()],
                list(&CLUSTER, vec![]),
            ]),
        );
        let metrics = Metrics::default();
        lead_through(&watching(&[], true), &cluster, &metrics);
        for watch in ["pods", "events", "deployments"] {
            assert_eq!(watch_errors(&metrics, watch), 0, "{watch}");
            assert_eq!(relists(&metrics, watch), 1, "{watch}");
            assert_eq!(restarts(&metrics, watch), 0, "{watch}");
        }
        // Any other status in the watch, and a refusal in any shape, is still an error.
        for code in [0, 403, 500] {
            assert!(
                !expired(&watcher::Error::WatchError(status(code, "Other"))),
                "{code}"
            );
        }
        for error in forbidden_errors() {
            assert!(!expired(&error), "{error}");
        }
    }

    #[test]
    fn a_refused_watch_counts_a_restart_beside_its_error() {
        // A case: its name, the error and the restarts it counts.
        type Case = (&'static str, fn() -> watcher::Error, u64);
        let cases: [Case; 5] = [
            (
                "list refused",
                || watcher::Error::InitialListFailed(api_error(403)),
                1,
            ),
            (
                "watch start refused",
                || watcher::Error::WatchStartFailed(api_error(403)),
                1,
            ),
            (
                "watch refused",
                || watcher::Error::WatchError(status(403, "Forbidden")),
                1,
            ),
            (
                "open watch refused",
                || watcher::Error::WatchFailed(api_error(403)),
                1,
            ),
            (
                "server error",
                || watcher::Error::InitialListFailed(api_error(500)),
                0,
            ),
        ];
        assert_eq!(
            forbidden_errors().len(),
            4,
            "every shape of a refusal is a case"
        );
        for (case, error, expected) in cases {
            assert_eq!(forbidden(&error()), expected == 1, "{case}");
            // Each watch lists, then fails once with the error.
            let cluster = ScriptedCluster::new(
                chain(vec![list(&CLUSTER, vec![]), vec![(CLUSTER, Err(error()))]]),
                chain(vec![list(&CLUSTER, vec![]), vec![(CLUSTER, Err(error()))]]),
                chain(vec![list(&CLUSTER, vec![]), vec![(CLUSTER, Err(error()))]]),
            );
            let metrics = Metrics::default();
            lead_through(&watching(&[], true), &cluster, &metrics);
            for watch in ["pods", "events", "deployments"] {
                assert_eq!(watch_errors(&metrics, watch), 1, "{case}: {watch}");
                assert_eq!(restarts(&metrics, watch), expected, "{case}: {watch}");
                assert_eq!(relists(&metrics, watch), 0, "{case}: {watch}");
            }
        }
        // A refusal that repeats counts each restart.
        let refused = || {
            (
                CLUSTER,
                Err(watcher::Error::WatchStartFailed(api_error(403))),
            )
        };
        let cluster = ScriptedCluster::new(
            chain(vec![list(&CLUSTER, vec![]), vec![refused(), refused()]]),
            list(&CLUSTER, vec![]),
            list(&CLUSTER, vec![]),
        );
        let metrics = Metrics::default();
        lead_through(&watching(&[], true), &cluster, &metrics);
        assert_eq!(restarts(&metrics, "pods"), 2);
        assert_eq!(watch_errors(&metrics, "pods"), 2);
        assert_eq!(restarts(&metrics, "events"), 0);
    }

    #[test]
    fn the_start_shows_build_info_zero_records_and_the_zero_series_of_each_mode() {
        use crate::notify::{self, Format};

        let term = Term::unbounded();
        let build_info = format!(
            "kausa_build_info{{version=\"{}\",prompt_version=\"3\"}} 1\n",
            env!("CARGO_PKG_VERSION")
        );
        let notifying = |mut options: Options| {
            let url = notify::check_url("https://hooks.example.com/a/b", &Format::Json, false)
                .expect("a valid URL");
            options.notify = Some(Notify {
                notifier: Notifier::new(url, Format::Json, None, false).expect("a client"),
                max_per_hour: notify::DEFAULT_MAX_PER_HOUR,
                dedup_ttl: Duration::from_secs(3600),
            });
            options
        };
        let no_rollouts = |mut options: Options| {
            options.rollouts = false;
            options
        };
        // Each mode, and what it can count: a model (--endpoint without --dry-run), explanations
        // (--endpoint or --dry-run), notifications (--notify-url-file) and the Lease.
        let modes: Vec<(&str, Options, bool, bool, bool, bool)> = vec![
            ("watching", watching(&[], true), false, false, false, false),
            (
                "watching, notifications",
                notifying(watching(&[], true)),
                false,
                false,
                true,
                false,
            ),
            (
                "watching, --no-rollouts",
                watching(&[], false),
                false,
                false,
                false,
                false,
            ),
            ("dry run", options(false, 30), false, true, false, false),
            (
                "dry run, --no-rollouts",
                no_rollouts(options(false, 30)),
                false,
                true,
                false,
                false,
            ),
            (
                "model",
                with_endpoint(options(false, 30)),
                true,
                true,
                false,
                false,
            ),
            (
                "model, notifications, --no-rollouts",
                no_rollouts(notifying(with_endpoint(options(false, 30)))),
                true,
                true,
                true,
                false,
            ),
            (
                "lease, dry run",
                options(true, 30),
                false,
                true,
                false,
                true,
            ),
            (
                "lease, model, notifications",
                notifying(with_endpoint(options(true, 30))),
                true,
                true,
                true,
                true,
            ),
        ];
        for (mode, options, model, explaining, notifies, lease) in modes {
            let settings = options.explain.as_ref();
            assert_eq!(settings.is_some(), explaining, "{mode}");
            assert_eq!(settings.is_some_and(|s| s.model.is_some()), model, "{mode}");
            assert_eq!(options.notify.is_some(), notifies, "{mode}");
            assert_eq!(options.leader_lease.is_some(), lease, "{mode}");
            let rollouts = options.rollouts;
            let metrics = Metrics::default();
            let shared = settings.map(|_| shared_of(&options, &metrics, &term));
            show_start(&metrics, &options, shared.as_ref(), Instant::now());
            let text = metrics.render();
            let zero_if = |shown: bool| shown.then_some(0u64);

            // Build info, always, one sample.
            assert!(text.contains(&build_info), "{mode}: {text}");
            assert_eq!(
                text.lines()
                    .filter(|l| l.starts_with("kausa_build_info"))
                    .count(),
                1,
                "{mode}: {text}"
            );
            // Records and the owner cache: 0 before the first term; deployments only with the
            // Deployment watch.
            assert_eq!(gauge(&text, RECORDS_OF_PODS), Some(0), "{mode}: {text}");
            assert_eq!(gauge(&text, RECORDS_OF_EVENTS), Some(0), "{mode}: {text}");
            assert_eq!(
                gauge(&text, RECORDS_OF_DEPLOYMENTS),
                zero_if(rollouts),
                "{mode}: {text}"
            );
            assert_eq!(gauge(&text, OWNER_CACHE), Some(0), "{mode}: {text}");
            // The deduplication cache only with a model.
            assert_eq!(
                gauge(&text, DEDUP_ENTRIES),
                zero_if(model),
                "{mode}: {text}"
            );

            // The watch counters, always, one series per watch.
            for name in [
                "kausa_watch_errors_total",
                "kausa_watch_relists_total",
                "kausa_watch_restarts_total",
            ] {
                for (watch, shown) in [("pods", true), ("events", true), ("deployments", rollouts)]
                {
                    assert_eq!(
                        gauge(&text, &format!("{name}{{watch=\"{watch}\"}}")),
                        zero_if(shown),
                        "{mode}: {name} {watch}: {text}"
                    );
                }
                assert!(!text.contains(&format!("\n{name} 0\n")), "{mode}: {text}");
            }
            // The other counters with fixed labels: one 0 series per value in the modes that can
            // count them, the unlabelled 0 line otherwise.
            let model_calls = ["ok", "error", "invalid"];
            let notifications = ["sent", "failed", "dropped", "capped"];
            let changes = ["leader", "standby"];
            for (name, label, values, shown) in [
                (
                    "kausa_model_calls_total",
                    "outcome",
                    &model_calls[..],
                    model,
                ),
                (
                    "kausa_explanations_skipped_total",
                    "reason",
                    &explain::SKIP_REASONS[..],
                    explaining,
                ),
                (
                    "kausa_notifications_total",
                    "outcome",
                    &notifications[..],
                    notifies,
                ),
                ("kausa_leadership_changes_total", "to", &changes[..], lease),
            ] {
                for value in values {
                    assert_eq!(
                        gauge(&text, &format!("{name}{{{label}=\"{value}\"}}")),
                        zero_if(shown),
                        "{mode}: {name} {value}: {text}"
                    );
                }
                assert_eq!(
                    text.contains(&format!("\n{name} 0\n")),
                    !shown,
                    "{mode}: {name}: {text}"
                );
                let series = text
                    .lines()
                    .filter(|l| l.starts_with(&format!("{name}{{")))
                    .count();
                assert_eq!(
                    series,
                    if shown { values.len() } else { 0 },
                    "{mode}: {name}"
                );
            }
        }
    }

    #[test]
    fn the_tick_shows_the_records_and_owner_cache_and_a_step_down_zeroes_them() {
        for rollouts in [true, false] {
            let mut options = with_endpoint(options(true, 30));
            options.rollouts = rollouts;
            let (metrics, term) = (Metrics::default(), Term::closed());
            let shared = shared_of(&options, &metrics, &term);
            let lease = FakeLease::new(None);
            // Two incidents, both explained and remembered in the deduplication cache.
            let cluster = FakeCluster::new(crashing_pods(&["api-1", "api-2"]), Explains::Remember);
            let leading = RefCell::new(String::new());
            let result =
                runtime().block_on(serve(&options, &lease, &cluster, &shared, None, async {
                    assert!(
                        until(WAIT, || {
                            let text = metrics.render();
                            gauge(&text, RECORDS_OF_PODS) == Some(2)
                                && gauge(&text, DEDUP_ENTRIES) == Some(2)
                        })
                        .await,
                        "the tick showed the two Pods and the two cached explanations"
                    );
                    leading.replace(metrics.render());
                    // Another replica takes the Lease and keeps renewing it.
                    lease.renewing.set(true);
                    lease.write(Some(OTHER));
                    assert!(
                        until(WAIT, || counter(&metrics, TO_STANDBY) == 1).await,
                        "stepped down"
                    );
                }));
            served(result);
            let leading = leading.into_inner();
            let deployments = rollouts.then_some(0u64);
            assert_eq!(gauge(&leading, RECORDS_OF_EVENTS), Some(0), "{leading}");
            assert_eq!(
                gauge(&leading, RECORDS_OF_DEPLOYMENTS),
                deployments,
                "{leading}"
            );
            assert_eq!(
                gauge(&leading, OWNER_CACHE),
                Some(u64::try_from(FAKE_CACHED).expect("small")),
                "{leading}"
            );
            assert_eq!(shared.dedup.borrow().count(), 2);
            // A standby holds no record and no owner cache; the deduplication cache is kept.
            let text = metrics.render();
            assert_eq!(gauge(&text, RECORDS_OF_PODS), Some(0), "{text}");
            assert_eq!(gauge(&text, RECORDS_OF_EVENTS), Some(0), "{text}");
            assert_eq!(gauge(&text, RECORDS_OF_DEPLOYMENTS), deployments, "{text}");
            assert_eq!(gauge(&text, OWNER_CACHE), Some(0), "{text}");
            assert_eq!(gauge(&text, DEDUP_ENTRIES), Some(2), "{text}");
        }
    }

    #[test]
    fn a_new_term_lists_its_watches_again_without_counting_a_relist() {
        let options = options(true, 10);
        let (metrics, term) = (Metrics::default(), Term::closed());
        let shared = shared_of(&options, &metrics, &term);
        let lease = FakeLease::new(None);
        let cluster = FakeCluster::new(crashing_pods(&["api-1", "api-2"]), Explains::Done);
        let result = runtime().block_on(serve(&options, &lease, &cluster, &shared, None, async {
            assert!(
                until(WAIT, || metrics.is_ready()).await,
                "the first term listed"
            );
            let first = cluster.yielded.load(Ordering::SeqCst);
            // Another replica takes the Lease and dies: it is taken back after lease_duration.
            lease.write(Some(OTHER));
            assert!(
                until(WAIT, || counter(&metrics, TO_LEADER) == 2).await,
                "a second term"
            );
            assert!(
                until(WAIT, || cluster.yielded.load(Ordering::SeqCst) >= 2 * first).await,
                "the second term listed"
            );
            tokio::time::sleep(TEST_TICK * 3).await;
        }));
        served(result);
        assert_eq!(cluster.watches.get(), 2, "two terms' watches");
        for watch in ["pods", "events", "deployments"] {
            assert_eq!(relists(&metrics, watch), 0, "{watch}");
        }
    }

    // docs/adr/0028-incident-resource-and-remediation-report.md, point 3: what a settled fact
    // keeps for its Incident, from the records of the tick that emits it.

    const POD_UID: &str = "0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0";
    const OWNER_UID: &str = "1f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0";

    /// The one incident of `state` at a tick, and its fact with incidents off and on, from the
    /// options `lead` passes: `run`'s options leave them off.
    fn facts_of(state: &State) -> (Fact, Fact) {
        let now = Timestamp::now();
        let mut tracker = Tracker::new(SignedDuration::ZERO);
        let (incidents, _) = state.tick(&mut tracker, now);
        assert_eq!(incidents.len(), 1);
        let incident = &incidents[0];
        let facts = || fact::statement(incident, 1).facts;
        let mut options = options(false, 10);
        let off = state.fact(incident, facts(), &options, now);
        options.incidents = Some(INCIDENTS);
        let on = state.fact(incident, facts(), &options, now);
        assert_eq!(on.incident.as_ref().expect("the data").settled_at, now);
        // The data is the only difference.
        assert_eq!(
            Fact {
                incident: None,
                ..on.clone()
            },
            off
        );
        (off, on)
    }

    fn about(fact: &Fact) -> (&About, bool) {
        let data = fact.incident.as_ref().expect("the data");
        (&data.about, data.owner_lookup_failed)
    }

    #[test]
    fn a_fact_keeps_its_incident_data_only_with_incidents_on() {
        use k8s_openapi::apimachinery::pkg::apis::meta::v1::OwnerReference;
        let uid = |text| crate::record::Uid::parse(text);
        // `D001`, a Pod of a ReplicaSet: its UID, its controller's kind and UID, and the
        // ReplicaSet's name, from the Pod's records; the lookup worked, then failed.
        let mut pod = crashing("checkout-7fffb9bf5c-x1y2z");
        pod.metadata.uid = Some(POD_UID.into());
        pod.metadata.owner_references = Some(vec![OwnerReference {
            api_version: "apps/v1".into(),
            kind: "ReplicaSet".into(),
            name: "checkout-7fffb9bf5c".into(),
            uid: OWNER_UID.into(),
            controller: Some(true),
            ..OwnerReference::default()
        }]);
        let sample = About::Sample {
            pod_uid: uid(POD_UID),
            controller: Some(report::Controller {
                kind: report::ControllerKind::ReplicaSet,
                uid: uid(OWNER_UID),
                replica_set: Some("checkout-7fffb9bf5c".into()),
            }),
        };
        for (failed, counted) in [(false, 0), (true, 1)] {
            let calls = Rc::new(Cell::new(0));
            let mut state = State::default();
            let event = watcher::Event::Apply(pod.clone());
            if failed {
                block_on(state.on_pod(&CLUSTER, event, &CountingLookup(calls.clone())))
            } else {
                block_on(state.on_pod(&CLUSTER, event, &Parents))
            }
            .expect("the log is written");
            assert_eq!(calls.get(), counted);
            let (off, on) = facts_of(&state);
            assert_eq!(off.incident, None);
            assert_eq!(about(&on), (&sample, failed));
        }

        // `D008`, a failed Job whose lookup failed: the Event's entry keeps the failure, with
        // incidents off too, and the data names the Job.
        let mut event = event_about(
            ("batch/v1", "Job", "nightly-29000000"),
            "BackoffLimitExceeded",
        );
        event.regarding.as_mut().expect("regarding").uid = Some(OWNER_UID.into());
        let mut state = State::default();
        let calls = Rc::new(Cell::new(0));
        block_on(state.on_event(
            &CLUSTER,
            watcher::Event::Apply(event),
            &CountingLookup(calls.clone()),
        ))
        .expect("the log is written");
        assert_eq!(calls.get(), 1);
        let (_, _, lookup_failed) = state.events.values().next().expect("the Event is kept");
        assert!(lookup_failed);
        let (off, on) = facts_of(&state);
        assert_eq!(off.incident, None);
        let regarding = About::Regarding {
            kind: Some("Job"),
            name: Some("nightly-29000000".into()),
            uid: MaybeUid::Uid(uid(OWNER_UID).expect("a UID")),
        };
        assert_eq!(about(&on), (&regarding, true));

        // `D011`, a ReplicaSet whose lookup worked; the fixture's UID is not one.
        let event = event_about(
            ("apps/v1", "ReplicaSet", "checkout-7fffb9bf5c"),
            "FailedCreate",
        );
        let mut state = State::default();
        block_on(state.on_event(&CLUSTER, watcher::Event::Apply(event), &Parents))
            .expect("the log is written");
        let (_, _, lookup_failed) = state.events.values().next().expect("the Event is kept");
        assert!(!lookup_failed);
        let (_, on) = facts_of(&state);
        let regarding = About::Regarding {
            kind: Some("ReplicaSet"),
            name: Some("checkout-7fffb9bf5c".into()),
            uid: MaybeUid::NotAUid,
        };
        assert_eq!(about(&on), (&regarding, false));

        // `D014`: the Deployment's generation and revision, from its record.
        let mut state = State::default();
        on_deployment(
            &mut state,
            &CLUSTER,
            watcher::Event::Apply(deployment("shop", "checkout", true)),
        );
        let (off, on) = facts_of(&state);
        assert_eq!(off.incident, None);
        let rollout = About::Deployment {
            generation: Some(2),
            revision: Some(3),
        };
        assert_eq!(about(&on), (&rollout, false));
    }

    #[test]
    fn the_data_names_the_record_the_sample_was_taken_from_when_two_share_a_name() {
        use k8s_openapi::apimachinery::pkg::apis::meta::v1::OwnerReference;
        // While a relist is open, the old record of a Pod deleted in a watch gap sits beside its
        // replacement of the same name: here the old one crashes and the new one runs.
        const OLD: &str = "2f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0";
        const NEW: &str = "3f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0";
        const OLD_RS: &str = "4f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0";
        const NEW_RS: &str = "5f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0";
        let of = |mut pod: Pod, uid: &str, rs_uid: &str| {
            pod.metadata.uid = Some(uid.into());
            pod.metadata.owner_references = Some(vec![OwnerReference {
                api_version: "apps/v1".into(),
                kind: "ReplicaSet".into(),
                name: "checkout-7fffb9bf5c".into(),
                uid: rs_uid.into(),
                controller: Some(true),
                ..OwnerReference::default()
            }]);
            pod
        };
        let name = "checkout-7fffb9bf5c-x1y2z";
        let old = of(crashing(name), OLD, OLD_RS);
        let new = of(pod("shop", name), NEW, NEW_RS);
        let uid = |text| crate::record::Uid::parse(text);
        let sample = About::Sample {
            pod_uid: uid(OLD),
            controller: Some(report::Controller {
                kind: report::ControllerKind::ReplicaSet,
                uid: uid(OLD_RS),
                replica_set: Some("checkout-7fffb9bf5c".into()),
            }),
        };
        // Each map has its own order: both orders of arrival, many times.
        for run in 0..128 {
            let mut state = State::default();
            let pods = if run % 2 == 0 {
                [old.clone(), new.clone()]
            } else {
                [new.clone(), old.clone()]
            };
            for pod in pods {
                on_pod(&mut state, &CLUSTER, watcher::Event::Apply(pod));
            }
            assert_eq!(state.pods.len(), 2);
            let (_, on) = facts_of(&state);
            assert_eq!(about(&on), (&sample, true), "run {run}");
        }
    }

    /// The report of kurita's Remediations on.
    const REPORT: crate::incidents::Settings = crate::incidents::Settings {
        report_remediations: true,
        ..INCIDENTS
    };

    const KURITA: &str = "/apis/kurita.fedeam.com/";

    /// `lead` with the fact path of `options` and a webhook never reached, against a fake API
    /// server whose lists of Remediations answer `code` and whose other requests hang, for
    /// `run_for` once the first request about Remediations came (with the report on, within
    /// `WAIT`; with it off, from the start), closing the term at that request when `close` holds: the paths of
    /// the requests, those about Remediations sent before the term closed, and the metrics.
    fn lead_with_remediations(
        options: &Options,
        code: u16,
        close: bool,
        run_for: Duration,
    ) -> (Vec<String>, usize, Metrics) {
        use crate::incidents::tests::{Answer, api_server, client, failure, sent};
        let (url, requests) = api_server(move |request| {
            if request.path.starts_with(KURITA) && !request.path.contains("watch=true") {
                failure(code)
            } else {
                Answer::Hang
            }
        });
        // Every watch of kausa's own lists, so kausa is Ready.
        let keys: Vec<WatchKey> = if options.namespaces.is_empty() {
            vec![CLUSTER]
        } else {
            options.namespaces.iter().map(|n| ns(n)).collect()
        };
        let pods = keys
            .iter()
            .flat_map(|k| list(k, Vec::<Pod>::new()))
            .collect();
        let events = keys
            .iter()
            .flat_map(|k| list(k, Vec::<Event>::new()))
            .collect();
        let deployments = keys
            .iter()
            .flat_map(|k| list(k, Vec::<Deployment>::new()))
            .collect();
        let cluster = ScriptedCluster::new(pods, events, deployments);
        let (metrics, term) = (Metrics::default(), Term::unbounded());
        let notifier = crate::notify::tests::nowhere();
        let outbox = Outbox::new(notifier, Duration::ZERO, 30, &metrics, &term);
        let kurita = || {
            sent(&requests)
                .iter()
                .filter(|r| r.path.starts_with(KURITA))
                .count()
        };
        let before_close = runtime().block_on(async {
            let client = client(&url);
            let incidents = incidents_of(&client, options, &metrics);
            let reporter = reporter(
                &client,
                options,
                Some(&outbox),
                incidents.as_ref(),
                &metrics,
                &term,
            )
            .expect("a reporter");
            let leading = lead(
                options,
                &cluster,
                None,
                Some(&reporter),
                Some(&outbox),
                &metrics,
                TEST_TICK,
            );
            let watching = async {
                // With the report off, no request about Remediations is waited for.
                let report = options.incidents.is_some_and(|s| s.report_remediations);
                let limit = if report { WAIT } else { Duration::ZERO };
                let _ = until(limit, || kurita() >= 1).await;
                let before_close = kurita();
                if close {
                    term.close();
                }
                tokio::time::sleep(run_for).await;
                before_close
            };
            tokio::select! {
                result = leading => {
                    let Err(error) = result;
                    match error {
                        RunError::Failure(error) => panic!("the term ended: {error}"),
                        RunError::Output(error) => panic!("the log failed: {error}"),
                    }
                }
                before_close = watching => before_close,
            }
        });
        let paths = sent(&requests).into_iter().map(|r| r.path).collect();
        drop(outbox);
        (paths, before_close, metrics)
    }

    fn report_on(namespaces: &[&str]) -> Options {
        Options {
            incidents: Some(REPORT),
            ..watching(namespaces, false)
        }
    }

    #[test]
    fn with_the_report_off_nothing_is_asked_about_remediations() {
        // Incidents on and a webhook (the outbox), the report off; and incidents off.
        for incidents in [Some(INCIDENTS), None] {
            let off = Options {
                incidents,
                ..watching(&[], false)
            };
            let (paths, _, metrics) =
                lead_with_remediations(&off, 404, false, Duration::from_millis(300));
            // With incidents on, the sweep's list of Incidents was sent: the server was reached.
            assert_eq!(!paths.is_empty(), incidents.is_some(), "{paths:?}");
            assert!(paths.iter().all(|p| !p.starts_with(KURITA)), "{paths:?}");
            assert!(!metrics.render().contains("remediation"));
        }
    }

    /// The watch of Remediations is not a readiness watch and no watch counter counts it.
    fn assert_untouched(metrics: &Metrics) {
        assert!(metrics.is_ready());
        let rendered = metrics.render();
        for counter in [
            "kausa_watch_relists_total",
            "kausa_watch_restarts_total",
            "kausa_watch_errors_total",
        ] {
            for watch in ["pods", "events", "deployments", "remediations"] {
                assert_eq!(
                    metrics.counter(counter, &[("watch", watch)]),
                    0,
                    "{counter}"
                );
            }
        }
        assert!(!rendered.contains("watch=\"remediations\""), "{rendered}");
    }

    #[test]
    fn a_missing_or_refused_source_leaves_kausa_ready_and_its_counters_untouched() {
        for code in [404, 403] {
            for namespaces in [&[][..], &["shop", "pay"][..]] {
                let (paths, _, metrics) = lead_with_remediations(
                    &report_on(namespaces),
                    code,
                    false,
                    Duration::from_millis(1500),
                );
                let kurita: Vec<&String> = paths.iter().filter(|p| p.starts_with(KURITA)).collect();
                // Listed, and listed again after the named wait.
                assert!(kurita.len() >= 2 * namespaces.len().max(1), "{kurita:?}");
                for path in &kurita {
                    let scoped = namespaces.iter().any(|n| {
                        path.starts_with(&format!(
                            "/apis/kurita.fedeam.com/v1alpha1/namespaces/{n}/remediations?"
                        ))
                    });
                    let cluster =
                        path.starts_with("/apis/kurita.fedeam.com/v1alpha1/remediations?");
                    assert!(
                        if namespaces.is_empty() {
                            cluster
                        } else {
                            scoped
                        },
                        "{path}"
                    );
                }
                assert_untouched(&metrics);
                let rendered = metrics.render();
                assert!(
                    rendered.contains("\nkausa_remediation_source_ready 0\n"),
                    "{rendered}"
                );
                let state = metrics.counter(
                    crate::remediations::IGNORED,
                    &[("reason", "incident-unknown")],
                );
                assert_eq!(state, 0);
            }
        }
    }

    #[test]
    fn the_end_of_the_term_stops_the_watch_of_remediations() {
        // Open, the source missing is listed again after 1 then 2 seconds.
        let (paths, _, _) =
            lead_with_remediations(&report_on(&[]), 404, false, Duration::from_millis(2500));
        let open = paths.iter().filter(|p| p.starts_with(KURITA)).count();
        assert!(open >= 2, "{paths:?}");
        // Closed at the first list, nothing more is asked.
        let (paths, before_close, _) =
            lead_with_remediations(&report_on(&[]), 404, true, Duration::from_millis(2500));
        let closed = paths.iter().filter(|p| p.starts_with(KURITA)).count();
        assert_eq!(before_close, 1, "{paths:?}");
        assert_eq!(closed, before_close, "{paths:?}");
    }

    #[test]
    fn a_lower_message_waits_for_a_detected_one_and_is_never_taken_with_the_report_off() {
        use crate::notify::LowEnqueued;
        use crate::notify::tests::{detected_for, nowhere, outbox, remediation_for};
        let rt = crate::incidents::tests::runtime();
        let _guard = rt.enter();
        let metrics = Metrics::default();
        let outbox = outbox(nowhere(), &metrics, crate::notify::tests::TTL);
        let now = tokio::time::Instant::now();
        assert!(matches!(
            outbox.enqueue_low(remediation_for("a"), now),
            Ok(LowEnqueued::Queued)
        ));
        outbox.enqueue(detected_for("b")).expect("the log");
        // Off, only the `detected` message is taken.
        let first = next_message(&outbox, None, false, now).expect("the log");
        assert!(matches!(first, Some(Message::Ranked(Outgoing::Message(_)))));
        assert!(
            next_message(&outbox, None, false, now)
                .expect("the log")
                .is_none()
        );
        assert_eq!(outbox.low_queue().len(), 1);
        // On, the lower message comes once no other waits.
        outbox.enqueue(detected_for("c")).expect("the log");
        let order: Vec<&str> = std::iter::from_fn(|| {
            next_message(&outbox, None, true, now)
                .expect("the log")
                .map(|m| match m {
                    Message::Ranked(_) => "ranked",
                    Message::Low(_) => "low",
                })
        })
        .collect();
        assert_eq!(order, ["ranked", "low"]);
    }

    #[test]
    fn the_lower_classes_are_sent_with_either_report_and_a_webhook() {
        let rt = runtime();
        let _guard = rt.enter();
        let (metrics, term) = (Metrics::default(), Term::unbounded());
        let notifier = webhook_never_reached();
        let outbox = Outbox::new(&notifier, Duration::ZERO, 30, &metrics, &term);
        for (remediations, end, webhook, low) in [
            (false, false, true, false),
            (true, false, true, true),
            (false, true, true, true),
            (true, true, true, true),
            (false, true, false, false),
            (true, false, false, false),
        ] {
            let incidents = Incidents::new(
                crate::incidents::tests::client("http://127.0.0.1:9"),
                crate::incidents::Settings {
                    report_remediations: remediations,
                    report_end: end,
                    outcome_window: crate::outcome::DEFAULT_WINDOW,
                    ..INCIDENTS
                },
                &metrics,
            );
            let outbox = webhook.then_some(&outbox);
            let reporter = Reporter {
                writer: None,
                outbox,
                incidents: Some(&incidents),
                metrics: &metrics,
                term: &term,
            };
            assert_eq!(
                reports_low(Some(&reporter), outbox),
                low,
                "{remediations} {end} {webhook}"
            );
            // The source gauge stays with the remediation report alone.
            assert_eq!(
                reports_remediations(Some(&reporter), outbox),
                remediations && webhook
            );
        }
    }

    /// A lookup whose forced reads each hold for the next of `holds` (`None`: no answer ever;
    /// none left: no wait), and then fill the entry of their name with the ReplicaSet of
    /// `incidents::tests::web_pod` and revision 1, fresh from then on.
    #[derive(Default)]
    struct HeldReads {
        holds: RefCell<VecDeque<Option<Duration>>>,
        starts: RefCell<Vec<tokio::time::Instant>>,
        ends: RefCell<Vec<tokio::time::Instant>>,
        filled: RefCell<HashMap<(String, String), Instant>>,
    }

    impl HeldReads {
        fn holding(holds: &[Option<Duration>]) -> Self {
            Self {
                holds: RefCell::new(holds.iter().copied().collect()),
                ..Self::default()
            }
        }
    }

    impl OwnerLookup for HeldReads {
        async fn controller_of(
            &self,
            _hop: Hop,
            namespace: &str,
            name: &str,
        ) -> Result<Option<OwnerRef>, String> {
            Err(format!("unexpected owner lookup of {namespace}/{name}"))
        }

        fn read(&self, namespace: &str, name: &str) -> Option<crate::outcome::Read> {
            let filled = self.filled.borrow();
            let at = filled.get(&(namespace.to_owned(), name.to_owned()))?;
            let uid = Uid::parse("00000000-0000-4000-8000-000000000004").expect("a UID");
            Some(crate::outcome::Read {
                filled_at: *at,
                fresh: true,
                answer: Ok(Some((uid, 1))),
            })
        }

        async fn force_replica_set(&self, namespace: &str, name: &str) {
            self.starts.borrow_mut().push(tokio::time::Instant::now());
            let hold = self.holds.borrow_mut().pop_front();
            match hold {
                Some(Some(hold)) => tokio::time::sleep(hold).await,
                Some(None) => std::future::pending::<()>().await,
                None => {}
            }
            let now = tokio::time::Instant::now();
            self.ends.borrow_mut().push(now);
            self.filled
                .borrow_mut()
                .insert((namespace.to_owned(), name.to_owned()), now.into_std());
        }
    }

    /// What `serve_reads` saw: the facts written, and each check's verdict with when it came.
    struct ServedReads {
        facts: usize,
        verdicts: Vec<(table::Slot, Verdict, Duration)>,
    }

    /// Runs `slot` for `run_for` as `lead` runs its read slot: started before each `select!`,
    /// polled as one of its branches, beside a fact slot whose writes take 100 ms each and a tick
    /// of 1 second at which, with `incidents`, the checks tick and then list the slot's names.
    /// The checks read the paused clock.
    async fn serve_reads<'a, L: OwnerLookup>(
        slot: &mut ReadSlot<'a>,
        lookup: &'a L,
        incidents: Option<&Incidents<'_>>,
        pods: &ByOwner<'_>,
        run_for: Duration,
    ) -> ServedReads {
        let start = tokio::time::Instant::now();
        let end = tokio::time::sleep(run_for);
        let mut end = pin!(end);
        let mut ticker = tokio::time::interval(Duration::from_secs(1));
        let mut writing: Option<Pin<Box<tokio::time::Sleep>>> = None;
        let mut served = ServedReads {
            facts: 0,
            verdicts: Vec::new(),
        };
        loop {
            if writing.is_none() {
                writing = Some(Box::pin(tokio::time::sleep(Duration::from_millis(100))));
            }
            slot.start(lookup, tokio::time::Instant::now(), |index| {
                incidents.is_none_or(|incidents| incidents.checks_slot(index))
            });
            tokio::select! {
                () = &mut end => return served,
                () = async { writing.as_mut().expect("armed").await } => {
                    writing = None;
                    served.facts += 1;
                }
                () = slot.wait(), if slot.waits() => {}
                _ = ticker.tick() => {
                    if let Some(incidents) = incidents
                        && incidents.checking()
                    {
                        let now = tokio::time::Instant::now();
                        let ended = incidents.tick_checks(
                            pods,
                            &CacheReads(lookup),
                            |_| None,
                            now.into_std(),
                        );
                        served
                            .verdicts
                            .extend(ended.into_iter().map(|(s, v)| (s, v, now - start)));
                        let listed = incidents.listed(
                            pods,
                            &CacheReads(lookup),
                            slot.last(),
                            slot.in_flight(),
                        );
                        slot.list(listed);
                    }
                }
            }
        }
    }

    fn paused() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .start_paused(true)
            .build()
            .expect("a runtime")
    }

    fn names(slots: std::ops::Range<usize>) -> Vec<Listed> {
        slots
            .map(|slot| (slot, "shop".to_owned(), format!("web-{slot}")))
            .collect()
    }

    /// Asserts that each start is `READ_SPACING` or more after the one before it.
    fn assert_spaced(starts: &[tokio::time::Instant]) {
        for pair in starts.windows(2) {
            let gap = pair[1] - pair[0];
            assert!(gap >= READ_SPACING, "{gap:?}");
        }
    }

    #[test]
    fn the_names_of_a_check_that_ended_outside_the_tick_are_never_read() {
        paused().block_on(async {
            let lookup = HeldReads::default();
            let mut slot = ReadSlot::new();
            // Slot 1's check ended between two ticks, its names still listed; slot 2's goes on.
            slot.list(vec![
                (1, "shop".to_owned(), "web-a".to_owned()),
                (1, "shop".to_owned(), "web-b".to_owned()),
                (2, "shop".to_owned(), "api-a".to_owned()),
            ]);
            slot.start(&lookup, tokio::time::Instant::now(), |index| index == 2);
            assert_eq!(slot.in_flight(), Some((2, "shop", "api-a")));
            slot.wait().await;
            assert_eq!(lookup.starts.borrow().len(), 1);
            // The last check ended too: the names left are dropped, and nothing is waited for.
            slot.list(names(0..16));
            tokio::time::advance(READ_SPACING).await;
            slot.start(&lookup, tokio::time::Instant::now(), |_| false);
            assert_eq!(slot.in_flight(), None);
            assert!(!slot.waits());
            assert_eq!(lookup.starts.borrow().len(), 1);
        });
    }

    #[test]
    fn the_read_slot_starts_its_gets_at_least_312_5_ms_apart_also_after_the_loop_was_held() {
        paused().block_on(async {
            let lookup = HeldReads::default();
            let mut slot = ReadSlot::new();
            // With nothing listed, as without the end report, it waits for nothing and starts
            // nothing.
            slot.start(&lookup, tokio::time::Instant::now(), |_| true);
            assert!(!slot.waits());
            assert!(lookup.starts.borrow().is_empty());
            slot.list(names(0..5));
            let pods = ByOwner::default();
            // Answers come at once: each start waits for the spacing, and no longer.
            serve_reads(&mut slot, &lookup, None, &pods, Duration::from_secs(3)).await;
            let starts = lookup.starts.borrow().clone();
            assert_eq!(starts.len(), 5);
            assert_spaced(&starts);
            for pair in starts.windows(2) {
                assert!(pair[1] - pair[0] < READ_SPACING + Duration::from_millis(2));
            }
            assert_eq!(slot.last(), Some(4));
            // Within the spacing, the next start is refused, even with the slot free.
            slot.list(names(5..8));
            let now = tokio::time::Instant::now();
            slot.start(&lookup, now, |_| true);
            slot.wait().await;
            assert_eq!(lookup.starts.borrow().len(), 6);
            slot.start(
                &lookup,
                now + READ_SPACING - Duration::from_millis(1),
                |_| true,
            );
            assert_eq!(slot.in_flight(), None);
            // The run loop held for 3 seconds, polling nothing: the next start comes when it is
            // polled again, and the one after it the spacing later, not in a burst.
            tokio::time::advance(Duration::from_secs(3)).await;
            let held_until = tokio::time::Instant::now();
            serve_reads(&mut slot, &lookup, None, &pods, Duration::from_secs(2)).await;
            let starts = lookup.starts.borrow().clone();
            assert_eq!(starts.len(), 8);
            assert_spaced(&starts);
            assert!(starts[6] - held_until < Duration::from_millis(2));
            assert_eq!(slot.last(), Some(7));
            assert!(!slot.waits());
        });
    }

    #[test]
    fn answers_held_2_3_and_4_seconds_hold_the_read_slot_and_never_the_fact_slot() {
        paused().block_on(async {
            let second = Duration::from_secs(1);
            let lookup =
                HeldReads::holding(&[Some(2 * second), Some(3 * second), Some(4 * second)]);
            let mut slot = ReadSlot::new();
            slot.list(names(0..3));
            let pods = ByOwner::default();
            let start = tokio::time::Instant::now();
            let served = serve_reads(&mut slot, &lookup, None, &pods, 12 * second).await;
            let at = |instants: &[tokio::time::Instant]| -> Vec<Duration> {
                instants.iter().map(|i| *i - start).collect()
            };
            // One `get` at a time: each starts when the one before ends, past the spacing.
            assert_eq!(at(&lookup.starts.borrow()), [0, 2, 5].map(|s| s * second));
            assert_eq!(at(&lookup.ends.borrow()), [2, 5, 9].map(|s| s * second));
            assert_eq!(slot.last(), Some(2));
            // The fact slot wrote one fact every 100 ms all along (invariant 6).
            assert!(served.facts >= 119, "{}", served.facts);
        });
    }

    #[test]
    fn a_get_unanswered_past_5_seconds_ends_failed_at_the_lookup_timeout() {
        use crate::incidents::tests::{Answer, api_server, client};
        let (url, _requests) = api_server(|_| Answer::Hang);
        paused().block_on(async {
            let options = Options {
                incidents: Some(INCIDENTS),
                ..watching(&[], false)
            };
            let lookup = KubeCluster::new(client(&url), &options).lookup();
            let mut slot = ReadSlot::new();
            slot.list(vec![(3, "shop".to_owned(), "web-7d4b9c6f5".to_owned())]);
            let pods = ByOwner::default();
            let before = OWNER_LOOKUP_TIMEOUT - Duration::from_millis(100);
            let served = serve_reads(&mut slot, &lookup, None, &pods, before).await;
            assert_eq!(slot.in_flight(), Some((3, "shop", "web-7d4b9c6f5")));
            assert!(served.facts >= 48, "{}", served.facts);
            serve_reads(&mut slot, &lookup, None, &pods, Duration::from_millis(200)).await;
            // Ended at the timeout, a failure, which fills the entry the check reads.
            assert_eq!((slot.in_flight(), slot.last()), (None, Some(3)));
            let read = lookup.read("shop", "web-7d4b9c6f5").expect("an entry");
            assert_eq!(read.answer, Err(()));
        });
    }

    #[test]
    fn a_baseline_not_taken_900_seconds_after_acceptance_ends_not_checkable() {
        use crate::detect::Detection::CrashLoop;
        use crate::incidents::tests::{accepted, client, metrics, web_pod};
        use crate::remediation::Action::RolloutUndo;
        let checking = crate::incidents::Settings {
            report_remediations: true,
            report_end: true,
            ..INCIDENTS
        };
        let (pod, top) = web_pod();
        let pods = ByOwner::new([(&pod, &top)]);
        // A `get` that never answers: read once, never again, and `not-checkable` at 900 s.
        // One answered in 2 seconds: the baseline completes, and nothing ends at 900 s.
        for (hold, verdict) in [
            (None, Some(Verdict::NotCheckable)),
            (Some(Duration::from_secs(2)), None),
        ] {
            paused().block_on(async {
                let incidents = Incidents::new(client("http://192.0.2.1"), checking, metrics());
                incidents.table_mut().begin_term();
                let (undo, _) = accepted(&incidents, 0, CrashLoop, RolloutUndo);
                let t0 = tokio::time::Instant::now();
                assert_eq!(incidents.start_checks(|| &pods, t0.into_std()), []);
                let lookup = HeldReads::holding(&[hold]);
                let mut slot = ReadSlot::new();
                let run_for = crate::outcome::BASELINE_DEADLINE + Duration::from_secs(5);
                let served =
                    serve_reads(&mut slot, &lookup, Some(&incidents), &pods, run_for).await;
                assert_eq!(lookup.starts.borrow().len(), 1);
                match verdict {
                    Some(verdict) => {
                        let [(slot, ended, at)] = served.verdicts[..] else {
                            panic!("{:?}", served.verdicts);
                        };
                        assert_eq!((slot, ended), (undo, verdict));
                        let deadline = crate::outcome::BASELINE_DEADLINE;
                        assert!(at >= deadline && at < deadline + Duration::from_secs(1));
                        assert!(!incidents.checking());
                    }
                    None => {
                        assert!(served.verdicts.is_empty(), "{:?}", served.verdicts);
                        assert!(incidents.checking());
                    }
                }
            });
        }
    }
}
