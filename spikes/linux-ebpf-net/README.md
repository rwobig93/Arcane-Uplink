# Spike 0-4: Linux eBPF network collection

Throwaway spike code for `temp/finished/0-4-spike-linux-ebpf-network.md`.
Results: `temp/research/spike-0-4-results.md`.

Two independent single-crate Cargo workspaces (see each crate's `Cargo.toml`
doc comment for why they're not unified or part of the root workspace):

- `netspike-ebpf/` - the `aya-ebpf` (no_std) BPF programs, dual-licensed
  `MIT OR GPL-2.0-only`.
- `netspike/` - the userspace loader (`aya` 0.14) that attaches them, polls
  the per-CPU byte map, runs the `sock_diag` comparison, resolves cgroup
  ids, and checks DNS varlink monitor feasibility.

## Build/run (Docker only - this only runs on Linux)

```sh
docker build -t netspike:latest .
docker run --rm --privileged --pid=host \
  -v netspike-cargo-registry:/usr/local/cargo/registry \
  -v netspike-target-ebpf:/workspace/netspike-ebpf/target \
  -v netspike-target-userspace:/workspace/netspike/target \
  netspike:latest build-and-run -- --duration-secs 60
```

Other `entrypoint.sh` subcommands: `build-ebpf`, `build-userspace`, `build`,
`test-cgroup` (fixture unit tests, no root needed), `check-btf`,
`dump-tracepoint-format`, `proc-self-cgroup`, `shell`.

## On a real host/VM (fills in the distro/kernel matrix)

```sh
sudo ./scripts/matrix.sh 60
```

See `temp/research/spike-0-4-results.md` for why this spike's own Docker
Desktop environment could only ever exercise one kernel (WSL2 6.6).
