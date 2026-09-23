#!/usr/bin/env bash
# Shared bash library for the Linux packaging test scripts that need a real
# systemd instance (packaging/linux/test-matrix.sh and
# packaging/linux/scriptlet-upgrade-test.sh). Source it, do not execute it:
#
#     . "$(dirname "${BASH_SOURCE[0]}")/lib/docker-systemd.sh"
#
# Everything here is bash (not POSIX sh) on purpose - these are developer
# test drivers, not maintainer scripts. The scripts that ship inside the
# packages (agent/debian/*, agent/rpm/*, agent/scripts/common.sh) must stay
# POSIX sh; do not move any of this into them.

# Stop MSYS/Cygwin rewriting *container-side* paths in docker arguments:
# without this "-v C:\repo:/workspace:ro" becomes
# "-v C:\repo:C:/Program Files/Git/workspace:ro" and docker rejects it.
# Must be at file scope - setting it inside a function that callers invoke
# as $(...) would only export it into the command-substitution subshell.
export MSYS_NO_PATHCONV=1

# Repo root as Docker's `-v` wants it. Under MSYS/Cygwin bash (Git Bash on
# Windows) the CLI is the *Windows* docker.exe, which splits `-v` on ':' -
# `pwd -W`'s "C:/path" form therefore parses as a mount named "C". Only the
# backslash form from `cygpath -w` survives that parse, so use it.
arcane_repo_root() {
    if [[ "${OSTYPE:-}" == "msys" || "${OSTYPE:-}" == "cygwin" ]]; then
        cygpath -w "$(pwd)"
    else
        pwd
    fi
}

# Starts a detached, privileged "fake machine" container running systemd as
# PID 1 and waits for it to reach a running/degraded system state. A real
# PID 1 systemd is the point: `systemctl start`/`is-active`/`try-restart`
# only mean anything against one, and the whole upgrade-restart contract
# this suite exists to prove is expressed in those verbs.
#
#   docker_systemd_start <container-name> <image> [bootstrap-shell-command]
#
# The official debian:*/ubuntu:* base images ship no systemd at all, so
# there is no /sbin/init to be PID 1 - and it is too late to install one
# once the container is up, because PID 1 is already something else. The
# optional third argument is therefore run as PID 1 *before* exec'ing
# /sbin/init, so the init system is in place by the time systemd takes over
# (fedora/arch/opensuse images already carry systemd and need no bootstrap).
#
# Mounts the repo read-only at /workspace. Caller is responsible for
# `docker rm -f`.
docker_systemd_start() {
    local name="$1" image="$2" bootstrap="${3:-}"
    local -a init_cmd=(/sbin/init)
    if [[ -n "$bootstrap" ]]; then
        init_cmd=(bash -c "$bootstrap && exec /sbin/init")
    fi
    # The `-v /sys/fs/cgroup:/sys/fs/cgroup:rw` bind this used to carry is
    # deliberately gone: `--privileged --cgroupns=host` already gives the
    # container a writable cgroup2 mount, and under Docker Desktop the
    # daemon runs in its own Linux VM so the host has no /sys/fs/cgroup to
    # bind (from Git Bash the path is even rewritten to
    # C:\Program Files\Git\sys and `docker run` fails outright).
    local -a extra=()
    [[ -n "${ARCANE_DOCKER_RUN_ARGS:-}" ]] && read -r -a extra <<<"$ARCANE_DOCKER_RUN_ARGS"
    docker run -d --privileged --name "$name" \
        --tmpfs /tmp --tmpfs /run --tmpfs /run/lock \
        -v "${ARCANE_REPO_ROOT:?arcane_repo_root not captured into ARCANE_REPO_ROOT}:/workspace:ro" \
        --cgroupns=host \
        ${extra[@]+"${extra[@]}"} \
        "$image" "${init_cmd[@]}" >/dev/null
    # Wall-clock budget, not an iteration count: a bootstrap that has to
    # install systemd over the network dominates, and every `docker exec`
    # probe itself costs a fraction of a second on Windows.
    # NOTE: no `... | grep -q` here, deliberately. Callers run with
    # `set -o pipefail`, and `grep -q` exits at its first match, closing the
    # pipe under `docker exec`, which then dies of SIGPIPE (141) - pipefail
    # propagates that and the readiness test can NEVER succeed. Capture into
    # a variable and match instead.
    local deadline=$(( SECONDS + ${ARCANE_SYSTEMD_TIMEOUT:-600} )) state running
    while (( SECONDS < deadline )); do
        running="$(docker inspect -f '{{.State.Running}}' "$name" 2>/dev/null || true)"
        if [[ "$running" != "true" ]]; then
            echo "docker-systemd: $name exited during bootstrap" >&2
            docker logs --tail 40 "$name" >&2 || true
            return 1
        fi
        # is-system-running exits non-zero for every state but `running`
        # (including the `degraded` that a container boot normally reaches).
        state="$(docker exec "$name" systemctl is-system-running 2>/dev/null || true)"
        case "$state" in
            running | degraded) return 0 ;;
        esac
        sleep 2
    done
    echo "docker-systemd: $name did not reach a running systemd state in time" >&2
    docker logs "$name" >&2 || true
    return 1
}

# Echoes `systemctl is-active <unit>`'s word (active/inactive/failed/...).
# Never fails the caller: is-active exits non-zero for every state except
# active, which would abort an `set -e` script before it could compare.
docker_systemd_state() {
    local name="$1" unit="${2:-arcane-uplink-agent.service}"
    docker exec "$name" systemctl is-active "$unit" 2>/dev/null || true
}

# Asserts the unit's state, printing a labelled PASS/FAIL line.
#   docker_systemd_assert_state <container> <unit> <expected> <what>
docker_systemd_assert_state() {
    local name="$1" unit="$2" expected="$3" what="$4"
    local actual
    actual="$(docker_systemd_state "$name" "$unit")"
    if [[ "$actual" == "$expected" ]]; then
        echo "  ok   - $what: $unit is '$actual'"
        return 0
    fi
    echo "  FAIL - $what: $unit is '$actual', expected '$expected'" >&2
    docker exec "$name" systemctl status --no-pager --full "$unit" >&2 2>&1 || true
    return 1
}
