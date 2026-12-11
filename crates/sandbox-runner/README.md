# Linux Landlock and native resource limits

Linux requires bubblewrap with user namespaces and Landlock ABI 3 or later.
A bundled static launcher applies Landlock after bubblewrap has mounted the
worktree and before the task environment or executable is loaded. The launcher
and its environment are staged outside the shared paths and mounted read-only.
Sandbox initialization failure prevents the task from starting.

Memory and task counts on Linux require a delegated cgroup v2 with the
`memory` and `pids` controllers enabled in `cgroup.subtree_control`.
Set `HILO_SANDBOX_CGROUP` in the Hilo host environment to that directory.
The host must be allowed to create task cgroups and move its children into
them. Start Hilo from a leaf sibling of the task cgroups so the delegated
parent can enable domain controllers. The pids budget counts threads and
bubblewrap processes as well as task processes. The memory budget includes
the whole cgroup and sets its swap allowance to zero.

On a systemd user session with delegated controllers, the following verifies
the cgroup limits in a temporary scope.

```sh
systemd-run --user --scope -p Delegate=yes --expand-environment=no sh -eu -c '
    group=/sys/fs/cgroup$(cut -d: -f3 /proc/self/cgroup)
    mkdir "$group/host"
    printf "0\n" > "$group/host/cgroup.procs"
    printf "+memory +pids\n" > "$group/cgroup.subtree_control"
    export HILO_SANDBOX_CGROUP="$group"
    cargo test -p sandbox-runner --test bubblewrap delegated_cgroup_bounds_descendants_and_is_removed -- --ignored
'
```

Linux and macOS support `ResourceLimits::max_file_bytes` as a per-file
ceiling. macOS rounds down to the nearest KiB. CPU time on those
platforms is per process and rounds up to whole seconds. Windows uses Job
Objects for aggregate CPU, memory and process-count limits. A filesystem-wide
quota is open. macOS continues to refuse per-sandbox memory and task counts.
