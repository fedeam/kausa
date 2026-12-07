//! The two messages of the end of an incident (docs/adr/0029-incident-end-report.md, points 4
//! and 8): `closed`, that kausa stopped counting the signal of one of its Incidents, and
//! `outcome`, whether the typed change of an accepted action was seen within a window.
//!
//! Each is built only from the table's [`Entry`] of kausa's own Incident and kausa's own values:
//! fixed words, integers and times. Nothing of a Remediation reaches them but the action and the
//! `proposedAt` that 0028's checks let out. Their fields are private, and the bodies are built by
//! `notification.rs`.

use std::time::Duration;

use k8s_openapi::jiff::Timestamp;

use crate::detect::Detection;
use crate::incident_resource::table::{Accepted, Entry};
use crate::metrics::Metrics;
use crate::notify::{LowOutcome, LowType};
use crate::outcome::{Acting, Verdict};
use crate::remediation::Action;

/// `remediation.result` and `outcome.result_of_record`: kurita only proposes.
pub(crate) const RESULT_OF_RECORD: &str = "proposed";
/// The most Pods `closed.pods_now` says.
pub(crate) const MAX_PODS_NOW: usize = 1_000_000;

/// The counters of `metrics::END_COUNTERS` (point 6), only with 0029's flags.
pub(crate) const ENDS: &str = "kausa_incident_ends_total";
pub(crate) const NOTIFICATIONS: &str = "kausa_end_notifications_total";
pub(crate) const LOST: &str = "kausa_incident_ends_lost_total";
/// The `result` of `kausa_incident_ends_total{kind="closed"}` for a closing that matched no
/// Incident.
pub(crate) const NO_INCIDENT: &str = "no-incident";
/// The line of point 7, logged at most once an hour, of closings and checks dropped before they
/// happened.
pub(crate) const LOST_LINE: &str = "incident end lost";

/// Sets each series of `metrics::END_COUNTERS` at 0, so that all are shown from the start (point
/// 6): 3 + 5 results, 2 × 4 outcomes and 2 kinds lost, 18 series.
pub(crate) fn start_counters(metrics: &Metrics) {
    for result in How::ALL.map(How::as_str).into_iter().chain([NO_INCIDENT]) {
        metrics.add(ENDS, &[("kind", "closed"), ("result", result)], 0);
    }
    for verdict in Verdict::ALL {
        metrics.add(
            ENDS,
            &[("kind", "outcome"), ("result", verdict.as_str())],
            0,
        );
    }
    for kind in [LowType::Closed, LowType::Outcome] {
        for outcome in LowOutcome::ALL {
            metrics.add(
                NOTIFICATIONS,
                &[("type", kind.as_str()), ("outcome", outcome.as_str())],
                0,
            );
        }
        metrics.add(LOST, &[("kind", kind.as_str())], 0);
    }
}

/// How an incident was closed (point 1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum How {
    StoppedObserving,
    /// A watch that covers the Incident's namespace dropped its records on a `403` after the last
    /// signal.
    SourceLost,
}

impl How {
    pub(crate) const ALL: [How; 2] = [How::StoppedObserving, How::SourceLost];

    pub(crate) fn as_str(self) -> &'static str {
        match self {
            How::StoppedObserving => "stopped-observing",
            How::SourceLost => "source-lost",
        }
    }
}

/// What a closing counts on (point 1's table), fixed by the detection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Basis {
    State,
    RecentState,
    Event,
}

impl Basis {
    #[cfg(test)]
    pub(crate) const ALL: [Basis; 3] = [Basis::State, Basis::RecentState, Basis::Event];

    /// The basis of `detection`; `D008`, a terminal fact, has none and never closes.
    pub(crate) fn of(detection: Detection) -> Option<Basis> {
        use Detection::*;
        match detection {
            CrashLoop | ImagePull | OutOfMemory | ContainerCreate | Unschedulable
            | RolloutStalled => Some(Basis::State),
            PodEvicted => Some(Basis::RecentState),
            ProbeFailure | VolumeFailure | SandboxCreate | PodCreate | ClaimProvisioning
            | AutoscalerMetrics => Some(Basis::Event),
            JobFailed => None,
        }
    }

    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Basis::State => "state",
            Basis::RecentState => "recent-state",
            Basis::Event => "event",
        }
    }
}

/// What kausa holds of kurita's record for the Incident (`remediation.recorded`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Recorded {
    /// A record that passed 0028's checks: its action and `proposedAt`.
    Yes(Action, Timestamp),
    /// The report is on and kausa holds no such record.
    No,
    /// The report is off.
    NotRead,
    /// 0028's gauge of the `remediations` watch is 0.
    SourceMissing,
}

impl Recorded {
    /// The four values of `remediation.recorded`, `Yes` with an invented record.
    #[cfg(test)]
    pub(crate) const ALL: [Recorded; 4] = [
        Recorded::Yes(Action::None, Timestamp::UNIX_EPOCH),
        Recorded::No,
        Recorded::NotRead,
        Recorded::SourceMissing,
    ];

    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Recorded::Yes(..) => "yes",
            Recorded::No => "no",
            Recorded::NotRead => "not-read",
            Recorded::SourceMissing => "source-missing",
        }
    }
}

/// The fields every message about an Incident starts with, from kausa's own entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct About {
    detection: Detection,
    api_version: String,
    kind: String,
    namespace: String,
    name: String,
    fingerprint: String,
    first_seen: Timestamp,
}

impl About {
    fn of(entry: &Entry) -> About {
        let target = entry.target();
        About {
            detection: entry.detection(),
            api_version: target.api_version().to_owned(),
            kind: target.kind().to_owned(),
            namespace: entry.namespace().to_owned(),
            name: target.name().to_owned(),
            fingerprint: entry.fingerprint(),
            first_seen: entry.first_seen(),
        }
    }

    pub(crate) fn detection(&self) -> Detection {
        self.detection
    }

    pub(crate) fn api_version(&self) -> &str {
        &self.api_version
    }

    pub(crate) fn kind(&self) -> &str {
        &self.kind
    }

    pub(crate) fn namespace(&self) -> &str {
        &self.namespace
    }

    pub(crate) fn name(&self) -> &str {
        &self.name
    }

    pub(crate) fn fingerprint(&self) -> &str {
        &self.fingerprint
    }

    pub(crate) fn first_seen(&self) -> Timestamp {
        self.first_seen
    }
}

/// A `closed` message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Closed {
    about: About,
    how: How,
    basis: Basis,
    last_seen: Timestamp,
    at: Timestamp,
    /// `None` for `D012` and `D013`, whose owner is no Pod's owner.
    pods_now: Option<usize>,
    recorded: Recorded,
}

impl Closed {
    /// The message of the closing of `entry`: the last tick that counted a signal, `last_seen`,
    /// the closing tick, `at`, the Pods of the owner kausa holds then, at most `MAX_PODS_NOW`,
    /// and kurita's record. `None` for `D008`, which never closes.
    pub(crate) fn new(
        entry: &Entry,
        how: How,
        (last_seen, at): (Timestamp, Timestamp),
        pods_now: usize,
        recorded: Recorded,
    ) -> Option<Closed> {
        let detection = entry.detection();
        let basis = Basis::of(detection)?;
        let counts_pods = !matches!(
            detection,
            Detection::ClaimProvisioning | Detection::AutoscalerMetrics
        );
        Some(Closed {
            about: About::of(entry),
            how,
            basis,
            last_seen,
            at,
            pods_now: counts_pods.then_some(pods_now.min(MAX_PODS_NOW)),
            recorded,
        })
    }

    pub(crate) fn about(&self) -> &About {
        &self.about
    }

    pub(crate) fn how(&self) -> How {
        self.how
    }

    pub(crate) fn basis(&self) -> Basis {
        self.basis
    }

    pub(crate) fn last_seen(&self) -> Timestamp {
        self.last_seen
    }

    pub(crate) fn at(&self) -> Timestamp {
        self.at
    }

    pub(crate) fn pods_now(&self) -> Option<usize> {
        self.pods_now
    }

    pub(crate) fn recorded(&self) -> Recorded {
        self.recorded
    }
}

/// An `outcome` message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Ended {
    about: About,
    acting: Acting,
    proposed_at: Timestamp,
    window: Duration,
    verdict: Verdict,
    ended_at: Timestamp,
}

impl Ended {
    /// The message of the check of `accepted` on `entry`, in the window `window`, which ended
    /// `verdict` at `ended_at`. `None` when the action has no outcome on the entry's detection or
    /// its time is out of range.
    pub(crate) fn new(
        entry: &Entry,
        accepted: Accepted,
        window: Duration,
        verdict: Verdict,
        ended_at: Timestamp,
    ) -> Option<Ended> {
        Some(Ended {
            about: About::of(entry),
            acting: Acting::of(accepted.action, entry.detection())?,
            proposed_at: Timestamp::from_second(accepted.proposed_at).ok()?,
            window,
            verdict,
            ended_at,
        })
    }

    pub(crate) fn about(&self) -> &About {
        &self.about
    }

    pub(crate) fn acting(&self) -> Acting {
        self.acting
    }

    pub(crate) fn proposed_at(&self) -> Timestamp {
        self.proposed_at
    }

    pub(crate) fn window_seconds(&self) -> u64 {
        self.window.as_secs()
    }

    pub(crate) fn verdict(&self) -> Verdict {
        self.verdict
    }

    pub(crate) fn ended_at(&self) -> Timestamp {
        self.ended_at
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use serde_json::Value;

    use super::*;
    use crate::incident_resource::DETECTIONS;
    use crate::notify::LowClass;
    use crate::outcome::WINDOW_MINUTES;
    use crate::remediation::example_entry_at;

    /// The words no value and no fixed text of the end messages holds, in any case and within any
    /// word (docs/adr/0029-incident-end-report.md, point 4 and bar 11): they would say that an
    /// incident is over, or that an action did something.
    pub(crate) const BANNED: [&str; 11] = [
        "healthy",
        "fixed",
        "resolved",
        "recovered",
        "ok",
        "success",
        "worked",
        "applied",
        "succeeded",
        "remediated",
        "restored",
    ];

    /// The banned words `text` holds.
    pub(crate) fn banned_in(text: &str) -> Vec<&'static str> {
        let text = text.to_lowercase();
        BANNED.into_iter().filter(|w| text.contains(w)).collect()
    }

    fn at(text: &str) -> Timestamp {
        text.parse().expect("a timestamp")
    }

    /// Every string in `value`, keys included.
    fn strings(value: &Value, out: &mut Vec<String>) {
        match value {
            Value::String(text) => out.push(text.clone()),
            Value::Array(items) => items.iter().for_each(|v| strings(v, out)),
            Value::Object(map) => {
                for (key, v) in map {
                    out.push(key.clone());
                    strings(v, out);
                }
            }
            _ => {}
        }
    }

    #[test]
    fn the_banned_words_are_found_in_any_case_and_within_a_word() {
        assert_eq!(banned_in("Rollout OK"), ["ok"]);
        assert_eq!(banned_in("unhealthy, broken"), ["healthy", "ok"]);
        assert!(banned_in("kausa: stopped seeing").is_empty());
    }

    #[test]
    fn no_value_and_no_line_of_the_end_messages_holds_a_banned_word() {
        use crate::notification::{closed_json_body, closed_text, outcome_json_body, outcome_text};
        let mut texts: Vec<String> = Vec::new();
        texts.extend(How::ALL.map(|h| h.as_str().to_owned()));
        texts.extend(Basis::ALL.map(|b| b.as_str().to_owned()));
        texts.extend(Recorded::ALL.map(|r| r.as_str().to_owned()));
        texts.extend(Action::ALL.map(|a| a.as_str().to_owned()));
        texts.extend(Verdict::ALL.map(|v| v.as_str().to_owned()));
        texts.extend(Acting::ALL.map(|a| a.condition().to_owned()));
        texts.push(RESULT_OF_RECORD.to_owned());
        // The queue's words for the end messages, the counters and the lines of point 6.
        texts.extend(LowType::ALL.map(|t| t.as_str().to_owned()));
        texts.extend(LowOutcome::ALL.map(|o| o.as_str().to_owned()));
        texts.extend(LowClass::ALL.map(|c| c.dropped_line().to_owned()));
        texts.extend(LowClass::ALL.map(|c| c.capped_line().to_owned()));
        texts.extend([NO_INCIDENT, LOST_LINE].map(str::to_owned));
        for (name, help) in crate::metrics::END_COUNTERS {
            texts.extend([name, help].map(str::to_owned));
        }
        for detection in DETECTIONS {
            texts.push(detection.id().to_owned());
            texts.push(detection.name().to_owned());
        }

        let (last_seen, closed_at) = (at("2026-11-24T09:58:42Z"), at("2026-11-24T10:04:12Z"));
        let proposed = at("2026-11-24T09:41:20Z");
        let mut closings = 0;
        let mut outcomes = 0;
        for detection in DETECTIONS {
            let entry = example_entry_at(detection, "5d0c2b7e9a1f4c38", "2026-11-24T09:30:05Z");
            for how in How::ALL {
                for pods in [0, 1, 3, MAX_PODS_NOW + 1] {
                    for action in Action::ALL {
                        for recorded in [
                            Recorded::Yes(action, proposed),
                            Recorded::No,
                            Recorded::NotRead,
                            Recorded::SourceMissing,
                        ] {
                            let times = (last_seen, closed_at);
                            let Some(c) = Closed::new(&entry, how, times, pods, recorded) else {
                                assert_eq!(detection, Detection::JobFailed);
                                continue;
                            };
                            closings += 1;
                            texts.push(closed_text(&c));
                            strings(&closed_json_body(&c, "0.9.0"), &mut texts);
                        }
                    }
                }
            }
            for action in Action::ALL {
                let accepted = Accepted {
                    action,
                    proposed_at: proposed.as_second(),
                };
                for minutes in [*WINDOW_MINUTES.start(), 60, *WINDOW_MINUTES.end()] {
                    let window = Duration::from_secs(minutes * 60);
                    for verdict in Verdict::ALL {
                        let ended_at = at("2026-11-24T09:55:40Z");
                        if let Some(o) = Ended::new(&entry, accepted, window, verdict, ended_at) {
                            outcomes += 1;
                            texts.push(outcome_text(&o));
                            strings(&outcome_json_body(&o, "0.9.0"), &mut texts);
                        }
                    }
                }
            }
        }
        // Every detection but D008 closes; the outcomes are the 8 rows of point 2's table.
        assert_eq!(closings, 13 * 2 * 4 * 7 * 4);
        assert_eq!(outcomes, 8 * 3 * 5);
        for text in &texts {
            assert!(
                banned_in(text).is_empty(),
                "{text:?} holds {:?}",
                banned_in(text)
            );
        }
    }

    #[test]
    fn the_counters_have_no_line_until_started_and_then_eighteen_at_zero() {
        // 0029, point 6: all series start at 0 and are shown from the start, with its flags;
        // without them, the exposition has none.
        let m = Metrics::default();
        let off = m.render();
        for (name, _) in crate::metrics::END_COUNTERS {
            assert!(!off.contains(name), "{name}");
        }
        start_counters(&m);
        let on = m.render();
        let series: Vec<&str> = on
            .lines()
            .filter(|l| {
                [ENDS, NOTIFICATIONS, LOST]
                    .iter()
                    .any(|n| l.starts_with(&format!("{n}{{")))
            })
            .collect();
        assert_eq!(series.len(), 3 + 5 + 2 * 4 + 2, "{on}");
        assert!(series.iter().all(|l| l.ends_with("} 0")), "{series:?}");
        for (name, _) in crate::metrics::END_COUNTERS {
            assert!(on.contains(&format!("# TYPE {name} counter\n")), "{name}");
        }
        assert_eq!(
            crate::metrics::END_COUNTERS.map(|(name, _)| name),
            [ENDS, NOTIFICATIONS, LOST]
        );
        assert!(on.contains("kausa_incident_ends_total{kind=\"closed\",result=\"no-incident\"} 0"));
    }
}
