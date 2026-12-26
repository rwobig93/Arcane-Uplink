//! `cargo xtask verify` - runs every repository check in a fixed order and
//! prints one PASS / FAIL / SKIPPED summary. `--quick` (default) is the
//! inner-loop sweep; `--full` adds the slow, Docker-backed and packaging
//! checks. A skipped step is always listed, and under `--full` it makes the
//! exit code 2 unless `--allow-skip` is given, so slow steps cannot be
//! dropped silently.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Host {
    Windows,
    Linux,
    Any,
}

impl Host {
    fn label(self) -> &'static str {
        match self {
            Host::Windows => "Windows",
            Host::Linux => "Linux",
            Host::Any => "any OS",
        }
    }

    fn current() -> Host {
        if cfg!(target_os = "windows") {
            Host::Windows
        } else {
            Host::Linux
        }
    }

    fn matches(self, actual: Host) -> bool {
        self == Host::Any || self == actual
    }
}

/// Quick steps run in both modes; long steps only under `--full` (or when
/// named explicitly with `--only`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cost {
    Quick,
    Long,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Needs {
    None,
    Docker,
    DockerPrivileged,
}

/// What a step executes. Interpreted by [`SystemRunner`]; tests fake the
/// whole runner instead.
#[derive(Clone, Copy, Debug)]
pub enum Action {
    Cargo(&'static [&'static str]),
    /// Re-invokes this xtask binary with the given subcommand.
    SelfXtask(&'static [&'static str]),
    /// A bash script relative to the repo root plus its arguments.
    Bash(&'static str, &'static [&'static str]),
    /// A Python script run through `uv run --with pyyaml python`.
    UvPython(&'static str),
    /// The scripts/perf Pester suite through PowerShell.
    Pester,
}

#[derive(Clone, Copy, Debug)]
pub struct VerifyStep {
    pub name: &'static str,
    pub host: Host,
    pub cost: Cost,
    pub needs: Needs,
    pub run: Action,
}

/// The fixed step order. Quick: fmt, clippy, tests, lint. Full adds the
/// remaining steps in the order below.
pub fn steps() -> Vec<VerifyStep> {
    use Action::*;
    use Cost::*;
    let step = |name, cost, needs, run| VerifyStep {
        name,
        host: Host::Any,
        cost,
        needs,
        run,
    };
    vec![
        step(
            "fmt",
            Quick,
            Needs::None,
            Cargo(&["fmt", "--all", "--check"]),
        ),
        step(
            "clippy",
            Quick,
            Needs::None,
            Cargo(&[
                "clippy",
                "--workspace",
                "--all-targets",
                "--",
                "-D",
                "warnings",
            ]),
        ),
        step(
            "tests",
            Quick,
            Needs::None,
            Cargo(&["test", "--workspace", "--no-fail-fast"]),
        ),
        step("lint", Quick, Needs::None, SelfXtask(&["license"])),
        step("deny", Long, Needs::None, Cargo(&["deny", "check"])),
        step(
            "notices",
            Long,
            Needs::None,
            SelfXtask(&["notices", "--check"]),
        ),
        step(
            "ci-check",
            Long,
            Needs::None,
            UvPython("scripts/ci/check-gitlab-ci.py"),
        ),
        step("pester", Long, Needs::None, Pester),
        step(
            "linux-clippy",
            Long,
            Needs::Docker,
            SelfXtask(&[
                "docker-cargo-ui",
                "clippy",
                "--workspace",
                "--all-targets",
                "--",
                "-D",
                "warnings",
            ]),
        ),
        step(
            "linux-tests",
            Long,
            Needs::Docker,
            SelfXtask(&["docker-cargo-ui", "test", "--workspace"]),
        ),
        step(
            "verify-units",
            Long,
            Needs::Docker,
            Bash("packaging/linux/verify-units.sh", &[]),
        ),
        step(
            "scriptlet-upgrade",
            Long,
            Needs::DockerPrivileged,
            Bash("packaging/linux/scriptlet-upgrade-test.sh", &[]),
        ),
        step(
            "cross-version-upgrade",
            Long,
            Needs::DockerPrivileged,
            Bash("packaging/linux/cross-version-upgrade.sh", &["all"]),
        ),
        step(
            "agent-no-ca",
            Long,
            Needs::Docker,
            Bash("scripts/ci/test-agent-no-ca.sh", &[]),
        ),
        step(
            "linux-runtime",
            Long,
            Needs::DockerPrivileged,
            Bash("scripts/ci/linux-runtime/run.sh", &[]),
        ),
    ]
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Quick,
    Full,
}

#[derive(Debug, PartialEq, Eq)]
pub struct VerifyOptions {
    pub mode: Mode,
    pub only: Vec<String>,
    pub skip: Vec<String>,
    pub allow_skip: bool,
}

impl VerifyOptions {
    pub fn parse(args: &[String]) -> Result<Self> {
        let mut quick = false;
        let mut full = false;
        let mut only = Vec::new();
        let mut skip = Vec::new();
        let mut allow_skip = false;
        let mut iter = args.iter();
        while let Some(arg) = iter.next() {
            match arg.as_str() {
                "--quick" => quick = true,
                "--full" => full = true,
                "--allow-skip" => allow_skip = true,
                "--only" | "--skip" => {
                    let value = iter
                        .next()
                        .with_context(|| format!("verify: {arg} needs a comma-separated list"))?;
                    let target = if arg == "--only" { &mut only } else { &mut skip };
                    target.extend(
                        value
                            .split(',')
                            .map(str::trim)
                            .filter(|name| !name.is_empty())
                            .map(String::from),
                    );
                }
                other => bail!(
                    "verify: unknown argument `{other}` (usage: cargo xtask verify [--quick | --full] [--only a,b] [--skip a,b] [--allow-skip])"
                ),
            }
        }
        if quick && full {
            bail!("verify: --quick and --full are mutually exclusive");
        }
        Ok(Self {
            mode: if full { Mode::Full } else { Mode::Quick },
            only,
            skip,
            allow_skip,
        })
    }
}

/// Picks the steps to run, in table order. `--only` selects from the whole
/// table regardless of mode; otherwise quick takes the quick steps and full
/// takes everything. `--skip` then removes names. Unknown names are errors.
pub fn select(table: &[VerifyStep], opts: &VerifyOptions) -> Result<Vec<VerifyStep>> {
    for name in opts.only.iter().chain(&opts.skip) {
        if !table.iter().any(|step| step.name == name) {
            let known: Vec<&str> = table.iter().map(|step| step.name).collect();
            bail!(
                "verify: unknown step `{name}` (known: {})",
                known.join(", ")
            );
        }
    }
    Ok(table
        .iter()
        .filter(|step| {
            if opts.only.is_empty() {
                opts.mode == Mode::Full || step.cost == Cost::Quick
            } else {
                opts.only.iter().any(|name| name == step.name)
            }
        })
        .filter(|step| !opts.skip.iter().any(|name| name == step.name))
        .copied()
        .collect())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DockerState {
    Missing,
    Unprivileged,
    Privileged,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    Pass,
    Fail(String),
    Skipped(String),
}

#[derive(Clone, Debug)]
pub struct StepResult {
    pub name: &'static str,
    pub outcome: Outcome,
    pub elapsed: Duration,
}

/// Environment probes and step execution, faked in tests.
pub trait Runner {
    fn host(&self) -> Host;
    fn docker(&mut self) -> DockerState;
    fn run(&mut self, step: &VerifyStep) -> Outcome;
}

/// Why a step cannot run here, if it cannot.
fn skip_reason(step: &VerifyStep, runner: &mut dyn Runner) -> Option<String> {
    if !step.host.matches(runner.host()) {
        return Some(format!(
            "wrong host OS (needs {}, this is {})",
            step.host.label(),
            runner.host().label()
        ));
    }
    match (step.needs, runner.docker()) {
        (Needs::None, _) => None,
        (_, DockerState::Missing) => {
            Some("docker not available (CLI missing or daemon down)".into())
        }
        (Needs::DockerPrivileged, DockerState::Unprivileged) => {
            Some("docker cannot run privileged containers (rootless daemon)".into())
        }
        _ => None,
    }
}

pub fn execute(steps: &[VerifyStep], runner: &mut dyn Runner) -> Vec<StepResult> {
    let total = steps.len();
    steps
        .iter()
        .enumerate()
        .map(|(index, step)| {
            eprintln!("\n=== verify [{}/{total}] {} ===", index + 1, step.name);
            let started = Instant::now();
            let outcome = match skip_reason(step, runner) {
                Some(reason) => Outcome::Skipped(reason),
                None => runner.run(step),
            };
            if let Outcome::Skipped(reason) = &outcome {
                eprintln!("SKIPPED {}: {reason}", step.name);
            }
            StepResult {
                name: step.name,
                outcome,
                elapsed: started.elapsed(),
            }
        })
        .collect()
}

/// 1 when any step failed; otherwise 2 when `--full` skipped a step without
/// `--allow-skip`; otherwise 0.
pub fn exit_code(results: &[StepResult], opts: &VerifyOptions) -> i32 {
    if results
        .iter()
        .any(|r| matches!(r.outcome, Outcome::Fail(_)))
    {
        return 1;
    }
    let skipped = results
        .iter()
        .any(|r| matches!(r.outcome, Outcome::Skipped(_)));
    if skipped && opts.mode == Mode::Full && !opts.allow_skip {
        return 2;
    }
    0
}

pub fn render_table(results: &[StepResult]) -> String {
    let width = results
        .iter()
        .map(|r| r.name.len())
        .max()
        .unwrap_or(4)
        .max(4);
    let mut out = format!(
        "{:<width$}  {:<7}  {:>8}  detail\n",
        "step", "result", "time"
    );
    for result in results {
        let (label, detail) = match &result.outcome {
            Outcome::Pass => ("PASS", ""),
            Outcome::Fail(message) => ("FAIL", message.as_str()),
            Outcome::Skipped(reason) => ("SKIPPED", reason.as_str()),
        };
        out.push_str(&format!(
            "{:<width$}  {:<7}  {:>7.1}s  {detail}\n",
            result.name,
            label,
            result.elapsed.as_secs_f64()
        ));
    }
    let count = |pred: fn(&Outcome) -> bool| results.iter().filter(|r| pred(&r.outcome)).count();
    out.push_str(&format!(
        "\n{} passed, {} failed, {} skipped\n",
        count(|o| matches!(o, Outcome::Pass)),
        count(|o| matches!(o, Outcome::Fail(_))),
        count(|o| matches!(o, Outcome::Skipped(_))),
    ));
    out
}

/// Real runner: spawns the tools each [`Action`] needs with inherited stdio.
pub struct SystemRunner {
    repo_root: PathBuf,
    docker: Option<DockerState>,
}

impl SystemRunner {
    pub fn new(repo_root: &Path) -> Self {
        Self {
            repo_root: repo_root.to_path_buf(),
            docker: None,
        }
    }

    fn tool_exists(program: &str, probe: &[&str]) -> bool {
        Command::new(program)
            .args(probe)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok()
    }

    fn probe_docker() -> DockerState {
        let output = Command::new("docker")
            .args(["info", "--format", "{{.SecurityOptions}}"])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output();
        match output {
            Ok(out) if out.status.success() => {
                if String::from_utf8_lossy(&out.stdout).contains("rootless") {
                    DockerState::Unprivileged
                } else {
                    DockerState::Privileged
                }
            }
            _ => DockerState::Missing,
        }
    }

    fn spawn(&self, program: &str, args: &[&str]) -> Outcome {
        eprintln!("+ {program} {}", args.join(" "));
        match Command::new(program)
            .args(args)
            .current_dir(&self.repo_root)
            .status()
        {
            Ok(status) if status.success() => Outcome::Pass,
            Ok(status) => Outcome::Fail(format!("exited with {status}")),
            Err(err) => Outcome::Fail(format!("failed to spawn `{program}`: {err}")),
        }
    }

    /// A real bash: on Windows a bare `bash` can resolve to the `System32`
    /// WSL relay stub, which fails without a default distro.
    fn bash_program() -> String {
        if cfg!(windows) {
            for candidate in [
                r"C:\Program Files\Git\bin\bash.exe",
                r"C:\Program Files\Git\usr\bin\bash.exe",
                r"C:\Program Files (x86)\Git\bin\bash.exe",
            ] {
                if std::path::Path::new(candidate).is_file() {
                    return candidate.to_string();
                }
            }
        }
        "bash".to_string()
    }

    /// Windows PowerShell first: the perf scripts and their tests are written for it.
    fn powershell() -> Option<&'static str> {
        ["powershell.exe", "pwsh"]
            .into_iter()
            .find(|candidate| Self::tool_exists(candidate, &["-NoProfile", "-Command", "exit 0"]))
    }
}

impl Runner for SystemRunner {
    fn host(&self) -> Host {
        Host::current()
    }

    fn docker(&mut self) -> DockerState {
        *self.docker.get_or_insert_with(Self::probe_docker)
    }

    fn run(&mut self, step: &VerifyStep) -> Outcome {
        match step.run {
            Action::Cargo(args) => self.spawn("cargo", args),
            Action::SelfXtask(args) => match std::env::current_exe() {
                Ok(exe) => self.spawn(&exe.to_string_lossy(), args),
                Err(err) => Outcome::Fail(format!("cannot locate the xtask binary: {err}")),
            },
            Action::Bash(script, args) => {
                if !self.repo_root.join(script).is_file() {
                    return Outcome::Skipped(format!("{script} not found"));
                }
                let bash = Self::bash_program();
                if !Self::tool_exists(&bash, &["-c", "exit 0"]) {
                    return Outcome::Skipped("bash not found on PATH".into());
                }
                let mut full = vec![script];
                full.extend_from_slice(args);
                self.spawn(&bash, &full)
            }
            Action::UvPython(script) => {
                if !Self::tool_exists("uv", &["--version"]) {
                    return Outcome::Skipped("uv not found on PATH".into());
                }
                self.spawn("uv", &["run", "--with", "pyyaml", "python", script])
            }
            Action::Pester => {
                let Some(powershell) = Self::powershell() else {
                    return Outcome::Skipped(
                        "no PowerShell (powershell.exe or pwsh) on PATH".into(),
                    );
                };
                self.spawn(
                    powershell,
                    &[
                        "-NoProfile",
                        "-ExecutionPolicy",
                        "Bypass",
                        "-File",
                        "scripts/perf/tests/Run-PesterTests.ps1",
                    ],
                )
            }
        }
    }
}

/// Entry point for `cargo xtask verify`; returns the process exit code.
pub fn run(repo_root: &Path, args: &[String]) -> Result<i32> {
    let opts = VerifyOptions::parse(args)?;
    let selected = select(&steps(), &opts)?;
    if selected.is_empty() {
        bail!("verify: no steps selected");
    }
    let mut runner = SystemRunner::new(repo_root);
    let results = execute(&selected, &mut runner);
    eprintln!("\n=== verify summary ===");
    eprint!("{}", render_table(&results));
    let code = exit_code(&results, &opts);
    if code == 2 {
        eprintln!("verify: --full skipped steps; rerun where they can run or pass --allow-skip");
    }
    Ok(code)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opts(args: &[&str]) -> VerifyOptions {
        VerifyOptions::parse(&args.iter().map(|a| a.to_string()).collect::<Vec<_>>()).unwrap()
    }

    fn names(steps: &[VerifyStep]) -> Vec<&'static str> {
        steps.iter().map(|s| s.name).collect()
    }

    struct Fake {
        host: Host,
        docker: DockerState,
        failing: Vec<&'static str>,
        ran: Vec<&'static str>,
    }

    impl Fake {
        fn new(docker: DockerState) -> Self {
            Self {
                host: Host::Windows,
                docker,
                failing: vec![],
                ran: vec![],
            }
        }
    }

    impl Runner for Fake {
        fn host(&self) -> Host {
            self.host
        }
        fn docker(&mut self) -> DockerState {
            self.docker
        }
        fn run(&mut self, step: &VerifyStep) -> Outcome {
            self.ran.push(step.name);
            if self.failing.contains(&step.name) {
                Outcome::Fail("boom".into())
            } else {
                Outcome::Pass
            }
        }
    }

    fn fake_step(name: &'static str, host: Host, needs: Needs) -> VerifyStep {
        VerifyStep {
            name,
            host,
            cost: Cost::Quick,
            needs,
            run: Action::Pester,
        }
    }

    #[test]
    fn quick_is_default_and_takes_only_quick_steps() {
        let selected = select(&steps(), &opts(&[])).unwrap();
        assert_eq!(names(&selected), ["fmt", "clippy", "tests", "lint"]);
        assert_eq!(select(&steps(), &opts(&["--quick"])).unwrap().len(), 4);
    }

    #[test]
    fn full_takes_every_step_in_table_order() {
        let table = steps();
        let selected = select(&table, &opts(&["--full"])).unwrap();
        assert_eq!(names(&selected), names(&table));
        assert!(names(&selected).ends_with(&["agent-no-ca", "linux-runtime"]));
    }

    #[test]
    fn only_selects_from_whole_table_and_skip_removes() {
        let selected = select(&steps(), &opts(&["--only", "fmt,deny"])).unwrap();
        assert_eq!(names(&selected), ["fmt", "deny"]);
        let selected = select(
            &steps(),
            &opts(&["--full", "--skip", "pester,linux-runtime"]),
        )
        .unwrap();
        assert!(!names(&selected).contains(&"pester"));
        assert!(!names(&selected).contains(&"linux-runtime"));
        assert!(names(&selected).contains(&"deny"));
    }

    #[test]
    fn unknown_names_and_conflicting_modes_are_rejected() {
        assert!(select(&steps(), &opts(&["--only", "nope"])).is_err());
        let args = ["--quick", "--full"].map(String::from);
        assert!(VerifyOptions::parse(&args).is_err());
        assert!(VerifyOptions::parse(&["--bogus".to_string()]).is_err());
    }

    #[test]
    fn host_filtering_skips_with_reason() {
        let table = [
            fake_step("win", Host::Windows, Needs::None),
            fake_step("lin", Host::Linux, Needs::None),
            fake_step("any", Host::Any, Needs::None),
        ];
        let mut fake = Fake::new(DockerState::Privileged);
        let results = execute(&table, &mut fake);
        assert_eq!(fake.ran, ["win", "any"]);
        assert!(matches!(&results[1].outcome, Outcome::Skipped(r) if r.contains("wrong host OS")));
    }

    #[test]
    fn docker_requirements_skip_when_unmet() {
        let table = [
            fake_step("plain", Host::Any, Needs::None),
            fake_step("dock", Host::Any, Needs::Docker),
            fake_step("priv", Host::Any, Needs::DockerPrivileged),
        ];
        let mut missing = Fake::new(DockerState::Missing);
        let results = execute(&table, &mut missing);
        assert_eq!(missing.ran, ["plain"]);
        assert!(matches!(&results[1].outcome, Outcome::Skipped(r) if r.contains("docker")));

        let mut rootless = Fake::new(DockerState::Unprivileged);
        execute(&table, &mut rootless);
        assert_eq!(rootless.ran, ["plain", "dock"]);
    }

    #[test]
    fn exit_codes_cover_pass_fail_and_skip() {
        let table = [
            fake_step("a", Host::Any, Needs::None),
            fake_step("b", Host::Any, Needs::Docker),
        ];
        let full = opts(&["--full"]);
        let quick = opts(&[]);

        let ok = execute(&table[..1], &mut Fake::new(DockerState::Privileged));
        assert_eq!(exit_code(&ok, &full), 0);

        let skipped = execute(&table, &mut Fake::new(DockerState::Missing));
        assert_eq!(exit_code(&skipped, &full), 2);
        assert_eq!(exit_code(&skipped, &opts(&["--full", "--allow-skip"])), 0);
        assert_eq!(exit_code(&skipped, &quick), 0);

        let mut failing = Fake::new(DockerState::Missing);
        failing.failing.push("a");
        let failed = execute(&table, &mut failing);
        assert_eq!(exit_code(&failed, &full), 1);
    }

    #[test]
    fn summary_table_lists_every_step_and_counts() {
        let table = [
            fake_step("a", Host::Any, Needs::None),
            fake_step("b", Host::Any, Needs::Docker),
        ];
        let results = execute(&table, &mut Fake::new(DockerState::Missing));
        let text = render_table(&results);
        assert!(text.contains("PASS"));
        assert!(text.contains("SKIPPED"));
        assert!(text.contains("1 passed, 0 failed, 1 skipped"));
    }
}
