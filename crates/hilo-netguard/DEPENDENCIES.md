# hilo-netguard dependency & unsafe review (LOT 14-C)

`hilo-netguard` is a minimal, standalone Windows Filtering Platform (WFP) micro-service crate.
It contains **no** HTTP parser, **no** JSON/text serializer (`serde` is forbidden here), **no**
async runtime, and **never** accesses task worktrees or API credentials.

Its fixed-size binary wire codec (`src/protocol.rs`, 88-byte requests / 20-byte responses) carries
`#[forbid(unsafe_code)]` and compiles on every OS. Win32 FFI modules (`#[cfg(windows)]`) require
`// SAFETY:` documentation on every `unsafe` block and `# Safety` sections on any `unsafe fn`.

## `windows-sys = 0.61.2`

Exact lockfile-pinned crate (`ae137229bcbd6cdf0f7b80a31df61766145077ddf49416a728b02cb3921ff3fc`),
introducing zero external crates beyond existing workspace bindings.

## Approved Win32 API surface

| Subsystem | Functions |
|---|---|
| Named Pipe IPC & DACL | `ConvertStringSecurityDescriptorToSecurityDescriptorW`, `CreateNamedPipeW`, `ConnectNamedPipe`, `DisconnectNamedPipe`, `WaitNamedPipeW`, `ReadFile`, `WriteFile`, `FlushFileBuffers`, `LocalFree` |
| Client identity & Authenticode | `GetNamedPipeClientProcessId`, `OpenProcess`, `OpenProcessToken`, `GetTokenInformation`, `QueryFullProcessImageNameW`, `WinVerifyTrust` |
| SID validation | `IsValidSid`, `GetLengthSid`, `GetSidIdentifierAuthority`, `GetSidSubAuthorityCount`, `GetSidSubAuthority`, `EqualSid` |
| Loopback TCP ownership | `GetExtendedTcpTable` (`AF_INET`, `TCP_TABLE_OWNER_PID_LISTENER`) |
| Dynamic WFP locking | `FwpmEngineOpen0` (`FWPM_SESSION_FLAG_DYNAMIC`), `FwpmEngineClose0`, `FwpmTransactionBegin0`, `FwpmTransactionCommit0`, `FwpmTransactionAbort0`, `FwpmSubLayerAdd0`, `FwpmFilterAdd0`, `FwpmFilterDeleteById0` |
| AppContainer `LoopbackExempt` & purge | `NetworkIsolationGetAppContainerConfig`, `NetworkIsolationSetAppContainerConfig`, `NetworkIsolationEnumAppContainers`, `NetworkIsolationFreeAppContainers`, `GetProcessHeap`, `HeapFree` |
| Host PID death watcher & SCM | `CreateEventW`, `SetEvent`, `WaitForSingleObject`, `WaitForMultipleObjects`, `GetExitCodeProcess`, `CloseHandle`, `StartServiceCtrlDispatcherW`, `RegisterServiceCtrlHandlerExW`, `SetServiceStatus`, `OpenSCManagerW`, `OpenServiceW`, `CreateServiceW`, `ChangeServiceConfigW`, `StartServiceW`, `QueryServiceStatus`, `CloseServiceHandle` |
| Explicit UAC elevation | `ShellExecuteExW` (`"runas"`, `SEE_MASK_NOCLOSEPROCESS \| SEE_MASK_NOASYNC`) |
