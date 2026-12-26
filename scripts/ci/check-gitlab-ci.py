"""Offline structural check of the GitLab CI configuration (no GitLab token or lint API needed).

Checks every pipeline config reachable from `.gitlab-ci.yml` (the root plus any `trigger:include:local`
child pipeline and every committed config a `trigger:include:artifact` generator may select, `DYNAMIC_CHILD_CONFIGS`):
included files exist and parse, every `extends` / `needs` / `dependencies` / `!reference`
target exists, every job's stage is declared, every `tags` entry is a known runner tag, every script file
named in a job exists, `UI_BUILD_TAG` matches `docker/ui-build/` + `rust-toolchain.toml`, and every
`scripts/ci/*.sh|*.ps1` parses (`bash -n` / Windows PowerShell's parser).

Lean MR pipeline: every root-pipeline job is automatic and required (no `when: manual`, no `allow_failure`,
including in rules), every MR job except the release trigger runs in MR pipelines, and the production
validation and build jobs (`REQUIRED_MR_JOBS`) all exist. Main may only run `release:plan` and `release`.

Release plan: `release` triggers exactly one dynamic child config, the artifact `release:plan` writes with
`release-version.sh --plan`, needs it, shares its rules, keeps `resource_group: release` with a waiting strategy and
passes no variables (a pipeline variable would outrank release:version's dotenv). `release:plan` publishes no dotenv
report, uses no cache and a fresh clone. The plan selects only `.gitlab/ci/release-pipeline.yml`, which must still
re-decide in `release:version` (no `--plan`), or `.gitlab/ci/release-skip.yml`, a single no-clone `release:skipped`
job.

Signing key isolation: `release:sign` must be the only job that references `UPDATER_SIGNING_KEY*` (or the legacy `TAURI_SIGNING_PRIVATE_KEY*`) or
declares the `release-signing` environment; it must use `environment: {name: release-signing, action: prepare}`,
the `general` runner, a digest-pinned image and no cache/before_script/after_script/services/hooks, live in a child
pipeline, and run only the `build:xtask` binary (`XTASK_BIN`, sha256-checked inline and by release-sign.sh). Artifacts
can replace any file of the job's checkout, so its script must follow `SIGNING_STEPS` in order (keys unexported, a
second checkout of $CI_COMMIT_SHA from GitLab, links refused, hash checked) and may name a `scripts/` file only in
that second checkout. The same holds for the rpm GPG
key: only `release:sign` references `RPM_GPG_*` variables or runs release-sign-rpm.sh, and it GPG-signs the rpm
before release-sign.sh makes the minisign signatures (rpmsign rewrites the rpm). `build:xtask` must build
`--locked` in a digest-pinned upstream `rust:<channel>` image with a fresh clone, a CARGO_HOME inside it, no
cache and a sha256 dotenv. Every child-pipeline job runs without cache. Only the allow-listed `scripts/ci` files
may name the keys.

GitHub release: `release:github` exists once, in `.gitlab/ci/release-pipeline.yml`, is automatic and required (no
`when: manual`, no `allow_failure`), needs `release:create` and `release:manifest` (whose artifacts keep
`dist/github/latest.json`) and runs `scripts/ci/release-github.sh`. It is the only job with the environment
`{name: release-github, action: prepare}` (the token's scope). It is the only job, and that script the only
`scripts/ci` file, that references `WT_GITHUB_MIRROR_TOKEN`, except that release:sign must unset it and may test
whether it is visible.

Supply chain: no pipeline builds or pushes an image. The CI image is pushed by hand
(`scripts/publish-ui-build-image`), `UI_BUILD_IMAGE` is `$CI_REGISTRY_IMAGE/ui-build:$UI_BUILD_TAG@$UI_BUILD_DIGEST`
and every other image and service is digest-pinned. `docker/ui-build/Dockerfile` pins its `rust` base by digest, its
nightly toolchain to `crates/uplink-ebpf/rust-toolchain.toml` and its downloads by hardcoded checksums.

Build gating: build:linux and build:windows run in MR pipelines only when `rules:changes:paths` (compared with
`refs/heads/main`) matches a build-relevant path (`BUILD_PATH_PREFIXES`); lint, test, version and commits never use `changes`.

Secret scan: `scan:secrets` runs gitleaks (digest-pinned `GITLEAKS_IMAGE`) on every merge request push through
`scripts/ci/scan-secrets.sh`, a blocking job like the others.

Schedule: the nightly advisory pipeline runs only `advisories:schedule` (SCHEDULE_JOB), whose script is exactly
`cargo deny check advisories` in the CI image; the workflow accepts the `schedule` source and no other job's rules
match a schedule pipeline. lint:windows runs `cargo xtask lint --clippy-only`; lint:linux runs the full lint.

Timeouts and retry: every non-trigger job sets `timeout`; each pipeline has a `default: retry` limited to infrastructure
failure reasons (never script_failure or an omitted `when`); release:sign sets `retry: 0`; the MR workflow
rule sets `auto_cancel: {on_job_failure: all}`.

Release range: every job that runs a script reading `<latest v* tag>..HEAD` (`FULL_HISTORY_SCRIPTS`: version next,
the git-cliff release notes) sets `GIT_DEPTH: "0"`.

Target cache: only lint:linux and test:linux cache `target/` (key prefix per job, `Cargo.lock` + `rust-toolchain.toml`,
`policy: pull-push`, MR pipelines only) and both set `CARGO_INCREMENTAL: "0"`; no other job may cache `target/`.

Usage: python scripts/ci/check-gitlab-ci.py [--repo <dir>] [--skip-parse]
Exit 0 when clean, 1 listing every problem otherwise.
"""

# region Imports

# Python native packages
import argparse
import copy
import os
import re
import shutil
import subprocess
import sys
import tempfile
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any

# Non-native packages
import yaml

# endregion

# region Globals

RUNNER_TAGS: set[str] = {"windows", "general"}
# Jobs every merge request pipeline must run (automatic, required).
REQUIRED_MR_JOBS: set[str] = {
	"commits:conventional",
	"lint:linux",
	"lint:windows",
	"test:linux",
	"test:windows",
	"version:check",
	"scan:secrets",
	"build:linux",
	"build:windows",
}
# Build jobs run in an MR pipeline only when the MR changes one of these (compared with main); each entry must be
# covered by a path of the build rule (a path starting with it), so dropping one would let a build break reach main.
BUILD_JOBS: set[str] = {"build:linux", "build:windows"}
BUILD_PATH_PREFIXES: tuple[str, ...] = ("crates/", "xtask/", "packaging/", "scripts/ci/", "docker/", "assets/", ".gitlab/", ".gitlab-ci.yml", ".cargo/", "Cargo.", "rust-toolchain.toml", "LICENSE", "THIRD_PARTY_NOTICES")
BUILD_COMPARE_TO = "refs/heads/main"
# Validation jobs that must run on every MR push, whatever it changes.
UNFILTERED_MR_JOBS: set[str] = {"commits:conventional", "lint:linux", "lint:windows", "test:linux", "test:windows", "version:check", "scan:secrets"}
# The only job a scheduled pipeline runs, and the only command it may run.
SCHEDULE_JOB = "advisories:schedule"
SCHEDULE_COMMAND = "cargo deny check advisories"
SCHEDULE_SOURCE = '$CI_PIPELINE_SOURCE == "schedule"'
LINT_WINDOWS_COMMAND = "cargo xtask lint --clippy-only"
# Jobs that may run on default-branch pipelines (everything else is MR-only validation or release-child only).
MAIN_JOBS: set[str] = {"release:plan", "release"}
# Root job that writes a child pipeline config (trigger:include:artifact) -> every committed config it may include.
DYNAMIC_CHILD_CONFIGS: dict[str, tuple[str, ...]] = {
	"release:plan": (".gitlab/ci/release-pipeline.yml", ".gitlab/ci/release-skip.yml"),
}
# The only jobs that cache target/ (the general runner keeps no build volume), and what the cache key must track.
TARGET_CACHE_JOBS: set[str] = {"lint:linux", "test:linux"}
TARGET_CACHE_KEY_FILES: tuple[str, ...] = ("Cargo.lock", "rust-toolchain.toml")
PLAN_JOB = "release:plan"
RELEASE_TRIGGER = "release"
RELEASE_RESOURCE_GROUP = "release"
RELEASE_CHILD = ".gitlab/ci/release-pipeline.yml"
SKIP_CHILD = ".gitlab/ci/release-skip.yml"
SKIP_JOB = "release:skipped"
# The child job that re-decides the version under the release lock (the plan ran before the lock).
DECIDE_JOB = "release:version"
VERSION_SCRIPT = "scripts/ci/release-version.sh"
PLAN_COMMAND = re.compile(r"release-version\.sh\s+\S+\s+--plan\s+(\S+)\s*$")
# Trigger strategies that keep the trigger (and its resource group) running until the child finishes.
WAITING_STRATEGIES: set[str] = {"depend", "mirror"}
RESERVED_KEYS: set[str] = {"default", "include", "stages", "variables", "workflow", "image", "services", "cache", "before_script", "after_script", "spec"}
DEFAULT_STAGES: list[str] = [".pre", "build", "test", "deploy", ".post"]
RULE_WHEN: set[str] = {"on_success", "on_failure", "always", "never", "manual", "delayed"}
# Retry reasons that mean the runner or GitLab failed, not the job's own script.
RETRY_INFRASTRUCTURE: set[str] = {"runner_system_failure", "runner_interrupted", "scheduler_failure", "api_failure", "unmet_prerequisites"}
RETRY_FORBIDDEN: set[str] = {"script_failure", "always", "unknown_failure"}
# Release jobs that must not be retried (signing is not repeated).
NO_RETRY_JOBS: set[str] = {"release:sign"}
SIGNING_JOB = "release:sign"
SIGNER_BUILD_JOB = "build:xtask"
SIGNER_BUILD_COMMAND = "cargo build --release --locked -p xtask"
SIGNING_ENVIRONMENT = "release-signing"
# What release:sign's script must do itself, in this order: nothing it could call instead is trustworthy before the
# second checkout exists.
SIGNING_ENTER_CHECKOUT = 'cd "$checkout"'
SIGNING_CHECKOUT_READY = '[[ "$(git -C "$checkout" rev-parse HEAD)" == "$CI_COMMIT_SHA" ]] || die'
SIGNING_STEPS: tuple[tuple[str, str], ...] = (
	(
		"export -n UPDATER_SIGNING_KEY UPDATER_SIGNING_KEY_PASSWORD TAURI_SIGNING_PRIVATE_KEY TAURI_SIGNING_PRIVATE_KEY_PASSWORD RPM_GPG_PRIVATE_KEY RPM_GPG_PASSPHRASE",
		"keep the keys out of the environment of every command before signing",
	),
	('git -C "$checkout" fetch --quiet --depth 1 --no-tags "$CI_REPOSITORY_URL" "$CI_COMMIT_SHA"', "fetch the second checkout from GitLab, not from the artifact tree"),
	(SIGNING_CHECKOUT_READY, "stop unless the second checkout is at $CI_COMMIT_SHA"),
	('[[ ! -L "$path" ]] || die', "refuse artifacts reached through a symbolic link"),
	('[[ "$(stat -c %h -- "$path")" == "1" ]] || die', "refuse hard-linked artifacts"),
	('"$XTASK_SHA256" "$checkout/$XTASK_BIN" | sha256sum --check --strict --quiet || die', "check the copied xtask binary against XTASK_SHA256"),
	(SIGNING_ENTER_CHECKOUT, "sign inside the second checkout"),
)
# A scripts/ file named in a job script, with whatever path precedes it.
SCRIPT_REFERENCE = re.compile(r"(?P<prefix>[^\s\"';|&()]*)\bscripts/[\w./-]+\.(?:sh|ps1|py)")
CHANGE_DIRECTORY = re.compile(r"\b(?:cd|pushd|popd)\b")
# The job that mirrors each release to GitHub: required, in the release child, after the GitLab release and the GitHub
# manifest, and the only job (and script) that references the GitHub token.
GITHUB_JOB = "release:github"
GITHUB_SCRIPT = "scripts/ci/release-github.sh"
GITHUB_ENVIRONMENT = "release-github"
GITHUB_TOKEN_PATTERN = re.compile(r"\bWT_GITHUB_MIRROR_TOKEN\b")
# release:sign must drop the token and may only test whether it is visible.
GITHUB_TOKEN_VISIBLE_TEST = '[[ -n "${WT_GITHUB_MIRROR_TOKEN:-}" ]]'
GITHUB_TOKEN_VALUE = re.compile(r"\$\{?WT_GITHUB_MIRROR_TOKEN\b")
GITHUB_TOKEN_UNSET = re.compile(r"^\s*unset WT_GITHUB_MIRROR_TOKEN\s*$", re.MULTILINE)
GITHUB_NEEDS: tuple[str, ...] = ("release:create", "release:manifest")
GITHUB_MANIFEST_JOB = "release:manifest"
GITHUB_MANIFEST_ARTIFACT = "dist/github/latest.json"
# scripts/ci files allowed to name the GitHub token, and why.
GITHUB_TOKEN_SCRIPTS: dict[str, str] = {
	GITHUB_SCRIPT: "publishes the GitHub release (run only by release:github)",
	"scripts/ci/check-gitlab-ci.py": "this checker",
}
# The hand-pushed CI image: pinned through UI_BUILD_TAG and UI_BUILD_DIGEST instead of a literal reference.
CI_IMAGE_VARIABLE = "UI_BUILD_IMAGE"
CI_IMAGE_VALUE = "$CI_REGISTRY_IMAGE/ui-build:$UI_BUILD_TAG@$UI_BUILD_DIGEST"
CI_IMAGE_DIGEST_VARIABLE = "UI_BUILD_DIGEST"
CI_IMAGE_DIGEST_VALUE = re.compile(r"^sha256:[0-9a-f]{64}$")
# Image build or push commands no job may run: only a human publishes the CI image.
IMAGE_BUILD_COMMAND = re.compile(r"\b(?:docker|podman|buildah|buildctl|kaniko|skopeo)\b.*\b(?:build|buildx|push|copy|executor)\b|/kaniko/executor|\bbuildah\s+(?:bud|push)\b")
DOCKERFILE = "docker/ui-build/Dockerfile"
EBPF_TOOLCHAIN = "crates/uplink-ebpf/rust-toolchain.toml"
# Prebuilt tool downloads in the Dockerfile, each verified against a hardcoded SHA-256.
DOCKERFILE_CHECKSUM_ARGS: tuple[str, ...] = ("CARGO_DENY_SHA256", "GIT_CLIFF_SHA256", "BPF_LINKER_SHA256")
# scripts/ci entry points that read <v* tag>..HEAD (version next, git-cliff notes): a job running one needs
# GIT_DEPTH "0". Every script calling ci_require_release_history must be listed here or be called by one that is.
FULL_HISTORY_SCRIPTS: dict[str, str] = {
	"release-version.sh": "cargo xtask version next",
	"release-manifest.sh": "latest.json notes (git-cliff)",
	"release-publish.sh": "release page notes via release-notes.sh (git-cliff)",
	"release-github.sh": "pushes tag v<V> with its history to GitHub (a shallow clone cannot)",
	"version-check.sh": "the notes a merge would publish (git-cliff)",
}
FULL_HISTORY_HELPER = "ci_require_release_history"
SIGNING_KEY_PATTERN = re.compile(r"TAURI_SIGNING_PRIVATE_KEY|UPDATER_SIGNING_KEY")
# scripts/ci files allowed to name the signing key, and why.
SIGNING_KEY_SCRIPTS: dict[str, str] = {
	"scripts/ci/release-sign.sh": "signs (run only by release:sign)",
	"scripts/ci/lib.sh": "ci_assert_no_signing_key tripwire (fails if the key is visible)",
	"scripts/ci/check-gitlab-ci.py": "this checker",
}
RPM_KEY_PATTERN = re.compile(r"RPM_GPG_\w+")
RPM_SIGN_SCRIPT = re.compile(r"release-sign-rpm\.sh\b")
MINISIGN_SCRIPT = re.compile(r"release-sign\.sh\b")
# scripts/ci files allowed to name the RPM_GPG_* variables, and why.
RPM_KEY_SCRIPTS: dict[str, str] = {
	"scripts/ci/release-sign-rpm.sh": "GPG-signs the rpm (run only by release:sign)",
	"scripts/ci/lib.sh": "ci_assert_no_signing_key tripwire (fails if the key is visible)",
	"scripts/ci/check-gitlab-ci.py": "this checker",
}
IMAGE_DIGEST = re.compile(r"@sha256:[0-9a-f]{64}$")
IMAGE_VARIABLE = re.compile(r"^\$\{?(\w+)\}?$")
SCRIPT_PATH = re.compile(r"scripts[\\/][\w.\\/-]+\.(?:sh|ps1|py)")
DOCKERFILE_RUST_BASE = re.compile(r"^\s*FROM\s+(?:--\S+\s+)*rust:\S+@sha256:[0-9a-f]{64}(?:\s|$)", re.IGNORECASE | re.MULTILINE)
DOCKERFILE_NIGHTLY_ARG = re.compile(r"^ARG NIGHTLY_TOOLCHAIN=(\S+)$", re.MULTILINE)
NIGHTLY_CHANNEL = re.compile(r"^nightly-\d{4}-\d{2}-\d{2}$")
DOCKERFILE_FROM = re.compile(r"^\s*FROM\s+(?:--\S+\s+)*(\S+)", re.IGNORECASE | re.MULTILINE)

# endregion

# region Classes


@dataclass
class Reference:
	"""A `!reference [job, key, ...]` tag, resolved after all includes are merged."""

	path: list[str]


class CiLoader(yaml.SafeLoader):
	"""SafeLoader that understands GitLab's `!reference` tag."""


def _construct_reference(loader: yaml.SafeLoader, node: yaml.Node) -> Reference:
	return Reference([str(item) for item in loader.construct_sequence(node)])


CiLoader.add_constructor("!reference", _construct_reference)


@dataclass
class Pipeline:
	"""One pipeline configuration: its entry file, merged top-level keys and jobs."""

	entry: str
	files: list[str] = field(default_factory=list)
	config: dict[str, Any] = field(default_factory=dict)
	stages: list[str] = field(default_factory=list)
	resolved: dict[str, dict[str, Any]] = field(default_factory=dict)


class CiConfigChecker:
	"""Collects problems across every pipeline reachable from the root `.gitlab-ci.yml`."""

	def __init__(self, repo: Path) -> None:
		self.repo = repo
		self.errors: list[str] = []
		self.pipelines: list[Pipeline] = []

	def error(self, message: str) -> None:
		self.errors.append(message)

	def load_yaml(self, relative: str) -> dict[str, Any] | None:
		path = self.repo / relative
		if not path.is_file():
			self.error(f"{relative}: file not found")
			return None
		try:
			with path.open(encoding="utf-8") as handle:
				data = yaml.load(handle, Loader=CiLoader)
		except yaml.YAMLError as ex:
			self.error(f"{relative}: YAML parse error: {ex}")
			return None
		if data is None:
			return {}
		if not isinstance(data, dict):
			self.error(f"{relative}: top level is not a mapping")
			return None
		return data

	def local_includes(self, relative: str, data: dict[str, Any]) -> list[str]:
		include = data.get("include")
		if include is None:
			return []
		entries = include if isinstance(include, list) else [include]
		result: list[str] = []
		for entry in entries:
			if isinstance(entry, str):
				result.append(entry.lstrip("/"))
			elif isinstance(entry, dict) and "local" in entry:
				result.append(str(entry["local"]).lstrip("/"))
			else:
				self.error(f"{relative}: unsupported include entry {entry!r} (only include:local is used here)")
		return result

	def load_pipeline(self, entry: str) -> Pipeline:
		pipeline = Pipeline(entry=entry)
		pending = [entry]
		while pending:
			relative = pending.pop(0)
			if relative in pipeline.files:
				self.error(f"{entry}: {relative} included more than once")
				continue
			pipeline.files.append(relative)
			data = self.load_yaml(relative)
			if data is None:
				continue
			pending.extend(self.local_includes(relative, data))
			for key, value in data.items():
				if key == "include":
					continue
				if key in pipeline.config and key not in ("variables",):
					self.error(f"{entry}: key '{key}' defined in more than one included file ({relative})")
				if key == "variables" and isinstance(value, dict):
					pipeline.config.setdefault("variables", {}).update(value)
				else:
					pipeline.config[key] = value
		stages = pipeline.config.get("stages")
		pipeline.stages = [".pre", *stages, ".post"] if isinstance(stages, list) else DEFAULT_STAGES
		return pipeline

	def jobs(self, pipeline: Pipeline) -> dict[str, Any]:
		return {name: value for name, value in pipeline.config.items() if name not in RESERVED_KEYS}

	@staticmethod
	def deep_merge(base: Any, override: Any) -> Any:
		if isinstance(base, dict) and isinstance(override, dict):
			merged = copy.deepcopy(base)
			for key, value in override.items():
				merged[key] = CiConfigChecker.deep_merge(merged.get(key), value) if key in merged else copy.deepcopy(value)
			return merged
		return copy.deepcopy(override)

	def resolve_extends(self, pipeline: Pipeline, name: str, stack: list[str]) -> dict[str, Any]:
		jobs = self.jobs(pipeline)
		job = jobs.get(name)
		if not isinstance(job, dict):
			return {}
		if name in stack:
			self.error(f"{pipeline.entry}: extends cycle {' -> '.join([*stack, name])}")
			return {}
		parents = job.get("extends", [])
		parents = [parents] if isinstance(parents, str) else parents
		resolved: dict[str, Any] = {}
		for parent in parents:
			if parent not in jobs:
				self.error(f"{pipeline.entry}: job '{name}' extends unknown '{parent}'")
				continue
			resolved = self.deep_merge(resolved, self.resolve_extends(pipeline, parent, [*stack, name]))
		own = {key: value for key, value in job.items() if key != "extends"}
		return self.deep_merge(resolved, own)

	def resolve_references(self, pipeline: Pipeline, value: Any, where: str) -> Any:
		if isinstance(value, Reference):
			target: Any = pipeline.config
			for part in value.path:
				if not isinstance(target, dict) or part not in target:
					self.error(f"{pipeline.entry}: {where}: !reference {value.path} does not resolve")
					return None
				target = target[part]
			return self.resolve_references(pipeline, target, where)
		if isinstance(value, dict):
			return {key: self.resolve_references(pipeline, item, where) for key, item in value.items()}
		if isinstance(value, list):
			flattened: list[Any] = []
			for item in value:
				resolved = self.resolve_references(pipeline, item, where)
				if isinstance(item, Reference) and isinstance(resolved, list):
					flattened.extend(resolved)
				else:
					flattened.append(resolved)
			return flattened
		return value

	@staticmethod
	def script_lines(job: dict[str, Any]) -> list[str]:
		lines: list[str] = []
		for key in ("before_script", "script", "after_script"):
			value = job.get(key)
			items = value if isinstance(value, list) else ([value] if value is not None else [])
			for item in items:
				if isinstance(item, list):
					lines.extend(str(inner) for inner in item)
				elif item is not None:
					lines.append(str(item))
		return lines

	def check_job(self, pipeline: Pipeline, name: str, job: dict[str, Any], visible: dict[str, dict[str, Any]]) -> None:
		where = f"{pipeline.entry}: job '{name}'"
		stage = job.get("stage", "test")
		if stage not in pipeline.stages:
			self.error(f"{where}: stage '{stage}' not in stages {pipeline.stages[1:-1]}")
		trigger = job.get("trigger")
		if trigger is not None:
			if "tags" in job or "script" in job:
				self.error(f"{where}: trigger jobs cannot have tags or script")
			include = trigger.get("include") if isinstance(trigger, dict) else None
			entries = include if isinstance(include, list) else ([include] if include is not None else [])
			for entry in entries:
				if isinstance(entry, dict) and "artifact" in entry:
					self.check_artifact_trigger(where, job, entry, visible)
					continue
				child = entry.get("local") if isinstance(entry, dict) else entry
				if isinstance(child, str):
					self.add_child_pipeline(where, child)
		else:
			tags = job.get("tags")
			if not isinstance(tags, list) or not tags:
				self.error(f"{where}: no tags (every job must target 'windows' or 'general')")
			else:
				for tag in tags:
					if tag not in RUNNER_TAGS:
						self.error(f"{where}: unknown runner tag '{tag}' (expected one of {sorted(RUNNER_TAGS)})")
			if not job.get("script"):
				self.error(f"{where}: no script")
		for need in job.get("needs", []) or []:
			if isinstance(need, str):
				target, optional = need, False
			elif isinstance(need, dict) and "job" in need:
				target, optional = str(need["job"]), bool(need.get("optional", False))
			else:
				continue
			if target not in visible:
				if not optional:
					self.error(f"{where}: needs unknown job '{target}'")
				continue
			needed_stage = visible[target].get("stage", "test")
			if needed_stage in pipeline.stages and stage in pipeline.stages and pipeline.stages.index(needed_stage) > pipeline.stages.index(stage):
				self.error(f"{where}: needs '{target}' from later stage '{needed_stage}'")
		for dependency in job.get("dependencies", []) or []:
			if dependency not in visible:
				self.error(f"{where}: dependencies lists unknown job '{dependency}'")
		for rule in job.get("rules", []) or []:
			if isinstance(rule, dict) and "when" in rule and rule["when"] not in RULE_WHEN:
				self.error(f"{where}: rule when '{rule['when']}' invalid")
		for line in self.script_lines(job):
			for match in SCRIPT_PATH.findall(line):
				relative = match.replace("\\", "/")
				if not (self.repo / relative).is_file():
					self.error(f"{where}: script references missing file {relative}")

	def add_child_pipeline(self, where: str, child: str) -> None:
		child = child.lstrip("/")
		if not (self.repo / child).is_file():
			self.error(f"{where}: trigger include '{child}' not found")
		elif child not in [known.entry for known in self.pipelines]:
			self.pipelines.append(self.load_pipeline(child))

	@staticmethod
	def need_names(job: dict[str, Any]) -> list[str]:
		return [str(need.get("job")) if isinstance(need, dict) else str(need) for need in job.get("needs", []) or []]

	def check_artifact_trigger(self, where: str, job: dict[str, Any], entry: dict[str, Any], visible: dict[str, dict[str, Any]]) -> None:
		"""A dynamic child pipeline: the generator job runs first, publishes the file and may only select committed configs."""
		artifact = str(entry.get("artifact", ""))
		producer = entry.get("job")
		if not isinstance(producer, str) or producer not in visible:
			self.error(f"{where}: trigger include artifact '{artifact}' needs `job:` naming a job of this pipeline, found {producer!r}")
			return
		if producer not in self.need_names(job):
			self.error(f"{where}: must need '{producer}' (the trigger runs after the job that writes its config)")
		paths = [str(path) for path in (visible[producer].get("artifacts") or {}).get("paths") or []]
		if artifact not in paths:
			self.error(f"{where}: '{producer}' does not publish artifacts:paths '{artifact}'")
		children = DYNAMIC_CHILD_CONFIGS.get(producer)
		if children is None:
			self.error(f"{where}: '{producer}' generates a child pipeline config but is not in DYNAMIC_CHILD_CONFIGS in {Path(__file__).name} (list every committed config it may include)")
			return
		for child in children:
			self.add_child_pipeline(where, child)

	def check_pipeline(self, pipeline: Pipeline) -> None:
		for key in ("stages",):
			if key not in pipeline.config:
				self.error(f"{pipeline.entry}: no '{key}' declared")
		resolved: dict[str, dict[str, Any]] = {}
		for name in self.jobs(pipeline):
			if not isinstance(pipeline.config[name], dict):
				self.error(f"{pipeline.entry}: '{name}' is not a job mapping")
				continue
			job = self.resolve_extends(pipeline, name, [])
			resolved[name] = self.resolve_references(pipeline, job, f"job '{name}'")
		visible = {name: job for name, job in resolved.items() if not name.startswith(".")}
		pipeline.resolved = visible
		if not visible:
			self.error(f"{pipeline.entry}: no jobs")
		for name, job in visible.items():
			self.check_job(pipeline, name, job, visible)

	@staticmethod
	def image_name(job: dict[str, Any]) -> str | None:
		image = job.get("image")
		if isinstance(image, dict):
			image = image.get("name")
		return str(image) if image is not None else None

	@staticmethod
	def environment_name(job: dict[str, Any]) -> str | None:
		environment = job.get("environment")
		if isinstance(environment, dict):
			environment = environment.get("name")
		return str(environment) if environment is not None else None

	@staticmethod
	def rule_applies(rule: Any, source: str) -> bool:
		"""Whether a rules entry can start the job in an MR pipeline (`merge_request_event`) or a default-branch one (`main`); reads the `if` text only."""
		if not isinstance(rule, dict):
			return False
		if rule.get("when") == "never":
			return False
		condition = str(rule.get("if", ""))
		if source == "merge_request_event":
			return not condition or "merge_request_event" in condition
		return not condition or ("CI_DEFAULT_BRANCH" in condition and "== \"parent_pipeline\"" not in condition)

	def check_lean_pipeline(self) -> None:
		"""The root pipeline is all automatic and required; main repeats no MR validation."""
		if not self.pipelines:
			return
		root = self.pipelines[0]
		for name, job in root.resolved.items():
			where = f"{root.entry}: job '{name}'"
			if job.get("when") == "manual" or job.get("allow_failure"):
				self.error(f"{where}: manual or allow_failure - every pipeline job must be automatic and required")
			for rule in job.get("rules", []) or []:
				if isinstance(rule, dict) and (rule.get("when") == "manual" or rule.get("allow_failure")):
					self.error(f"{where}: a rule is manual or allow_failure - every pipeline job must be automatic and required")
			rules = job.get("rules", []) or []
			if name in MAIN_JOBS:
				if any(self.rule_applies(rule, "merge_request_event") for rule in rules):
					self.error(f"{where}: runs in merge request pipelines - it is a default-branch release job")
				continue
			if any(self.rule_applies(rule, "main") for rule in rules):
				self.error(f"{where}: runs on default-branch pipelines - main only runs {sorted(MAIN_JOBS)}")
			if name == SCHEDULE_JOB:
				continue
			if name in REQUIRED_MR_JOBS and not any(self.rule_applies(rule, "merge_request_event") for rule in rules):
				self.error(f"{where}: must run in merge request pipelines")
		for name in sorted(REQUIRED_MR_JOBS):
			if name not in root.resolved:
				self.error(f"{root.entry}: required merge request job '{name}' is missing")
		for name in sorted(root.resolved):
			if name not in REQUIRED_MR_JOBS and name not in MAIN_JOBS and name != SCHEDULE_JOB:
				self.error(f"{root.entry}: unexpected job '{name}' - keep the pipeline lean (add it to REQUIRED_MR_JOBS in {Path(__file__).name} only for production validation or builds)")

	@staticmethod
	def rule_matches_schedule(rule: Any) -> bool:
		"""Whether a rules entry can start the job in a schedule pipeline; a default-branch rule matches unless it excludes the source."""
		if not isinstance(rule, dict) or rule.get("when") == "never":
			return False
		condition = str(rule.get("if", ""))
		if not condition or SCHEDULE_SOURCE in condition:
			return True
		if '!= "schedule"' in condition or "merge_request_event" in condition or '== "parent_pipeline"' in condition:
			return False
		return "CI_DEFAULT_BRANCH" in condition or "CI_COMMIT_BRANCH" in condition

	def check_schedule(self) -> None:
		"""Schedule pipelines run only the advisory check; every other job's rules must exclude them."""
		if not self.pipelines:
			return
		root = self.pipelines[0]
		workflow = (root.config.get("workflow") or {}).get("rules", []) or []
		conditions = [str(rule.get("if", "")) if isinstance(rule, dict) else "" for rule in workflow]
		schedule_index = next((index for index, condition in enumerate(conditions) if SCHEDULE_SOURCE in condition), None)
		branch_index = next((index for index, condition in enumerate(conditions) if "CI_DEFAULT_BRANCH" in condition), None)
		if schedule_index is None:
			self.error(f".gitlab-ci.yml: workflow rules must accept {SCHEDULE_SOURCE} (the nightly advisory pipeline)")
		elif branch_index is not None and schedule_index > branch_index:
			self.error(".gitlab-ci.yml: the schedule workflow rule must come before the default-branch rule")
		job = root.resolved.get(SCHEDULE_JOB)
		if job is None:
			self.error(f"{root.entry}: scheduled job '{SCHEDULE_JOB}' is missing")
		else:
			where = f"{root.entry}: job '{SCHEDULE_JOB}'"
			rules = job.get("rules", []) or []
			if not rules or not all(isinstance(rule, dict) and rule.get("if") == SCHEDULE_SOURCE for rule in rules):
				self.error(f"{where}: rules must be only `if: {SCHEDULE_SOURCE}`")
			lines = [line.strip() for line in self.script_lines(job) if not line.strip().startswith(". scripts/ci/lib.sh") and line.strip() != "ci_linux_setup"]
			if lines != [SCHEDULE_COMMAND]:
				self.error(f"{where}: script must run only '{SCHEDULE_COMMAND}', found {lines}")
			if self.image_name(job) != f"${CI_IMAGE_VARIABLE}":
				self.error(f"{where}: must run in the ${CI_IMAGE_VARIABLE} image")
		for name, other in root.resolved.items():
			if name == SCHEDULE_JOB:
				continue
			rules = other.get("rules")
			if not rules:
				self.error(f"{root.entry}: job '{name}': no rules - it would run in schedule pipelines (only {SCHEDULE_JOB} may)")
			elif any(self.rule_matches_schedule(rule) for rule in rules):
				self.error(f"{root.entry}: job '{name}': a rule matches schedule pipelines - only {SCHEDULE_JOB} may run there")
		lint_windows = root.resolved.get("lint:windows")
		if lint_windows is not None and not any(LINT_WINDOWS_COMMAND in line for line in self.script_lines(lint_windows)):
			self.error(f"{root.entry}: job 'lint:windows': must run '{LINT_WINDOWS_COMMAND}' (fmt, deny and notices run on Linux only)")

	def check_build_gating(self) -> None:
		"""Builds run in MR pipelines only for build-relevant changes; validation jobs always run."""
		if not self.pipelines:
			return
		root = self.pipelines[0]
		for name in sorted(BUILD_JOBS & set(root.resolved)):
			where = f"{root.entry}: job '{name}'"
			rules = [rule for rule in root.resolved[name].get("rules", []) or [] if self.rule_applies(rule, "merge_request_event")]
			gated = [rule for rule in rules if isinstance(rule, dict) and rule.get("changes")]
			if not gated:
				self.error(f"{where}: the merge request rule needs rules:changes so docs-only merge requests skip the build")
				continue
			for rule in gated:
				changes = rule["changes"]
				paths = [str(path) for path in (changes.get("paths") if isinstance(changes, dict) else changes) or []]
				if not isinstance(changes, dict) or changes.get("compare_to") != BUILD_COMPARE_TO:
					self.error(f"{where}: rules:changes must set compare_to: {BUILD_COMPARE_TO} (otherwise it compares with the previous push)")
				for prefix in BUILD_PATH_PREFIXES:
					if not any(path.startswith(prefix) for path in paths):
						self.error(f"{where}: rules:changes:paths has no entry starting with '{prefix}' - a change there would skip the build")
		for name in sorted(UNFILTERED_MR_JOBS & set(root.resolved)):
			for rule in root.resolved[name].get("rules", []) or []:
				if isinstance(rule, dict) and "changes" in rule:
					self.error(f"{root.entry}: job '{name}': rules:changes is not allowed - it must run on every merge request push")

	def pipeline_for(self, entry: str) -> Pipeline | None:
		return next((pipeline for pipeline in self.pipelines if pipeline.entry == entry), None)

	def check_release_plan(self) -> None:
		"""Main starts the release child only through release:plan's generated config; the child still re-decides."""
		if not self.pipelines:
			return
		root = self.pipelines[0]
		trigger = root.resolved.get(RELEASE_TRIGGER)
		plan = root.resolved.get(PLAN_JOB)
		if trigger is None or plan is None:
			self.error(f"{root.entry}: needs both '{PLAN_JOB}' and '{RELEASE_TRIGGER}'")
			return
		where = f"{root.entry}: job '{RELEASE_TRIGGER}'"
		settings = trigger.get("trigger") if isinstance(trigger.get("trigger"), dict) else {}
		include = settings.get("include")
		entries = include if isinstance(include, list) else [include]
		artifact = None
		if len(entries) == 1 and isinstance(entries[0], dict) and set(entries[0]) == {"artifact", "job"} and entries[0].get("job") == PLAN_JOB:
			artifact = str(entries[0]["artifact"])
		else:
			self.error(f"{where}: trigger:include must be exactly one `artifact` with `job: {PLAN_JOB}` (a static include starts the release child on every merge)")
		if trigger.get("resource_group") != RELEASE_RESOURCE_GROUP:
			self.error(f"{where}: needs resource_group: {RELEASE_RESOURCE_GROUP} (one release at a time)")
		if settings.get("strategy") not in WAITING_STRATEGIES:
			self.error(f"{where}: trigger:strategy must be one of {sorted(WAITING_STRATEGIES)} so the lock is held until the child finishes")
		if trigger.get("variables") or settings.get("forward"):
			self.error(f"{where}: must not pass variables to the child - a pipeline variable outranks {DECIDE_JOB}'s dotenv RELEASE_VERSION")
		if trigger.get("rules") != plan.get("rules"):
			self.error(f"{where}: rules must equal {PLAN_JOB}'s (the trigger needs the plan in every pipeline it runs in)")
		where = f"{root.entry}: job '{PLAN_JOB}'"
		commands = [match.group(1) for line in self.script_lines(plan) if (match := PLAN_COMMAND.search(line.strip()))]
		if len(commands) != 1:
			self.error(f"{where}: script must run '{VERSION_SCRIPT} <dotenv-file> --plan <child-pipeline-file>' once")
		elif artifact is not None and commands[0] != artifact:
			self.error(f"{where}: writes '{commands[0]}' but {RELEASE_TRIGGER} includes the artifact '{artifact}'")
		artifacts = plan.get("artifacts") or {}
		if (artifacts.get("reports") or {}).get("dotenv"):
			self.error(f"{where}: must not publish a dotenv report - its values would reach the release child ahead of {DECIDE_JOB}'s")
		if not artifacts.get("expire_in"):
			self.error(f"{where}: artifacts need expire_in (a retried trigger re-reads the plan artifact)")
		if plan.get("cache"):
			self.error(f"{where}: must not use a cache (its output configures the pipeline that signs)")
		if (plan.get("variables") or {}).get("GIT_STRATEGY") != "clone":
			self.error(f"{where}: needs GIT_STRATEGY: clone (no build directory left by an MR job)")
		script = self.repo / VERSION_SCRIPT
		text = script.read_text(encoding="utf-8") if script.is_file() else ""
		for child in DYNAMIC_CHILD_CONFIGS.get(PLAN_JOB, ()):
			if child not in text:
				self.error(f"{VERSION_SCRIPT}: never names '{child}' - the plan must select one of {list(DYNAMIC_CHILD_CONFIGS[PLAN_JOB])}")
		release_child = self.pipeline_for(RELEASE_CHILD)
		if release_child is not None:
			decide = release_child.resolved.get(DECIDE_JOB)
			lines = self.script_lines(decide) if decide is not None else []
			if not any(VERSION_SCRIPT in line and "--plan" not in line for line in lines):
				self.error(f"{RELEASE_CHILD}: job '{DECIDE_JOB}' must run {VERSION_SCRIPT} without --plan (it re-decides under the release lock)")
			if PLAN_JOB in release_child.resolved:
				self.error(f"{RELEASE_CHILD}: '{PLAN_JOB}' belongs to the root pipeline")
		skip_child = self.pipeline_for(SKIP_CHILD)
		if skip_child is not None:
			if set(skip_child.resolved) != {SKIP_JOB}:
				self.error(f"{SKIP_CHILD}: must hold only '{SKIP_JOB}', found {sorted(skip_child.resolved)}")
			skip = skip_child.resolved.get(SKIP_JOB) or {}
			if (skip.get("variables") or {}).get("GIT_STRATEGY") != "none":
				self.error(f"{SKIP_CHILD}: job '{SKIP_JOB}' needs GIT_STRATEGY: none (it only logs)")
			for key in ("needs", "environment", "trigger", "services", "before_script"):
				if skip.get(key):
					self.error(f"{SKIP_CHILD}: job '{SKIP_JOB}' must not use '{key}'")

	@staticmethod
	def retry_settings(retry: Any) -> tuple[int, list[str]]:
		"""(max, when) of a `retry` value: an int, or a mapping whose omitted `when` means every failure."""
		if isinstance(retry, int):
			return retry, ["always"]
		if isinstance(retry, dict):
			when = retry.get("when", ["always"])
			return int(retry.get("max", 0)), [when] if isinstance(when, str) else [str(item) for item in when]
		return 0, []

	def check_timeouts_and_retry(self) -> None:
		"""Every non-trigger job sets a timeout; retry covers infrastructure failures only; MR pipelines cancel on a failed job."""
		for pipeline in self.pipelines:
			default_retry = (pipeline.config.get("default") or {}).get("retry")
			if default_retry is None:
				self.error(f"{pipeline.entry}: no default retry (infrastructure failures must retry; a child pipeline needs its own default)")
			for name, job in pipeline.resolved.items():
				where = f"{pipeline.entry}: job '{name}'"
				if "trigger" not in job and "timeout" not in job:
					self.error(f"{where}: no timeout (set a per-job timeout instead of the 60 minute project default)")
				retries, when = self.retry_settings(job.get("retry", default_retry))
				if retries > 0:
					blocked = sorted(set(when) & RETRY_FORBIDDEN)
					if not when or blocked:
						self.error(f"{where}: retry must list infrastructure failure reasons only, not {blocked or 'every failure'} (never script_failure)")
					unknown = sorted(set(when) - RETRY_INFRASTRUCTURE - RETRY_FORBIDDEN)
					if unknown:
						self.error(f"{where}: retry when {unknown} is not an allowed infrastructure reason {sorted(RETRY_INFRASTRUCTURE)}")
				if name in NO_RETRY_JOBS and retries != 0:
					self.error(f"{where}: must set retry: 0")
		if self.pipelines:
			workflow = self.pipelines[0].config.get("workflow") or {}
			mr_rules = [rule for rule in workflow.get("rules", []) or [] if isinstance(rule, dict) and "merge_request_event" in str(rule.get("if", ""))]
			for rule in mr_rules:
				if (rule.get("auto_cancel") or {}).get("on_job_failure") != "all":
					self.error(".gitlab-ci.yml: the merge_request_event workflow rule must set auto_cancel: {on_job_failure: all}")
			for rule in workflow.get("rules", []) or []:
				if isinstance(rule, dict) and rule not in mr_rules and (rule.get("auto_cancel") or {}).get("on_job_failure") == "all":
					self.error(".gitlab-ci.yml: auto_cancel on_job_failure must apply to merge request pipelines only")

	def check_signing_isolation(self) -> None:
		"""Only `release:sign` may see the updater signing key (environment-scoped to `release-signing`)."""
		signing_jobs: list[tuple[Pipeline, dict[str, Any]]] = []
		for pipeline in self.pipelines:
			for name, job in pipeline.resolved.items():
				where = f"{pipeline.entry}: job '{name}'"
				if name == SIGNING_JOB:
					signing_jobs.append((pipeline, job))
					continue
				if SIGNING_KEY_PATTERN.search(yaml.safe_dump(job, default_flow_style=False)):
					self.error(f"{where}: references the updater signing key variables - only {SIGNING_JOB} may")
				if self.environment_name(job) == SIGNING_ENVIRONMENT:
					self.error(f"{where}: declares environment '{SIGNING_ENVIRONMENT}' - only {SIGNING_JOB} may (it exposes the signing key)")
				if any("release-sign.sh" in line for line in self.script_lines(job)):
					self.error(f"{where}: runs scripts/ci/release-sign.sh - only {SIGNING_JOB} may")
				if RPM_KEY_PATTERN.search(yaml.safe_dump(job, default_flow_style=False)):
					self.error(f"{where}: references RPM_GPG_* variables - only {SIGNING_JOB} may")
				if any(RPM_SIGN_SCRIPT.search(line) for line in self.script_lines(job)):
					self.error(f"{where}: runs scripts/ci/release-sign-rpm.sh - only {SIGNING_JOB} may")
			for key, value in (pipeline.config.get("variables") or {}).items():
				if SIGNING_KEY_PATTERN.search(f"{key} {value}") or RPM_KEY_PATTERN.search(f"{key} {value}"):
					self.error(f"{pipeline.entry}: global variable '{key}' names a signing key variable - it would reach every job")
		if len(signing_jobs) != 1:
			self.error(f"expected exactly one '{SIGNING_JOB}' job across all pipelines, found {len(signing_jobs)}")
		for pipeline, job in signing_jobs:
			where = f"{pipeline.entry}: job '{SIGNING_JOB}'"
			if pipeline is self.pipelines[0]:
				self.error(f"{where}: must live in the release child pipeline, not the root pipeline")
			environment = job.get("environment")
			if not (isinstance(environment, dict) and environment.get("name") == SIGNING_ENVIRONMENT and environment.get("action") == "prepare"):
				self.error(f"{where}: needs environment {{name: {SIGNING_ENVIRONMENT}, action: prepare}}, found {environment!r}")
			if job.get("tags") != ["general"]:
				self.error(f"{where}: must run on the ephemeral 'general' runner only, found tags {job.get('tags')!r}")
			image = self.image_name(job) or ""
			if "$" in image or not IMAGE_DIGEST.search(image):
				self.error(f"{where}: image '{image}' must be a literal image pinned by digest")
			defaults = {**pipeline.config, **(pipeline.config.get("default") or {})}
			for key in ("cache", "before_script", "after_script", "services", "hooks"):
				if job.get(key, defaults.get(key)):
					self.error(f"{where}: must not use '{key}' (no shared state or extra code next to the key)")
			needs = [need.get("job") if isinstance(need, dict) else need for need in job.get("needs", []) or []]
			if SIGNER_BUILD_JOB not in needs:
				self.error(f"{where}: must need '{SIGNER_BUILD_JOB}' (its xtask binary and XTASK_SHA256 dotenv)")
			if not (job.get("variables") or {}).get("XTASK_BIN"):
				self.error(f"{where}: must set XTASK_BIN to the {SIGNER_BUILD_JOB} binary (never compile repo code next to the key)")
			script = "\n".join(self.script_lines(job))
			self.check_signing_script(where, script)
			self.check_rpm_sign_order(where, script)
		sign_script = self.repo / "scripts" / "ci" / "release-sign.sh"
		if sign_script.is_file():
			text = sign_script.read_text(encoding="utf-8")
			if "XTASK_SHA256" not in text or "sha256sum --check" not in text:
				self.error("scripts/ci/release-sign.sh: must verify XTASK_BIN against XTASK_SHA256 before running it")
		for script in sorted((self.repo / "scripts" / "ci").glob("*")):
			relative = script.relative_to(self.repo).as_posix()
			if not script.is_file():
				continue
			text = script.read_text(encoding="utf-8", errors="replace")
			if relative not in SIGNING_KEY_SCRIPTS and SIGNING_KEY_PATTERN.search(text):
				self.error(f"{relative}: names the updater signing key variables - only {sorted(SIGNING_KEY_SCRIPTS)} may")
			if relative not in RPM_KEY_SCRIPTS and RPM_KEY_PATTERN.search(text):
				self.error(f"{relative}: names RPM_GPG_* variables - only {sorted(RPM_KEY_SCRIPTS)} may")

	def check_signing_script(self, where: str, script: str) -> None:
		"""The artifacts can replace every file of the job's checkout: nothing may run from it, only from the second checkout."""
		position = 0
		for step, reason in SIGNING_STEPS:
			found = script.find(step, position)
			if found < 0:
				self.error(f"{where}: the job must do this inline, in the order of SIGNING_STEPS: {reason} (`{step}`)")
			else:
				position = found + len(step)
		ready = script.find(SIGNING_CHECKOUT_READY)
		entered = script.find(SIGNING_ENTER_CHECKOUT)
		last_reference = 0
		for match in SCRIPT_REFERENCE.finditer(script):
			reference = match.group(0)
			if match.group("prefix") == "$checkout/":
				if ready < 0 or match.start() < ready:
					self.error(f"{where}: runs '{reference}' before the second checkout is verified")
			elif match.group("prefix"):
				self.error(f"{where}: runs '{reference}' from outside the second checkout - artifacts can replace that file")
			elif entered < 0 or match.start() < entered:
				self.error(f"{where}: runs '{reference}' before it enters the second checkout - artifacts can replace that file")
			else:
				last_reference = match.start()
		if entered >= 0 and CHANGE_DIRECTORY.search(script, entered + len(SIGNING_ENTER_CHECKOUT), max(last_reference, entered)):
			self.error(f"{where}: leaves the second checkout before the last signing script ran")

	def check_rpm_sign_order(self, where: str, script: str) -> None:
		"""rpm GPG signing must run, and run before minisign signing: rpmsign rewrites the rpm the .sig covers."""
		rpm = RPM_SIGN_SCRIPT.search(script)
		minisign = MINISIGN_SCRIPT.search(script)
		if rpm is None:
			self.error(f"{where}: must run scripts/ci/release-sign-rpm.sh (rpm GPG signature)")
		if minisign is None:
			self.error(f"{where}: must run scripts/ci/release-sign.sh (minisign signatures)")
		if rpm is not None and minisign is not None and rpm.start() > minisign.start():
			self.error(f"{where}: release-sign-rpm.sh must run before release-sign.sh (rpmsign rewrites the rpm the minisign .sig covers)")

	def check_signing_job_token(self, where: str, job: dict[str, Any]) -> None:
		"""release:sign drops the GitHub token, which reaches it only while the variable's scope is too wide."""
		script = "\n".join(self.script_lines(job))
		settings = {key: value for key, value in job.items() if key != "script"}
		if GITHUB_TOKEN_VALUE.search(script.replace(GITHUB_TOKEN_VISIBLE_TEST, "")) or GITHUB_TOKEN_PATTERN.search(yaml.safe_dump(settings, default_flow_style=False)):
			self.error(f"{where}: may only test whether WT_GITHUB_MIRROR_TOKEN is visible ({GITHUB_TOKEN_VISIBLE_TEST}) - {GITHUB_JOB} alone uses it")
		dropped = GITHUB_TOKEN_UNSET.search(script)
		if dropped is None or dropped.start() > script.find(SIGNING_STEPS[1][0]):
			self.error(f"{where}: must unset WT_GITHUB_MIRROR_TOKEN before it runs other commands")

	def check_github_release(self) -> None:
		"""`release:github` mirrors every release to GitHub: required, after the GitLab release, sole user of the GitHub token."""
		found: list[tuple[Pipeline, dict[str, Any]]] = []
		for pipeline in self.pipelines:
			for name, job in pipeline.resolved.items():
				where = f"{pipeline.entry}: job '{name}'"
				if name == GITHUB_JOB:
					found.append((pipeline, job))
					continue
				if self.environment_name(job) == GITHUB_ENVIRONMENT:
					self.error(f"{where}: declares environment '{GITHUB_ENVIRONMENT}' - only {GITHUB_JOB} may (it exposes the GitHub token)")
				if name == SIGNING_JOB:
					self.check_signing_job_token(where, job)
				elif GITHUB_TOKEN_PATTERN.search(yaml.safe_dump(job, default_flow_style=False)):
					self.error(f"{where}: references WT_GITHUB_MIRROR_TOKEN - only {GITHUB_JOB} may")
				if any(GITHUB_SCRIPT in line for line in self.script_lines(job)):
					self.error(f"{where}: runs {GITHUB_SCRIPT} - only {GITHUB_JOB} may")
			for key, value in (pipeline.config.get("variables") or {}).items():
				if GITHUB_TOKEN_PATTERN.search(f"{key} {value}"):
					self.error(f"{pipeline.entry}: global variable '{key}' names WT_GITHUB_MIRROR_TOKEN - it would reach every job")
		if len(found) != 1 or found[0][0].entry != RELEASE_CHILD:
			self.error(f"expected exactly one '{GITHUB_JOB}' job, in {RELEASE_CHILD}, found {[pipeline.entry for pipeline, _ in found]}")
		for pipeline, job in found:
			where = f"{pipeline.entry}: job '{GITHUB_JOB}'"
			rules = [rule for rule in job.get("rules", []) or [] if isinstance(rule, dict)]
			if job.get("when") == "manual" or job.get("allow_failure") or any(rule.get("when") == "manual" or rule.get("allow_failure") for rule in rules):
				self.error(f"{where}: manual or allow_failure - a failed GitHub publish must fail the release pipeline")
			environment = job.get("environment")
			if not (isinstance(environment, dict) and environment.get("name") == GITHUB_ENVIRONMENT and environment.get("action") == "prepare"):
				self.error(f"{where}: needs environment {{name: {GITHUB_ENVIRONMENT}, action: prepare}} (the scope of WT_GITHUB_MIRROR_TOKEN), found {environment!r}")
			needs = [need.get("job") if isinstance(need, dict) else need for need in job.get("needs", []) or []]
			for need in GITHUB_NEEDS:
				if need not in needs:
					self.error(f"{where}: must need '{need}' (the GitLab release and the GitHub manifest come first)")
			if not any(GITHUB_SCRIPT in line for line in self.script_lines(job)):
				self.error(f"{where}: must run {GITHUB_SCRIPT}")
		release_child = self.pipeline_for(RELEASE_CHILD)
		manifest = release_child.resolved.get(GITHUB_MANIFEST_JOB) if release_child is not None else None
		if manifest is not None and GITHUB_MANIFEST_ARTIFACT not in ((manifest.get("artifacts") or {}).get("paths") or []):
			self.error(f"{RELEASE_CHILD}: job '{GITHUB_MANIFEST_JOB}' must keep {GITHUB_MANIFEST_ARTIFACT} as an artifact ({GITHUB_JOB} uploads it)")
		for script in sorted((self.repo / "scripts" / "ci").glob("*")):
			relative = script.relative_to(self.repo).as_posix()
			if script.is_file() and relative not in GITHUB_TOKEN_SCRIPTS and GITHUB_TOKEN_PATTERN.search(script.read_text(encoding="utf-8", errors="replace")):
				self.error(f"{relative}: names WT_GITHUB_MIRROR_TOKEN - only {sorted(GITHUB_TOKEN_SCRIPTS)} may")

	def toolchain_channel(self) -> str | None:
		toolchain = (self.repo / "rust-toolchain.toml").read_text(encoding="utf-8")
		match = re.search(r'^\s*channel\s*=\s*"([^"]+)"', toolchain, re.MULTILINE)
		return match.group(1) if match else None

	def check_signer_build(self) -> None:
		"""`build:xtask` compiles the binary that receives the key: nothing an MR pipeline writes may reach it."""
		found = [(pipeline, pipeline.resolved[SIGNER_BUILD_JOB]) for pipeline in self.pipelines if SIGNER_BUILD_JOB in pipeline.resolved]
		if len(found) != 1:
			self.error(f"expected exactly one '{SIGNER_BUILD_JOB}' job across all pipelines, found {len(found)}")
			return
		pipeline, job = found[0]
		where = f"{pipeline.entry}: job '{SIGNER_BUILD_JOB}'"
		if pipeline is self.pipelines[0]:
			self.error(f"{where}: must live in the release child pipeline, not the root pipeline")
		channel = self.toolchain_channel()
		image = self.image_name(job) or ""
		if "$" in image or not IMAGE_DIGEST.search(image) or not image.startswith(f"rust:{channel}-"):
			self.error(f"{where}: image '{image}' must be the upstream rust:{channel}-<variant>@sha256:<digest> (rust-toolchain.toml channel)")
		variables = job.get("variables") or {}
		if str(variables.get("RUSTUP_TOOLCHAIN", "")) != channel:
			self.error(f"{where}: RUSTUP_TOOLCHAIN must be '{channel}' (rust-toolchain.toml) so rustup downloads nothing")
		if variables.get("GIT_STRATEGY") != "clone":
			self.error(f"{where}: needs GIT_STRATEGY: clone (no build directory left by an earlier job)")
		if not str(variables.get("CARGO_HOME", "")).startswith("$CI_PROJECT_DIR/"):
			self.error(f"{where}: CARGO_HOME must live inside the fresh clone ($CI_PROJECT_DIR/...)")
		if job.get("tags") != ["general"]:
			self.error(f"{where}: must run on the ephemeral 'general' runner only, found tags {job.get('tags')!r}")
		for key in ("cache", "before_script", "services"):
			if job.get(key):
				self.error(f"{where}: must not use '{key}'")
		if not any(SIGNER_BUILD_COMMAND in line for line in self.script_lines(job)):
			self.error(f"{where}: script must run '{SIGNER_BUILD_COMMAND}'")
		reports = (job.get("artifacts") or {}).get("reports") or {}
		if not reports.get("dotenv"):
			self.error(f"{where}: must publish XTASK_SHA256 through artifacts:reports:dotenv")

	def check_full_history(self) -> None:
		"""Jobs that read the release range (version next, git-cliff notes) clone with full history."""
		for pipeline in self.pipelines:
			for name, job in pipeline.resolved.items():
				lines = self.script_lines(job)
				needs_history = sorted(script for script in FULL_HISTORY_SCRIPTS if any(re.search(rf"\b{re.escape(script)}\b", line) for line in lines))
				if needs_history and str((job.get("variables") or {}).get("GIT_DEPTH", "")) != "0":
					self.error(f"{pipeline.entry}: job '{name}' runs {', '.join(needs_history)} but does not set GIT_DEPTH: \"0\" (needs every commit and tag since the latest v* tag)")
		ci_dir = self.repo / "scripts" / "ci"
		entry_texts = [(ci_dir / script).read_text(encoding="utf-8", errors="replace") for script in FULL_HISTORY_SCRIPTS if (ci_dir / script).is_file()]
		for script in sorted(ci_dir.glob("*.sh")):
			if script.name == "lib.sh" or script.name in FULL_HISTORY_SCRIPTS:
				continue
			if FULL_HISTORY_HELPER in script.read_text(encoding="utf-8", errors="replace") and not any(script.name in text for text in entry_texts):
				self.error(f"scripts/ci/{script.name}: calls {FULL_HISTORY_HELPER} - add it (or the script calling it) to FULL_HISTORY_SCRIPTS in {Path(__file__).name}")

	def check_release_caches(self) -> None:
		"""No release child-pipeline job restores a cache (an MR pipeline may have written it)."""
		for pipeline in self.pipelines[1:]:
			for name, job in pipeline.resolved.items():
				if job.get("cache"):
					self.error(f"{pipeline.entry}: job '{name}' uses a cache - release jobs need cache: []")

	def check_target_cache(self) -> None:
		"""Only the Linux lint and test jobs cache target/ (per job, keyed on the lockfile and toolchain) with incremental builds off."""
		for pipeline in self.pipelines:
			for name, job in pipeline.resolved.items():
				where = f"{pipeline.entry}: job '{name}'"
				entries = [entry for entry in job.get("cache") or [] if isinstance(entry, dict)]
				target_entries = [entry for entry in entries if any(str(path).rstrip("/") == "target" for path in entry.get("paths") or [])]
				if name not in TARGET_CACHE_JOBS:
					if target_entries:
						self.error(f"{where}: caches target/ - only {sorted(TARGET_CACHE_JOBS)} may (release and build jobs compile from a clean tree)")
					continue
				if pipeline is not self.pipelines[0]:
					self.error(f"{where}: a target/ cache job must live in the root pipeline")
				if len(target_entries) != 1:
					self.error(f"{where}: needs exactly one cache entry with paths: [target/], found {len(target_entries)}")
					continue
				entry = target_entries[0]
				key = entry.get("key")
				prefix = str(key.get("prefix", "")) if isinstance(key, dict) else ""
				files = [str(path) for path in key.get("files") or []] if isinstance(key, dict) else []
				if "$CI_JOB_NAME" not in prefix:
					self.error(f"{where}: the target/ cache key prefix must include $CI_JOB_NAME_SLUG (lint and test must not share one target/), found '{prefix}'")
				for required in TARGET_CACHE_KEY_FILES:
					if required not in files:
						self.error(f"{where}: the target/ cache key must list {required} in key:files")
				if entry.get("policy") != "pull-push":
					self.error(f"{where}: the target/ cache needs policy: pull-push, found {entry.get('policy')!r}")
				if str((job.get("variables") or {}).get("CARGO_INCREMENTAL", "")) != "0":
					self.error(f"{where}: needs CARGO_INCREMENTAL: \"0\" (a cached target/ should not carry incremental state)")
				rules = job.get("rules", []) or []
				if not rules or any(self.rule_applies(rule, "main") for rule in rules) or not any(self.rule_applies(rule, "merge_request_event") for rule in rules):
					self.error(f"{where}: the target/ cache is for merge request pipelines only")

	def resolve_image(self, pipeline: Pipeline, image: str) -> str:
		match = IMAGE_VARIABLE.match(image)
		if not match:
			return image
		value = pipeline.config.get("variables", {}).get(match.group(1), image)
		if isinstance(value, dict):
			value = value.get("value", image)
		return str(value)

	def check_image_pins(self) -> None:
		"""Every image and service except the CI image variable (pinned by UI_BUILD_DIGEST) is pinned by digest."""
		for pipeline in self.pipelines:
			for name, job in pipeline.resolved.items():
				where = f"{pipeline.entry}: job '{name}'"
				candidates: list[tuple[str, str]] = []
				image = self.image_name(job)
				if image is not None:
					candidates.append(("image", image))
				for service in job.get("services", []) or []:
					service_name = service.get("name") if isinstance(service, dict) else service
					if service_name is not None:
						candidates.append(("service", str(service_name)))
				for kind, value in candidates:
					variable = IMAGE_VARIABLE.match(value)
					if variable and variable.group(1) == CI_IMAGE_VARIABLE:
						continue
					resolved = self.resolve_image(pipeline, value)
					if "$" in resolved or not IMAGE_DIGEST.search(resolved):
						self.error(f"{where}: {kind} '{value}' is not pinned by digest (<name>:<tag>@sha256:<digest>)")

	def check_ci_image(self) -> None:
		"""The CI image is one pinned tag@digest from the registry and no job builds or pushes an image."""
		if not self.pipelines:
			return
		root = self.pipelines[0]
		variables = root.config.get("variables", {})
		declared = str(variables.get(CI_IMAGE_VARIABLE, ""))
		if declared != CI_IMAGE_VALUE:
			self.error(f"{CI_IMAGE_VARIABLE} is '{declared}' - it must be '{CI_IMAGE_VALUE}'")
		digest = str(variables.get(CI_IMAGE_DIGEST_VARIABLE, ""))
		if not CI_IMAGE_DIGEST_VALUE.match(digest):
			self.error(f"{CI_IMAGE_DIGEST_VARIABLE} is '{digest}' - it must match sha256:<64 lowercase hex>")
		workflow = root.config.get("workflow") or {}
		for rule in workflow.get("rules", []) or []:
			if isinstance(rule, dict) and CI_IMAGE_VARIABLE in (rule.get("variables") or {}):
				self.error(f".gitlab-ci.yml: a workflow rule overrides {CI_IMAGE_VARIABLE} - every pipeline must pull the same pinned image")
		for pipeline in self.pipelines:
			for name, job in pipeline.resolved.items():
				where = f"{pipeline.entry}: job '{name}'"
				for line in self.script_lines(job):
					if IMAGE_BUILD_COMMAND.search(line):
						self.error(f"{where}: builds or pushes an image ('{line.strip()}') - only scripts/publish-ui-build-image does, by hand")
				for variable in ((job.get("variables") or {}).keys()):
					if variable == CI_IMAGE_VARIABLE:
						self.error(f"{where}: overrides {CI_IMAGE_VARIABLE} - every job must pull the same pinned image")

	def check_dockerfile_pins(self) -> None:
		path = self.repo / DOCKERFILE
		if not path.is_file():
			self.error(f"{DOCKERFILE}: file not found")
			return
		text = path.read_text(encoding="utf-8")
		for image in DOCKERFILE_FROM.findall(text):
			# `rust:${RUST_VERSION}` is the toolchain base the tag check versions; local stage names are not images.
			if "$" in image or ":" not in image:
				continue
			if not IMAGE_DIGEST.search(image):
				self.error(f"{DOCKERFILE}: FROM {image} is not pinned by digest")
		if not DOCKERFILE_RUST_BASE.search(text):
			self.error(f"{DOCKERFILE}: needs a `FROM rust:<version>@sha256:<digest>` base pinned by digest")
		nightly = DOCKERFILE_NIGHTLY_ARG.search(text)
		ebpf = self.repo / EBPF_TOOLCHAIN
		ebpf_channel = re.search(r'^\s*channel\s*=\s*"([^"]+)"', ebpf.read_text(encoding="utf-8"), re.MULTILINE) if ebpf.is_file() else None
		if nightly is None or not NIGHTLY_CHANNEL.match(nightly.group(1)):
			self.error(f"{DOCKERFILE}: needs `ARG NIGHTLY_TOOLCHAIN=nightly-YYYY-MM-DD` (a dated nightly, never a floating one)")
		elif ebpf_channel is None or ebpf_channel.group(1) != nightly.group(1):
			self.error(f"{DOCKERFILE}: NIGHTLY_TOOLCHAIN '{nightly.group(1)}' must equal the {EBPF_TOOLCHAIN} channel '{ebpf_channel.group(1) if ebpf_channel else 'missing'}'")
		for argument in DOCKERFILE_CHECKSUM_ARGS:
			if not re.search(rf"^ARG {argument}=[0-9a-f]{{64}}$", text, re.MULTILINE):
				self.error(f"{DOCKERFILE}: needs a hardcoded ARG {argument}=<sha256> (never the checksum from the download origin)")
		if ".tar.gz.sha256" in text:
			self.error(f"{DOCKERFILE}: downloads a .sha256 next to the artifact - hardcode the checksum instead")

	def check_ui_build_tag(self) -> None:
		variables = self.pipelines[0].config.get("variables", {}) if self.pipelines else {}
		declared = str(variables.get("UI_BUILD_TAG", ""))
		channel = self.toolchain_channel()
		if channel is None:
			self.error("rust-toolchain.toml: no channel")
			return
		tree = self.working_tree_hash("docker/ui-build")
		if tree is None:
			return
		expected = f"{channel}-{tree[:12]}"
		if declared != expected:
			self.error(f"UI_BUILD_TAG is '{declared}', docker/ui-build + rust-toolchain.toml give '{expected}' - run scripts/publish-ui-build-image to push the new image and update UI_BUILD_TAG and UI_BUILD_DIGEST in .gitlab/ci/templates.yml")

	def working_tree_hash(self, relative: str) -> str | None:
		"""Git tree hash `relative` will have once committed as it is now (what `git rev-parse HEAD:<dir>` gives CI)."""
		with tempfile.TemporaryDirectory() as scratch:
			env = {**os.environ, "GIT_INDEX_FILE": str(Path(scratch) / "index")}
			try:
				subprocess.run(["git", "add", "--", relative], cwd=self.repo, env=env, check=True, capture_output=True)
				result = subprocess.run(["git", "write-tree", f"--prefix={relative}/"], cwd=self.repo, env=env, check=True, capture_output=True, text=True)
			except (OSError, subprocess.CalledProcessError) as ex:
				self.error(f"cannot hash {relative} with git: {ex}")
				return None
			return result.stdout.strip()

	def check_script_syntax(self) -> None:
		scripts = sorted((self.repo / "scripts" / "ci").glob("*"))
		bash = self.find_bash()
		powershell = shutil.which("powershell.exe") or shutil.which("powershell")
		for script in scripts:
			relative = script.relative_to(self.repo).as_posix()
			if script.suffix == ".sh":
				if bash is None:
					self.error(f"{relative}: no bash found to syntax-check it")
					continue
				result = subprocess.run([bash, "-n", str(script)], capture_output=True, text=True)
				if result.returncode != 0:
					self.error(f"{relative}: bash -n failed: {result.stderr.strip()}")
			elif script.suffix == ".ps1":
				if powershell is None:
					print(f"note: {relative}: no Windows PowerShell here - parse check skipped", file=sys.stderr)
					continue
				command = (
					"$errors = $null; $tokens = $null; "
					f"[System.Management.Automation.Language.Parser]::ParseFile('{script}', [ref]$tokens, [ref]$errors) | Out-Null; "
					"if ($errors) { $errors | ForEach-Object { \"$($_.Extent.StartLineNumber): $($_.Message)\" }; exit 1 }"
				)
				result = subprocess.run([powershell, "-NoProfile", "-NonInteractive", "-Command", command], capture_output=True, text=True)
				if result.returncode != 0:
					self.error(f"{relative}: PowerShell parse errors: {result.stdout.strip()} {result.stderr.strip()}")

	@staticmethod
	def find_bash() -> str | None:
		for candidate in (r"C:\Program Files\Git\bin\bash.exe", r"C:\Program Files\Git\usr\bin\bash.exe"):
			if Path(candidate).is_file():
				return candidate
		return shutil.which("bash")

	def run(self, parse_scripts: bool) -> int:
		self.pipelines.append(self.load_pipeline(".gitlab-ci.yml"))
		index = 0
		while index < len(self.pipelines):
			self.check_pipeline(self.pipelines[index])
			index += 1
		self.check_ui_build_tag()
		self.check_lean_pipeline()
		self.check_build_gating()
		self.check_release_plan()
		self.check_schedule()
		self.check_timeouts_and_retry()
		self.check_signing_isolation()
		self.check_github_release()
		self.check_signer_build()
		self.check_release_caches()
		self.check_target_cache()
		self.check_full_history()
		self.check_image_pins()
		self.check_ci_image()
		self.check_dockerfile_pins()
		if parse_scripts:
			self.check_script_syntax()
		for pipeline in self.pipelines:
			jobs = [name for name in self.jobs(pipeline) if not name.startswith(".")]
			print(f"{pipeline.entry}: {len(pipeline.files)} file(s), {len(jobs)} job(s): {', '.join(jobs)}")
		if self.errors:
			for message in self.errors:
				print(f"ERROR: {message}", file=sys.stderr)
			print(f"{len(self.errors)} problem(s)", file=sys.stderr)
			return 1
		print("GitLab CI config OK")
		return 0


# endregion

# region Functions


def main() -> int:
	parser = argparse.ArgumentParser(description="Offline structural check of the GitLab CI configuration.")
	parser.add_argument("--repo", type=Path, default=Path(__file__).resolve().parents[2], help="repository root")
	parser.add_argument("--skip-parse", action="store_true", help="skip bash -n / PowerShell parse checks of scripts/ci")
	arguments = parser.parse_args()
	return CiConfigChecker(arguments.repo.resolve()).run(parse_scripts=not arguments.skip_parse)


if __name__ == "__main__":
	sys.exit(main())

# endregion
