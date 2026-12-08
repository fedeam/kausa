//! kausa: a tiny Kubernetes controller that explains failing workloads with an LLM. It reads the
//! cluster and writes nothing but its own Events and, with `--history`, its own Explanation
//! objects, with `--incidents`, its own Incident objects, and, with `--leader-lease`, the spec of
//! its one Lease.
//!
//! Pre-alpha. `kausa run` watches the cluster and logs incidents and, with `--endpoint` or
//! `--dry-run`, sends or logs a redacted request for each; with `--endpoint`, the explanation is
//! also an Event on the failing object unless `--no-events`, and, with `--history`, kept in an
//! Explanation object in its namespace, and, with `--notify-url-file`, posted to a webhook.

mod breaker;
mod budget;
mod check;
mod context;
mod detect;
mod end;
mod events;
mod explain;
mod fact;
mod fingerprint;
mod history;
mod incident;
mod incident_resource;
mod incidents;
mod leader;
mod log;
mod metrics;
mod model;
mod notification;
mod notify;
mod outcome;
mod owner;
mod prompt;
mod record;
mod redact;
mod remediation;
mod remediations;
mod report;
mod run;

use std::ffi::OsString;
use std::io::{self, Write};
use std::process::ExitCode;
use std::time::Duration;

use k8s_openapi::jiff::SignedDuration;
use serde_json::json;

use owner::{is_dns_label, is_dns_subdomain};

const VERSION_LINE: &str = concat!(env!("CARGO_PKG_NAME"), " ", env!("CARGO_PKG_VERSION"), "\n");

/// The default settle window: a failure has to persist this long to be an incident.
const DEFAULT_SETTLE_SECONDS: u32 = 60;

/// How many days `kausa run --incidents` keeps an Incident without `--incident-days`
/// (docs/adr/0028-incident-resource-and-remediation-report.md, point 4).
const DEFAULT_INCIDENT_DAYS: u32 = 1;

/// How many days `kausa run --history` keeps an explanation without `--history-days`
/// (docs/adr/0014-explanation-history.md).
const DEFAULT_HISTORY_DAYS: u32 = 7;

/// The most namespaces `kausa run --namespace` watches (docs/adr/0013-namespaced-install-mode.md).
/// The help line spells the number out, so the two must change together.
const MAX_NAMESPACES: usize = 32;

/// A model call's total timeout without `--model-timeout`, in seconds, and the values the flag
/// takes (docs/adr/0020-check-the-endpoint.md). The help line spells them out.
const DEFAULT_MODEL_TIMEOUT: u64 = 120;
const MODEL_TIMEOUTS: std::ops::RangeInclusive<u64> = 10..=600;

/// The flags of `kausa run` that `kausa check-endpoint` refuses by name: every flag of `run` but
/// the six model flags they share ([`ModelFlags`]).
const RUN_ONLY_FLAGS: [&str; 25] = [
    "--settle-seconds",
    "--namespace",
    "--no-rollouts",
    "--dry-run",
    "--no-logs",
    "--no-events",
    "--history",
    "--history-days",
    "--incidents",
    "--incident-days",
    "--report-remediations",
    "--report-end",
    "--outcome-window-minutes",
    "--notify-url-file",
    "--notify-format",
    "--notify-telegram-chat-id",
    "--notify-token-file",
    "--notify-allow-http",
    "--notify-max-per-hour",
    "--max-calls-per-hour",
    "--max-calls-per-day",
    "--max-input-tokens",
    "--dedup-hours",
    "--metrics-address",
    "--leader-lease",
];

const HELP: &str = concat!(
    env!("CARGO_PKG_NAME"),
    " ",
    env!("CARGO_PKG_VERSION"),
    "\n",
    env!("CARGO_PKG_DESCRIPTION"),
    ".\n",
    "\n",
    "Status: pre-alpha. `kausa run` detects and groups failures, logs each incident\n",
    "with a statement of its facts and writes that statement as a Detected Event on\n",
    "the failing workload; with --endpoint it also explains each one with the model,\n",
    "within a call budget, and writes the explanation as an Event, marked as the\n",
    "model's and not verified.\n",
    "\n",
    "Usage:\n",
    "  kausa run [OPTIONS]    Run the controller\n",
    "  kausa check-endpoint [OPTIONS]  Send one synthetic request to the model endpoint\n",
    "  kausa -h, --help       Print this help\n",
    "  kausa -V, --version    Print the version\n",
    "\n",
    "Options of kausa run:\n",
    "  --settle-seconds <N>   How long a failure must persist (0-3600, default 60)\n",
    "  --namespace <NAME>     Watch only this namespace; repeat for more (up to 32)\n",
    "  --no-rollouts          Do not watch Deployments for stalled rollouts (D014)\n",
    "  --endpoint <URL>       OpenAI-compatible base URL, e.g. https://host/v1;\n",
    "                         each incident's redacted context is sent there\n",
    "  --model <NAME>         The model to ask (needed with --endpoint)\n",
    "  --api-key-file <PATH>  A file with the API key (or KAUSA_API_KEY)\n",
    "  --allow-http           Allow a plain http:// endpoint (local or in-cluster)\n",
    "  --dry-run              Log the redacted request instead of sending it\n",
    "  --no-logs              Do not read container logs\n",
    "  --no-json-schema       Do not ask for structured output (response_format)\n",
    "  --model-timeout <N>    A call's total timeout in seconds (10-600, default 120)\n",
    "  --no-events            Do not write Events (log the incidents and\n",
    "                         explanations only)\n",
    "  --history              Keep each incident's explanations in an Explanation\n",
    "                         object in its namespace (needs the CRD)\n",
    "  --history-days <N>     Delete history older than N days (1-30, default 7)\n",
    "  --incidents            Keep each settled incident's facts in an Incident\n",
    "                         object in its namespace (needs the CRD)\n",
    "  --incident-days <N>    Delete Incidents older than N days (1-30, default 1)\n",
    "  --report-remediations  Post kurita's proposals for these Incidents to the\n",
    "                         webhook (needs --incidents and --notify-url-file)\n",
    "  --report-end           Log when kausa stopped seeing an Incident's failure,\n",
    "                         and post it to the webhook (needs --incidents)\n",
    "  --outcome-window-minutes <N>  How long to look for the change of a reported\n",
    "                         proposal (20-360, default 60; needs --report-end\n",
    "                         and --report-remediations)\n",
    "  --notify-url-file <PATH>  Post each detection and each new explanation to the\n",
    "                            webhook whose URL is in this file\n",
    "  --notify-format <FORMAT>  json (default), slack or telegram\n",
    "  --notify-telegram-chat-id <ID>  telegram's chat: an integer or @channel\n",
    "  --notify-token-file <PATH>  json only: a bearer token for the webhook\n",
    "  --notify-allow-http       Allow a plain http:// webhook (local or in-cluster)\n",
    "  --notify-max-per-hour <N>  Detections posted in any hour (1-3600, default 30);\n",
    "                            as many remediations, counted apart\n",
    "  --max-calls-per-hour <N>  Model calls allowed in any hour (default 30); each\n",
    "                            start allows 3 at once, then one every 3600/N seconds\n",
    "  --max-calls-per-day <N>   Model calls allowed in any day, per process\n",
    "                            (default 200)\n",
    "  --max-input-tokens <N>    Cap on a request's estimated tokens (default 6000)\n",
    "  --dedup-hours <N>         Reuse an explanation for N hours (default 6)\n",
    "  --metrics-address <ADDR>  Serve /metrics, /healthz and /readyz there\n",
    "                            (for example 0.0.0.0:9090)\n",
    "  --leader-lease <NS>/<NAME>  Act only while holding this Lease; wait as a\n",
    "                              standby otherwise (for two replicas)\n",
    "\n",
    "  kausa run uses the in-cluster service account when it runs in a Pod, and the\n",
    "  current context of the kubeconfig otherwise. It watches Pods, Warning events\n",
    "  and Deployments, groups the failures of one workload into one incident once\n",
    "  they persist for the settle window, and writes one JSON object per line to\n",
    "  stdout. It stops on SIGTERM or Ctrl-C.\n",
    "\n",
    "Options of kausa check-endpoint:\n",
    "  --endpoint <URL>       OpenAI-compatible base URL to check (required)\n",
    "  --model <NAME>         The model to ask (required)\n",
    "  --api-key-file <PATH>  A file with the API key (or KAUSA_API_KEY)\n",
    "  --allow-http           Allow a plain http:// endpoint (local or in-cluster)\n",
    "  --no-json-schema       Do not ask for structured output (response_format)\n",
    "  --model-timeout <N>    The call's total timeout in seconds (10-600, default 120)\n",
    "\n",
    "  kausa check-endpoint reads nothing from the cluster. It sends one fixed request\n",
    "  with synthetic data, outside the call budget (the provider may bill it), and\n",
    "  writes one JSON line that names the step that failed. It exits with 0 when the\n",
    "  check passed, 1 when it failed, and 2 on a usage error or when stdout cannot\n",
    "  be written.\n",
    "\n",
    "By design, kausa never reads Secrets or ConfigMaps, writes nothing but Events\n",
    "and, with --history, its own Explanation objects, with --incidents, its own\n",
    "Incident objects, and, with --leader-lease, the spec of its one Lease, and\n",
    "sends nothing unredacted to the model. With --notify-url-file, only the\n",
    "documented fields of each detection, each new explanation and, with\n",
    "--report-remediations, each proposal of kurita's it reports and, with\n",
    "--report-end, each end of an Incident it reports go to the webhook.\n",
    "\n",
    "Exit status: 0 on success or a clean stop, 1 when it cannot start or a watch\n",
    "ends (watch errors are logged and retried), 2 on a usage error or when stdout\n",
    "cannot be written.\n",
);

fn main() -> ExitCode {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    run_cli(&args)
}

fn run_cli(args: &[OsString]) -> ExitCode {
    let Some((first, rest)) = args.split_first() else {
        return usage_error("no command or option given");
    };
    let output = match first.to_str() {
        Some("-h" | "--help") => HELP,
        Some("-V" | "--version") => VERSION_LINE,
        Some("run") => return run_command(rest),
        Some("check-endpoint") => return check_command(rest),
        _ => {
            return usage_error(&format!(
                "unknown command or option '{}'",
                first.to_string_lossy()
            ));
        }
    };
    if let Some(extra) = rest.first() {
        return usage_error(&format!(
            "unexpected argument '{}'",
            extra.to_string_lossy()
        ));
    }
    write_stdout(output)
}

fn run_command(args: &[OsString]) -> ExitCode {
    let mut settle_seconds = DEFAULT_SETTLE_SECONDS;
    let mut model_flags = ModelFlags::default();
    let (mut dry_run, mut no_logs) = (false, false);
    let mut no_events = false;
    let mut no_rollouts = false;
    let mut history = false;
    let mut history_days: Option<u32> = None;
    let mut incidents = false;
    let mut incident_days: Option<u32> = None;
    let mut report_remediations = false;
    let mut report_end = false;
    let mut outcome_window: Option<u64> = None;
    let mut metrics_address: Option<String> = None;
    let mut namespaces: Vec<String> = Vec::new();
    let mut leader_lease: Option<(String, String)> = None;
    let mut notify_flags = NotifyFlags::default();
    let mut notify_max_per_hour: Option<usize> = None;
    let mut limits = Limits::default();
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let flag = arg.to_string_lossy();
        // A repeated model flag keeps its last value, as before kausa check-endpoint.
        match model_flags.take(&flag, &mut args, false) {
            Ok(true) => continue,
            Ok(false) => {}
            Err(message) => return usage_error(&message),
        }
        let mut value = || -> Result<String, ExitCode> {
            match args.next().map(|v| v.to_str()) {
                Some(Some(v)) if !v.is_empty() => Ok(v.to_owned()),
                _ => Err(usage_error(&format!("{flag} needs a value"))),
            }
        };
        match flag.as_ref() {
            "--settle-seconds" => match value() {
                Ok(v) => match v.parse::<u32>() {
                    Ok(n) if n <= 3600 => settle_seconds = n,
                    _ => {
                        return usage_error(&format!(
                            "--settle-seconds takes a number of seconds from 0 to 3600, not '{v}'"
                        ));
                    }
                },
                Err(code) => return code,
            },
            "--max-calls-per-hour"
            | "--max-calls-per-day"
            | "--max-input-tokens"
            | "--dedup-hours" => {
                let name = flag.to_string();
                let parsed = match value() {
                    Ok(v) => v.parse::<usize>().ok().filter(|&n| n <= 1_000_000),
                    Err(code) => return code,
                };
                let Some(n) = parsed else {
                    return usage_error(&format!("{name} takes a whole number from 0 to 1000000"));
                };
                match name.as_str() {
                    "--max-calls-per-hour" => limits.per_hour = n,
                    "--max-calls-per-day" => limits.per_day = n,
                    "--max-input-tokens" => limits.input_tokens = n,
                    _ => limits.dedup_hours = n,
                }
            }
            "--namespace" => match value() {
                Ok(v) => namespaces.push(v),
                Err(code) => return code,
            },
            "--leader-lease" => {
                let value = match args.next().and_then(|v| v.to_str()) {
                    Some(v) if !v.is_empty() => v,
                    _ => return usage_error("--leader-lease needs <NAMESPACE>/<NAME>"),
                };
                if leader_lease.is_some() {
                    return usage_error("--leader-lease is given twice");
                }
                match parse_leader_lease(value) {
                    Ok(parts) => leader_lease = Some(parts),
                    Err(message) => return usage_error(&message),
                }
            }
            "--metrics-address" => match value() {
                Ok(v) if v.parse::<std::net::SocketAddr>().is_ok() => metrics_address = Some(v),
                Ok(v) => {
                    return usage_error(&format!(
                        "--metrics-address takes an address and port such as 127.0.0.1:9090, not '{v}'"
                    ));
                }
                Err(code) => return code,
            },
            "--history-days" => match value() {
                Ok(v) => match v.parse::<u32>() {
                    Ok(n) if (1..=30).contains(&n) => history_days = Some(n),
                    _ => {
                        return usage_error(&format!(
                            "--history-days takes a whole number of days from 1 to 30, not '{v}'"
                        ));
                    }
                },
                Err(code) => return code,
            },
            "--notify-url-file" => match args.next() {
                Some(path) => notify_flags.url_file = Some(path.clone()),
                None => return usage_error("--notify-url-file needs a value"),
            },
            "--notify-token-file" => match args.next() {
                Some(path) => notify_flags.token_file = Some(path.clone()),
                None => return usage_error("--notify-token-file needs a value"),
            },
            "--notify-format" => match value() {
                Ok(v) => match NotifyFormat::parse(&v) {
                    Some(format) => notify_flags.format = Some(format),
                    None => {
                        return usage_error(&format!(
                            "--notify-format takes json, slack or telegram, not '{v}'"
                        ));
                    }
                },
                Err(code) => return code,
            },
            "--notify-telegram-chat-id" => match value() {
                Ok(v) => notify_flags.chat_id = Some(v),
                Err(code) => return code,
            },
            "--notify-allow-http" => notify_flags.allow_http = true,
            "--notify-max-per-hour" => match value() {
                Ok(v) => match v.parse::<usize>() {
                    Ok(n) if notify::MAX_PER_HOUR.contains(&n) => notify_max_per_hour = Some(n),
                    _ => {
                        return usage_error(&format!(
                            "--notify-max-per-hour takes a whole number from 1 to 3600, not '{v}'"
                        ));
                    }
                },
                Err(code) => return code,
            },
            "--incident-days" => match value() {
                Ok(v) => match v.parse::<u32>() {
                    Ok(n) if (1..=30).contains(&n) => incident_days = Some(n),
                    _ => {
                        return usage_error(&format!(
                            "--incident-days takes a whole number of days from 1 to 30, not '{v}'"
                        ));
                    }
                },
                Err(code) => return code,
            },
            "--outcome-window-minutes" => match value() {
                Ok(v) => match v.parse::<u64>() {
                    Ok(n) if outcome::window(n).is_some() => outcome_window = Some(n),
                    _ => {
                        return usage_error(&format!(
                            "--outcome-window-minutes takes a whole number of minutes from 20 to 360, not '{v}'"
                        ));
                    }
                },
                Err(code) => return code,
            },
            "--history" => history = true,
            "--incidents" => incidents = true,
            "--report-remediations" => report_remediations = true,
            "--report-end" => report_end = true,
            "--no-events" => no_events = true,
            "--no-rollouts" => no_rollouts = true,
            "--dry-run" => dry_run = true,
            "--no-logs" => no_logs = true,
            _ => return usage_error(&format!("unexpected argument '{flag}'")),
        }
    }
    // POD_NAME is needed only with --leader-lease, and looked at only once the value is valid.
    let leader_lease = match leader_lease {
        None => None,
        Some((namespace, name)) => match check_pod_name(std::env::var("POD_NAME").ok()) {
            Ok(identity) => Some(run::LeaderLease {
                namespace,
                name,
                identity,
            }),
            Err(message) => return usage_error(message),
        },
    };
    if let Err(message) = check_namespaces(&namespaces) {
        return usage_error(&message);
    }
    let endpoint = model_flags.endpoint.is_some();
    if let Err(message) = check_history(history, history_days, dry_run, endpoint) {
        return usage_error(message);
    }
    if let Err(message) = check_incidents(incidents, incident_days, dry_run) {
        return usage_error(message);
    }
    let notify = notify_flags.url_file.is_some();
    if let Err(message) = check_report(report_remediations, incidents, notify, dry_run) {
        return usage_error(message);
    }
    let end = End {
        report: report_end,
        window: outcome_window,
    };
    if let Err(message) = check_end(&end, incidents, report_remediations, dry_run) {
        return usage_error(message);
    }
    let notifier = match check_notify(notify_flags, notify_max_per_hour.is_some(), dry_run) {
        Ok(notifier) => notifier,
        Err(message) => return usage_error(&message),
    };
    let explain = match explain_settings(
        model_flags,
        dry_run,
        no_logs,
        no_events,
        history.then(|| history_days.unwrap_or(DEFAULT_HISTORY_DAYS)),
        &limits,
    ) {
        Ok(settings) => settings,
        Err(message) => return usage_error(&message),
    };
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            let _ = log::error(
                "cannot start the runtime",
                json!({"error": error.to_string()}),
            );
            return ExitCode::FAILURE;
        }
    };
    let notify = notifier.map(|notifier| run::Notify {
        notifier,
        max_per_hour: notify_max_per_hour.unwrap_or(notify::DEFAULT_MAX_PER_HOUR),
        dedup_ttl: limits.dedup_ttl(),
    });
    let options = run::Options {
        settle: SignedDuration::from_secs(i64::from(settle_seconds)),
        explain,
        metrics_address,
        namespaces,
        rollouts: !no_rollouts,
        leader_lease,
        // docs/adr/0027-fact-statement-for-the-detections.md: the `Detected` Event is written
        // unless --no-events, and never in a dry run, with or without --endpoint.
        detected: (!no_events && !dry_run).then(|| {
            std::env::var("POD_NAME")
                .ok()
                .filter(|n| !n.is_empty())
                .unwrap_or_else(|| "kausa".to_owned())
        }),
        notify,
        // docs/adr/0028-incident-resource-and-remediation-report.md, point 1: the gate's window is
        // --dedup-hours.
        incidents: incident_settings(incidents, incident_days, report_remediations, &end, &limits),
    };
    match runtime.block_on(run::run(options)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(run::RunError::Failure(error)) => {
            let _ = log::error("stopped on an error", json!({"error": error}));
            ExitCode::FAILURE
        }
        // The log itself cannot be written: say so on stderr, the only place left.
        Err(run::RunError::Output(error)) => {
            let _ = writeln!(
                io::stderr().lock(),
                "error: cannot write to stdout: {error}"
            );
            ExitCode::from(2)
        }
    }
}

/// Checks the `--namespace` values in argument order: each must be a namespace name, the first
/// repeat is refused, and then the count against [`MAX_NAMESPACES`].
fn check_namespaces(namespaces: &[String]) -> Result<(), String> {
    let mut seen = std::collections::HashSet::new();
    for name in namespaces {
        if !is_dns_label(name) {
            return Err(format!(
                "--namespace takes a namespace name (lowercase letters, digits and '-', starting \
                 and ending with a letter or digit, at most 63 characters), not '{name}'"
            ));
        }
        if !seen.insert(name.as_str()) {
            return Err(format!("--namespace '{name}' is given twice"));
        }
    }
    if namespaces.len() > MAX_NAMESPACES {
        return Err(format!(
            "--namespace is given {} times; kausa watches at most {MAX_NAMESPACES} namespaces \
             (watch the whole cluster instead)",
            namespaces.len()
        ));
    }
    Ok(())
}

/// Splits the value of `--leader-lease` into its namespace and its Lease name
/// (docs/adr/0019-high-availability.md): exactly one `/` between two non-empty parts, a namespace
/// name and a DNS-1123 subdomain.
fn parse_leader_lease(value: &str) -> Result<(String, String), String> {
    let parts = value.split_once('/').filter(|(namespace, name)| {
        !namespace.is_empty() && !name.is_empty() && !name.contains('/')
    });
    let Some((namespace, name)) = parts else {
        return Err(format!(
            "--leader-lease takes <NAMESPACE>/<NAME>, not '{value}'"
        ));
    };
    if !is_dns_label(namespace) {
        return Err(format!(
            "--leader-lease: '{namespace}' is not a namespace name"
        ));
    }
    if !is_dns_subdomain(name) {
        return Err(format!("--leader-lease: '{name}' is not a Lease name"));
    }
    Ok((namespace.to_owned(), name.to_owned()))
}

/// The identity this replica holds the Lease with: `POD_NAME`, which `--leader-lease` needs,
/// non-empty and at most 253 bytes. It is compared byte for byte, never checked as a name.
fn check_pod_name(pod_name: Option<String>) -> Result<String, &'static str> {
    match pod_name.filter(|name| !name.is_empty()) {
        None => Err(
            "--leader-lease needs POD_NAME, the name this replica holds the Lease with (the chart \
             sets it from the Pod's name)",
        ),
        Some(name) if name.len() > 253 => Err("POD_NAME is longer than 253 bytes"),
        Some(name) => Ok(name),
    }
}

/// Checks `--history` and `--history-days` against the other flags, in this order: the days need
/// `--history`, which is not used with `--dry-run` and needs `--endpoint`.
fn check_history(
    history: bool,
    days: Option<u32>,
    dry_run: bool,
    endpoint: bool,
) -> Result<(), &'static str> {
    if days.is_some() && !history {
        return Err("--history-days needs --history");
    }
    if history && dry_run {
        return Err("--history is not used with --dry-run: no explanation is written");
    }
    if history && !endpoint {
        return Err("--history needs --endpoint");
    }
    Ok(())
}

/// Checks `--incidents` and `--incident-days` against the other flags, in this order: the days
/// need `--incidents`, which is not used with `--dry-run`
/// (docs/adr/0028-incident-resource-and-remediation-report.md, point 1).
fn check_incidents(incidents: bool, days: Option<u32>, dry_run: bool) -> Result<(), &'static str> {
    if days.is_some() && !incidents {
        return Err("--incident-days needs --incidents");
    }
    if incidents && dry_run {
        return Err("--incidents is not used with --dry-run: no Incident is written");
    }
    Ok(())
}

/// Checks `--report-remediations` against the other flags, in this order: it is not used with
/// `--dry-run`, and needs `--incidents` and `--notify-url-file`
/// (docs/adr/0028-incident-resource-and-remediation-report.md, point 6): it is never silently off.
fn check_report(
    report: bool,
    incidents: bool,
    notify: bool,
    dry_run: bool,
) -> Result<(), &'static str> {
    if !report {
        return Ok(());
    }
    if dry_run {
        return Err("--report-remediations is not used with --dry-run: no message is sent");
    }
    if !incidents {
        return Err("--report-remediations needs --incidents");
    }
    if !notify {
        return Err("--report-remediations needs --notify-url-file");
    }
    Ok(())
}

/// `--report-end` and `--outcome-window-minutes` as given
/// (docs/adr/0029-incident-end-report.md, point 7).
struct End {
    report: bool,
    window: Option<u64>,
}

/// Checks `--report-end` and `--outcome-window-minutes` against the other flags, in this order:
/// `--report-end` is not used with `--dry-run` and needs `--incidents`; the window needs
/// `--report-end` and `--report-remediations`, the outcome checks' two switches
/// (docs/adr/0029-incident-end-report.md, point 7). Neither is ever silently off.
fn check_end(
    end: &End,
    incidents: bool,
    report_remediations: bool,
    dry_run: bool,
) -> Result<(), &'static str> {
    if end.report {
        if dry_run {
            return Err("--report-end is not used with --dry-run: no Incident is written");
        }
        if !incidents {
            return Err("--report-end needs --incidents");
        }
    }
    if end.window.is_some() {
        if !end.report {
            return Err("--outcome-window-minutes needs --report-end");
        }
        if !report_remediations {
            return Err("--outcome-window-minutes needs --report-remediations");
        }
    }
    Ok(())
}

/// The `--notify-*` flags as given (docs/adr/0015-notifications.md). The two files are paths
/// only: what they hold is read by [`check_notify`] and never echoed.
#[derive(Default)]
struct NotifyFlags {
    url_file: Option<OsString>,
    format: Option<NotifyFormat>,
    chat_id: Option<String>,
    token_file: Option<OsString>,
    allow_http: bool,
}

/// The value of `--notify-format`; the Telegram chat comes from its own flag.
#[derive(Clone, Copy, PartialEq, Eq)]
enum NotifyFormat {
    Json,
    Slack,
    Telegram,
}

impl NotifyFormat {
    fn parse(value: &str) -> Option<Self> {
        match value {
            "json" => Some(Self::Json),
            "slack" => Some(Self::Slack),
            "telegram" => Some(Self::Telegram),
            _ => None,
        }
    }
}

/// Checks the `--notify-*` flags and builds the webhook's client, in this order: every other
/// notify flag needs `--notify-url-file` (the first one named in the order format, chat id, token
/// file, allow-http, max per hour), which is not used with `--dry-run`; the chat id is
/// for `telegram` only and the token file for `json` only; `telegram` needs a well-formed chat
/// id; then the URL file is read and its URL checked, and then the token file is read. `None`
/// when notifications are off. No message carries what either file holds.
fn check_notify(
    flags: NotifyFlags,
    max_per_hour: bool,
    dry_run: bool,
) -> Result<Option<notify::Notifier>, String> {
    let Some(url_file) = flags.url_file else {
        let given = [
            ("--notify-format", flags.format.is_some()),
            ("--notify-telegram-chat-id", flags.chat_id.is_some()),
            ("--notify-token-file", flags.token_file.is_some()),
            ("--notify-allow-http", flags.allow_http),
            ("--notify-max-per-hour", max_per_hour),
        ];
        return match given.into_iter().find(|&(_, given)| given) {
            Some((flag, _)) => Err(format!("{flag} needs --notify-url-file")),
            None => Ok(None),
        };
    };
    if dry_run {
        return Err(
            "--notify-url-file is not used with --dry-run: no explanation is written".into(),
        );
    }
    let format = flags.format.unwrap_or(NotifyFormat::Json);
    if flags.chat_id.is_some() && format != NotifyFormat::Telegram {
        return Err("--notify-telegram-chat-id is used only with --notify-format telegram".into());
    }
    if flags.token_file.is_some() && format != NotifyFormat::Json {
        return Err("--notify-token-file is used only with --notify-format json".into());
    }
    let format = match format {
        NotifyFormat::Json => notify::Format::Json,
        NotifyFormat::Slack => notify::Format::Slack,
        NotifyFormat::Telegram => {
            let Some(id) = flags.chat_id else {
                return Err("--notify-format telegram needs --notify-telegram-chat-id".into());
            };
            match notification::parse_chat_id(&id) {
                Some(chat) => notify::Format::Telegram(chat),
                None => {
                    return Err(format!(
                        "--notify-telegram-chat-id takes an integer or @ and a channel's \
                         username, not '{id}'"
                    ));
                }
            }
        }
    };
    let url_text = read_secret_file("--notify-url-file", &url_file)?;
    let url = notify::check_url(&url_text, &format, flags.allow_http).map_err(|problem| {
        format!(
            "the URL in --notify-url-file '{}' {problem}",
            url_file.to_string_lossy()
        )
    })?;
    let token = match &flags.token_file {
        Some(path) => Some(read_secret_file("--notify-token-file", path)?),
        None => None,
    };
    notify::Notifier::new(url, format, token, flags.allow_http).map(Some)
}

/// The trimmed content of the file `path` given to `flag`. The error names the flag and the path,
/// never the content.
fn read_secret_file(flag: &str, path: &OsString) -> Result<String, String> {
    let shown = path.to_string_lossy();
    let content = std::fs::read_to_string(path)
        .map_err(|e| format!("{flag} '{shown}' cannot be read: {e}"))?;
    let trimmed = content.trim();
    if trimmed.is_empty() {
        return Err(format!("{flag} '{shown}' is empty"));
    }
    Ok(trimmed.to_owned())
}

/// The explanation settings from the flags: `None` when neither `--endpoint` nor `--dry-run` is
/// given (kausa then only logs incidents). The API key comes from `--api-key-file` or the
/// environment variable `KAUSA_API_KEY`, never from an argument.
/// The cost limits from the flags.
struct Limits {
    per_hour: usize,
    per_day: usize,
    input_tokens: usize,
    dedup_hours: usize,
}

impl Limits {
    /// `--dedup-hours` as a duration: the explanation cache's and the `detected` messages' window,
    /// and the window of the incidents' gate.
    fn dedup_ttl(&self) -> std::time::Duration {
        std::time::Duration::from_secs(self.dedup_hours as u64 * 3600)
    }
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            per_hour: 30,
            per_day: 200,
            input_tokens: 6000,
            dedup_hours: 6,
        }
    }
}

/// `Options.incidents`: set by `--incidents` only, with `--incident-days` or its default, and the
/// gate's window of `--dedup-hours`.
fn incident_settings(
    incidents: bool,
    days: Option<u32>,
    report_remediations: bool,
    end: &End,
    limits: &Limits,
) -> Option<incidents::Settings> {
    incidents.then(|| incidents::Settings {
        window: limits.dedup_ttl(),
        days: days.unwrap_or(DEFAULT_INCIDENT_DAYS),
        report_remediations,
        report_end: end.report,
        outcome_window: end
            .window
            .and_then(outcome::window)
            .unwrap_or(outcome::DEFAULT_WINDOW),
    })
}

fn explain_settings(
    model_flags: ModelFlags,
    dry_run: bool,
    no_logs: bool,
    no_events: bool,
    history_days: Option<u32>,
    limits: &Limits,
) -> Result<Option<explain::Settings>, String> {
    if model_flags.endpoint.is_none() && !dry_run {
        if model_flags.any_but_endpoint() {
            return Err(
                "--model, --api-key-file, --allow-http, --no-json-schema and \
                        --model-timeout need --endpoint or --dry-run"
                    .into(),
            );
        }
        return Ok(None);
    }
    let api_key = model_flags.api_key()?;
    // With --dry-run, the endpoint is not used: no client, so neither its scheme nor
    // --model-timeout matters.
    let model_client = match (&model_flags.endpoint, dry_run) {
        (Some(url), false) => Some(model_flags.client(url, api_key)?),
        _ => None,
    };
    let mode = model_flags.mode();
    let model_name = match (model_flags.model, &model_client) {
        (Some(name), _) => name,
        (None, None) => "unset".to_owned(),
        (None, Some(_)) => return Err("--endpoint needs --model".into()),
    };
    Ok(Some(explain::Settings {
        model: model_client,
        model_name,
        logs: !no_logs,
        mode,
        max_tokens: prompt::MAX_TOKENS,
        max_input_tokens: limits.input_tokens,
        events: !no_events && !dry_run,
        history_days,
        calls_per_hour: limits.per_hour,
        calls_per_day: limits.per_day,
        dedup_ttl: limits.dedup_ttl(),
        instance: std::env::var("POD_NAME")
            .ok()
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| "kausa".to_owned()),
    }))
}

/// The six flags `kausa run` and `kausa check-endpoint` share (docs/adr/0020-check-the-endpoint.md),
/// read by one function so that their messages cannot drift.
#[derive(Default)]
struct ModelFlags {
    endpoint: Option<String>,
    model: Option<String>,
    api_key_file: Option<OsString>,
    allow_http: bool,
    no_json_schema: bool,
    timeout: Option<u64>,
}

impl ModelFlags {
    /// Reads `flag`, and its value from `args`, when it is one of the six: `Ok(true)` when it is,
    /// `Ok(false)` for any other argument, which is left to the caller. With `once`, a flag given
    /// twice is refused (`kausa check-endpoint`); without it the last one wins (`kausa run`).
    fn take(
        &mut self,
        flag: &str,
        args: &mut std::slice::Iter<'_, OsString>,
        once: bool,
    ) -> Result<bool, String> {
        let given = match flag {
            "--endpoint" => self.endpoint.is_some(),
            "--model" => self.model.is_some(),
            "--api-key-file" => self.api_key_file.is_some(),
            "--allow-http" => self.allow_http,
            "--no-json-schema" => self.no_json_schema,
            "--model-timeout" => self.timeout.is_some(),
            _ => return Ok(false),
        };
        if once && given {
            return Err(format!("{flag} is given twice"));
        }
        match flag {
            "--endpoint" => self.endpoint = Some(flag_value(flag, args)?),
            "--model" => self.model = Some(flag_value(flag, args)?),
            // A path, which may be any bytes; what the file holds is checked when it is read.
            "--api-key-file" => match args.next() {
                Some(path) => self.api_key_file = Some(path.clone()),
                None => return Err("--api-key-file needs a value".into()),
            },
            "--allow-http" => self.allow_http = true,
            "--no-json-schema" => self.no_json_schema = true,
            _ => {
                let value = flag_value(flag, args)?;
                self.timeout = Some(parse_model_timeout(&value)?);
            }
        }
        Ok(true)
    }

    /// Whether a model flag other than `--endpoint` is given.
    fn any_but_endpoint(&self) -> bool {
        self.model.is_some()
            || self.api_key_file.is_some()
            || self.allow_http
            || self.no_json_schema
            || self.timeout.is_some()
    }

    /// The API key: the trimmed content of `--api-key-file`, or else of the environment variable
    /// `KAUSA_API_KEY`; empty is no key. Never an argument, and never in a message.
    fn api_key(&self) -> Result<Option<String>, String> {
        let key = match &self.api_key_file {
            Some(path) => std::fs::read_to_string(path).map_err(|e| {
                format!(
                    "cannot read the API key file '{}': {e}",
                    path.to_string_lossy()
                )
            })?,
            None => std::env::var("KAUSA_API_KEY").unwrap_or_default(),
        };
        Ok(Some(key.trim().to_owned()).filter(|k| !k.is_empty()))
    }

    /// The client of `url`, with the scheme checks of [`model::ModelClient::new`].
    fn client(&self, url: &str, api_key: Option<String>) -> Result<model::ModelClient, String> {
        let seconds = self.timeout.unwrap_or(DEFAULT_MODEL_TIMEOUT);
        model::ModelClient::new(url, api_key, self.allow_http, Duration::from_secs(seconds))
    }

    fn mode(&self) -> prompt::OutputMode {
        if self.no_json_schema {
            prompt::OutputMode::Instructions
        } else {
            prompt::OutputMode::JsonSchema
        }
    }
}

/// The value after `flag`: present, UTF-8 and not empty.
fn flag_value(flag: &str, args: &mut std::slice::Iter<'_, OsString>) -> Result<String, String> {
    match args.next().map(|v| v.to_str()) {
        Some(Some(v)) if !v.is_empty() => Ok(v.to_owned()),
        _ => Err(format!("{flag} needs a value")),
    }
}

/// The value of `--model-timeout`: ASCII digits only (no sign, space or fraction), within
/// [`MODEL_TIMEOUTS`].
fn parse_model_timeout(value: &str) -> Result<u64, String> {
    value
        .bytes()
        .all(|b| b.is_ascii_digit())
        .then(|| value.parse::<u64>().ok())
        .flatten()
        .filter(|seconds| MODEL_TIMEOUTS.contains(seconds))
        .ok_or_else(|| {
            format!("--model-timeout takes a whole number of seconds from 10 to 600, not '{value}'")
        })
}

/// `kausa check-endpoint` (docs/adr/0020-check-the-endpoint.md): the usage errors, in this order,
/// before anything connects: each argument in turn (a flag of `run` only, a model flag given
/// twice, a missing value, a bad `--model-timeout`, anything else), then a missing `--endpoint`,
/// the key file, the endpoint's scheme and a missing `--model`. Then one request, no Kubernetes
/// client: exit 0 when the check passed, 1 when it failed.
fn check_command(args: &[OsString]) -> ExitCode {
    let mut flags = ModelFlags::default();
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let flag = arg.to_string_lossy();
        if RUN_ONLY_FLAGS.contains(&flag.as_ref()) {
            return usage_error(&format!(
                "{flag} is a flag of kausa run, not of kausa check-endpoint"
            ));
        }
        match flags.take(&flag, &mut args, true) {
            Ok(true) => {}
            Ok(false) => return usage_error(&format!("unexpected argument '{flag}'")),
            Err(message) => return usage_error(&message),
        }
    }
    let Some(endpoint) = flags.endpoint.as_deref() else {
        return usage_error("kausa check-endpoint needs --endpoint");
    };
    let api_key = match flags.api_key() {
        Ok(key) => key,
        Err(message) => return usage_error(&message),
    };
    let target_api_key = api_key.is_some();
    let client = match flags.client(endpoint, api_key) {
        Ok(client) => client,
        Err(message) => return usage_error(&message),
    };
    let Some(model) = flags.model.as_deref() else {
        return usage_error("--endpoint needs --model");
    };
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            let _ = log::error(
                "cannot start the runtime",
                json!({"error": error.to_string()}),
            );
            return ExitCode::FAILURE;
        }
    };
    let target = check::Target {
        endpoint,
        model,
        mode: flags.mode(),
        api_key: target_api_key,
    };
    match runtime.block_on(check::run(&client, &target)) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(error) => {
            let _ = writeln!(
                io::stderr().lock(),
                "error: cannot write to stdout: {error}"
            );
            ExitCode::from(2)
        }
    }
}

fn usage_error(message: &str) -> ExitCode {
    // If stderr itself cannot be written there is nowhere left to report it; the exit code
    // still tells the caller.
    let _ = write!(
        io::stderr().lock(),
        "error: {message}\n\nRun 'kausa --help' for usage.\n"
    );
    ExitCode::from(2)
}

fn write_stdout(text: &str) -> ExitCode {
    let mut stdout = io::stdout().lock();
    match stdout
        .write_all(text.as_bytes())
        .and_then(|()| stdout.flush())
    {
        Ok(()) => ExitCode::SUCCESS,
        // The reader went away (`kausa --help | head -n 1`): not an error.
        Err(error) if error.kind() == io::ErrorKind::BrokenPipe => ExitCode::SUCCESS,
        // The same code as a usage error: 1 is a failure while running (see the exit codes in
        // docs/explanation/architecture.md).
        Err(error) => {
            let _ = writeln!(
                io::stderr().lock(),
                "error: cannot write to stdout: {error}"
            );
            ExitCode::from(2)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Both end flags not given.
    const OFF: End = End {
        report: false,
        window: None,
    };

    #[test]
    fn incidents_are_off_unless_the_switch_is_given() {
        let limits = Limits::default();
        assert_eq!(incident_settings(false, None, false, &OFF, &limits), None);
        // The days alone never turn incidents on (the usage error comes first).
        assert_eq!(
            incident_settings(false, Some(7), false, &OFF, &limits),
            None
        );
        let six_hours = std::time::Duration::from_secs(6 * 3600);
        assert_eq!(
            incident_settings(true, None, false, &OFF, &limits),
            Some(incidents::Settings {
                window: six_hours,
                days: 1,
                report_remediations: false,
                report_end: false,
                outcome_window: crate::outcome::DEFAULT_WINDOW,
            })
        );
        let twelve = Limits {
            dedup_hours: 12,
            ..Limits::default()
        };
        assert_eq!(
            incident_settings(true, Some(30), true, &OFF, &twelve),
            Some(incidents::Settings {
                window: std::time::Duration::from_secs(12 * 3600),
                days: 30,
                report_remediations: true,
                report_end: false,
                outcome_window: crate::outcome::DEFAULT_WINDOW,
            })
        );
    }

    #[test]
    fn the_end_flags_set_the_end_report_and_its_window() {
        let limits = Limits::default();
        let settings = |end: &End| {
            incident_settings(true, None, true, end, &limits)
                .map(|s| (s.report_end, s.outcome_window))
        };
        let minutes = |n: u64| std::time::Duration::from_secs(n * 60);
        assert_eq!(settings(&OFF), Some((false, minutes(60))));
        let on = End {
            report: true,
            window: None,
        };
        assert_eq!(settings(&on), Some((true, minutes(60))));
        for n in [20, 61, 360] {
            let end = End {
                report: true,
                window: Some(n),
            };
            assert_eq!(settings(&end), Some((true, minutes(n))));
        }
        // Without --incidents nothing is reported (the usage error comes first).
        assert_eq!(incident_settings(false, None, true, &on, &limits), None);
    }

    #[test]
    fn check_end_refuses_in_order() {
        let end = |report, window: Option<u64>| End { report, window };
        for (incidents, report_remediations, dry_run) in [
            (false, false, false),
            (false, false, true),
            (true, true, true),
        ] {
            assert_eq!(
                check_end(&end(false, None), incidents, report_remediations, dry_run),
                Ok(())
            );
        }
        assert_eq!(check_end(&end(true, None), true, false, false), Ok(()));
        assert_eq!(check_end(&end(true, Some(20)), true, true, false), Ok(()));
        let dry_run = "--report-end is not used with --dry-run: no Incident is written";
        assert_eq!(check_end(&end(true, None), true, true, true), Err(dry_run));
        assert_eq!(
            check_end(&end(true, Some(20)), false, false, true),
            Err(dry_run)
        );
        let incidents = "--report-end needs --incidents";
        assert_eq!(
            check_end(&end(true, None), false, true, false),
            Err(incidents)
        );
        assert_eq!(
            check_end(&end(true, Some(20)), false, true, false),
            Err(incidents)
        );
        let report_end = "--outcome-window-minutes needs --report-end";
        assert_eq!(
            check_end(&end(false, Some(60)), true, true, false),
            Err(report_end)
        );
        assert_eq!(
            check_end(&end(false, Some(60)), false, false, true),
            Err(report_end)
        );
        assert_eq!(
            check_end(&end(true, Some(60)), true, false, false),
            Err("--outcome-window-minutes needs --report-remediations")
        );
    }

    #[test]
    fn check_incidents_refuses_in_order() {
        assert_eq!(check_incidents(false, None, false), Ok(()));
        assert_eq!(check_incidents(false, None, true), Ok(()));
        assert_eq!(check_incidents(true, None, false), Ok(()));
        assert_eq!(check_incidents(true, Some(30), false), Ok(()));
        assert_eq!(
            check_incidents(false, Some(1), true),
            Err("--incident-days needs --incidents")
        );
        assert_eq!(
            check_incidents(true, Some(1), true),
            Err("--incidents is not used with --dry-run: no Incident is written")
        );
    }

    #[test]
    fn check_report_refuses_in_order() {
        for (incidents, notify, dry_run) in [
            (false, false, false),
            (false, false, true),
            (true, true, true),
            (true, false, false),
        ] {
            assert_eq!(check_report(false, incidents, notify, dry_run), Ok(()));
        }
        assert_eq!(check_report(true, true, true, false), Ok(()));
        let dry_run = "--report-remediations is not used with --dry-run: no message is sent";
        assert_eq!(check_report(true, true, true, true), Err(dry_run));
        assert_eq!(check_report(true, false, false, true), Err(dry_run));
        let incidents = "--report-remediations needs --incidents";
        assert_eq!(check_report(true, false, true, false), Err(incidents));
        assert_eq!(check_report(true, false, false, false), Err(incidents));
        assert_eq!(
            check_report(true, true, false, false),
            Err("--report-remediations needs --notify-url-file")
        );
    }

    #[test]
    fn the_help_line_names_the_namespace_cap() {
        assert!(
            HELP.contains(&format!("repeat for more (up to {MAX_NAMESPACES})\n")),
            "{HELP}"
        );
    }

    #[test]
    fn check_endpoint_refuses_by_name_every_flag_of_run_it_does_not_share() {
        // The flags under "Options of kausa run:" are the model flags and RUN_ONLY_FLAGS.
        let run_flags: Vec<&str> = HELP
            .lines()
            .skip_while(|l| *l != "Options of kausa run:")
            .skip(1)
            .take_while(|l| !l.is_empty())
            .filter_map(|l| l.strip_prefix("  --"))
            .filter_map(|l| l.split_whitespace().next())
            .collect();
        let model_flags = [
            "endpoint",
            "model",
            "api-key-file",
            "allow-http",
            "no-json-schema",
            "model-timeout",
        ];
        let mut expected: Vec<String> = RUN_ONLY_FLAGS.iter().map(|f| f.to_string()).collect();
        expected.extend(model_flags.iter().map(|f| format!("--{f}")));
        expected.sort();
        let mut listed: Vec<String> = run_flags.iter().map(|f| format!("--{f}")).collect();
        listed.sort();
        assert_eq!(listed, expected);
        for flag in model_flags {
            let mut flags = ModelFlags::default();
            let args = [OsString::from("30")];
            assert_eq!(
                flags.take(&format!("--{flag}"), &mut args.iter(), true),
                Ok(true),
                "{flag}"
            );
        }
        for flag in RUN_ONLY_FLAGS {
            let mut flags = ModelFlags::default();
            assert_eq!(flags.take(flag, &mut [].iter(), true), Ok(false), "{flag}");
        }
    }

    #[test]
    fn the_model_timeout_is_whole_seconds_from_10_to_600() {
        for (value, seconds) in [("10", 10), ("120", 120), ("600", 600), ("0060", 60)] {
            assert_eq!(parse_model_timeout(value), Ok(seconds), "{value}");
        }
        for value in [
            "",
            "9",
            "601",
            "+30",
            "-30",
            " 30",
            "30 ",
            "30s",
            "1e2",
            "10.0",
            "abc",
            "99999999999999999999999",
        ] {
            assert_eq!(
                parse_model_timeout(value),
                Err(format!(
                    "--model-timeout takes a whole number of seconds from 10 to 600, not '{value}'"
                )),
                "{value:?}"
            );
        }
        assert!(MODEL_TIMEOUTS.contains(&DEFAULT_MODEL_TIMEOUT));
        let range = format!(
            "({}-{}, default {DEFAULT_MODEL_TIMEOUT})",
            MODEL_TIMEOUTS.start(),
            MODEL_TIMEOUTS.end()
        );
        assert_eq!(HELP.matches(range.as_str()).count(), 2, "{HELP}");
    }

    #[test]
    fn run_keeps_the_last_model_flag_and_check_endpoint_refuses_a_repeat() {
        let args: Vec<OsString> = ["a", "b"].map(OsString::from).to_vec();
        let mut flags = ModelFlags::default();
        let mut iter = args.iter();
        assert_eq!(flags.take("--model", &mut iter, false), Ok(true));
        assert_eq!(flags.take("--model", &mut iter, false), Ok(true));
        assert_eq!(flags.model.as_deref(), Some("b"));
        let mut flags = ModelFlags::default();
        let mut iter = args.iter();
        assert_eq!(flags.take("--model", &mut iter, true), Ok(true));
        assert_eq!(
            flags.take("--model", &mut iter, true),
            Err("--model is given twice".to_owned())
        );
    }
}
