//! `cargo xtask` - the single cross-platform entry point for build, test,
//! lint, typecheck, dev and release-support (license, checksums) commands.
//! Thin `scripts/*.ps1` / `scripts/*.sh` wrappers call into this so CI and
//! developers on Windows and Linux run identical logic. See
//! `CONTRIBUTING.md` "Parallel work rules".

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use uplink_core::collector::CollectorHealth;
use uplink_proto::agent;
use uplink_proto::client::{Connection, ConnectionConfig};
use uplink_proto::installs;
use uplink_proto::query::{EventQuery, TimeRange, MAX_EVENTS_LIMIT};
use uplink_proto::transport::{
    Endpoint, PlatformTransport, ServerTrust, Transport, TransportOptions,
};

mod sign_artifacts;
mod updater_manifest;
mod version;

/// Runs the xtask subcommands against a fixed repo root. Encapsulated as a
/// struct (rather than free functions) so commands share the resolved root
/// and can be extended/tested without re-deriving paths each time.
struct Xtask {
    repo_root: PathBuf,
}

impl Xtask {
    fn new() -> Result<Self> {
        let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let repo_root = manifest_dir
            .parent()
            .context("xtask crate must live one directory below the repo root")?
            .to_path_buf();
        Ok(Self { repo_root })
    }

    fn ui_dir(&self) -> PathBuf {
        self.repo_root.join("ui")
    }

    /// Runs a command with inherited stdio, failing loudly (non-zero exit)
    /// if the command itself fails to spawn or exits non-zero.
    fn run(&self, program: &str, args: &[&str], cwd: &Path) -> Result<()> {
        eprintln!("+ (cwd={}) {program} {}", cwd.display(), args.join(" "));
        let status = Command::new(program)
            .args(args)
            .current_dir(cwd)
            .status()
            .with_context(|| format!("failed to spawn `{program}`"))?;
        if !status.success() {
            bail!("`{program} {}` exited with {status}", args.join(" "));
        }
        Ok(())
    }

    fn cargo(&self, args: &[&str]) -> Result<()> {
        self.run("cargo", args, &self.repo_root)
    }

    fn pnpm(&self, args: &[&str]) -> Result<()> {
        // On Windows, pnpm is installed as a `.cmd` shim; `Command::new`
        // does not consult PATHEXT, so the plain name fails to spawn.
        let program = if cfg!(target_os = "windows") {
            "pnpm.cmd"
        } else {
            "pnpm"
        };
        self.run(program, args, &self.ui_dir())
    }

    /// `release`: also passes `--release` to the workspace build and, per
    /// the 2026-09-15 user decision that HTTPS/TLS service checks ship
    /// enabled, enables `uplink-agent`'s `https-checks` feature (which
    /// forwards to `uplink-collectors/https-checks`) explicitly rather than
    /// flipping either crate's default - a plain (non-release)
    /// `cargo xtask build`/`cargo build` stays default-featured, so local
    /// dev and CI keep working without a C toolchain (see
    /// `crates/uplink-collectors/Cargo.toml`'s doc comment on the feature).
    ///
    /// After the usual `--workspace` compile check and frontend build, also
    /// rebuilds `uplink-ui` alone with `tauri/custom-protocol` on, so
    /// `cargo xtask build` never produces the "every window is an error
    /// page" exe a plain `cargo build -p uplink-ui` does: without
    /// `custom-protocol`, `tauri::generate_context!()` treats the build as
    /// dev and the exe loads `build.devUrl` (`http://localhost:1420`,
    /// `ui/src-tauri/tauri.conf.json`) instead of the embedded frontend - see
    /// `tauri` 2.11.5's `build.rs` (`dev = !custom_protocol`) and
    /// `tauri-build` 2.6.3's `is_dev()`. `ui/src-tauri/Cargo.toml` has no
    /// project-level `custom-protocol = ["tauri/custom-protocol"]`
    /// passthrough feature (the usual `create-tauri-app` scaffold's `DO NOT
    /// REMOVE!!` feature), so the dependency's feature is named directly via
    /// cargo's `<dep>/<feature>` command-line syntax instead. `pnpm build`
    /// (into `ui/dist`) runs before this step because
    /// `generate_context!()` embeds `frontendDist` into the binary at
    /// compile time - building the frontend after would embed whatever
    /// `ui/dist` happened to already contain, stale or missing, rather than
    /// what was just built.
    ///
    /// This final step is a separate `-p uplink-ui` build - not folded into
    /// the `--workspace` one above by just always passing
    /// `--features tauri/custom-protocol` - because `xtask` is itself a
    /// workspace member: `cargo xtask build` runs as `cargo run --package
    /// xtask`, and a `--workspace` build with a feature set that differs
    /// from the one `cargo run` just built `xtask`'s own exe with makes
    /// cargo try to relink `target/{debug,release}/xtask.exe` while this
    /// process is still running it, which fails on Windows with "Access is
    /// denied" (the same reason `agent` runs its copy from
    /// `target/dev-agent/`, not `target/debug/`, above). `-p uplink-ui`
    /// excludes `xtask` from its unit graph entirely, so no such conflict is
    /// possible regardless of which features differ.
    fn build(&self, release: bool) -> Result<()> {
        self.stage_sidecar(release, None)?;
        let mut workspace_args: Vec<&str> = vec!["build", "--workspace"];
        if release {
            workspace_args.extend(["--release", "--features", "uplink-agent/https-checks"]);
        }
        self.cargo(&workspace_args)?;
        self.pnpm(&["install", "--frozen-lockfile"])?;
        self.pnpm(&["build"])?;
        // Every asset the emitted ui/dist bundle references must exist on
        // disk - Tauri's asset protocol answers a missing path with
        // `index.html` at HTTP 200 instead of a 404, so a missing bundled
        // file is otherwise invisible at runtime (see
        // ui/scripts/check-dist-assets.mjs's doc comment).
        self.pnpm(&["run", "check-assets"])?;
        let mut ui_args: Vec<&str> = vec![
            "build",
            "-p",
            "uplink-ui",
            "--features",
            "tauri/custom-protocol",
        ];
        if release {
            ui_args.push("--release");
        }
        self.cargo(&ui_args)
    }

    /// `all_features`: additionally runs `cargo test --workspace
    /// --all-features` (item 5-4 step 2), so the `https-checks` feature -
    /// and therefore the HTTP/TLS check kinds release builds ship with - has
    /// its own tests compiled *and* run, not just default-featured ones.
    /// Opt-in rather than the default because `--all-features` pulls in
    /// rustls' `aws-lc-sys` backend, which needs a C toolchain and cmake
    /// this host does not have for cross-compiling, and doubles the Rust
    /// test compile time; every test that runs under it uses loopback
    /// fixtures only; the crate's other network-touching suites are
    /// `#[ignore]`d already and stay skipped either way. See
    /// `crates/uplink-collectors/tests/https_checks_capability.rs` and
    /// CONTRIBUTING.md "Building with/without https-checks".
    fn test(&self, all_features: bool) -> Result<()> {
        self.stage_sidecar(false, None)?;
        self.cargo(&["test", "--workspace"])?;
        if all_features {
            self.cargo(&["test", "--workspace", "--all-features"])?;
        }
        self.pnpm(&["install", "--frozen-lockfile"])?;
        self.pnpm(&["test", "--", "--run"])?;
        self.test_perf_pester()
    }

    /// Runs scripts/perf/tests' Pester suite - the widget perf harness's pure
    /// logic ([WidgetCountsParser], [RendererCostAnalyzer],
    /// [ExternalLoadAnalyzer], [InstancePrecondition], [ProcessTreeWalker],
    /// [SampleFailureClassifier], ...) unit-tested with no live process tree,
    /// per scripts/perf/tests/PerfScriptClassLoader.psm1's own doc comment.
    /// These specs previously ran only by hand - not from `cargo xtask test`
    /// or CI - so a regression there could sit unnoticed; this wires them
    /// into the same command everything else here runs from.
    ///
    /// Skips - prints why, returns `Ok(())`, never fails the suite - when no
    /// PowerShell interpreter is found on PATH at all (`find_powershell`
    /// tries `pwsh`, then Windows' built-in `powershell.exe`), which is the
    /// normal case on Linux: this workspace also builds and tests in a Linux
    /// Docker container (see `docker/**`) that has no PowerShell and has no
    /// business treating that absence as a failure of Windows-only perf
    /// scripts it was never going to run anyway.
    /// `scripts/perf/tests/Run-PesterTests.ps1` itself additionally skips
    /// (also exit 0) the one Windows-has-PowerShell-but-not-Pester case; see
    /// that script's own doc comment. A genuine test failure inside the
    /// suite still fails `cargo xtask test`, the same as any other step here.
    fn test_perf_pester(&self) -> Result<()> {
        let Some(powershell) = self.find_powershell() else {
            eprintln!(
                "xtask test: no PowerShell (pwsh or powershell.exe) found on PATH - skipping scripts/perf/tests (Windows-only perf harness specs)"
            );
            return Ok(());
        };
        let script = self
            .repo_root
            .join("scripts/perf/tests/Run-PesterTests.ps1")
            .to_string_lossy()
            .to_string();
        self.run(
            &powershell,
            &["-NoProfile", "-ExecutionPolicy", "Bypass", "-File", &script],
            &self.repo_root,
        )
    }

    /// Finds a working PowerShell executable for `test_perf_pester` - `pwsh`
    /// (PowerShell 7, cross-platform) first, then Windows' built-in
    /// `powershell.exe` (Windows PowerShell 5.1, which is what
    /// scripts/perf/tests' Pester specs are actually written against and run
    /// under today - see Run-PesterTests.ps1's own doc comment). Spawns each
    /// candidate with a trivial no-op command rather than just checking PATH
    /// membership, so this also returns `None` if a `pwsh`/`powershell.exe`
    /// name exists on PATH but cannot actually execute. Returns `None`
    /// (never errors) when neither works, so the caller can skip gracefully
    /// instead of failing the whole `cargo xtask test` run - expected on
    /// Linux, which has neither.
    fn find_powershell(&self) -> Option<String> {
        for candidate in ["pwsh", "powershell.exe"] {
            let spawned = Command::new(candidate)
                .args(["-NoProfile", "-Command", "exit 0"])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
            if spawned.is_ok() {
                return Some(candidate.to_string());
            }
        }
        None
    }

    fn lint(&self) -> Result<()> {
        self.stage_sidecar(false, None)?;
        self.cargo(&["fmt", "--all", "--check"])?;
        self.cargo(&[
            "clippy",
            "--workspace",
            "--all-targets",
            "--",
            "-D",
            "warnings",
        ])?;
        // Full `cargo deny check` (advisories, bans, licenses, sources) -
        // not just `license()`'s license-only check - see `deny.toml`.
        self.cargo(&["deny", "check"])?;
        self.pnpm(&["install", "--frozen-lockfile"])?;
        self.pnpm(&["lint"])?;
        self.pnpm(&["format:check"])?;
        self.pnpm(&["license:check"])
    }

    fn typecheck(&self) -> Result<()> {
        self.pnpm(&["install", "--frozen-lockfile"])?;
        self.pnpm(&["typecheck"])
    }

    fn dev(&self) -> Result<()> {
        self.stage_sidecar(false, None)?;
        self.pnpm(&["install", "--frozen-lockfile"])?;
        self.pnpm(&["tauri", "dev"])
    }

    /// Builds `uplink-agent` alone (before any workspace-wide `cargo`/`pnpm
    /// tauri` command that would otherwise compile `uplink-ui`'s Tauri build
    /// script first and fail its `externalBin` sidecar check - order
    /// matters) and copies the result into `ui/src-tauri/binaries/` under
    /// the `-<target-triple>[.exe]` suffix Tauri's sidecar mechanism expects
    /// (`bundle.externalBin` in `ui/src-tauri/tauri.windows.conf.json`; see
    /// `packaging/windows/README.md` "Local development"). `target` defaults
    /// to the host triple (`rustc -vV`). Skips the copy - but still builds,
    /// so behaviour stays predictable regardless of what already exists - if
    /// the staged file is already newer than the freshly built agent binary.
    ///
    /// `release` also enables `uplink-agent`'s `https-checks` feature (item
    /// 5-4 step 1, user decision 2026-09-15): the shipped sidecar binary
    /// must carry the HTTP/TLS check kinds, while a plain (non-release)
    /// sidecar build - what `dev`/`lint`/`test`/`build` use - stays
    /// default-featured for local development without a C toolchain.
    fn stage_sidecar(&self, release: bool, target: Option<&str>) -> Result<()> {
        let triple = match target {
            Some(triple) => triple.to_string(),
            None => self.host_target_triple()?,
        };

        let mut build_args: Vec<&str> = vec!["build", "-p", "uplink-agent"];
        if release {
            build_args.extend(["--release", "--features", "https-checks"]);
        }
        self.cargo(&build_args)?;

        let profile_dir = if release { "release" } else { "debug" };
        let is_windows_target = triple.contains("windows");
        let agent_exe_name = if is_windows_target {
            "uplink-agent.exe"
        } else {
            "uplink-agent"
        };
        let agent_bin = self
            .repo_root
            .join("target")
            .join(profile_dir)
            .join(agent_exe_name);
        if !agent_bin.is_file() {
            bail!(
                "stage-sidecar: built agent binary not found at '{}'",
                agent_bin.display()
            );
        }

        let sidecar_ext = if is_windows_target { ".exe" } else { "" };
        let binaries_dir = self.ui_dir().join("src-tauri").join("binaries");
        std::fs::create_dir_all(&binaries_dir)
            .with_context(|| format!("creating '{}'", binaries_dir.display()))?;
        let sidecar_path = binaries_dir.join(format!("uplink-agent-{triple}{sidecar_ext}"));

        let needs_copy = match std::fs::metadata(&sidecar_path) {
            Ok(sidecar_meta) => {
                let agent_meta = std::fs::metadata(&agent_bin)
                    .with_context(|| format!("reading metadata for '{}'", agent_bin.display()))?;
                agent_meta.modified()? > sidecar_meta.modified()?
            }
            Err(_) => true,
        };
        if needs_copy {
            std::fs::copy(&agent_bin, &sidecar_path).with_context(|| {
                format!(
                    "copying '{}' to '{}'",
                    agent_bin.display(),
                    sidecar_path.display()
                )
            })?;
            eprintln!("stage-sidecar: staged '{}'", sidecar_path.display());
        } else {
            eprintln!(
                "stage-sidecar: '{}' already up to date",
                sidecar_path.display()
            );
        }
        Ok(())
    }

    /// Detects the host's Rust target triple via `rustc -vV`'s `host:` line
    /// (same source `rustc`/`cargo` themselves use), for `stage_sidecar`'s
    /// default when no `--target` is given.
    fn host_target_triple(&self) -> Result<String> {
        let output = Command::new("rustc")
            .arg("-vV")
            .output()
            .context("failed to spawn `rustc -vV` to detect the host target triple")?;
        if !output.status.success() {
            bail!("`rustc -vV` exited with {}", output.status);
        }
        let stdout = String::from_utf8_lossy(&output.stdout);
        stdout
            .lines()
            .find_map(|line| line.strip_prefix("host: "))
            .map(str::to_string)
            .context("`rustc -vV` output has no `host:` line")
    }

    /// Directory `gen-ts` writes into: 2-11 (UI IPC bridge) starts once this
    /// exists and `gen-ts --check` passes.
    fn generated_ts_dir(&self) -> PathBuf {
        self.ui_dir()
            .join("src")
            .join("app")
            .join("ipc")
            .join("pillars")
            .join("generated")
    }

    /// Generates TypeScript bindings for every `uplink-proto` pillar message
    /// type into `ui/src/app/ipc/pillars/generated/` (one `.ts` file per
    /// type, grouped in one subdirectory per proto module, mirroring
    /// `ts-rs`'s own `#[ts(export_to = "<module>/")]` layout - see the
    /// `#[cfg_attr(feature = "ts-export", ...)]` annotations in
    /// `crates/uplink-proto/src/**`). `--check` regenerates into a scratch
    /// directory and diffs it against the committed one instead of
    /// overwriting it, exiting non-zero on any difference (including a
    /// proto change that has not been regenerated yet).
    fn gen_ts(&self, check: bool) -> Result<()> {
        let generated_dir = self.generated_ts_dir();
        if check {
            let scratch = std::env::temp_dir().join(format!(
                "arcane-uplink-xtask-gen-ts-check-{}",
                std::process::id()
            ));
            if scratch.exists() {
                std::fs::remove_dir_all(&scratch)
                    .with_context(|| format!("clearing stale '{}'", scratch.display()))?;
            }
            std::fs::create_dir_all(&scratch)
                .with_context(|| format!("creating '{}'", scratch.display()))?;
            let result = self
                .generate_ts_into(&scratch)
                .and_then(|()| self.diff_ts_dirs(&generated_dir, &scratch));
            let _ = std::fs::remove_dir_all(&scratch);
            result
        } else {
            if generated_dir.exists() {
                std::fs::remove_dir_all(&generated_dir)
                    .with_context(|| format!("clearing stale '{}'", generated_dir.display()))?;
            }
            std::fs::create_dir_all(&generated_dir)
                .with_context(|| format!("creating '{}'", generated_dir.display()))?;
            self.generate_ts_into(&generated_dir)
        }
    }

    /// Runs the `ts-rs`-derived `export_bindings_*` tests (gated behind the
    /// `ts-export` feature so a plain `cargo test --workspace` never writes
    /// these as a side effect), writes the deterministic `index.ts` barrel,
    /// then formats everything with the UI's own prettier config so
    /// `cargo xtask lint`'s `pnpm format:check` never fails on generated
    /// output.
    fn generate_ts_into(&self, dir: &Path) -> Result<()> {
        eprintln!(
            "+ (cwd={}) TS_RS_EXPORT_DIR={} TS_RS_LARGE_INT=number cargo test -p uplink-proto --lib --features ts-export export_bindings",
            self.repo_root.display(),
            dir.display()
        );
        // ts-rs defaults `i64`/`u64`/`i128`/`u128` to `bigint`, but the pillar
        // bridge delivers plain JSON numbers - `TS_RS_LARGE_INT=number` is
        // ts-rs 12's single central switch for that (one env var here beats
        // annotating every field with `#[ts(type = "number")]`). JS's
        // `number` only keeps integer precision up to 2^53; every large-int
        // field this crate exports is a millisecond timestamp or a byte
        // count, both far below that bound, so the loss is acceptable.
        let status = Command::new("cargo")
            .args([
                "test",
                "-p",
                "uplink-proto",
                "--lib",
                "--features",
                "ts-export",
                "--quiet",
                "export_bindings",
            ])
            .current_dir(&self.repo_root)
            .env("TS_RS_EXPORT_DIR", dir)
            .env("TS_RS_LARGE_INT", "number")
            .status()
            .context("failed to spawn `cargo test` for gen-ts")?;
        if !status.success() {
            bail!("`cargo test -p uplink-proto --features ts-export export_bindings` exited with {status}");
        }
        self.write_ts_index(dir)?;
        self.format_ts(dir)?;
        self.assert_no_bigint(dir)
    }

    /// Fails loudly if any generated `.ts` file still contains `bigint` -
    /// the regression this guards against is `TS_RS_LARGE_INT=number` (see
    /// [`Self::generate_ts_into`]) silently stopping being honoured, e.g. by
    /// a `ts-rs` upgrade changing the env var's name or default.
    fn assert_no_bigint(&self, dir: &Path) -> Result<()> {
        let mut files = BTreeSet::new();
        self.collect_all_files(dir, dir, &mut files)?;
        let mut offenders = Vec::new();
        for path in &files {
            if path.extension().is_some_and(|ext| ext == "ts") {
                let contents = std::fs::read_to_string(dir.join(path))
                    .with_context(|| format!("reading '{}'", dir.join(path).display()))?;
                if contents.contains("bigint") {
                    offenders.push(path.display().to_string());
                }
            }
        }
        if offenders.is_empty() {
            Ok(())
        } else {
            bail!(
                "gen-ts: found `bigint` in generated output (TS_RS_LARGE_INT=number is not being \
                 honoured) in: {}",
                offenders.join(", ")
            );
        }
    }

    /// Writes one `index.ts` per proto module directory (re-exporting every
    /// type in that directory by name) plus a top-level `index.ts` that
    /// re-exports each module as a namespace (`export * as agent from
    /// "./agent/index"`). Namespacing avoids collisions between the many
    /// pillars that each define their own `Command`/`Response`/`Topic`/...
    /// names, and sorted iteration keeps both files independent of `cargo
    /// test`'s test-execution order.
    fn write_ts_index(&self, dir: &Path) -> Result<()> {
        let mut modules = BTreeSet::new();
        for entry in std::fs::read_dir(dir)
            .with_context(|| format!("reading directory '{}'", dir.display()))?
        {
            let entry = entry?;
            let path = entry.path();
            if path.is_dir() {
                self.write_ts_module_index(&path)?;
                let name = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .with_context(|| format!("non-UTF8 directory name '{}'", path.display()))?
                    .to_string();
                modules.insert(name);
            }
        }
        let mut contents =
            String::from("// Generated by `cargo xtask gen-ts`. Do not edit by hand.\n\n");
        for module in &modules {
            contents.push_str(&format!(
                "export * as {module} from \"./{module}/index\";\n"
            ));
        }
        std::fs::write(dir.join("index.ts"), contents)
            .with_context(|| format!("writing '{}'", dir.join("index.ts").display()))
    }

    /// Writes `<module_dir>/index.ts`, re-exporting every `*.ts` type file
    /// directly inside `module_dir` by name, sorted.
    fn write_ts_module_index(&self, module_dir: &Path) -> Result<()> {
        let mut type_names = BTreeSet::new();
        for entry in std::fs::read_dir(module_dir)
            .with_context(|| format!("reading directory '{}'", module_dir.display()))?
        {
            let entry = entry?;
            let path = entry.path();
            if path.extension().is_some_and(|ext| ext == "ts")
                && path.file_name() != Some(std::ffi::OsStr::new("index.ts"))
            {
                let type_name = path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .with_context(|| format!("non-UTF8 generated file name '{}'", path.display()))?
                    .to_string();
                type_names.insert(type_name);
            }
        }
        let mut contents =
            String::from("// Generated by `cargo xtask gen-ts`. Do not edit by hand.\n\n");
        for type_name in &type_names {
            contents.push_str(&format!(
                "export type {{ {type_name} }} from \"./{type_name}\";\n"
            ));
        }
        std::fs::write(module_dir.join("index.ts"), contents)
            .with_context(|| format!("writing '{}'", module_dir.join("index.ts").display()))
    }

    /// Formats every file under `dir` with the UI's prettier config. `dir`
    /// may be outside `ui/` (the `--check` scratch directory is), so the
    /// config is passed explicitly rather than relying on prettier's
    /// upward config search from `dir`.
    fn format_ts(&self, dir: &Path) -> Result<()> {
        let config = self.ui_dir().join(".prettierrc.json");
        let program = if cfg!(target_os = "windows") {
            "pnpm.cmd"
        } else {
            "pnpm"
        };
        self.run(
            program,
            &[
                "exec",
                "prettier",
                "--config",
                &config.to_string_lossy(),
                "--write",
                &dir.to_string_lossy(),
            ],
            &self.ui_dir(),
        )
    }

    /// Compares `committed` (the tracked `generated/` directory) against
    /// `fresh` (a just-regenerated scratch directory) file-by-file, failing
    /// on any missing, stale (no longer generated) or differing file.
    fn diff_ts_dirs(&self, committed: &Path, fresh: &Path) -> Result<()> {
        let mut committed_files = BTreeSet::new();
        if committed.exists() {
            self.collect_all_files(committed, committed, &mut committed_files)?;
        }
        let mut fresh_files = BTreeSet::new();
        self.collect_all_files(fresh, fresh, &mut fresh_files)?;

        let mut problems = Vec::new();
        for path in fresh_files.difference(&committed_files) {
            problems.push(format!(
                "missing from committed generated/: {}",
                path.display()
            ));
        }
        for path in committed_files.difference(&fresh_files) {
            problems.push(format!(
                "stale in committed generated/ (no longer produced): {}",
                path.display()
            ));
        }
        for path in fresh_files.intersection(&committed_files) {
            let committed_bytes = std::fs::read(committed.join(path))?;
            let fresh_bytes = std::fs::read(fresh.join(path))?;
            if committed_bytes != fresh_bytes {
                problems.push(format!(
                    "content differs from regenerated output: {}",
                    path.display()
                ));
            }
        }

        if problems.is_empty() {
            Ok(())
        } else {
            for problem in &problems {
                eprintln!("gen-ts --check: {problem}");
            }
            bail!(
                "gen-ts --check found {} difference(s); run `cargo xtask gen-ts` and commit the result",
                problems.len()
            );
        }
    }

    /// Recursively collects every file under `dir` as a path relative to
    /// `root` (used by [`Self::diff_ts_dirs`], unlike
    /// [`Self::collect_ts_files`] this includes `index.ts`).
    fn collect_all_files(
        &self,
        root: &Path,
        dir: &Path,
        out: &mut BTreeSet<PathBuf>,
    ) -> Result<()> {
        for entry in std::fs::read_dir(dir)
            .with_context(|| format!("reading directory '{}'", dir.display()))?
        {
            let entry = entry?;
            let path = entry.path();
            if path.is_dir() {
                self.collect_all_files(root, &path, out)?;
            } else {
                out.insert(
                    path.strip_prefix(root)
                        .expect("path is under root")
                        .to_path_buf(),
                );
            }
        }
        Ok(())
    }

    /// Dev only (Windows, elevated prompt): builds the agent and installs +
    /// starts it as the `ArcaneUplinkAgent` LocalSystem service.
    fn agent_install(&self) -> Result<()> {
        self.agent_service_command(&["install", "--start"])
    }

    /// Dev only (Windows, elevated prompt): stops and removes the service.
    fn agent_uninstall(&self) -> Result<()> {
        self.agent_service_command(&["uninstall"])
    }

    fn agent_service_command(&self, args: &[&str]) -> Result<()> {
        if !cfg!(target_os = "windows") {
            bail!(
                "agent-install/agent-uninstall are Windows-only; on Linux use the systemd unit in crates/uplink-agent/dist/linux"
            );
        }
        let exe = self.build_agent_debug()?;
        self.run(&exe.to_string_lossy(), args, &self.repo_root)
    }

    /// Builds `uplink-agent` (debug profile) and returns the path to the
    /// resulting binary under `target/debug/` - the one build path every
    /// debug-agent consumer below (`agent`, `agent-install`/`-uninstall`)
    /// shares, so none of them duplicates the `cargo build -p uplink-agent`
    /// invocation or the profile-dir/exe-name logic.
    fn build_agent_debug(&self) -> Result<PathBuf> {
        self.cargo(&["build", "-p", "uplink-agent"])?;
        let exe_name = if cfg!(target_os = "windows") {
            "uplink-agent.exe"
        } else {
            "uplink-agent"
        };
        let exe = self.repo_root.join("target").join("debug").join(exe_name);
        if !exe.is_file() {
            bail!(
                "build-agent-debug: built agent binary not found at '{}'",
                exe.display()
            );
        }
        Ok(exe)
    }

    /// `agent [args...]`: builds `uplink-agent` (debug, via
    /// [`Self::build_agent_debug`]) and runs it from a separate location -
    /// `target/dev-agent/uplink-agent[.exe]` - instead of `target/debug/`.
    ///
    /// On Windows a running process locks its own exe, so an agent left
    /// running from `target/debug/uplink-agent.exe` (e.g. via `cargo run -p
    /// uplink-agent -- console`) blocks every later `cargo build -p
    /// uplink-agent` - which `stage_sidecar` runs, and therefore so does
    /// every xtask command that stages the sidecar (`dev`, `lint`, `test`,
    /// `build`) - with "Access is denied (os error 5)" while removing the
    /// old exe. Copying the freshly built binary to its own `dev-agent`
    /// directory and running *that* copy leaves `target/debug/` free for
    /// those builds to keep overwriting.
    ///
    /// `args` defaults to `["console"]` (foreground, no elevation - the
    /// common dev flow) with any extra args (e.g. `--data-dir <path>`)
    /// appended after it. Runs with inherited stdio and returns the agent
    /// process's own exit code, so callers/CI observe exactly what the agent
    /// reported.
    ///
    /// `--privileged` (item 18-1's `console` flag, item 18-2 here) is one of
    /// `extra_args` like any other and is forwarded as-is; detecting it only
    /// changes how the process gets *launched* - see
    /// [`Self::agent_privileged`].
    fn agent(&self, extra_args: &[String]) -> Result<i32> {
        let built_exe = self.build_agent_debug()?;

        let run_dir = self.repo_root.join("target").join("dev-agent");
        std::fs::create_dir_all(&run_dir)
            .with_context(|| format!("creating '{}'", run_dir.display()))?;
        let exe_name = if cfg!(target_os = "windows") {
            "uplink-agent.exe"
        } else {
            "uplink-agent"
        };
        let run_exe = run_dir.join(exe_name);

        match std::fs::copy(&built_exe, &run_exe) {
            Ok(_) => {}
            // Windows reports a locked destination file as either
            // ERROR_ACCESS_DENIED (5, `ErrorKind::PermissionDenied`) or
            // ERROR_SHARING_VIOLATION (32, an unstable `ErrorKind` that
            // `.kind()` cannot match on stable Rust) depending on exactly
            // how the running agent holds the file open - check the raw
            // code for both rather than relying on `.kind()` alone.
            Err(err)
                if err.kind() == std::io::ErrorKind::PermissionDenied
                    || matches!(err.raw_os_error(), Some(5) | Some(32)) =>
            {
                bail!("an agent started by `cargo xtask agent` is already running - stop it first");
            }
            Err(err) => {
                return Err(err).with_context(|| {
                    format!(
                        "copying '{}' to '{}'",
                        built_exe.display(),
                        run_exe.display()
                    )
                })
            }
        }

        if extra_args.iter().any(|arg| arg == "--privileged") {
            return self.agent_privileged(&run_exe, extra_args, &run_dir);
        }

        let mut args: Vec<&str> = vec!["console"];
        args.extend(extra_args.iter().map(String::as_str));
        eprintln!(
            "+ (cwd={}) {} {}",
            self.repo_root.display(),
            run_exe.display(),
            args.join(" ")
        );
        let status = Command::new(&run_exe)
            .args(&args)
            .current_dir(&self.repo_root)
            .status()
            .with_context(|| format!("failed to spawn '{}'", run_exe.display()))?;
        Ok(status.code().unwrap_or(1))
    }

    /// `agent --privileged` (item 18-2): the agent side (item 18-1) refuses
    /// `console --privileged` unless the *agent process itself* is
    /// genuinely elevated (`elevation::require_privileged_elevation`), so
    /// this only has to get the agent running elevated - it does not, and
    /// must not, decide whether privileged mode is granted.
    ///
    /// Two cases, decided with the user (see 18-2's brief):
    /// 1. This xtask shell is already elevated: nothing to prompt for, so
    ///    run inline exactly like the unprivileged path above - inherited
    ///    stdio, same blocking semantics - so output keeps streaming here.
    /// 2. Not elevated: raise the UAC prompt via PowerShell's
    ///    `Start-Process -Verb RunAs` (no `windows`-crate dependency added to
    ///    xtask just for this - see 18-2's brief) and run the agent elevated
    ///    in its own console. That console's stdio is not this process's, so
    ///    the agent is pointed at an explicit log directory via `--log-dir`
    ///    (unless the caller already passed one), and that directory is
    ///    printed BEFORE blocking on the elevated process - the developer
    ///    must never have to guess where the output went.
    ///
    /// Windows-only for now (mirrors `agent_service_command`'s refusal on
    /// non-Windows); a Linux `sudo` equivalent is a reasonable follow-up.
    fn agent_privileged(
        &self,
        run_exe: &Path,
        extra_args: &[String],
        run_dir: &Path,
    ) -> Result<i32> {
        if !cfg!(target_os = "windows") {
            bail!(
                "cargo xtask agent --privileged is Windows-only for now; on Linux, run \
                 `sudo {} console --privileged` directly instead",
                run_exe.display()
            );
        }

        let mut args: Vec<&str> = vec!["console"];
        args.extend(extra_args.iter().map(String::as_str));

        if Self::is_windows_process_elevated()? {
            eprintln!(
                "+ (cwd={}) {} {}  [already elevated - running inline]",
                self.repo_root.display(),
                run_exe.display(),
                args.join(" ")
            );
            let status = Command::new(run_exe)
                .args(&args)
                .current_dir(&self.repo_root)
                .status()
                .with_context(|| format!("failed to spawn '{}'", run_exe.display()))?;
            return Ok(status.code().unwrap_or(1));
        }

        let caller_gave_log_dir = extra_args.iter().any(|arg| arg == "--log-dir");
        let log_dir = run_dir.join("privileged-logs");
        if !caller_gave_log_dir {
            std::fs::create_dir_all(&log_dir)
                .with_context(|| format!("creating '{}'", log_dir.display()))?;
            args.push("--log-dir");
            args.push(
                log_dir
                    .to_str()
                    .context("privileged log directory path is not valid UTF-8")?,
            );
        }
        let log_dir_display = if caller_gave_log_dir {
            "the --log-dir you passed".to_string()
        } else {
            log_dir.display().to_string()
        };

        // Printed BEFORE the blocking Start-Process call below - see this
        // method's doc comment.
        eprintln!(
            "cargo xtask agent --privileged: this shell is not elevated - raising a UAC \
             prompt; agent output is logged to {log_dir_display}"
        );

        let argument_string = build_elevated_argument_string(&args);
        let script = format!(
            "$p = Start-Process -FilePath {} -ArgumentList {} -Verb RunAs -Wait -PassThru; \
             exit $p.ExitCode",
            powershell_single_quoted(&run_exe.to_string_lossy()),
            powershell_single_quoted(&argument_string),
        );
        eprintln!(
            "+ (cwd={}) powershell -Command <elevated Start-Process -Verb RunAs>",
            self.repo_root.display()
        );
        let status = Command::new("powershell")
            .args(["-NoProfile", "-NonInteractive", "-Command", &script])
            .current_dir(&self.repo_root)
            .status()
            .context("failed to spawn powershell to raise the UAC prompt")?;
        Ok(status.code().unwrap_or(1))
    }

    /// Whether this xtask process is already elevated: the classic `net
    /// session` probe - enumerating the Server service's sessions requires
    /// Administrator, and (like `crates/uplink-agent`'s own
    /// `service_windows::is_elevated`) a UAC-filtered token is correctly
    /// refused rather than treated as elevated just because the user account
    /// is an administrator. Output is discarded; only the exit code matters.
    fn is_windows_process_elevated() -> Result<bool> {
        let status = Command::new("net")
            .args(["session"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .context("failed to spawn 'net session' to probe elevation")?;
        Ok(status.success())
    }

    /// Builds the agent, starts it in console mode against a fresh
    /// process-unique endpoint and a scratch data directory under this
    /// repo's `target/` (never the real per-user store), queries `agent`
    /// status over real IPC (the same `uplink-proto` client the Tauri UI
    /// uses) and asserts every pillar collector is listed, then stops the
    /// agent. Depends on item 2-8 (agent runtime wiring): until every
    /// pillar's collectors are registered with `AgentHost`, this fails with
    /// a clear message naming the missing pillar(s) rather than passing
    /// silently.
    /// Forces a WAL checkpoint on a `store.db` and reports on-disk size plus
    /// key row counts as one JSON line on stdout, for
    /// `scripts/perf/Measure-AgentPerf.ps1`'s DB-growth measurement.
    ///
    /// WAL mode preallocates and recycles the `-wal` file, so neither a raw
    /// file-size delta nor a read of `store.db` alone (leaving `-wal`
    /// behind) reflects what actually landed (item 4-8). Checkpointing
    /// first (`PRAGMA wal_checkpoint(TRUNCATE)`) flushes the WAL into the
    /// main file and truncates it, the same technique
    /// `uplink-store::retention` already uses to make its own on-disk size
    /// checks meaningful. This exists as an xtask command because
    /// PowerShell has no built-in SQLite reader and `sqlite3.exe` cannot be
    /// assumed to be installed.
    fn checkpoint_db(&self, path: &str) -> Result<()> {
        let db_path = PathBuf::from(path);
        if !db_path.is_file() {
            bail!("checkpoint-db: '{}' does not exist", db_path.display());
        }
        let conn = rusqlite::Connection::open(&db_path)
            .with_context(|| format!("checkpoint-db: opening '{}'", db_path.display()))?;
        conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_row| Ok(()))
            .context("checkpoint-db: PRAGMA wal_checkpoint(TRUNCATE) failed")?;
        let main_bytes = std::fs::metadata(&db_path)
            .with_context(|| format!("checkpoint-db: stat '{}'", db_path.display()))?
            .len();
        let wal_bytes = std::fs::metadata(db_path.with_extension("db-wal"))
            .map(|meta| meta.len())
            .unwrap_or(0);
        // A scratch db from a very short run may not have every table yet
        // (e.g. before the first sample); missing/empty counts as 0 rather
        // than failing the whole measurement.
        let samples_raw: i64 = conn
            .query_row("SELECT COUNT(*) FROM samples_raw", [], |row| row.get(0))
            .unwrap_or(0);
        let series_metadata: i64 = conn
            .query_row("SELECT COUNT(*) FROM series_metadata", [], |row| row.get(0))
            .unwrap_or(0);
        println!(
            "{{\"mainBytes\":{main_bytes},\"walBytes\":{wal_bytes},\"totalBytes\":{},\"samplesRaw\":{samples_raw},\"seriesMetadata\":{series_metadata}}}",
            main_bytes + wal_bytes
        );
        Ok(())
    }

    fn smoke(&self) -> Result<()> {
        self.cargo(&["build", "-p", "uplink-agent"])?;
        let exe =
            self.repo_root
                .join("target")
                .join("debug")
                .join(if cfg!(target_os = "windows") {
                    "uplink-agent.exe"
                } else {
                    "uplink-agent"
                });
        if !exe.is_file() {
            bail!(
                "smoke: uplink-agent binary not found at '{}' after build",
                exe.display()
            );
        }
        let data_dir = self
            .repo_root
            .join("target")
            .join(format!("smoke-{}", std::process::id()));
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .thread_name("xtask-smoke")
            .build()
            .context("building tokio runtime for smoke")?
            .block_on(Self::smoke_async(exe, data_dir))
    }

    async fn smoke_async(exe: PathBuf, data_dir: PathBuf) -> Result<()> {
        let endpoint = Endpoint::unique("xtask-smoke");
        let log_dir =
            std::env::temp_dir().join(format!("arcane-uplink-xtask-smoke-{}", std::process::id()));
        if data_dir.exists() {
            std::fs::remove_dir_all(&data_dir)
                .with_context(|| format!("clearing stale '{}'", data_dir.display()))?;
        }
        std::fs::create_dir_all(&data_dir)
            .with_context(|| format!("creating '{}'", data_dir.display()))?;
        eprintln!(
            "+ {} console --endpoint {endpoint} --data-dir {}",
            exe.display(),
            data_dir.display()
        );
        let mut child = Command::new(&exe)
            .arg("console")
            .arg("--endpoint")
            .arg(endpoint.as_os_str())
            .arg("--log-dir")
            .arg(&log_dir)
            .arg("--data-dir")
            .arg(&data_dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .with_context(|| format!("spawning '{}'", exe.display()))?;

        let result = Self::smoke_probe(&endpoint).await;

        let _ = child.kill();
        let _ = child.wait();
        let _ = std::fs::remove_dir_all(&log_dir);
        let _ = std::fs::remove_dir_all(&data_dir);
        result
    }

    async fn smoke_status(connection: &Connection) -> Result<agent::AgentStatus> {
        let response = connection
            .request(&agent::Command::Read(agent::ReadCommand::Status))
            .await
            .context("smoke: querying agent status")?;
        match response {
            agent::Response::Status(status) => Ok(status),
            other => bail!("smoke: unexpected response to agent status query: {other:?}"),
        }
    }

    /// Names of the collectors that have started but have no first sample yet.
    ///
    /// Matches the real `CollectorHealth::Starting` variant (item 4-10) -
    /// `uplink-proto`'s `agent::CollectorStatus::health` field is the actual
    /// `uplink_core::collector::CollectorHealth` type, so this is a
    /// compile-time-checked variant match, not a string comparison against a
    /// rendered reason.
    fn smoke_pending(status: &agent::AgentStatus) -> Vec<String> {
        status
            .collectors
            .iter()
            .filter(|collector| matches!(collector.health, CollectorHealth::Starting))
            .map(|collector| collector.name.clone())
            .collect()
    }

    /// `agent status` read once no collector is still awaiting its first
    /// sample.
    ///
    /// The agent starts every collector *before* it serves IPC, so smoke's
    /// first read lands inside the resources sampler's first tick - roughly
    /// 2s on Windows. That startup state is honest health (item 4-9), but it
    /// is not steady-state health, and printing it as if it were is what made
    /// this run look broken. Wait for it to settle instead, and report any
    /// collector that never settles rather than passing its startup value off
    /// as the real one.
    async fn smoke_settled_status(connection: &Connection) -> Result<agent::AgentStatus> {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let status = Self::smoke_status(connection).await?;
            if Self::smoke_pending(&status).is_empty() || Instant::now() >= deadline {
                return Ok(status);
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }

    async fn smoke_probe(endpoint: &Endpoint) -> Result<()> {
        let transport = PlatformTransport::new(TransportOptions {
            server_trust: ServerTrust::PrivilegedOrCurrentUser,
            unix_socket_group: None,
        });
        let config = ConnectionConfig {
            client_name: "xtask-smoke".to_string(),
            ..ConnectionConfig::default()
        };

        let deadline = Instant::now() + Duration::from_secs(30);
        let connection = loop {
            match transport.connect(endpoint).await {
                Ok(stream) => match Connection::establish(stream, &config).await {
                    Ok(connection) => break connection,
                    Err(err) => {
                        if Instant::now() >= deadline {
                            bail!("smoke: handshake with uplink-agent failed: {err}");
                        }
                        tokio::time::sleep(Duration::from_millis(200)).await;
                    }
                },
                Err(_) if Instant::now() < deadline => {
                    tokio::time::sleep(Duration::from_millis(200)).await;
                }
                Err(err) => {
                    bail!("smoke: could not connect to uplink-agent within 30s: {err}")
                }
            }
        };

        let status = Self::smoke_settled_status(&connection).await?;

        let seen: Vec<String> = status
            .collectors
            .iter()
            .map(|collector| collector.name.to_lowercase())
            .collect();
        eprintln!(
            "smoke: agent {} reported {} collector(s): {:?}",
            status.agent_version,
            status.collectors.len(),
            seen
        );
        // Names alone don't show a degraded/unavailable collector (e.g. a
        // failed write marking resources Degraded per item 4-8) - print
        // health per pillar so that is visible in CI rather than silently
        // "fine". Not asserted on: some health states are expected in an
        // unelevated CI runner (e.g. network's ETW session needs Administrator).
        for collector in &status.collectors {
            eprintln!(
                "smoke: collector '{}' health: {:?}",
                collector.name, collector.health
            );
        }
        let pending = Self::smoke_pending(&status);
        if !pending.is_empty() {
            eprintln!(
                "smoke: collector(s) still awaiting a first sample after 20s: {} - \
                 reported as pending, not as steady-state health",
                pending.join(", ")
            );
        }

        let expected_pillars = ["resources", "installs", "network", "reachability", "alerts"];
        let missing: Vec<&str> = expected_pillars
            .into_iter()
            .filter(|pillar| !seen.iter().any(|name| name.contains(pillar)))
            .collect();
        if !missing.is_empty() {
            bail!(
                "smoke: agent runtime is not fully wired yet (item 2-8) - no collector registered for pillar(s): {}",
                missing.join(", ")
            );
        }

        Self::smoke_installs_second_cycle(&connection).await
    }

    /// Item 2-8's deferred manual check: after the startup reconcile
    /// (`InstallsSettings::reconcile_on_start`, on by default), a second
    /// reconcile cycle against an unchanged inventory should report zero new
    /// `Installed` events (see `runtime/persistence/installs.rs`'s
    /// `an_unchanged_inventory_reports_no_events_on_later_cycles` unit test,
    /// which covers the same logic without a live agent).
    ///
    /// Actually waiting for that second cycle here would need the reconcile
    /// interval shortened, but it is not configurable via settings or an env
    /// var - it is a hardcoded constant in `uplink-collectors` (out of this
    /// item's ownership): `RECONCILE_INTERVAL` = 300s in
    /// `crates/uplink-collectors/src/installs/windows/backend.rs`,
    /// `POLL_INTERVAL` = 30s in `crates/uplink-collectors/src/installs/linux/mod.rs`.
    /// Blocking every `cargo xtask smoke` run for minutes (Windows) is not
    /// worth it, so this reads the startup-cycle events over the same IPC a
    /// live wait would use and reports the finding instead.
    async fn smoke_installs_second_cycle(connection: &Connection) -> Result<()> {
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as i64;
        let response = connection
            .request(&installs::Command::Read(installs::ReadCommand::Events {
                query: EventQuery::new(TimeRange::new(0, now_ms), MAX_EVENTS_LIMIT),
                source: None,
            }))
            .await
            .context("smoke: querying installs events for the startup reconcile")?;
        let installs::Response::Events(events) = response else {
            bail!("smoke: unexpected response to installs events query: {response:?}");
        };
        eprintln!(
            "smoke: installs pillar reported {} event(s) from the startup reconcile; \
             skipping the second-cycle no-new-events assertion because the reconcile interval \
             has no settings/env override to shorten it for smoke (see uplink-collectors' \
             RECONCILE_INTERVAL/POLL_INTERVAL constants) - report only, per item 2-8's follow-up",
            events.len()
        );
        Ok(())
    }

    /// Runs a bash script with passthrough args (shared plumbing for every
    /// command below that wraps an existing Docker-driven Linux test entry
    /// point under `docker/**`/`scripts/**`, each already reached the same
    /// way from Windows via Git Bash, or natively on Linux/macOS).
    fn run_bash_script(&self, script: &Path, args: &[String]) -> Result<()> {
        if !script.is_file() {
            bail!("script not found: '{}'", script.display());
        }
        let script_str = script.to_string_lossy().to_string();
        let mut owned_args = vec![script_str];
        owned_args.extend(args.iter().cloned());
        let arg_refs: Vec<&str> = owned_args.iter().map(String::as_str).collect();
        self.run(&self.bash_program(), &arg_refs, &self.repo_root)
    }

    /// Resolves a real bash, not Windows' `System32\bash.exe` WSL relay
    /// stub: bare `"bash"` on PATH can resolve to that stub even when Git
    /// Bash is also installed, and the stub fails outright with no default
    /// WSL distro registered. Falls back to bare `"bash"` (plain PATH
    /// lookup, unambiguous on Linux/macOS) if Git Bash isn't found at either
    /// of its two common install layouts.
    fn bash_program(&self) -> String {
        if cfg!(target_os = "windows") {
            for candidate in [
                r"C:\Program Files\Git\bin\bash.exe",
                r"C:\Program Files\Git\usr\bin\bash.exe",
                r"C:\Program Files (x86)\Git\bin\bash.exe",
            ] {
                if Path::new(candidate).is_file() {
                    return candidate.to_string();
                }
            }
        }
        "bash".to_string()
    }

    /// Item 2-5's Linux network collector tests, in the
    /// `arcane-uplink-net-linux` container built by `docker/ebpf-build/`.
    /// `args` forwards to `docker/ebpf-build/run.sh` (default mode:
    /// `fixtures`; also `live-ebpf`, `live-degraded`, `embed-check`, ...).
    /// Docker Desktop's Linux VM shares the host kernel: modes needing BTF
    /// or capabilities the VM's kernel lacks fail with that reason via the
    /// collector's own health reporting rather than this wrapper silently
    /// passing.
    fn test_network_linux(&self, args: &[String]) -> Result<()> {
        self.run_bash_script(&self.repo_root.join("docker/ebpf-build/run.sh"), args)
    }

    /// Item 2-3's Linux install-tracker backends, live-tested against real
    /// package managers in one container per distro. `args` forwards to
    /// `scripts/test-installs-linux.sh` (default: the full distro matrix;
    /// pass e.g. `debian` to run one).
    fn test_installs_linux(&self, args: &[String]) -> Result<()> {
        self.run_bash_script(&self.repo_root.join("scripts/test-installs-linux.sh"), args)
    }

    /// Item 2-6's drop-localisation engine, exercised against real network
    /// namespaces (`tc netem`, `iptables`) in the privileged
    /// `docker/reachability-lab/` container. `args` forwards to
    /// `scripts/test-reachability-netns.sh` (default: every scenario).
    /// Needs `--privileged --cap-add NET_ADMIN`, which Docker Desktop grants;
    /// a host without netns/NET_ADMIN support would need this skipped.
    fn test_reachability_netns(&self, args: &[String]) -> Result<()> {
        self.run_bash_script(
            &self.repo_root.join("scripts/test-reachability-netns.sh"),
            args,
        )
    }

    /// Builds `crates/uplink-ebpf` (nightly + `bpf-linker`, excluded from the
    /// root workspace) in the same `arcane-uplink-net-linux` container as
    /// `test-network-linux`, via `docker/ebpf-build/run.sh build-ebpf`. The
    /// object lands in the `arcane-uplink-net-linux-target` volume at
    /// `/target/ebpf/bpfel-unknown-none/release/uplink-ebpf`, where the 2-5
    /// loader (`UPLINK_EBPF_OBJECT`) expects it.
    fn build_ebpf(&self) -> Result<()> {
        self.run_bash_script(
            &self.repo_root.join("docker/ebpf-build/run.sh"),
            &["build-ebpf".to_string()],
        )
    }

    /// The `[toolchain] channel` pinned in `rust-toolchain.toml`, e.g. `1.97.1`.
    fn toolchain_channel(&self) -> Result<String> {
        let toolchain = std::fs::read_to_string(self.repo_root.join("rust-toolchain.toml"))
            .context("reading rust-toolchain.toml")?;
        toolchain
            .lines()
            .find_map(|line| {
                let value = line
                    .trim()
                    .strip_prefix("channel")?
                    .trim()
                    .strip_prefix('=')?;
                Some(value.trim().trim_matches('"').to_string())
            })
            .context("rust-toolchain.toml has no channel")
    }

    /// Runs `cargo <args>` inside `image` with the repo bind-mounted. Target
    /// dir, registry and rustup live in named volumes so the host tree is
    /// untouched; shared across every image built from the same pinned
    /// Debian base so those volumes stay compatible between them.
    fn docker_cargo_in(&self, image: &str, args: &[String]) -> Result<()> {
        if args.is_empty() {
            bail!("usage: cargo xtask docker-cargo <cargo args...>");
        }
        let mount = format!("type=bind,source={},target=/work", self.repo_root.display());
        let mut docker_args: Vec<&str> = vec![
            "run",
            "--rm",
            "--mount",
            &mount,
            "-w",
            "/work",
            "-v",
            "arcane-uplink-linux-target:/target",
            "-v",
            "arcane-uplink-cargo-registry:/usr/local/cargo/registry",
            "-v",
            "arcane-uplink-rustup:/usr/local/rustup",
            "-e",
            "CARGO_TARGET_DIR=/target",
            image,
            "cargo",
        ];
        docker_args.extend(args.iter().map(String::as_str));
        self.run("docker", &docker_args, &self.repo_root)
    }

    /// Runs `cargo <args>` inside a Linux `rust:<pinned channel>` container
    /// with the repo bind-mounted, for Linux-only code paths (Unix socket,
    /// SO_PEERCRED, polkit/zbus) when developing on Windows. Target dir,
    /// registry and rustup live in named volumes so the host tree is untouched.
    fn docker_cargo(&self, args: &[String]) -> Result<()> {
        let channel = self.toolchain_channel()?;
        let image = format!("rust:{channel}");
        self.docker_cargo_in(&image, args)
    }

    /// Same as `docker_cargo`, but in the `arcane-uplink-ui-linux` image
    /// (`docker/ui-build/Dockerfile`), which layers the Tauri 2 Linux system
    /// packages (webkit2gtk, gtk3, dbus, appindicator, rsvg) that
    /// `uplink-ui` needs - `geolocation/geoclue*.rs` and
    /// `widgets/desktop_linux.rs` - on top of the plain `docker-cargo` image.
    /// Rebuilds the image first (cheap: cached unless the Dockerfile
    /// changed).
    fn docker_cargo_ui(&self, args: &[String]) -> Result<()> {
        let channel = self.toolchain_channel()?;
        let build_arg = format!("RUST_VERSION={channel}");
        let image = "arcane-uplink-ui-linux:latest";
        self.run(
            "docker",
            &[
                "build",
                "-q",
                "--build-arg",
                &build_arg,
                "-t",
                image,
                "docker/ui-build",
            ],
            &self.repo_root,
        )?;
        self.docker_cargo_in(image, args)
    }

    /// `cargo deny check licenses` - Rust dependency license allowlist,
    /// configured in root `deny.toml`.
    fn license(&self) -> Result<()> {
        self.cargo(&["deny", "check", "licenses"])
    }

    /// Computes SHA-256 checksums for every file under `dir` (recursively;
    /// defaults to `target/release`), writing `<file>.sha256` next to each
    /// one. Used by the release workflow before signing/attestation - Tauri
    /// bundle output nests artifacts under per-format subdirectories (msi,
    /// nsis, deb, appimage, ...), so this must recurse rather than only
    /// scanning the top level.
    fn checksums(&self, dir: Option<&str>) -> Result<()> {
        let dir = match dir {
            Some(d) => PathBuf::from(d),
            None => self.repo_root.join("target").join("release"),
        };
        if !dir.is_dir() {
            bail!("checksums: '{}' is not a directory", dir.display());
        }
        self.checksum_dir_recursive(&dir)
    }

    fn checksum_dir_recursive(&self, dir: &Path) -> Result<()> {
        for entry in std::fs::read_dir(dir)
            .with_context(|| format!("reading directory '{}'", dir.display()))?
        {
            let entry = entry?;
            let path = entry.path();
            if path.is_dir() {
                self.checksum_dir_recursive(&path)?;
            } else if path.is_file() && path.extension().is_none_or(|ext| ext != "sha256") {
                self.write_sha256(&path)?;
            }
        }
        Ok(())
    }

    #[cfg(target_os = "windows")]
    fn write_sha256(&self, file: &Path) -> Result<()> {
        let output = Command::new("certutil")
            .args(["-hashfile", &file.to_string_lossy(), "SHA256"])
            .output()
            .context("failed to spawn `certutil`")?;
        if !output.status.success() {
            bail!("certutil failed for '{}'", file.display());
        }
        let stdout = String::from_utf8_lossy(&output.stdout);
        // certutil prints a banner line, the hash line, then a footer line.
        let hash_line = stdout
            .lines()
            .nth(1)
            .with_context(|| format!("unexpected certutil output for '{}'", file.display()))?
            .trim()
            .replace(' ', "");
        let sha256_path = file.with_extension(format!(
            "{}.sha256",
            file.extension()
                .and_then(|e| e.to_str())
                .unwrap_or_default()
        ));
        std::fs::write(
            &sha256_path,
            format!(
                "{hash_line}  {}\n",
                file.file_name().unwrap().to_string_lossy()
            ),
        )?;
        eprintln!("wrote {}", sha256_path.display());
        Ok(())
    }

    #[cfg(not(target_os = "windows"))]
    fn write_sha256(&self, file: &Path) -> Result<()> {
        let output = Command::new("sha256sum")
            .arg(file.file_name().unwrap())
            .current_dir(file.parent().context("file must have a parent directory")?)
            .output()
            .context("failed to spawn `sha256sum`")?;
        if !output.status.success() {
            bail!("sha256sum failed for '{}'", file.display());
        }
        let sha256_path = file.with_extension(format!(
            "{}.sha256",
            file.extension()
                .and_then(|e| e.to_str())
                .unwrap_or_default()
        ));
        std::fs::write(&sha256_path, &output.stdout)?;
        eprintln!("wrote {}", sha256_path.display());
        Ok(())
    }
}

/// Quotes a single argument the way the Windows C runtime parses a command
/// line (the same algorithm behind `CommandLineToArgvW`, and the one
/// `std::process::Command` itself applies to each argument it is given).
///
/// This is needed because that automatic quoting only happens for arguments
/// handed to `Command` directly. `agent_privileged`'s elevated invocation
/// instead has to build a single `-ArgumentList` *string* for PowerShell's
/// `Start-Process -Verb RunAs` - and unlike `Command`, `Start-Process`'s
/// array form of `-ArgumentList` does no quoting at all: it just joins the
/// array with plain spaces, silently mis-splitting any argument (e.g. a repo
/// path) that contains whitespace or a `"`. Quoting each argument ourselves
/// before joining is the only way such a path survives the round trip.
fn quote_windows_argument(arg: &str) -> String {
    let needs_quotes = arg.is_empty() || arg.contains([' ', '\t', '"']);
    if !needs_quotes {
        return arg.to_string();
    }

    let mut quoted = String::with_capacity(arg.len() + 2);
    quoted.push('"');
    let mut chars = arg.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\\' {
            let mut backslash_count = 1;
            while chars.peek() == Some(&'\\') {
                backslash_count += 1;
                chars.next();
            }
            // A run of backslashes only needs doubling when it immediately
            // precedes a literal `"` (or the closing quote this function
            // adds at the end) - otherwise it is passed through unchanged.
            let multiplier = if matches!(chars.peek(), Some('"') | None) {
                2
            } else {
                1
            };
            for _ in 0..backslash_count * multiplier {
                quoted.push('\\');
            }
        } else if c == '"' {
            quoted.push('\\');
            quoted.push('"');
        } else {
            quoted.push(c);
        }
    }
    quoted.push('"');
    quoted
}

/// Builds the single `-ArgumentList` string `Start-Process` expects from
/// already-separate argv-style arguments, quoting each one with
/// [`quote_windows_argument`] first.
fn build_elevated_argument_string(args: &[&str]) -> String {
    args.iter()
        .map(|arg| quote_windows_argument(arg))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Escapes text for embedding inside a PowerShell single-quoted string
/// literal - the only rule is doubling an embedded `'`. Single-quoted
/// strings do no interpolation or backslash processing, which is exactly
/// what's wanted for a repo path that might otherwise contain `$` or a
/// backtick.
fn powershell_single_quoted(text: &str) -> String {
    format!("'{}'", text.replace('\'', "''"))
}

fn print_usage() {
    eprintln!(
        "cargo xtask <command>\n\n\
         Commands:\n  \
         build [--release]    cargo build --workspace + pnpm --dir ui build + cargo build -p uplink-ui --features tauri/custom-protocol (embeds the frontend, so the exe never loads the dev server URL); --release also builds uplink-agent with its https-checks feature on\n  \
         test [--all-features]   cargo test --workspace + pnpm --dir ui test; --all-features additionally runs `cargo test --workspace --all-features` (needs a C toolchain - see CONTRIBUTING.md)\n  \
         lint         fmt --check, clippy -D warnings, cargo deny check (advisories/bans/licenses/sources), eslint, prettier --check, JS license check\n  \
         typecheck    pnpm --dir ui typecheck (tsc --noEmit)\n  \
         dev          pnpm --dir ui tauri dev\n  \
         license      cargo deny check licenses only\n  \
         checksums [dir]   SHA-256 checksum files for release artifacts (default target/release)\n  \
         agent [args...]   build uplink-agent (debug) and run it from target/dev-agent/ (not target/debug/, which a running agent would lock) - defaults to `console`, passes any extra args (e.g. --data-dir) through; with --privileged (item 18-1's console flag), Windows-only: runs inline if this shell is already elevated, otherwise raises a UAC prompt and runs the agent elevated in its own console, printing the log directory before blocking\n  \
         agent-install     Windows dev (elevated): build + install + start the agent service\n  \
         agent-uninstall   Windows dev (elevated): stop + remove the agent service\n  \
         docker-cargo <args>  run `cargo <args>` in a Linux rust container (e.g. test -p uplink-agent)\n  \
         docker-cargo-ui <args>  same, in a Linux container with Tauri's webkit2gtk/gtk3/dbus dev packages (uplink-ui, e.g. clippy -p uplink-ui --all-targets -- -D warnings)\n  \
         gen-ts [--check]     generate ui/src/app/ipc/pillars/generated/ TS bindings from uplink-proto\n  \
         stage-sidecar [--release] [--target <triple>]   build uplink-agent and copy it into ui/src-tauri/binaries/ as the Tauri externalBin sidecar\n  \
         smoke                build + start the agent against a scratch data dir, assert every pillar over real IPC, then stop it\n  \
         checkpoint-db <path>  PRAGMA wal_checkpoint(TRUNCATE) on a store.db and print size + row counts as JSON (scripts/perf DB-growth measurement)\n  \
         test-network-linux [mode]         item 2-5 Linux network collector tests in Docker (default: fixtures)\n  \
         test-installs-linux [distro...]   item 2-3 Linux install-tracker live tests in Docker\n  \
         test-reachability-netns [scenario...]  item 2-6 netns drop-localisation lab in Docker\n  \
         build-ebpf            build crates/uplink-ebpf in Docker (nightly + bpf-linker)\n  \
         version <current|next|write <X.Y.Z>|check|lint <range>>   compute/stamp the semver from Conventional Commits (item 11-1)\n  \
         sign-artifacts <dir>   sign every installer (*-setup.exe/*.deb/*.rpm/*.AppImage) in <dir> via `pnpm --dir ui exec tauri signer sign`; needs TAURI_SIGNING_PRIVATE_KEY(_PASSWORD) set (item 11-6)\n  \
         updater-manifest --version <X.Y.Z> --dir <dir> --base-url <url> --out <file> [--notes <text>]   write latest.json from <dir>'s signed installers (item 11-6)"
    );
}

fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let command = args.next();
    let xtask = Xtask::new()?;

    match command.as_deref() {
        Some("build") => xtask.build(args.next().as_deref() == Some("--release")),
        Some("test") => xtask.test(args.next().as_deref() == Some("--all-features")),
        Some("lint") => xtask.lint(),
        Some("typecheck") => xtask.typecheck(),
        Some("dev") => xtask.dev(),
        Some("license") => xtask.license(),
        Some("checksums") => xtask.checksums(args.next().as_deref()),
        Some("agent") => {
            let rest: Vec<String> = args.collect();
            let code = xtask.agent(&rest)?;
            std::process::exit(code);
        }
        Some("agent-install") => xtask.agent_install(),
        Some("agent-uninstall") => xtask.agent_uninstall(),
        Some("docker-cargo") => xtask.docker_cargo(&args.collect::<Vec<_>>()),
        Some("docker-cargo-ui") => xtask.docker_cargo_ui(&args.collect::<Vec<_>>()),
        Some("gen-ts") => xtask.gen_ts(args.next().as_deref() == Some("--check")),
        Some("stage-sidecar") => {
            let rest: Vec<String> = args.collect();
            let release = rest.iter().any(|arg| arg == "--release");
            let target = rest
                .iter()
                .position(|arg| arg == "--target")
                .and_then(|i| rest.get(i + 1))
                .cloned();
            xtask.stage_sidecar(release, target.as_deref())
        }
        Some("smoke") => xtask.smoke(),
        Some("checkpoint-db") => {
            let path = args
                .next()
                .context("checkpoint-db: usage: cargo xtask checkpoint-db <path-to-store.db>")?;
            xtask.checkpoint_db(&path)
        }
        Some("test-network-linux") => xtask.test_network_linux(&args.collect::<Vec<_>>()),
        Some("test-installs-linux") => xtask.test_installs_linux(&args.collect::<Vec<_>>()),
        Some("test-reachability-netns") => xtask.test_reachability_netns(&args.collect::<Vec<_>>()),
        Some("build-ebpf") => xtask.build_ebpf(),
        Some("version") => {
            let rest: Vec<String> = args.collect();
            let code = version::run(&xtask.repo_root, &rest)?;
            std::process::exit(code);
        }
        Some("sign-artifacts") => {
            let rest: Vec<String> = args.collect();
            let code = sign_artifacts::run(&xtask.repo_root, &rest)?;
            std::process::exit(code);
        }
        Some("updater-manifest") => {
            let rest: Vec<String> = args.collect();
            let code = updater_manifest::run(&xtask.repo_root, &rest)?;
            std::process::exit(code);
        }
        _ => {
            print_usage();
            bail!("missing or unknown xtask command");
        }
    }
}

#[cfg(test)]
mod elevated_agent_quoting_tests {
    use super::*;

    #[test]
    fn quote_windows_argument_leaves_simple_text_unquoted() {
        assert_eq!(quote_windows_argument("console"), "console");
        assert_eq!(quote_windows_argument("--privileged"), "--privileged");
    }

    #[test]
    fn quote_windows_argument_wraps_a_path_with_spaces() {
        assert_eq!(
            quote_windows_argument(r"C:\Users\dev name\repo"),
            r#""C:\Users\dev name\repo""#
        );
    }

    #[test]
    fn quote_windows_argument_escapes_an_embedded_quote() {
        // A literal `"` inside the argument (e.g. a maliciously or oddly
        // named directory) must not be able to terminate the quoted
        // argument early.
        assert_eq!(
            quote_windows_argument(r#"C:\Users\dev "quoted" name\repo"#),
            r#""C:\Users\dev \"quoted\" name\repo""#
        );
    }

    #[test]
    fn quote_windows_argument_doubles_backslashes_before_a_trailing_quote() {
        // A path ending in a backslash immediately before the closing quote
        // this function adds needs that backslash doubled, or the parser on
        // the other end reads it as escaping the closing quote itself.
        assert_eq!(
            quote_windows_argument(r"C:\Users\dev name\"),
            r#""C:\Users\dev name\\""#
        );
    }

    #[test]
    fn quote_windows_argument_does_not_double_backslashes_with_no_following_quote() {
        assert_eq!(
            quote_windows_argument(r"C:\Users\dev name\repo"),
            r#""C:\Users\dev name\repo""#
        );
    }

    #[test]
    fn quote_windows_argument_quotes_an_empty_argument() {
        assert_eq!(quote_windows_argument(""), r#""""#);
    }

    #[test]
    fn build_elevated_argument_string_joins_and_quotes_every_argument() {
        assert_eq!(
            build_elevated_argument_string(&[
                "console",
                "--privileged",
                "--data-dir",
                r"C:\Users\dev name\data",
            ]),
            r#"console --privileged --data-dir "C:\Users\dev name\data""#
        );
    }

    #[test]
    fn powershell_single_quoted_wraps_plain_text() {
        assert_eq!(
            powershell_single_quoted(r"C:\Users\dev\repo"),
            r"'C:\Users\dev\repo'"
        );
    }

    #[test]
    fn powershell_single_quoted_doubles_an_embedded_single_quote() {
        assert_eq!(
            powershell_single_quoted("C:\\Users\\dev's repo"),
            "'C:\\Users\\dev''s repo'"
        );
    }

    #[test]
    fn powershell_single_quoted_is_inert_to_powershell_special_characters() {
        // `$` and a backtick would otherwise trigger interpolation/escaping
        // inside a double-quoted PowerShell string - single-quoting must
        // pass them through untouched.
        assert_eq!(
            powershell_single_quoted(r"C:\Users\dev`$name\repo"),
            r"'C:\Users\dev`$name\repo'"
        );
    }

    #[test]
    fn round_trip_survives_a_repo_path_with_spaces_and_a_quote() {
        // The exact failure mode 18-2's brief calls out: a repo path
        // containing both a space and an embedded double quote, going
        // through argv quoting and then PowerShell single-quote embedding.
        let path = r#"D:\dev work\"weird" repo\uplink-agent.exe"#;
        let quoted_arg = quote_windows_argument(path);
        assert_eq!(
            quoted_arg,
            r#""D:\dev work\\\"weird\" repo\uplink-agent.exe""#
        );
        let embedded = powershell_single_quoted(&quoted_arg);
        assert_eq!(
            embedded,
            r#"'"D:\dev work\\\"weird\" repo\uplink-agent.exe"'"#
        );
        // No stray single quote was introduced, and the PowerShell literal's
        // outer delimiters are exactly one pair.
        assert_eq!(embedded.matches('\'').count(), 2);
    }
}
