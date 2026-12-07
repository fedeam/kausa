//! The bodies of a notification (docs/adr/0015-notifications.md,
//! docs/adr/0027-fact-statement-for-the-detections.md): the `json`, `slack` and `telegram` bodies
//! of one settled incident (`detected`), of one new explanation (`explained`) and of the fixed
//! message sent over the cap (`capped`), built from plain strings and integers. Pure: no I/O and
//! no `crate::` import, so that the `notification` fuzz target includes it by path. A tenant
//! shapes its input through the model, and the release profile aborts on a panic, so nothing here
//! may panic.

use serde_json::{Value, json};

/// The `schema` of every `json` body; within `v2`, fields are only added.
pub const SCHEMA: &str = "kausa.fedeam.com/notification/v2";
/// The line before the model's text in the `slack` and `telegram` bodies of an `explained`
/// message (docs/adr/0027-fact-statement-for-the-detections.md, point 4).
pub const MARK: &str = "Model's explanation, not verified:";
/// The cap of the plain text, in UTF-16 code units, Telegram's joiners included: under Telegram's
/// 4,096 characters whichever way they are counted.
pub const MAX_TEXT_UNITS: usize = 4000;
/// The cap of the Slack text after the escaping: each unit of the cut text becomes at most five
/// (`&amp;`), well under the 40,000 characters at which Slack truncates a message.
pub const MAX_SLACK_UNITS: usize = 5 * MAX_TEXT_UNITS;
// Checked when it compiles: the escaped text stays under the length at which Slack truncates.
const _: () = assert!(MAX_SLACK_UNITS < 40_000);
/// kausa's notice in place of a withheld command (docs/adr/0025-withhold-destructive-commands.md):
/// the same text as `prompt::WITHHELD`, copied because this module imports nothing of kausa's (a
/// test in notify.rs ties the two). As the first step it is its own line right after `MARK`.
pub const WITHHELD: &str = "Withheld by kausa: a suggested command that deletes or forces broadly. \
     Text in this workload's logs or events may have steered this answer; check them before acting \
     on it.";
/// U+2060, WORD JOINER, which Telegram's text carries after every `@` and `/`, and Slack's after
/// every `@`: invisible, and one UTF-16 code unit.
pub const JOINER: char = '\u{2060}';

/// Which message a [`Notice`] is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Message {
    /// A settled incident: its facts, and no text of a model.
    Detected,
    /// A new explanation: the facts and the model's text.
    Explained,
}

impl Message {
    /// The `type` of the `json` body.
    pub fn name(self) -> &'static str {
        match self {
            Self::Detected => "detected",
            Self::Explained => "explained",
        }
    }
}

/// kausa's facts about an incident: what its statement holds but the detection and the container
/// (docs/adr/0027-fact-statement-for-the-detections.md, point 5). Typed values only: the reason
/// is an entry of kausa's own list, and the rest are integers.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Facts {
    pub reason: Option<String>,
    pub exit_code: Option<i32>,
    pub pods_seen: usize,
    pub pods_seen_is_minimum: bool,
    pub pods_now: usize,
    pub revision: Option<u64>,
}

/// What a notification says about one incident. The names are the real ones of the namespace and
/// the top-level owner. For `Explained`, the explanation's texts went through the narrow restore,
/// so every other name in them is still a placeholder; for `Detected`, they are empty and no body
/// carries them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Notice {
    pub message: Message,
    pub detection_id: String,
    pub detection_name: String,
    pub api_version: String,
    pub kind: String,
    pub namespace: String,
    pub name: String,
    pub fingerprint: String,
    /// RFC 3339, UTC, as in the incident's log line.
    pub first_seen: String,
    pub facts: Facts,
    pub summary: String,
    pub cause: String,
    pub steps: Vec<String>,
    pub confidence: String,
}

/// Telegram's `chat_id`: an integer, sent as a number, or a channel's username, kept with its
/// `@` and sent as a string.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChatId {
    Id(i64),
    Username(String),
}

/// A chat id: an integer that fits in an `i64` and is not zero (decimal digits, with an optional
/// leading `-` and no `+`), or `@` and a username of 5 to 32 ASCII letters, digits and
/// underscores that starts with a letter. Anything else is `None`.
pub fn parse_chat_id(text: &str) -> Option<ChatId> {
    if let Some(username) = text.strip_prefix('@') {
        let starts_with_letter = username
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_alphabetic());
        let allowed = username
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_');
        // All ASCII, so the length in bytes is the length in characters.
        return (starts_with_letter && allowed && (5..=32).contains(&username.len()))
            .then(|| ChatId::Username(text.to_owned()));
    }
    let digits = text.strip_prefix('-').unwrap_or(text);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    match text.parse::<i64>() {
        Ok(id) if id != 0 => Some(ChatId::Id(id)),
        _ => None,
    }
}

/// The `json` body of a `remediation` message
/// (docs/adr/0028-incident-resource-and-remediation-report.md, point 6): these fields and nothing
/// else. `result` is kausa's fixed word, since kurita only proposes. The message,
/// [`Proposal`](crate::remediation::Proposal), is built only from kausa's own entry; it lives in
/// `src/remediation.rs`, and the four `remediation` functions are left out with `cfg(fuzzing)`, so
/// that this file still builds alone in the `notification` fuzz target.
#[cfg(not(fuzzing))]
pub fn remediation_json_body(r: &crate::remediation::Proposal, kausa_version: &str) -> Value {
    json!({
        "schema": SCHEMA,
        "type": "remediation",
        "kausa_version": kausa_version,
        "detection": {"id": r.detection_id(), "name": r.detection_name()},
        "object": {
            "apiVersion": r.api_version(),
            "kind": r.kind(),
            "namespace": r.namespace(),
            "name": r.name(),
        },
        "fingerprint": r.fingerprint(),
        "remediation": {"action": r.action(), "result": "proposed", "time": r.time()},
    })
}

/// The one line of a `remediation` message's text formats. Its values are fixed words and the
/// names of kausa's own Incident, bounded by their patterns, so it needs no cut; the kind and the
/// name go through [`one_line`] as in every other header.
#[cfg(not(fuzzing))]
pub fn remediation_text(r: &crate::remediation::Proposal) -> String {
    format!(
        "kausa: kurita proposed {} for {} ({}) in {}, {} {}",
        r.action(),
        r.detection_name(),
        r.detection_id(),
        r.namespace(),
        one_line(r.kind()),
        one_line(r.name())
    )
}

/// The `slack` body of a `remediation` message: its line with a `JOINER` after every `@`, then
/// escaped, as every `slack` body.
#[cfg(not(fuzzing))]
pub fn remediation_slack_body(r: &crate::remediation::Proposal) -> Value {
    slack_json(join(remediation_text(r), |c| c == '@'))
}

/// The `telegram` body of a `remediation` message: its line with a `JOINER` after every `@` and
/// every `/`, as every `telegram` body.
#[cfg(not(fuzzing))]
pub fn remediation_telegram_body(r: &crate::remediation::Proposal, chat: &ChatId) -> Value {
    telegram_json(join(remediation_text(r), |c| matches!(c, '@' | '/')), chat)
}

/// The fields every `closed` and `outcome` body starts with
/// (docs/adr/0029-incident-end-report.md, point 4): those of `detected` but its facts, from
/// kausa's own memory of the Incident. The messages, [`Closed`](crate::end::Closed) and
/// [`Ended`](crate::end::Ended), are built only from kausa's own entry; they live in
/// `src/end.rs`, and the functions of both are left out with `cfg(fuzzing)`, as those of
/// `remediation` are.
#[cfg(not(fuzzing))]
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "the end messages are sent with 0029's flags, not yet in the binary"
    )
)]
fn end_body(kind: &str, a: &crate::end::About, kausa_version: &str) -> Value {
    json!({
        "schema": SCHEMA,
        "type": kind,
        "kausa_version": kausa_version,
        "detection": {"id": a.detection().id(), "name": a.detection().name()},
        "object": {
            "apiVersion": a.api_version(),
            "kind": a.kind(),
            "namespace": a.namespace(),
            "name": a.name(),
        },
        "fingerprint": a.fingerprint(),
        "first_seen": crate::incident_resource::time(a.first_seen()),
    })
}

/// The `json` body of a `closed` message: these fields and nothing else. `pods_now` is absent for
/// `D012` and `D013`, and `remediation` holds the action, the result and the time only with
/// `recorded` `yes`.
#[cfg(not(fuzzing))]
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "the end messages are sent with 0029's flags, not yet in the binary"
    )
)]
pub fn closed_json_body(c: &crate::end::Closed, kausa_version: &str) -> Value {
    use crate::end::{RESULT_OF_RECORD, Recorded};
    use crate::incident_resource::time;
    let mut body = end_body("closed", c.about(), kausa_version);
    body["closed"] = json!({
        "how": c.how().as_str(),
        "basis": c.basis().as_str(),
        "last_seen": time(c.last_seen()),
        "at": time(c.at()),
    });
    if let Some(pods) = c.pods_now() {
        body["closed"]["pods_now"] = json!(pods);
    }
    body["remediation"] = match c.recorded() {
        Recorded::Yes(action, at) => json!({
            "recorded": "yes",
            "action": action.as_str(),
            "result": RESULT_OF_RECORD,
            "time": time(at),
        }),
        other => json!({"recorded": other.as_str()}),
    };
    body
}

/// The `json` body of an `outcome` message: these fields and nothing else.
#[cfg(not(fuzzing))]
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "the end messages are sent with 0029's flags, not yet in the binary"
    )
)]
pub fn outcome_json_body(o: &crate::end::Ended, kausa_version: &str) -> Value {
    use crate::incident_resource::time;
    let mut body = end_body("outcome", o.about(), kausa_version);
    body["outcome"] = json!({
        "action": o.acting().action().as_str(),
        "result_of_record": crate::end::RESULT_OF_RECORD,
        "time": time(o.proposed_at()),
        "condition": o.acting().condition(),
        "window_seconds": o.window_seconds(),
        "result": o.verdict().as_str(),
        "ended_at": time(o.ended_at()),
    });
    body
}

/// `time` as `HH:MM:SS`, in UTC: the times of the end lines, all of one day or close to it.
#[cfg(not(fuzzing))]
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "the end messages are sent with 0029's flags, not yet in the binary"
    )
)]
fn clock(time: k8s_openapi::jiff::Timestamp) -> String {
    time.strftime("%H:%M:%S").to_string()
}

/// The one line of a `closed` message's text formats, one fixed line per combination of `how`,
/// `basis`, the Pod count and `recorded`: it says what kausa stopped seeing, when and how, and
/// never why, nor that anything is over. An `event` basis has the same line whether the Event
/// grew old, was deleted or the Pod it is about was. With the report off it says nothing of
/// kurita. Its values are fixed words, times and the names of kausa's own Incident, so it needs
/// no cut; the kind and the name go through [`one_line`].
#[cfg(not(fuzzing))]
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "the end messages are sent with 0029's flags, not yet in the binary"
    )
)]
pub fn closed_text(c: &crate::end::Closed) -> String {
    use crate::end::{Basis, How, Recorded};
    let a = c.about();
    let (detection, id) = (a.detection().name(), a.detection().id());
    let subject = match c.basis() {
        Basis::State => format!("{detection} ({id})"),
        Basis::RecentState => format!("a recent {detection} ({id})"),
        Basis::Event => format!("a fresh Warning event for {detection} ({id})"),
    };
    let how = match c.how() {
        How::StoppedObserving => "",
        How::SourceLost => ", having lost the permission to see it",
    };
    let held = match c.pods_now() {
        None => String::new(),
        Some(1) => "; 1 Pod held".to_owned(),
        Some(pods) => format!("; {pods} Pods held"),
    };
    let record = match c.recorded() {
        Recorded::Yes(action, at) => {
            format!(" kurita proposed {} at {}.", action.as_str(), clock(at))
        }
        Recorded::No => " kausa holds no record of kurita's for it.".to_owned(),
        Recorded::NotRead => String::new(),
        Recorded::SourceMissing => " kausa cannot read kurita's records.".to_owned(),
    };
    format!(
        "kausa: stopped seeing {subject} in {}, {} {} at {} UTC{how} (last seen {}{held}).{record}",
        a.namespace(),
        one_line(a.kind()),
        one_line(a.name()),
        clock(c.at()),
        clock(c.last_seen()),
    )
}

/// The one line of an `outcome` message's text formats, one fixed line per action and result:
/// whether kausa saw the typed change on every non-terminal Pod it holds of the owner, and never
/// that anyone made it or what it caused.
#[cfg(not(fuzzing))]
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "the end messages are sent with 0029's flags, not yet in the binary"
    )
)]
pub fn outcome_text(o: &crate::end::Ended) -> String {
    use crate::outcome::{Acting, Verdict};
    let a = o.about();
    let change = match o.acting() {
        Acting::RolloutUndo => "the ReplicaSet revision of every non-terminal Pod changed",
        Acting::RaiseMemoryLimit => {
            "the memory limit of the reported container changed in every non-terminal Pod"
        }
        Acting::SetImagePullPolicy => {
            "the image pull policy of the reported container was not Never in every non-terminal \
             Pod"
        }
    };
    let minutes = o.window_seconds() / 60;
    let end = clock(o.ended_at());
    let result = match o.verdict() {
        Verdict::Observed => format!("at {end} kausa observed that {change}"),
        Verdict::NotObserved => format!(
            "in the {minutes}-minute window, which ended at {end}, kausa did not observe that \
             {change}"
        ),
        Verdict::NoPods => format!(
            "at the end of the {minutes}-minute window, at {end}, kausa held no non-terminal Pod \
             of it"
        ),
        Verdict::NotCheckable => format!("at {end} kausa could not check whether {change}"),
        Verdict::SourceLost => format!(
            "in the {minutes}-minute window, which ended at {end}, kausa lost the permission to \
             see its Pods"
        ),
    };
    format!(
        "kausa: kurita proposed {} at {} UTC for {} ({}) in {}, {} {}; {result}.",
        o.acting().action().as_str(),
        clock(o.proposed_at()),
        a.detection().name(),
        a.detection().id(),
        a.namespace(),
        one_line(a.kind()),
        one_line(a.name()),
    )
}

/// The `slack` body of a `closed` message: its line with a `JOINER` after every `@`, then
/// escaped, as every `slack` body.
#[cfg(not(fuzzing))]
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "the end messages are sent with 0029's flags, not yet in the binary"
    )
)]
pub fn closed_slack_body(c: &crate::end::Closed) -> Value {
    slack_json(join(closed_text(c), |c| c == '@'))
}

/// The `telegram` body of a `closed` message: its line with a `JOINER` after every `@` and every
/// `/`, as every `telegram` body.
#[cfg(not(fuzzing))]
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "the end messages are sent with 0029's flags, not yet in the binary"
    )
)]
pub fn closed_telegram_body(c: &crate::end::Closed, chat: &ChatId) -> Value {
    telegram_json(join(closed_text(c), |c| matches!(c, '@' | '/')), chat)
}

/// The `slack` body of an `outcome` message, as [`closed_slack_body`].
#[cfg(not(fuzzing))]
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "the end messages are sent with 0029's flags, not yet in the binary"
    )
)]
pub fn outcome_slack_body(o: &crate::end::Ended) -> Value {
    slack_json(join(outcome_text(o), |c| c == '@'))
}

/// The `telegram` body of an `outcome` message, as [`closed_telegram_body`].
#[cfg(not(fuzzing))]
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "the end messages are sent with 0029's flags, not yet in the binary"
    )
)]
pub fn outcome_telegram_body(o: &crate::end::Ended, chat: &ChatId) -> Value {
    telegram_json(join(outcome_text(o), |c| matches!(c, '@' | '/')), chat)
}

/// The `json` body: these fields and nothing else. `explanation` is only in `explained`.
pub fn json_body(n: &Notice, kausa_version: &str) -> Value {
    let mut body = json!({
        "schema": SCHEMA,
        "type": n.message.name(),
        "kausa_version": kausa_version,
        "detection": {"id": n.detection_id, "name": n.detection_name},
        "object": {
            "apiVersion": n.api_version,
            "kind": n.kind,
            "namespace": n.namespace,
            "name": n.name,
        },
        "fingerprint": n.fingerprint,
        "first_seen": n.first_seen,
        "facts": {
            "reason": n.facts.reason,
            "exit_code": n.facts.exit_code,
            "pods_seen": n.facts.pods_seen,
            "pods_seen_is_minimum": n.facts.pods_seen_is_minimum,
            "pods_now": n.facts.pods_now,
            "revision": n.facts.revision,
        },
    });
    if n.message == Message::Explained {
        body["explanation"] = json!({
            "summary": n.summary,
            "cause": n.cause,
            "steps": n.steps,
            "confidence": n.confidence,
        });
    }
    body
}

/// The `json` body of the message sent over the cap: these fields and nothing else.
pub fn capped_json_body(limit: usize, kausa_version: &str) -> Value {
    json!({
        "schema": SCHEMA,
        "type": "capped",
        "kausa_version": kausa_version,
        "limit": limit,
    })
}

/// The text of the message that says some messages were not sent, over the cap or dropped by a
/// bound: fixed but for the limit. Each incident has its `incident` line in kausa's log.
pub fn capped_text(limit: usize) -> String {
    format!(
        "kausa: not every incident is posted here (more than {limit} in an hour, or more at once \
         than kausa queues); kausa's log has every one"
    )
}

/// The `slack` body of the message sent over the cap. Its text holds no `@`, `&`, `<` or `>`.
pub fn capped_slack_body(limit: usize) -> Value {
    slack_json(capped_text(limit))
}

/// The `telegram` body of the message sent over the cap. Its text holds no `@` or `/`.
pub fn capped_telegram_body(limit: usize, chat: &ChatId) -> Value {
    telegram_json(capped_text(limit), chat)
}

/// The `Facts:` line of the text formats: the statement without its first sentence and without
/// the container, or `None` when it would hold nothing.
pub fn facts_line(facts: &Facts) -> Option<String> {
    let mut parts = Vec::with_capacity(3);
    let mut sample = Vec::with_capacity(2);
    if let Some(reason) = &facts.reason {
        sample.push(format!("reason {reason}"));
    }
    if let Some(code) = facts.exit_code {
        sample.push(format!("exit code {code}"));
    }
    if !sample.is_empty() {
        parts.push(format!("{}.", sample.join(", ")));
    }
    if facts.pods_seen > 0 {
        let at_least = if facts.pods_seen_is_minimum {
            "at least "
        } else {
            ""
        };
        parts.push(format!(
            "Pods seen failing: {at_least}{}. Pods now: {}.",
            facts.pods_seen, facts.pods_now
        ));
    }
    if let Some(revision) = facts.revision {
        parts.push(format!("Revision: {revision}."));
    }
    (!parts.is_empty()).then(|| format!("Facts: {}", parts.join(" ")))
}

/// The plain text that `slack` and `telegram` share, cut on a character boundary to at most
/// `MAX_TEXT_UNITS` UTF-16 code units, with no marker: what the tests and the fuzz target compare
/// each one with once its joiners ([`telegram_text`], [`slack_text`]) are taken out.
#[allow(dead_code)]
pub fn text(n: &Notice) -> String {
    cut(render(n), char::len_utf16)
}

/// The text Telegram gets: the rendering cut so that it stays within `MAX_TEXT_UNITS` UTF-16 code
/// units with its joiners, then a `JOINER` after every `@` and every `/`. It looks the same, and
/// the joiners are meant to keep Telegram from finding a mention, bot command or `/command@bot` in
/// it (seen in a real post on 2026-10-29; a URL stays a link; ADR 0015). A prefix of [`text`] once
/// each joiner after an `@` or a `/` is taken out.
pub fn telegram_text(n: &Notice) -> String {
    joined(n, |c| matches!(c, '@' | '/'))
}

/// The text Slack gets before its escaping: the rendering cut so that it stays within
/// `MAX_TEXT_UNITS` UTF-16 code units with its joiners, then a `JOINER` after every `@`. A real
/// post on 2026-10-30 showed that `"parse": "none"` does not keep Slack from turning a plain
/// `@here` or `@channel` into a mention that notifies the channel; a second one, with the joiner,
/// showed `@here`, `@channel` and `@everyone` as plain text (ADR 0015). A prefix of [`text`] once
/// each joiner after an `@` is taken out.
pub fn slack_text(n: &Notice) -> String {
    joined(n, |c| c == '@')
}

/// The rendering cut so that it stays within `MAX_TEXT_UNITS` UTF-16 code units once a `JOINER`
/// follows every character `is_joined` picks, with those joiners.
fn joined(n: &Notice, is_joined: impl Fn(char) -> bool) -> String {
    let cut = cut(render(n), |c| c.len_utf16() + usize::from(is_joined(c)));
    join(cut, is_joined)
}

/// `cut` with a `JOINER` after every character `is_joined` picks.
fn join(cut: String, is_joined: impl Fn(char) -> bool) -> String {
    let mut joined = String::with_capacity(cut.len() + 3 * cut.matches(&is_joined).count());
    for c in cut.chars() {
        joined.push(c);
        if is_joined(c) {
            joined.push(JOINER);
        }
    }
    joined
}

/// The whole text, before any cut: the header and the `Facts:` line, then for `detected` the
/// fingerprint, and for `explained` the `MARK` line and the model's text. A first step equal to
/// `WITHHELD` is its own line right after `MARK`, where a cut cannot reach it, and the other steps
/// are numbered from 1 (docs/adr/0025-withhold-destructive-commands.md).
fn render(n: &Notice) -> String {
    let mut lines = Vec::with_capacity(8 + n.steps.len());
    lines.push(format!(
        "kausa: {} ({}) in {}, {} {}",
        n.detection_name,
        n.detection_id,
        n.namespace,
        one_line(&n.kind),
        one_line(&n.name)
    ));
    if let Some(facts) = facts_line(&n.facts) {
        lines.push(facts);
    }
    if n.message == Message::Detected {
        lines.push(format!("fingerprint {}", n.fingerprint));
        return lines.join("\n");
    }
    lines.push(MARK.to_owned());
    let mut steps = &n.steps[..];
    if let Some((first, rest)) = steps.split_first()
        && first == WITHHELD
    {
        lines.push(first.clone());
        steps = rest;
    }
    lines.push(n.summary.clone());
    lines.push(format!("Likely cause: {}", n.cause));
    if !steps.is_empty() {
        lines.push("Check:".to_owned());
        for (i, step) in steps.iter().enumerate() {
            lines.push(format!("{}. {step}", i + 1));
        }
    }
    lines.push(format!(
        "Confidence: {} \u{b7} fingerprint {}",
        n.confidence, n.fingerprint
    ));
    lines.join("\n")
}

/// `value` with each control character and each line or paragraph separator (U+2028, U+2029)
/// replaced by U+FFFD, so that it stays on its line. An owner's kind and name come from an
/// ownerReference or an Event's `regarding`, which the API server only requires to be non-empty:
/// a line break in them would forge lines of the text, such as a `Facts:` line or the mark. The
/// `json` body escapes them and keeps the value, as Events and the log do; only the text formats
/// read a line break as structure, so they are closed here.
fn one_line(value: &str) -> String {
    value
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '\u{2028}' | '\u{2029}') {
                char::REPLACEMENT_CHARACTER
            } else {
                c
            }
        })
        .collect()
}

/// The longest prefix of `text`, on a character boundary, whose characters cost at most
/// `MAX_TEXT_UNITS` in all, each at `cost`.
fn cut(mut text: String, cost: impl Fn(char) -> usize) -> String {
    let mut units: usize = 0;
    let end = text.char_indices().find_map(|(i, c)| {
        units = units.saturating_add(cost(c));
        (units > MAX_TEXT_UNITS).then_some(i)
    });
    if let Some(end) = end {
        // `end` comes from `char_indices`, so it is a character boundary.
        text.truncate(end);
    }
    text
}

/// The `slack` body: the text with its joiners, cut first and then escaped, with formatting,
/// previews and the turning of plain URLs into links (`"parse": "none"`) off.
pub fn slack_body(n: &Notice) -> Value {
    slack_json(slack_text(n))
}

/// The `slack` body of `text`, with its joiners already in it.
fn slack_json(text: String) -> Value {
    json!({
        "text": escape(&text),
        "mrkdwn": false,
        "unfurl_links": false,
        "unfurl_media": false,
        "parse": "none",
    })
}

/// The `telegram` body: the text with its joiners, with no `parse_mode` and previews off.
pub fn telegram_body(n: &Notice, chat: &ChatId) -> Value {
    telegram_json(telegram_text(n), chat)
}

/// The `telegram` body of `text`, with its joiners already in it.
fn telegram_json(text: String, chat: &ChatId) -> Value {
    let chat_id = match chat {
        ChatId::Id(id) => Value::from(*id),
        ChatId::Username(username) => Value::from(username.as_str()),
    };
    json!({
        "chat_id": chat_id,
        "text": text,
        "link_preview_options": {"is_disabled": true},
    })
}

/// Slack's three control characters, and only those, as entities. No text then becomes a
/// mention or a link, and kausa's `<redacted:…>` markers are shown as they are.
fn escape(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            c => escaped.push(c),
        }
    }
    escaped
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::detect::Detection;
    use crate::remediation::{self, Action, Proposal};
    use serde_json::{Value, json};

    /// The examples of docs/reference/data-sent-in-notifications.md, which holds each of them
    /// verbatim (`the_reference_page_holds_the_golden_bodies`).
    const GOLDEN_JSON: &str = include_str!("../tests/golden/notification-explained.json");
    const GOLDEN_DETECTED_JSON: &str = include_str!("../tests/golden/notification-detected.json");
    const GOLDEN_CAPPED_JSON: &str = include_str!("../tests/golden/notification-capped.json");
    const GOLDEN_REMEDIATION_JSON: &str =
        include_str!("../tests/golden/notification-remediation.json");

    /// The text of the explained example, with no trailing newline.
    const GOLDEN_TEXT: &str = "kausa: crash loop (D001) in shop, Deployment web\n\
        Facts: reason CrashLoopBackOff, exit code 1. Pods seen failing: 2. Pods now: 3.\n\
        Model's explanation, not verified:\n\
        The container exits right after it starts.\n\
        Likely cause: It is started with a flag it does not know.\n\
        Check:\n\
        1. Check the container's args in the Deployment.\n\
        Confidence: medium \u{b7} fingerprint 5d0c2b7e9a1f4c38";

    /// The text of the detected example (the ADR's three lines).
    const GOLDEN_DETECTED_TEXT: &str = "kausa: crash loop (D001) in shop, Deployment web\n\
        Facts: reason CrashLoopBackOff, exit code 1. Pods seen failing: 2. Pods now: 3.\n\
        fingerprint 5d0c2b7e9a1f4c38";

    fn facts() -> Facts {
        Facts {
            reason: Some("CrashLoopBackOff".into()),
            exit_code: Some(1),
            pods_seen: 2,
            pods_seen_is_minimum: false,
            pods_now: 3,
            revision: None,
        }
    }

    fn notice() -> Notice {
        Notice {
            message: Message::Explained,
            detection_id: "D001".into(),
            detection_name: "crash loop".into(),
            api_version: "apps/v1".into(),
            kind: "Deployment".into(),
            namespace: "shop".into(),
            name: "web".into(),
            fingerprint: "5d0c2b7e9a1f4c38".into(),
            first_seen: "2026-10-28T11:59:00Z".into(),
            facts: facts(),
            summary: "The container exits right after it starts.".into(),
            cause: "It is started with a flag it does not know.".into(),
            steps: vec!["Check the container's args in the Deployment.".into()],
            confidence: "medium".into(),
        }
    }

    fn detected() -> Notice {
        Notice {
            message: Message::Detected,
            summary: String::new(),
            cause: String::new(),
            steps: Vec::new(),
            confidence: String::new(),
            ..notice()
        }
    }

    /// The notice with every text field, the names included, set to `text`.
    /// The lines of an `explained` text before the model's: the header, the facts and the mark.
    fn preamble(n: &Notice) -> String {
        format!(
            "kausa: {} ({}) in {}, {} {}\n{}\n{MARK}\n",
            n.detection_name,
            n.detection_id,
            n.namespace,
            n.kind,
            n.name,
            facts_line(&n.facts).expect("a facts line")
        )
    }

    fn filled(text: &str, steps: usize) -> Notice {
        Notice {
            message: Message::Explained,
            detection_id: text.into(),
            detection_name: text.into(),
            api_version: text.into(),
            kind: text.into(),
            namespace: text.into(),
            name: text.into(),
            fingerprint: text.into(),
            first_seen: text.into(),
            facts: Facts {
                reason: Some(text.into()),
                ..facts()
            },
            summary: text.into(),
            cause: text.into(),
            steps: vec![text.to_owned(); steps],
            confidence: text.into(),
        }
    }

    /// The rendering of the contract before the cut, written out independently. A first step
    /// equal to `WITHHELD` is its own line after the header, and the other steps are numbered
    /// from 1 (docs/adr/0025-withhold-destructive-commands.md).
    fn uncut(n: &Notice) -> String {
        // The owner's kind and name stay on their line.
        let line = |value: &str| {
            value.replace(
                |c: char| c.is_control() || c == '\u{2028}' || c == '\u{2029}',
                "\u{fffd}",
            )
        };
        let mut lines = vec![format!(
            "kausa: {} ({}) in {}, {} {}",
            n.detection_name,
            n.detection_id,
            n.namespace,
            line(&n.kind),
            line(&n.name)
        )];
        if let Some(facts) = facts_line(&n.facts) {
            lines.push(facts);
        }
        if n.message == Message::Detected {
            lines.push(format!("fingerprint {}", n.fingerprint));
            return lines.join("\n");
        }
        lines.push("Model's explanation, not verified:".into());
        let mut steps = &n.steps[..];
        if let Some((first, rest)) = steps.split_first()
            && first == WITHHELD
        {
            lines.push(first.clone());
            steps = rest;
        }
        lines.push(n.summary.clone());
        lines.push(format!("Likely cause: {}", n.cause));
        if !steps.is_empty() {
            lines.push("Check:".into());
            for (i, step) in steps.iter().enumerate() {
                lines.push(format!("{}. {step}", i + 1));
            }
        }
        lines.push(format!(
            "Confidence: {} \u{b7} fingerprint {}",
            n.confidence, n.fingerprint
        ));
        lines.join("\n")
    }

    fn units(text: &str) -> usize {
        text.encode_utf16().count()
    }

    fn unescape(text: &str) -> String {
        text.replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&amp;", "&")
    }

    /// Every `&` starts one of the three entities.
    fn whole_entities(text: &str) -> bool {
        text.match_indices('&').all(|(i, _)| {
            let rest = &text[i..];
            rest.starts_with("&amp;") || rest.starts_with("&lt;") || rest.starts_with("&gt;")
        })
    }

    /// The text without the one joiner after each of `joined`; a joiner anywhere else stays.
    fn unjoin(text: &str, joined: &[char]) -> String {
        let mut plain = String::with_capacity(text.len());
        let mut chars = text.chars().peekable();
        while let Some(c) = chars.next() {
            plain.push(c);
            if joined.contains(&c) {
                assert_eq!(
                    chars.next(),
                    Some(JOINER),
                    "no joiner after {c:?} in {text:?}"
                );
            }
        }
        plain
    }

    fn telegram_of(n: &Notice) -> String {
        telegram_body(n, &ChatId::Id(-1))["text"]
            .as_str()
            .expect("the Telegram text is a string")
            .to_owned()
    }

    fn slack_of(n: &Notice) -> String {
        slack_body(n)["text"]
            .as_str()
            .expect("the Slack text is a string")
            .to_owned()
    }

    /// Checks every invariant of the three bodies for `n`.
    fn check_bodies(n: &Notice, case: &str) {
        let t = text(n);
        assert!(units(&t) <= MAX_TEXT_UNITS, "{case}: {} units", units(&t));
        assert!(
            uncut(n).starts_with(&t),
            "{case}: not a prefix of the rendering"
        );
        let slack = slack_of(n);
        assert!(
            units(&slack) <= MAX_SLACK_UNITS,
            "{case}: {}",
            units(&slack)
        );
        assert!(!slack.contains('<') && !slack.contains('>'), "{case}");
        assert!(whole_entities(&slack), "{case}: a split entity");
        // Every '@' carries a joiner, and without them the unescaped text is a prefix of the cut
        // text, or the cut text itself when it has none.
        let plain = unjoin(&unescape(&slack), &['@']);
        assert!(
            t.starts_with(&plain),
            "{case}: escaped before the cut, or not a prefix of the cut text"
        );
        if !t.contains('@') {
            assert_eq!(plain, t, "{case}");
        }
        let telegram = telegram_of(n);
        assert!(
            units(&telegram) <= MAX_TEXT_UNITS,
            "{case}: {} units in Telegram's text",
            units(&telegram)
        );
        // Every '@' and '/' carries a joiner, and without them the text is a prefix of the cut
        // text, or the cut text itself when it has neither.
        let plain = unjoin(&telegram, &['@', '/']);
        assert!(
            t.starts_with(&plain),
            "{case}: not a prefix of the cut text"
        );
        if !t.contains(['@', '/']) {
            assert_eq!(plain, t, "{case}");
        }
        let json = json_body(n, "0.2.0");
        let parsed: Value = serde_json::from_str(&json.to_string()).expect("the json body parses");
        assert_eq!(parsed, json, "{case}");
    }

    #[test]
    fn the_constants_of_the_contract() {
        assert_eq!(SCHEMA, "kausa.fedeam.com/notification/v2");
        assert_eq!(MARK, "Model's explanation, not verified:");
        assert_eq!(MAX_TEXT_UNITS, 4000);
        assert_eq!(MAX_SLACK_UNITS, 20_000);
    }

    #[test]
    fn the_json_body_is_the_reference_example() {
        let golden: Value = serde_json::from_str(GOLDEN_JSON).expect("the golden JSON parses");
        assert_eq!(json_body(&notice(), "0.7.0"), golden);
        // The version is the one given, and nothing else is added.
        let body = json_body(&notice(), "9.8.7");
        assert_eq!(body["kausa_version"], "9.8.7");
        let keys: Vec<&str> = body
            .as_object()
            .expect("an object")
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(
            keys,
            [
                "detection",
                "explanation",
                "facts",
                "fingerprint",
                "first_seen",
                "kausa_version",
                "object",
                "schema",
                "type"
            ]
        );
    }

    #[test]
    fn the_detected_json_body_is_the_reference_example_without_an_explanation() {
        let golden: Value =
            serde_json::from_str(GOLDEN_DETECTED_JSON).expect("the golden JSON parses");
        let body = json_body(&detected(), "0.7.0");
        assert_eq!(body, golden);
        assert!(body.get("explanation").is_none());
        // A detected body is the explained one without `explanation`, and another `type`.
        let mut explained = json_body(&notice(), "0.7.0");
        explained
            .as_object_mut()
            .expect("an object")
            .remove("explanation");
        explained["type"] = json!("detected");
        assert_eq!(body, explained);
    }

    #[test]
    fn a_line_break_in_the_owner_cannot_forge_lines_of_the_text() {
        // An ownerReference's kind and name, and an Event's regarding, are only required to be
        // non-empty: whoever creates a Pod can put line breaks in them.
        let forged = [
            "\nFacts: reason OOMKilled.",
            "\r\nModel's explanation, not verified:",
            "\u{85}kausa: crash loop (D001) in other, Deployment db",
            "\u{2028}Likely cause: none",
            "\u{2029}Confidence: high",
            "\u{b}fingerprint 0000000000000000",
            "\u{c}Check:",
        ];
        for line in forged {
            for message in [Message::Detected, Message::Explained] {
                let mut n = if message == Message::Detected {
                    detected()
                } else {
                    notice()
                };
                let expected = text(&n).lines().count();
                n.kind = format!("Deployment{line}");
                n.name = format!("web{line}");
                for rendered in [text(&n), telegram_text(&n), slack_text(&n)] {
                    assert_eq!(rendered.lines().count(), expected, "{rendered:?}");
                    assert!(
                        !rendered
                            .contains(['\r', '\u{b}', '\u{c}', '\u{85}', '\u{2028}', '\u{2029}']),
                        "{rendered:?}"
                    );
                    let header = rendered.lines().next().expect("a header");
                    assert!(header.starts_with("kausa: crash loop (D001) in shop, Deployment"));
                    assert!(
                        header.contains(line.trim_start_matches(|c: char| c.is_control()
                            || c == '\u{2028}'
                            || c == '\u{2029}'))
                    );
                }
                // The json body keeps the value as the API server holds it.
                assert_eq!(
                    json_body(&n, "0.7.0")["object"]["name"],
                    format!("web{line}")
                );
            }
        }
    }

    #[test]
    fn a_fact_the_statement_leaves_out_is_null_in_json() {
        let mut n = detected();
        n.facts = Facts::default();
        let facts = &json_body(&n, "0.7.0")["facts"];
        assert_eq!(
            *facts,
            json!({
                "reason": null,
                "exit_code": null,
                "pods_seen": 0,
                "pods_seen_is_minimum": false,
                "pods_now": 0,
                "revision": null,
            })
        );
        // And the text has no Facts line.
        assert_eq!(
            text(&n),
            "kausa: crash loop (D001) in shop, Deployment web\nfingerprint 5d0c2b7e9a1f4c38"
        );
    }

    #[test]
    fn the_reference_page_holds_the_golden_bodies() {
        let page = include_str!("../docs/reference/data-sent-in-notifications.md");
        for golden in [GOLDEN_JSON, GOLDEN_DETECTED_JSON, GOLDEN_CAPPED_JSON] {
            let block = format!("```json\n{}\n```", golden.trim_end());
            assert!(page.contains(&block), "the page lacks:\n{block}");
        }
        for text in [GOLDEN_TEXT, GOLDEN_DETECTED_TEXT, &capped_text(30)] {
            let block = format!("```text\n{text}\n```");
            assert!(page.contains(&block), "the page lacks:\n{block}");
        }
    }

    #[test]
    fn the_reference_page_holds_the_remediation_body_and_line() {
        let page = include_str!("../docs/reference/data-sent-in-notifications.md");
        let block = format!("```json\n{}\n```", GOLDEN_REMEDIATION_JSON.trim_end());
        assert!(page.contains(&block), "the page lacks:\n{block}");
        let block = format!("```text\n{}\n```", remediation_text(&remediation()));
        assert!(page.contains(&block), "the page lacks:\n{block}");
    }

    #[test]
    fn the_capped_json_body_is_the_reference_example() {
        let golden: Value =
            serde_json::from_str(GOLDEN_CAPPED_JSON).expect("the golden JSON parses");
        assert_eq!(capped_json_body(30, "0.7.0"), golden);
    }

    #[test]
    fn the_capped_text_is_fixed_but_for_the_limit() {
        let t = capped_text(30);
        assert_eq!(
            t,
            "kausa: not every incident is posted here (more than 30 in an hour, or more at once \
             than kausa queues); kausa's log has every one"
        );
        // Nothing in it that Slack escapes or that either receiver could turn into a mention, a
        // command or a link.
        assert!(!t.contains(['@', '/', '&', '<', '>']));
        assert_eq!(
            capped_slack_body(30),
            json!({
                "text": t,
                "mrkdwn": false,
                "unfurl_links": false,
                "unfurl_media": false,
                "parse": "none",
            })
        );
        assert_eq!(
            capped_telegram_body(30, &ChatId::Id(-1001234567890)),
            json!({
                "chat_id": -1001234567890_i64,
                "text": t,
                "link_preview_options": {"is_disabled": true},
            })
        );
    }

    #[test]
    fn the_detected_text_is_the_reference_rendering() {
        assert_eq!(text(&detected()), GOLDEN_DETECTED_TEXT);
        assert_eq!(uncut(&detected()), GOLDEN_DETECTED_TEXT);
        // The model's fields are never in a detected text, even when they are not empty.
        let mut n = notice();
        n.message = Message::Detected;
        assert_eq!(text(&n), GOLDEN_DETECTED_TEXT);
        check_bodies(&n, "detected");
    }

    #[test]
    fn the_facts_line_holds_what_the_statement_holds() {
        let mut facts = facts();
        assert_eq!(
            facts_line(&facts).as_deref(),
            Some("Facts: reason CrashLoopBackOff, exit code 1. Pods seen failing: 2. Pods now: 3.")
        );
        facts.pods_seen_is_minimum = true;
        facts.revision = Some(7);
        assert_eq!(
            facts_line(&facts).as_deref(),
            Some(
                "Facts: reason CrashLoopBackOff, exit code 1. Pods seen failing: at least 2. \
                 Pods now: 3. Revision: 7."
            )
        );
        let only_revision = Facts {
            revision: Some(7),
            ..Facts::default()
        };
        assert_eq!(
            facts_line(&only_revision).as_deref(),
            Some("Facts: Revision: 7.")
        );
        let only_code = Facts {
            exit_code: Some(-1),
            ..Facts::default()
        };
        assert_eq!(
            facts_line(&only_code).as_deref(),
            Some("Facts: exit code -1.")
        );
        assert_eq!(facts_line(&Facts::default()), None);
    }

    #[test]
    fn the_text_is_the_reference_rendering() {
        assert_eq!(text(&notice()), GOLDEN_TEXT);
        assert_eq!(uncut(&notice()), GOLDEN_TEXT);
        assert!(!text(&notice()).ends_with('\n'));
    }

    #[test]
    fn the_slack_body_is_the_reference_text_with_formatting_links_and_previews_off() {
        assert_eq!(
            slack_body(&notice()),
            json!({
                "text": GOLDEN_TEXT,
                "mrkdwn": false,
                "unfurl_links": false,
                "unfurl_media": false,
                "parse": "none",
            })
        );
    }

    #[test]
    fn the_telegram_body_is_plain_text_with_previews_off() {
        let chat = ChatId::Id(-1001234567890);
        let body = telegram_body(&notice(), &chat);
        assert_eq!(
            body,
            json!({
                "chat_id": -1001234567890_i64,
                "text": GOLDEN_TEXT,
                "link_preview_options": {"is_disabled": true},
            })
        );
        assert!(body.get("parse_mode").is_none());
        // A channel's username is sent as a string, with its '@'.
        let chat = parse_chat_id("@kausa_alerts").expect("a valid username");
        let body = telegram_body(&notice(), &chat);
        assert_eq!(body["chat_id"], "@kausa_alerts");
        assert!(body.get("parse_mode").is_none());
        assert_eq!(body["link_preview_options"], json!({"is_disabled": true}));
    }

    #[test]
    fn without_steps_the_check_block_is_left_out() {
        let mut n = notice();
        n.steps.clear();
        assert_eq!(
            text(&n),
            "kausa: crash loop (D001) in shop, Deployment web\n\
             Facts: reason CrashLoopBackOff, exit code 1. Pods seen failing: 2. Pods now: 3.\n\
             Model's explanation, not verified:\n\
             The container exits right after it starts.\n\
             Likely cause: It is started with a flag it does not know.\n\
             Confidence: medium \u{b7} fingerprint 5d0c2b7e9a1f4c38"
        );
        assert_eq!(json_body(&n, "0.2.0")["explanation"]["steps"], json!([]));
    }

    #[test]
    fn steps_are_numbered_from_one() {
        let mut n = notice();
        n.steps = (1..=5).map(|i| format!("step {i}")).collect();
        let t = text(&n);
        assert!(
            t.contains(
                "\nCheck:\n1. step 1\n2. step 2\n3. step 3\n4. step 4\n5. step 5\nConfidence: "
            ),
            "{t}"
        );
    }

    #[test]
    fn slack_escapes_ampersands_and_angle_brackets_in_every_field() {
        let hostile = "a&b <redacted:ip> <!channel> <https://evil.example|click> x>y";
        let n = filled(hostile, 2);
        let slack = slack_of(&n);
        assert!(!slack.contains('<') && !slack.contains('>'), "{slack}");
        assert!(slack.contains("&lt;redacted:ip&gt;"), "{slack}");
        assert!(slack.contains("&lt;!channel&gt;"), "{slack}");
        assert!(slack.contains("a&amp;b"), "{slack}");
        assert!(whole_entities(&slack), "{slack}");
        assert_eq!(unescape(&slack), text(&n));
        // Every field of the text, the names included (header 5, reason, summary, cause, two
        // steps, confidence and fingerprint), went through the escaping.
        assert_eq!(slack.matches("&lt;redacted:ip&gt;").count(), 12, "{slack}");
        // Only those three characters: quotes stay.
        let mut quoted = notice();
        quoted.summary = r#"it's "quoted""#.into();
        assert!(slack_of(&quoted).contains(r#"it's "quoted""#));
        // The other bodies keep the text as it is, but for Telegram's joiners.
        assert!(text(&n).contains("<redacted:ip>"));
        assert_eq!(
            telegram_body(&n, &ChatId::Id(1))["text"],
            text(&n).replace('/', "/\u{2060}")
        );
        assert_eq!(json_body(&n, "0.2.0")["explanation"]["summary"], hostile);
        assert_eq!(json_body(&n, "0.2.0")["object"]["name"], hostile);
        check_bodies(&n, "hostile");
    }

    #[test]
    fn the_text_is_cut_to_4000_units_on_a_character_boundary() {
        // Every field at its cap (300, 600 and five steps of 300 characters, a namespace of 63
        // and a name of 253) with characters outside the Basic Multilingual Plane, two units
        // each. A header of odd length makes the cut fall inside a surrogate pair.
        let emoji = "\u{1F600}";
        let mut n = filled(emoji, 0);
        n.detection_id = "D001".into();
        n.detection_name = "crash loop".into();
        n.namespace = "a".repeat(63);
        n.name = emoji.repeat(253);
        n.summary = emoji.repeat(300);
        n.cause = emoji.repeat(600);
        n.steps = vec![emoji.repeat(300); 5];
        n.confidence = "low".into();
        let full = uncut(&n);
        assert!(units(&full) > MAX_TEXT_UNITS);
        let t = text(&n);
        assert!(units(&t) <= MAX_TEXT_UNITS, "{}", units(&t));
        assert!(
            units(&t) >= MAX_TEXT_UNITS - 1,
            "cut too early: {}",
            units(&t)
        );
        // A prefix of the rendering, with no marker added.
        assert!(full.starts_with(&t));
        check_bodies(&n, "emoji at the caps");
        // The json body is not cut.
        assert_eq!(json_body(&n, "0.2.0")["explanation"]["summary"], n.summary);
        assert_eq!(json_body(&n, "0.2.0")["object"]["name"], n.name);
    }

    #[test]
    fn an_ascii_text_over_the_cap_keeps_exactly_4000_units() {
        let mut n = notice();
        n.summary = "x".repeat(5000);
        assert_eq!(units(&text(&n)), MAX_TEXT_UNITS);
        assert!(uncut(&n).starts_with(&text(&n)));
    }

    #[test]
    fn a_text_of_ampersands_at_the_cap_keeps_whole_entities_within_20000_units() {
        // Every field at its cap, all '&'.
        let mut n = filled("&", 0);
        n.namespace = "&".repeat(63);
        n.name = "&".repeat(253);
        n.summary = "&".repeat(300);
        n.cause = "&".repeat(600);
        n.steps = vec!["&".repeat(300); 5];
        check_bodies(&n, "ampersands at the field caps");
        // Over the text cap: cut to 4000 units first, then escaped, five units each.
        let mut n = notice();
        n.summary = "&".repeat(5000);
        let t = text(&n);
        assert_eq!(units(&t), MAX_TEXT_UNITS);
        let slack = slack_of(&n);
        let header = &preamble(&n);
        assert_eq!(
            units(&slack),
            header.len() + 5 * (MAX_TEXT_UNITS - header.len())
        );
        check_bodies(&n, "ampersands over the cap");
        // The worst case: every unit of the cut text is one '&' or '<'.
        for c in ["&", "<", ">"] {
            let n = filled(&c.repeat(MAX_TEXT_UNITS), 5);
            check_bodies(&n, c);
            assert!(units(&slack_of(&n)) <= MAX_SLACK_UNITS);
        }
    }

    #[test]
    fn telegram_gets_a_word_joiner_after_every_at_sign_and_slash() {
        for (cause, joined) in [
            ("Ask @someone.", "Ask @\u{2060}someone."),
            (
                "It answers /start@OtherBot.",
                "It answers /\u{2060}start@\u{2060}OtherBot.",
            ),
            (
                "It fetches https://example.com/a/b and a/b.",
                "It fetches https:/\u{2060}/\u{2060}example.com/\u{2060}a/\u{2060}b and \
                 a/\u{2060}b.",
            ),
            ("@@ //", "@\u{2060}@\u{2060} /\u{2060}/\u{2060}"),
        ] {
            let mut n = notice();
            n.cause = cause.into();
            let expected =
                GOLDEN_TEXT.replace("It is started with a flag it does not know.", joined);
            assert_eq!(telegram_of(&n), expected, "{cause}");
            // The same text once the joiners are taken out, and only Telegram's has them.
            assert_eq!(unjoin(&telegram_of(&n), &['@', '/']), text(&n));
            assert!(text(&n).contains(cause));
            // Slack's has them after '@' only.
            assert_eq!(
                slack_of(&n).contains(JOINER),
                cause.contains('@'),
                "{cause}"
            );
            assert!(!slack_of(&n).contains("/\u{2060}"), "{cause}");
            assert_eq!(json_body(&n, "0.2.0")["explanation"]["cause"], cause);
            check_bodies(&n, cause);
        }
        // Every field of the text, the names included (header 5, the facts' reason, summary,
        // cause, one step, confidence and fingerprint), gets them.
        let n = filled("@x/", 1);
        assert_eq!(telegram_of(&n).matches("@\u{2060}x/\u{2060}").count(), 11);
        // A joiner already in the text is kept, and the one added follows it.
        let mut n = notice();
        n.cause = "@\u{2060}x".into();
        assert!(telegram_of(&n).contains("@\u{2060}\u{2060}x"));
        check_bodies(&n, "a joiner in the text");
    }

    #[test]
    fn slack_gets_a_word_joiner_after_every_at_sign() {
        // Slack turned a plain @here and @channel into mentions in a real post on 2026-10-30,
        // although the body says "parse": "none".
        let mut n = notice();
        n.summary = "@here @channel @everyone <!here> and https://example.com/a".into();
        let slack = slack_of(&n);
        assert!(
            slack.contains(
                "@\u{2060}here @\u{2060}channel @\u{2060}everyone &lt;!here&gt; and https://example.com/a"
            ),
            "{slack}"
        );
        assert!(!slack.contains("@here") && !slack.contains("@channel"));
        check_bodies(&n, "slack mentions");
    }

    #[test]
    fn a_text_full_of_at_signs_stays_within_4000_units_with_its_joiners() {
        // Over the cap: Telegram's text is cut earlier than the shared text, so that each '@' and
        // its joiner fit.
        let mut n = notice();
        n.summary = "@".repeat(5000);
        let t = text(&n);
        assert_eq!(units(&t), MAX_TEXT_UNITS);
        let telegram = telegram_of(&n);
        assert!(units(&telegram) <= MAX_TEXT_UNITS, "{}", units(&telegram));
        assert!(
            units(&telegram) >= MAX_TEXT_UNITS - 1,
            "cut too early: {}",
            units(&telegram)
        );
        let header = &preamble(&n);
        let ats = (MAX_TEXT_UNITS - header.len()) / 2;
        assert_eq!(telegram, format!("{header}{}", "@\u{2060}".repeat(ats)));
        check_bodies(&n, "at signs over the cap");
        // Every field at the cap, in '@' and '/', and a cut that would fall between an '@' and
        // its joiner.
        for c in ["@", "/", "@/"] {
            let n = filled(&c.repeat(MAX_TEXT_UNITS), 5);
            check_bodies(&n, c);
        }
        let mut n = notice();
        n.summary = format!("a{}", "@".repeat(5000));
        check_bodies(&n, "an odd cut");
        // Right at the cap: a text of exactly 4000 units with its joiners is not cut.
        let mut n = notice();
        let room = MAX_TEXT_UNITS - units(&uncut(&n)) + n.summary.len();
        n.summary = "@".repeat(room / 2);
        assert_eq!(units(&uncut(&n)) + room / 2, MAX_TEXT_UNITS - room % 2);
        assert_eq!(unjoin(&telegram_of(&n), &['@', '/']), uncut(&n));
        n.summary.push('@');
        assert!(uncut(&n).starts_with(&unjoin(&telegram_of(&n), &['@', '/'])));
        assert_ne!(unjoin(&telegram_of(&n), &['@', '/']), uncut(&n));
    }

    #[test]
    fn chat_ids_are_integers_or_channel_usernames() {
        assert_eq!(
            parse_chat_id("-1001234567890"),
            Some(ChatId::Id(-1001234567890))
        );
        assert_eq!(parse_chat_id("12345"), Some(ChatId::Id(12345)));
        assert_eq!(parse_chat_id("-1"), Some(ChatId::Id(-1)));
        assert_eq!(
            parse_chat_id("9223372036854775807"),
            Some(ChatId::Id(i64::MAX))
        );
        assert_eq!(
            parse_chat_id("-9223372036854775808"),
            Some(ChatId::Id(i64::MIN))
        );
        for valid in [
            "@valid_name",
            "@abcde",
            "@A1234",
            "@kausa_alerts_2",
            "@abcdefghijklmnopqrstuvwxyz012345", // 32 characters after the '@'
        ] {
            let chat = parse_chat_id(valid).unwrap_or_else(|| panic!("{valid} is refused"));
            assert!(matches!(chat, ChatId::Username(_)), "{valid}");
            assert_eq!(telegram_body(&notice(), &chat)["chat_id"], valid);
        }
        for invalid in [
            "",
            "0",
            "-0",
            "+1",
            "--1",
            "1.5",
            "1e3",
            "0x10",
            " 1",
            "1 ",
            "1_000",
            "9223372036854775808",
            "-9223372036854775809",
            "99999999999999999999",
            "@",
            "@ab",
            "@abcd",
            "@1abcd",
            "@_abcd",
            "@abc-de",
            "@abc.de",
            "@abcdefghijklmnopqrstuvwxyz0123456", // 33 characters after the '@'
            "valid_name",
            "@valid_name ",
            "@vàlid_name",
            "-@valid_name",
        ] {
            assert_eq!(parse_chat_id(invalid), None, "{invalid:?}");
        }
    }

    #[test]
    fn nothing_panics_on_odd_input() {
        let long = "\u{1F600}a\u{301}".repeat(10_000);
        for text in [
            "",
            "\u{0}",
            "\u{FEFF}",
            "\u{301}",
            "a\u{301}",
            "\u{1F600}",
            "\r\n",
            "\u{10FFFF}",
            "&&&<<<>>>",
            "&amp;",
            "@/@/",
            "\u{2060}",
            "/\u{2060}@",
            long.as_str(),
        ] {
            for steps in [0, 1, 5, 50] {
                let n = filled(text, steps);
                check_bodies(&n, &format!("{text:?} with {steps} steps"));
                let _ = telegram_body(&n, &ChatId::Username("@valid_name".into()));
                let _ = parse_chat_id(text);
            }
        }
    }

    // Acceptance tests for docs/adr/0025-withhold-destructive-commands.md, written before the
    // code. They use `pub const WITHHELD: &str`, the same text as `prompt::WITHHELD` (a test in
    // notify.rs ties them): when it is the first step, the plain text puts it on the line after
    // the header and numbers the other steps from 1. The `json` body is unchanged: the notice is
    // `steps[0]`.

    /// The reference notice, withheld: the notice first, then the reference step, at low.
    fn withheld_notice(steps: &[&str]) -> Notice {
        let mut n = notice();
        n.steps = std::iter::once(WITHHELD)
            .chain(steps.iter().copied())
            .map(str::to_owned)
            .collect();
        n.confidence = "low".into();
        n
    }

    #[test]
    fn a_withheld_notice_follows_the_mark() {
        let n = withheld_notice(&["Check the container's args in the Deployment."]);
        let expected = format!(
            "kausa: crash loop (D001) in shop, Deployment web\n\
             Facts: reason CrashLoopBackOff, exit code 1. Pods seen failing: 2. Pods now: 3.\n\
             Model's explanation, not verified:\n\
             {WITHHELD}\n\
             The container exits right after it starts.\n\
             Likely cause: It is started with a flag it does not know.\n\
             Check:\n\
             1. Check the container's args in the Deployment.\n\
             Confidence: low \u{b7} fingerprint 5d0c2b7e9a1f4c38"
        );
        assert_eq!(text(&n), expected);
        assert_eq!(uncut(&n), expected);
        // Slack and Telegram show the same lines: the notice holds no '@', '/', '&', '<' or '>'.
        assert_eq!(slack_of(&n), expected);
        assert_eq!(telegram_of(&n), expected);
        check_bodies(&n, "withheld");
        // The notice alone: no Check block.
        let alone = withheld_notice(&[]);
        assert_eq!(
            text(&alone),
            format!(
                "kausa: crash loop (D001) in shop, Deployment web\n\
                 Facts: reason CrashLoopBackOff, exit code 1. Pods seen failing: 2. \
                 Pods now: 3.\n\
                 Model's explanation, not verified:\n\
                 {WITHHELD}\n\
                 The container exits right after it starts.\n\
                 Likely cause: It is started with a flag it does not know.\n\
                 Confidence: low \u{b7} fingerprint 5d0c2b7e9a1f4c38"
            )
        );
        check_bodies(&alone, "the notice alone");
        // The steps after the notice are numbered from 1.
        let four = withheld_notice(&["s1", "s2", "s3", "s4"]);
        assert!(
            text(&four).contains(&format!(
                "\n{MARK}\n{WITHHELD}\nThe container exits right after it starts.\n\
                 Likely cause: It is started with a flag it does not know.\n\
                 Check:\n1. s1\n2. s2\n3. s3\n4. s4\nConfidence: low "
            )),
            "four steps after the notice"
        );
        // The notice anywhere else is an ordinary step.
        let mut later = notice();
        later.steps.push(WITHHELD.into());
        assert!(
            text(&later).contains(&format!(
                "\nCheck:\n1. Check the container's args in the \
                                            Deployment.\n2. {WITHHELD}\nConfidence: "
            )),
            "the notice second"
        );
        check_bodies(&later, "the notice second");
    }

    #[test]
    fn a_withheld_notice_keeps_the_json_body() {
        let n = withheld_notice(&["Check the container's args in the Deployment."]);
        let body = json_body(&n, "0.7.0");
        let mut golden: Value = serde_json::from_str(GOLDEN_JSON).expect("the golden JSON parses");
        golden["explanation"]["steps"] =
            json!([WITHHELD, "Check the container's args in the Deployment."]);
        golden["explanation"]["confidence"] = json!("low");
        assert_eq!(body, golden);
        assert_eq!(body["schema"], SCHEMA);
    }

    #[test]
    fn a_withheld_notice_over_the_cap_keeps_the_notice_whole() {
        // Fields far over the cap, one or two units a character: the cut falls after the notice,
        // which stays whole right after the mark, and every body keeps its invariants.
        for (i, c) in ["x", "\u{e9}", "\u{1f600}", "&"].into_iter().enumerate() {
            let long = c.repeat(MAX_TEXT_UNITS);
            let mut n = withheld_notice(&[&long, &long, &long, &long]);
            n.summary.clone_from(&long);
            n.cause = long;
            let t = text(&n);
            assert!(
                t.starts_with(&format!(
                    "kausa: crash loop (D001) in shop, Deployment web\n\
                     Facts: reason CrashLoopBackOff, exit code 1. Pods seen failing: 2. \
                     Pods now: 3.\n{MARK}\n{WITHHELD}\n"
                )),
                "case {i}: the notice is not whole after the mark"
            );
            assert!(units(&t) <= MAX_TEXT_UNITS, "case {i}");
            check_bodies(&n, &format!("withheld over the cap, case {i}"));
        }
        // Every text field over the cap: the header alone fills the text, and the cut still holds.
        let mut n = filled(&"@/".repeat(MAX_TEXT_UNITS), 3);
        n.steps[0] = WITHHELD.into();
        check_bodies(&n, "every field over the cap, withheld");
    }

    #[test]
    fn the_notice_is_the_text_of_the_adr() {
        assert_eq!(WITHHELD.len(), 171);
        assert!(WITHHELD.starts_with("Withheld by kausa: "));
        assert!(WITHHELD.is_ascii());
        for c in ['@', '/', '&', '<', '>', '\n'] {
            assert!(!WITHHELD.contains(c), "the notice holds {c:?}");
        }
    }

    /// The example of 0028, point 6, built from an entry as every message is.
    fn remediation() -> Proposal {
        let entry = remediation::example_entry(Detection::OutOfMemory, "5d0c2b7e9a1f4c38");
        let at = "2026-11-24T10:00:12Z".parse().expect("a timestamp");
        Proposal::new(&entry, Action::RaiseMemoryLimit, at)
    }

    #[test]
    fn the_remediation_json_body_is_the_adr_example() {
        let golden: Value =
            serde_json::from_str(GOLDEN_REMEDIATION_JSON).expect("the golden JSON parses");
        assert_eq!(remediation_json_body(&remediation(), "0.8.0"), golden);
        // The golden file is the ADR's block, byte for byte.
        let adr = include_str!("../docs/adr/0028-incident-resource-and-remediation-report.md");
        let block = format!("```json\n{}\n```", GOLDEN_REMEDIATION_JSON.trim_end());
        assert!(adr.contains(&block), "the ADR lacks:\n{block}");
    }

    #[test]
    fn the_remediation_json_body_has_these_fields_and_no_other() {
        let body = remediation_json_body(&remediation(), "0.8.0");
        let keys = |v: &Value| -> Vec<String> {
            let mut keys: Vec<String> = v.as_object().expect("an object").keys().cloned().collect();
            keys.sort();
            keys
        };
        assert_eq!(
            keys(&body),
            [
                "detection",
                "fingerprint",
                "kausa_version",
                "object",
                "remediation",
                "schema",
                "type"
            ]
        );
        assert_eq!(keys(&body["detection"]), ["id", "name"]);
        assert_eq!(
            keys(&body["object"]),
            ["apiVersion", "kind", "name", "namespace"]
        );
        assert_eq!(keys(&body["remediation"]), ["action", "result", "time"]);
        assert_eq!(body["schema"], SCHEMA);
        assert_eq!(body["type"], "remediation");
        assert_eq!(body["remediation"]["result"], "proposed");
    }

    #[test]
    fn the_remediation_text_is_the_adr_line() {
        let line = "kausa: kurita proposed raise-memory-limit for out of memory (D003) in shop, \
                    Deployment web";
        assert_eq!(remediation_text(&remediation()), line);
        assert_eq!(
            remediation_slack_body(&remediation()),
            json!({
                "text": line,
                "mrkdwn": false,
                "unfurl_links": false,
                "unfurl_media": false,
                "parse": "none",
            })
        );
        let chat = ChatId::Id(-1001234567890);
        assert_eq!(
            remediation_telegram_body(&remediation(), &chat),
            json!({
                "chat_id": -1001234567890_i64,
                "text": line,
                "link_preview_options": {"is_disabled": true},
            })
        );
    }

    const GOLDEN_CLOSED_JSON: &str = include_str!("../tests/golden/notification-closed.json");
    const GOLDEN_OUTCOME_JSON: &str = include_str!("../tests/golden/notification-outcome.json");
    /// Every line of the end messages: each `closed` combination of `how`, basis, Pod count and
    /// `recorded`, then each `outcome` action and result.
    const GOLDEN_END_LINES: &str = include_str!("../tests/golden/notification-end-lines.txt");

    fn at(text: &str) -> k8s_openapi::jiff::Timestamp {
        text.parse().expect("a timestamp")
    }

    /// The entry of the examples of 0029's point 4, first seen at 09:30:05.
    fn end_entry(detection: Detection) -> crate::incident_resource::table::Entry {
        remediation::example_entry_at(detection, "5d0c2b7e9a1f4c38", "2026-11-24T09:30:05Z")
    }

    /// The `closed` example of 0029's point 4, with `how`, the Pods and the record given.
    fn closed(
        detection: Detection,
        how: crate::end::How,
        pods: usize,
        recorded: crate::end::Recorded,
    ) -> crate::end::Closed {
        let times = (at("2026-11-24T09:58:42Z"), at("2026-11-24T10:04:12Z"));
        crate::end::Closed::new(&end_entry(detection), how, times, pods, recorded)
            .expect("a detection that closes")
    }

    /// kurita's record of the examples: `action`, proposed at 09:41:20.
    fn accepted(action: Action) -> crate::incident_resource::table::Accepted {
        crate::incident_resource::table::Accepted {
            action,
            proposed_at: at("2026-11-24T09:41:20Z").as_second(),
        }
    }

    /// The `outcome` example of 0029's point 4, with the action and the result given.
    fn ended(
        detection: Detection,
        action: Action,
        verdict: crate::outcome::Verdict,
    ) -> crate::end::Ended {
        let window = std::time::Duration::from_secs(3600);
        let end = at("2026-11-24T09:55:40Z");
        crate::end::Ended::new(
            &end_entry(detection),
            accepted(action),
            window,
            verdict,
            end,
        )
        .expect("an action with an outcome")
    }

    fn closed_example() -> crate::end::Closed {
        let yes = crate::end::Recorded::Yes(Action::RaiseMemoryLimit, at("2026-11-24T09:41:20Z"));
        closed(
            Detection::OutOfMemory,
            crate::end::How::StoppedObserving,
            3,
            yes,
        )
    }

    fn outcome_example() -> crate::end::Ended {
        let observed = crate::outcome::Verdict::Observed;
        ended(Detection::OutOfMemory, Action::RaiseMemoryLimit, observed)
    }

    /// `text` with its runs of white space made one space: a Markdown paragraph's wrapped line.
    fn unwrapped(text: &str) -> String {
        text.split_whitespace().collect::<Vec<_>>().join(" ")
    }

    #[test]
    fn the_end_json_bodies_are_the_adr_examples() {
        let adr = include_str!("../docs/adr/0029-incident-end-report.md");
        for (golden, body) in [
            (
                GOLDEN_CLOSED_JSON,
                closed_json_body(&closed_example(), "0.9.0"),
            ),
            (
                GOLDEN_OUTCOME_JSON,
                outcome_json_body(&outcome_example(), "0.9.0"),
            ),
        ] {
            let parsed: Value = serde_json::from_str(golden).expect("the golden JSON parses");
            assert_eq!(body, parsed);
            // The golden file is the ADR's block, byte for byte.
            let block = format!("```json\n{}\n```", golden.trim_end());
            assert!(adr.contains(&block), "the ADR lacks:\n{block}");
        }
    }

    #[test]
    fn the_end_json_bodies_have_these_fields_and_no_other() {
        use crate::end::{How, Recorded};
        let keys = |v: &Value| -> Vec<String> {
            let mut keys: Vec<String> = v.as_object().expect("an object").keys().cloned().collect();
            keys.sort();
            keys
        };
        let common = [
            "detection",
            "fingerprint",
            "first_seen",
            "kausa_version",
            "object",
            "schema",
            "type",
        ];
        let with = |last: &str| {
            let mut all: Vec<String> = common.iter().map(|k| (*k).to_owned()).collect();
            all.push(last.to_owned());
            all.sort();
            all
        };
        let body = closed_json_body(&closed_example(), "0.9.0");
        let mut all = with("closed");
        all.push("remediation".to_owned());
        all.sort();
        assert_eq!(keys(&body), all);
        assert_eq!(
            keys(&body["closed"]),
            ["at", "basis", "how", "last_seen", "pods_now"]
        );
        assert_eq!(
            keys(&body["remediation"]),
            ["action", "recorded", "result", "time"]
        );
        // Without a record, `remediation` says only which: a `no` has no action and no time.
        for recorded in [Recorded::No, Recorded::NotRead, Recorded::SourceMissing] {
            let c = closed(Detection::OutOfMemory, How::SourceLost, 0, recorded);
            let body = closed_json_body(&c, "0.9.0");
            assert_eq!(body["remediation"], json!({"recorded": recorded.as_str()}));
            assert_eq!(body["closed"]["how"], "source-lost");
            assert_eq!(body["closed"]["pods_now"], 0);
        }
        // D012 and D013 have no count of Pods; the count stops at 1,000,000.
        for detection in [Detection::ClaimProvisioning, Detection::AutoscalerMetrics] {
            let c = closed(detection, How::StoppedObserving, 5, Recorded::NotRead);
            let body = closed_json_body(&c, "0.9.0");
            assert_eq!(keys(&body["closed"]), ["at", "basis", "how", "last_seen"]);
            assert_eq!(body["closed"]["basis"], "event");
        }
        let many = closed(
            Detection::CrashLoop,
            How::StoppedObserving,
            usize::MAX,
            Recorded::No,
        );
        assert_eq!(
            closed_json_body(&many, "0.9.0")["closed"]["pods_now"],
            1_000_000
        );

        let body = outcome_json_body(&outcome_example(), "0.9.0");
        assert_eq!(keys(&body), with("outcome"));
        assert_eq!(
            keys(&body["outcome"]),
            [
                "action",
                "condition",
                "ended_at",
                "result",
                "result_of_record",
                "time",
                "window_seconds"
            ]
        );
    }

    #[test]
    fn a_detection_that_never_closes_and_a_pair_with_no_outcome_have_no_message() {
        use crate::end::{Closed, Ended, How, Recorded};
        use crate::outcome::Verdict;
        let times = (at("2026-11-24T09:58:42Z"), at("2026-11-24T10:04:12Z"));
        let entry = end_entry(Detection::JobFailed);
        assert_eq!(
            Closed::new(&entry, How::StoppedObserving, times, 1, Recorded::No),
            None
        );
        let window = std::time::Duration::from_secs(3600);
        let end = at("2026-11-24T09:55:40Z");
        let entry = end_entry(Detection::ProbeFailure);
        let a = accepted(Action::RaiseMemoryLimit);
        assert_eq!(Ended::new(&entry, a, window, Verdict::Observed, end), None);
        let entry = end_entry(Detection::CrashLoop);
        let a = accepted(Action::Inspect);
        assert_eq!(Ended::new(&entry, a, window, Verdict::Observed, end), None);
    }

    /// Every line of the end messages, in the order of `GOLDEN_END_LINES`.
    fn end_lines() -> String {
        use crate::end::{How, Recorded};
        use crate::outcome::Verdict;
        let mut lines = Vec::new();
        for how in How::ALL {
            for detection in [
                Detection::OutOfMemory,
                Detection::PodEvicted,
                Detection::ProbeFailure,
                Detection::ClaimProvisioning,
            ] {
                let action = match detection {
                    Detection::OutOfMemory => Action::RaiseMemoryLimit,
                    _ => Action::Inspect,
                };
                for recorded in [
                    Recorded::Yes(action, at("2026-11-24T09:41:20Z")),
                    Recorded::No,
                    Recorded::NotRead,
                    Recorded::SourceMissing,
                ] {
                    lines.push(closed_text(&closed(detection, how, 3, recorded)));
                }
            }
        }
        lines.push(closed_text(&closed(
            Detection::CrashLoop,
            How::StoppedObserving,
            1,
            Recorded::NotRead,
        )));
        for (detection, action) in [
            (Detection::CrashLoop, Action::RolloutUndo),
            (Detection::OutOfMemory, Action::RaiseMemoryLimit),
            (Detection::ImagePull, Action::SetImagePullPolicy),
        ] {
            for verdict in Verdict::ALL {
                lines.push(outcome_text(&ended(detection, action, verdict)));
            }
        }
        lines.join("\n") + "\n"
    }

    #[test]
    fn the_end_lines_are_the_golden_file() {
        let lines = end_lines();
        if lines != GOLDEN_END_LINES {
            eprintln!("--- end lines ---\n{lines}--- end ---");
        }
        assert_eq!(lines, GOLDEN_END_LINES);
        // The ADR's example is the first line.
        let adr = unwrapped(include_str!("../docs/adr/0029-incident-end-report.md"));
        let first = closed_text(&closed_example());
        assert_eq!(lines.lines().next(), Some(first.as_str()));
        assert!(adr.contains(&first), "the ADR lacks:\n{first}");
        // No line breaks, and nothing either receiver could turn into a mention, a command or a
        // link.
        for line in lines.lines() {
            assert!(!line.contains(['@', '/', '&', '<', '>']), "{line}");
        }
    }

    #[test]
    fn the_end_bodies_of_slack_and_telegram_carry_the_line() {
        let chat = ChatId::Id(-1001234567890);
        let line = closed_text(&closed_example());
        assert_eq!(
            closed_slack_body(&closed_example()),
            json!({
                "text": line,
                "mrkdwn": false,
                "unfurl_links": false,
                "unfurl_media": false,
                "parse": "none",
            })
        );
        assert_eq!(
            closed_telegram_body(&closed_example(), &chat),
            json!({
                "chat_id": -1001234567890_i64,
                "text": line,
                "link_preview_options": {"is_disabled": true},
            })
        );
        let line = outcome_text(&outcome_example());
        assert_eq!(
            outcome_slack_body(&outcome_example()),
            json!({
                "text": line,
                "mrkdwn": false,
                "unfurl_links": false,
                "unfurl_media": false,
                "parse": "none",
            })
        );
        assert_eq!(
            outcome_telegram_body(&outcome_example(), &chat),
            json!({
                "chat_id": -1001234567890_i64,
                "text": line,
                "link_preview_options": {"is_disabled": true},
            })
        );
    }
}
