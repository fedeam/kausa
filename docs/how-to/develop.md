# Set up a development environment and run the checks

Install the toolchain, build kausa and run the same checks as CI before proposing a change.
Why CI is built this way, and where it runs for pull requests and for `main`: [0003. Run CI in
one pinned container build, on GitHub Actions and Gitea
Actions](../adr/0003-ci-in-one-pinned-container-build.md).

Status as of 2026-12-10: v0.6.3 is the latest release (the four implementation weekends of v0.1 were done on 2026-10-27). The unit tests cover the rules, grouping, fingerprints, owner correlation, redaction,
the context, the prompt, the validation of answers, the budget, the Events, the metrics and the
HTTP client (against a local test server) without a cluster. The end-to-end test in kind
(`tests/e2e/run.sh`) passed on the maintainer's machine (Docker Desktop, arm64) and on GitHub's
Linux runners on 2026-10-27.

## Before you start

- **Rust** through [rustup](https://rustup.rs). `rust-toolchain.toml` pins the Rust release, with
  clippy and rustfmt, the same release as the CI image; rustup installs it the first time you run
  `cargo` in the checkout. This page does not repeat the release, so that Dependabot's update of
  `rust-toolchain.toml` leaves nothing behind.
- **cargo-deny** and **cargo-audit**, for the dependency policy and the RustSec advisories.
- **gitleaks**, for the secret scan.
- **Docker** (BuildKit or the classic builder), for the CI target and the image.
- **promtool**, for the alerting rules and the metrics exposition. It ships in the Prometheus
  release archive (<https://github.com/prometheus/prometheus/releases>); the CI image pins 3.15.1.
- **helm**, for the chart's lint (the CI image pins 4.3.1). For the end-to-end test only:
  **kind** (the version and node image CI pins are in `.github/workflows/e2e.yml`), and
  **kubectl** and **python3** (CI uses the ones preinstalled on GitHub's `ubuntu-24.04` runner).

Versions on the maintainer's machine, verified on 2026-10-23: cargo-deny 0.20.2, cargo-audit
0.22.2, gitleaks 8.30.1 and Docker 29.9.2 on macOS (arm64), the same tool versions as the CI image;
the maintainer's Rust comes from Homebrew, one patch release behind `rust-toolchain.toml`, so the CI build is
the check that uses the pinned compiler. Install cargo tools with `--locked` so they build with the
dependency versions their authors tested:

```sh
cargo install --locked cargo-deny@0.20.2 cargo-audit@0.22.2
```

## Steps

1. Clone the repository from GitHub. To propose a change, fork it on GitHub first and clone your
   fork instead:

   ```sh
   git clone https://github.com/fedeam/kausa.git
   cd kausa
   ```

2. Build:

   ```sh
   cargo build --locked
   ```

3. Run the checks, the same set and order as CI, as listed in
   [Verification (same as CI)](../../AGENTS.md#verification-same-as-ci):

   ```sh
   gitleaks git --redact .
   cargo fmt --all -- --check
   cargo deny --locked check
   cargo audit
   helm lint --strict charts/kausa --set rbac.scope=cluster
   promtool check rules --lint=all --lint-fatal deploy/prometheus/kausa-alerts.yaml
   promtool test rules tests/prometheus/kausa-alerts.test.yaml
   promtool check metrics < tests/golden/metrics.prom
   cargo clippy --locked --all-targets --all-features -- -D warnings
   cargo test --locked --all-features
   ```

4. Run the CI build, which repeats the checks inside the pinned CI image on Linux:

   ```sh
   docker build --target ci .
   ```

   The chart has no default `rbac.scope`, so every `helm lint` and `helm template` sets it. The
   `ci` target also renders both scopes and every refusal of the chart; `tests/chart/render.sh`
   runs a longer set of chart checks with helm alone, without a cluster, among them that the
   default render of each scope equals `tests/golden/chart-default-cluster.yaml` and
   `tests/golden/chart-default-namespaced.yaml` byte for byte (with the chart's version replaced
   by `0.0.0-golden`). A change that is meant to alter the default render updates those files in
   the same change, and says why.

   On an arm64 Mac this builds for linux/arm64, the same platform as the Gitea Actions runner
   that checks `main`. GitHub's hosted runners, which check pull requests, are linux/amd64; to
   reproduce them, add `--platform linux/amd64` (emulated, and much slower).

5. Build the controller image, for your machine's architecture:

   ```sh
   docker build --target runtime -t kausa:dev .
   docker run --rm kausa:dev --version
   ```

6. Optionally, run the end-to-end test. It creates a kind cluster named `kausa-e2e` (and deletes
   it at the end), installs the chart with the image, runs a fake model endpoint on your machine,
   and checks the Events, what the endpoint received, the RBAC objects and what they grant, and
   the metrics. `KAUSA_E2E_SCOPE` picks the chart's `rbac.scope`: `cluster` when unset (a
   ClusterRole; then an Event about another namespace, which kausa must ignore, and an upgrade to
   the namespaced scope), or `namespaced` (Roles in two namespaces, an unlisted namespace with the
   same failures, a reset upgrade that must fail, a namespace that refuses kausa, and an uninstall
   that must leave no Role). Both install with `history.enabled=true` and check each failing
   workload's Explanation, its columns, who may read and write it, what the
   CustomResourceDefinition refuses, the sweep after a restart, and kausa's own update of an
   Explanation after it; the cluster scope also turns the history off with `dryRun=true` and
   `history.enabled=false`, and restarts kausa without the CustomResourceDefinition. With one
   replica, both scopes also check the Incidents: off, kausa is refused every verb on
   `incidents`; then an upgrade with `incidents.enabled=true` checks the rule, the flags, the
   counters, one Incident per failing workload and what it holds, what the schema refuses, who
   may read it, the sweep at start with 500 seeded Incidents, and that `incidents.enabled=false`
   leaves the defaults' matrix ([0028. Publish each incident as an immutable Incident that only
   kausa writes, and report by webhook what kurita proposed for it, both off by
   default](../adr/0028-incident-resource-and-remediation-report.md)). These Incident cases
   passed in both scopes in CI on 2026-11-25.
   `KAUSA_E2E_REPLICAS` picks the chart's `replicaCount`: `1` when unset (the value stays unset,
   and the test checks that nothing of the standby is installed), or `2`, with
   `KAUSA_E2E_SCOPE=namespaced` only: a leader and a standby behind the Lease `kausa-leader`,
   their grants on it (and a real server-side create refused), that only the leader writes, a
   graceful handover (a deleted leader), a frozen one (`SIGSTOP` from the kind node), a deleted
   `kausa-leader` RoleBinding (nobody acts until `helm upgrade`), a foreign label change on the
   Lease, a rollout and an uninstall ([0019. Offer an optional standby replica that takes over
   through a chart-created Lease, elected by kausa's own code](../adr/0019-high-availability.md)).
   Its three runs, which CI reports as the checks `kind (cluster)`, `kind (namespaced)` and
   `kind (namespaced, standby)`:

   ```sh
   KUBECONFIG=$(mktemp) KIND_NODE_IMAGE=<the node image pinned in .github/workflows/e2e.yml> \
     tests/e2e/run.sh
   KUBECONFIG=$(mktemp) KIND_NODE_IMAGE=<the same image> KAUSA_E2E_SCOPE=namespaced \
     tests/e2e/run.sh
   KUBECONFIG=$(mktemp) KIND_NODE_IMAGE=<the same image> KAUSA_E2E_SCOPE=namespaced \
     KAUSA_E2E_REPLICAS=2 tests/e2e/run.sh
   ```

   It ends with `e2e: ok`. The fake endpoint runs on your machine. On Linux the cluster reaches it
   through the kind network's gateway; on Docker Desktop, whose gateway belongs to Docker's VM,
   the script uses the address the nodes give `host.docker.internal` instead. The Docker Desktop
   path passed on 2026-10-27; the Linux one waits for GitHub's runners. kind writes its context to
   the kubeconfig and makes it the current one: to leave yours as it is, run the test with
   `KUBECONFIG` pointing at a file of its own.

   The upgrade test, `tests/e2e/upgrade.sh`, checks what a user's `helm upgrade` does to a running
   release. It creates its own kind cluster, `kausa-upgrade` (and deletes it at the end), and
   installs the latest release, pinned in `tests/e2e/upgrade-from.txt`, from its GitHub release:
   the chart, checked against the pinned SHA-256 before the cluster is created, and the image,
   pulled by digest from GHCR. It therefore needs network access to github.com and ghcr.io. It
   always runs two replicas, in the `rbac.scope` of `KAUSA_E2E_SCOPE` (`cluster` when unset, or
   `namespaced`), and has the release explain a seeded failure. Then it upgrades once, with
   `helm upgrade --reuse-values`, to this checkout's chart and image, and checks that the rollout
   completed, both new Pods are Ready on the new image with no restart, the release is deployed
   at revision 2, the user values are the old ones plus the four image values the upgrade sets,
   one Pod holds the Lease and the other is a standby, the new leader's `started` line has the
   settings of the old leader's and its arguments the user values' budget and history (what the
   new chart renders from the values, which `helm get values` cannot show), the new leader logs,
   explains and notifies the webhook of a failure seeded after the upgrade, and `helm test`
   passes. It ends with
   `e2e upgrade: vX.Y.Z to <this checkout's version>, rbac.scope=<scope>: ok`:

   ```sh
   KUBECONFIG=$(mktemp) KIND_NODE_IMAGE=<the same image> tests/e2e/upgrade.sh
   KUBECONFIG=$(mktemp) KIND_NODE_IMAGE=<the same image> KAUSA_E2E_SCOPE=namespaced \
     tests/e2e/upgrade.sh
   ```

   CI runs the five, as the checks `kind (cluster)`, `kind (namespaced)`,
   `kind (namespaced, standby)`, `upgrade (cluster)` and `upgrade (namespaced)`. Both scripts
   take their helpers (the constants, the `kubectl` and `helm` wrappers, the fake endpoint, the
   cleanup and the checks) from `tests/e2e/lib.sh`, which they source and which never runs on its
   own. After each release, a pull request points `tests/e2e/upgrade-from.txt` at it ([Maintain
   the repository](maintain.md), "Cut a release"); until it merges, the `upgrade` jobs warn that
   a newer release exists.

   The measurements ADR 0028 asked before it was accepted use scripts in `tests/bench/` that are
   not part of CI: [Measure the Incident resource and the remediation
   report](measure-incidents.md).

## Fuzz

`fuzz/` holds fuzz targets for the code that parses untrusted text: `redact` (redaction of
anything a cluster could produce), `validate` (validation of anything a model could answer) and
`history` (merging an explanation into any stored Explanation, which also checks that what kausa
writes survives its next read and that `prompt::clean` is idempotent), `notification` (the webhook
bodies built from any text), `endpoint_error` (the endpoint's error and chat completion answers)
`fact` (the fact statement of any incident, which holds only its allowed bytes within its
bound) and `remediation` (the parse and the checks of any Remediation, whose reported message holds
only the values of kausa's own Incident). GitHub Actions run them
with ClusterFuzzLite on pull requests that change that code and every week
(`.github/workflows/cflite.yml`). To run one locally you need a nightly toolchain and
[cargo-fuzz](https://github.com/rust-fuzz/cargo-fuzz) (`cargo install cargo-fuzz`):

```sh
cd fuzz
cargo +nightly fuzz run redact -- -max_total_time=60
```

A new target is a file in `fuzz/fuzz_targets/` and a `[[bin]]` entry in `fuzz/Cargo.toml`; kausa
has no library, so a target includes the module it tests by path, and the modules it uses with it
(`fact` includes `record`, `detect`, `fingerprint` and `incident`, and so depends on `k8s-openapi`
like kausa).

## Verify

Every command in steps 2 to 5 exits with code `0`. `gitleaks` ends with `no leaks found`.

## If something fails

- **`cargo fmt` reports a diff** → the code is not formatted → run `cargo fmt --all` and commit
  the result.
- **`cargo clippy` fails on a warning** → CI treats warnings as errors → fix the code. An
  `#[allow(...)]` needs a comment that says why.
- **`cargo deny --locked check` rejects a license, a source or a banned crate** → a new or
  updated dependency does not fit the policy in `deny.toml` → explain the dependency in the pull
  request before touching the policy.
- **`cargo audit` or `cargo deny check advisories` cannot fetch the advisory database** → both
  download the RustSec advisory database, and `cargo audit` also refreshes the crates.io index;
  that is the only network access of the checks themselves until there are dependencies, which
  cargo downloads (the image build also downloads the base image, Debian packages and the pinned
  tools) → work offline with the cached copy (`cargo audit --no-fetch`,
  `cargo deny --offline check`), and run the full check before pushing.
- **`gitleaks` finds something** → do not commit it. If it is a real secret, remove it and rotate
  it at its source, because it may already be in the history. If it is a false positive in a
  fixture, replace the value with an obviously fake one (`example.com`, `192.0.2.0/24`, AWS
  account `123456789012`) instead of allowlisting it.
- **`docker build --target ci .` passes locally but fails in CI** → check the platform (amd64 on
  GitHub, arm64 on Gitea) and that nothing in the build relies on files outside the build
  context.
