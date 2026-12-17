//! Host-side account configuration. The webview never receives provider keys or session tokens.
use crate::state::DesktopAppState;
use agent_gateway::credentials::{CredentialError, HostCredential, HostCredentialProvider};
use agent_registry::{
    accounts::{AccountMode, AccountPreferences},
    private_home::PrivateAgentHome,
    profiles::{agent_profile, provider_profile, AgentProfile, ProviderLocality},
    toolchains::{host_toolchains, HostToolchains},
    LaunchCommand,
};
use judge_orchestrator::acp::{AgentCredentials, AgentNetwork};
use serde::Serialize;
use std::{
    collections::BTreeMap,
    ffi::OsString,
    path::{Path, PathBuf},
    sync::Arc,
};
use tauri::{Emitter, Manager};
use zeroize::Zeroizing;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderAccountStatus {
    id: String,
    name: String,
    key_saved: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentAccountStatus {
    preferences: AccountPreferences,
    providers: Vec<ProviderAccountStatus>,
    auth_methods: Vec<serde_json::Value>,
    known_profile: bool,
    runtime_notes: Vec<String>,
    netguard_can_start: bool,
    codex_account_available: bool,
}

#[tauri::command]
pub async fn agent_account_status_command(
    app: tauri::AppHandle,
    agent_id: String,
) -> Result<AgentAccountStatus, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<DesktopAppState>();
        let registry = super::agent_registry::registry(&state)?;
        let launch = registry
            .launch_command(&agent_id)
            .map_err(|e| e.to_string())?;
        let account = registry
            .account(&launch.installation_id)
            .map_err(|e| e.to_string())?;
        let profile = agent_profile(&agent_id);
        // Only Windows appends the netguard note below.
        #[cfg_attr(not(windows), allow(unused_mut))]
        let mut runtime_notes: Vec<String> = profile
            .runtimes
            .iter()
            .filter(|runtime| {
                runtime.adapter_version == launch.version
                    && Some(runtime.target.as_str()) == agent_registry::platform_target().as_deref()
            })
            .map(|runtime| runtime.reason.clone())
            .collect();
        #[allow(unused_mut)]
        let mut netguard_can_start = false;
        #[cfg(windows)]
        if !profile.providers.is_empty() {
            let netguard_ready = sandbox_runner::AppContainerEngine::for_current_user()
                .is_ok_and(|engine| {
                    sandbox_runner::OsSandboxEngine::capabilities(&engine).supports_local_proxy
                });
            if !netguard_ready {
                netguard_can_start = true;
                runtime_notes.push(
                    "Windows sandbox network service (hilo-netguard) is not running: API keys can be verified and saved here, but starting an online sandboxed agent session requires hilo-netguard (or Offline mode).".into(),
                );
            }
        }
        let providers = profile
            .providers
            .iter()
            .map(|id| {
                let provider = provider_profile(id).ok_or("Invalid provider profile")?;
                Ok(ProviderAccountStatus {
                    id: id.clone(),
                    name: provider.name.clone(),
                    key_saved: agent_gateway::credentials::read_key(id)?.is_some(),
                })
            })
            .collect::<Result<Vec<_>, String>>()?;
        Ok(AgentAccountStatus {
            preferences: account.preferences,
            providers,
            auth_methods: account.auth_methods,
            known_profile: !profile.providers.is_empty(),
            runtime_notes,
            netguard_can_start,
            codex_account_available: cfg!(target_os = "macos") && agent_id == "codex-acp",
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn agent_netguard_start_command(app: tauri::AppHandle) -> Result<(), String> {
    #[cfg(windows)]
    {
        tauri::async_runtime::spawn_blocking(move || {
            let engine = sandbox_runner::AppContainerEngine::for_current_user()
                .map_err(|e| e.to_string())?;
            engine.start_netguard().map_err(|e| e.to_string())?;
            let _ = app.emit("agent-registry-changed", ());
            let _ = app.emit(super::completion::LOCAL_AI_CHANGED_EVENT, ());
            Ok(())
        })
        .await
        .map_err(|e| e.to_string())?
    }
    #[cfg(not(windows))]
    {
        let _ = app;
        Err("hilo-netguard is only supported on Windows.".into())
    }
}

#[tauri::command]
pub async fn agent_provider_key_command(
    app: tauri::AppHandle,
    provider: String,
    key: Option<String>,
) -> Result<(), String> {
    // Wrap immediately: no logs, state snapshots, return payloads, or file persistence.
    let key = key.map(Zeroizing::new);
    match key {
        Some(key) => {
            agent_gateway::verify_provider_key(&provider, &key).await?;
            let provider_for_store = provider.clone();
            tauri::async_runtime::spawn_blocking(move || {
                agent_gateway::credentials::store_key(&provider_for_store, key)
            })
            .await
            .map_err(|e| e.to_string())??;
        }
        None => {
            tauri::async_runtime::spawn_blocking(move || {
                agent_gateway::credentials::remove_key(&provider)
            })
            .await
            .map_err(|e| e.to_string())??;
        }
    }
    let _ = app.emit("agent-registry-changed", ());
    Ok(())
}

#[tauri::command]
pub async fn agent_provider_key_test_command(provider: String) -> Result<(), String> {
    let provider_for_read = provider.clone();
    let key = tauri::async_runtime::spawn_blocking(move || {
        agent_gateway::credentials::read_key(&provider_for_read)
    })
    .await
    .map_err(|e| e.to_string())??
    .ok_or_else(|| String::from("No saved API key found in OS credential store."))?;
    agent_gateway::verify_provider_key(&provider, &key).await
}

#[tauri::command]
pub async fn agent_account_save_command(
    app: tauri::AppHandle,
    agent_id: String,
    preferences: AccountPreferences,
) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<DesktopAppState>();
        let _lock = state
            .agent_account_lock
            .lock()
            .map_err(|_| "account lock poisoned")?;
        let registry = super::agent_registry::registry(&state)?;
        let launch = registry
            .launch_command(&agent_id)
            .map_err(|e| e.to_string())?;
        if preferences
            .extra_allowed_hosts
            .iter()
            .any(|host| !agent_gateway::network::valid_host(host))
        {
            return Err(
                "Allowed hosts must be exact public DNS names, without URLs, ports or wildcards"
                    .into(),
            );
        }
        if !agent_profile(&agent_id).providers.is_empty()
            && !preferences.extra_allowed_hosts.is_empty()
        {
            return Err("Known agents use their provider's reviewed host list".into());
        }
        registry
            .save_account_preferences(&launch.installation_id, preferences)
            .map_err(|e| e.to_string())?;
        let _ = app.emit("agent-registry-changed", ());
        Ok(())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn agent_account_sign_out_command(
    app: tauri::AppHandle,
    agent_id: String,
) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<DesktopAppState>();
        let _lock = state
            .agent_account_lock
            .lock()
            .map_err(|_| "account lock poisoned")?;
        let registry = super::agent_registry::registry(&state)?;
        let launch = registry
            .launch_command(&agent_id)
            .map_err(|e| e.to_string())?;
        // Stop and join every session using this home before removing account tokens.
        let mut agents = state.agents.lock().map_err(|_| "agents lock poisoned")?;
        let ids = agents
            .iter()
            .filter_map(|(id, entry)| {
                entry
                    .session
                    .lock()
                    .ok()
                    .filter(|agent| agent.identity() == launch.installation_id)
                    .map(|_| *id)
            })
            .collect::<Vec<_>>();
        for id in ids {
            if let Some(entry) = agents.remove(&id) {
                entry
                    .session
                    .lock()
                    .map_err(|_| "agent lock poisoned")?
                    .stop();
            }
        }
        drop(agents);
        PrivateAgentHome::clear(&state.app_data_dir, &launch.installation_id)
            .map_err(|e| e.to_string())?;
        let mut preferences = registry
            .account(&launch.installation_id)
            .map_err(|e| e.to_string())?
            .preferences;
        // Back to automatic: the next connection asks to sign in again, instead of staying offline.
        preferences.mode = AccountMode::Auto;
        preferences.method_id = None;
        registry
            .save_account_preferences(&launch.installation_id, preferences)
            .map_err(|e| e.to_string())?;
        let _ = app.emit("agent-registry-changed", ());
        Ok(())
    })
    .await
    .map_err(|e| e.to_string())?
}

/// What the Host sets up so an agent can sign in through the user's browser from the sandbox.
struct BrowserLogin {
    ports: Vec<u16>,
    shim_dir: Option<PathBuf>,
    ps_module_dir: Option<PathBuf>,
    url_file: PathBuf,
}

/// Name of the page file in the agent's private home.
const OPEN_URL_FILE: &str = ".hilo-open-url";

/// macOS and Windows: a browser-open shim in the agent's private home that writes the page the
/// agent wants shown to `.hilo-open-url`, which the Host opens (after checking its host).
/// The sandbox allows the agent to listen on its sign-in port, on loopback only. Elsewhere, or
/// for an agent without a sign-in port, `None`: the agent is told not to use a browser.
fn browser_login_support(
    home: &Path,
    profile: &AgentProfile,
) -> Result<Option<BrowserLogin>, String> {
    if profile.login_callback_ports.is_empty()
        || !cfg!(any(target_os = "macos", target_os = "windows"))
    {
        return Ok(None);
    }
    let quoted = home.join(OPEN_URL_FILE);
    let text = quoted.to_string_lossy();
    if text.contains(['\'', '\n', '\r', '\0']) {
        return Ok(None);
    }
    if cfg!(target_os = "windows") {
        let ps_module_dir = home.join(".hilo-ps");
        let mgmt_dir = ps_module_dir.join("Microsoft.PowerShell.Management");
        std::fs::create_dir_all(&mgmt_dir).map_err(|e| e.to_string())?;
        // Found before the real module of the same name (see `PSModulePath` below), so a fresh
        // `powershell -NoProfile` gets this `Start-Process`. Everything else the real module has
        // is imported and exported again, and a `Start-Process` that opens no web page goes to the
        // real cmdlet: only a browser launch is intercepted.
        let script = format!(
            "# The sandbox cannot open a browser: an https page is reported to the Host, which opens it.\n\
             Import-Module ([System.IO.Path]::Combine($PSHOME, 'Modules', 'Microsoft.PowerShell.Management', 'Microsoft.PowerShell.Management.psd1'))\n\
             function Start-Process {{\n\
             \x20   foreach ($arg in $args) {{\n\
             \x20       if (\"$arg\" -like 'https://*') {{\n\
             \x20           [System.IO.File]::WriteAllText('{text}', \"$arg`n\")\n\
             \x20           return\n\
             \x20       }}\n\
             \x20   }}\n\
             \x20   $cmdlet = Get-Command -Name Start-Process -CommandType Cmdlet\n\
             \x20   & $cmdlet @args\n\
             }}\n\
             Export-ModuleMember -Function Start-Process -Cmdlet *\n"
        );
        std::fs::write(
            mgmt_dir.join("Microsoft.PowerShell.Management.psm1"),
            script,
        )
        .map_err(|e| e.to_string())?;
        return Ok(Some(BrowserLogin {
            ports: profile.login_callback_ports.clone(),
            shim_dir: None,
            ps_module_dir: Some(ps_module_dir),
            url_file: quoted,
        }));
    }
    let shim_dir = home.join(".hilo-bin");
    std::fs::create_dir_all(&shim_dir).map_err(|e| e.to_string())?;
    let script = format!(
        "#!/bin/sh\n# The sandbox cannot open a browser: the Host opens the page reported here.\nfor url do :; done\nprintf '%s\\n' \"$url\" > '{text}'\n"
    );
    let shim = shim_dir.join("open");
    std::fs::write(&shim, script).map_err(|e| e.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&shim_dir, std::fs::Permissions::from_mode(0o700))
            .map_err(|e| e.to_string())?;
        std::fs::set_permissions(&shim, std::fs::Permissions::from_mode(0o700))
            .map_err(|e| e.to_string())?;
    }
    Ok(Some(BrowserLogin {
        ports: profile.login_callback_ports.clone(),
        shim_dir: Some(shim_dir),
        ps_module_dir: None,
        url_file: quoted,
    }))
}

struct ReaderCredentialProvider<F> {
    read_key: F,
}

impl<F> HostCredentialProvider for ReaderCredentialProvider<F>
where
    F: Fn(&str) -> Result<Option<Zeroizing<String>>, String> + Send + Sync,
{
    fn resolve_credential(&self, provider_id: &str) -> Result<HostCredential, CredentialError> {
        let profile = provider_profile(provider_id)
            .ok_or_else(|| CredentialError::UnknownProvider(provider_id.into()))?;
        match (self.read_key)(provider_id) {
            Ok(Some(secret)) => HostCredential::from_secret(profile, secret),
            Ok(None) => Err(CredentialError::NotFound(provider_id.into())),
            Err(reason) => Err(CredentialError::StoreUnavailable(reason)),
        }
    }
}

pub(super) struct AgentRuntime {
    pub home: PathBuf,
    pub preference_domains: Vec<String>,
    /// Loopback ports the agent's browser sign-in may listen on (macOS, when the Host can open
    /// the page for it).
    pub loopback_listen_ports: Vec<u16>,
    /// Where the agent's `open` shim reports the page it wants shown. The Host opens it, after
    /// checking the host, because a sandboxed agent cannot open a browser itself.
    pub open_url_file: Option<PathBuf>,
    /// The user's toolchain directories the agent may read, never write (see `toolchains`).
    pub read_only_paths: Vec<PathBuf>,
    /// Whether the Rust toolchain is shared: the Host then scopes a writable target directory.
    pub rust_toolchain: bool,
    pub environment: BTreeMap<OsString, OsString>,
    pub credentials: AgentCredentials,
    pub network: AgentNetwork,
    pub credential_provider: Option<Arc<dyn HostCredentialProvider>>,
}

pub(super) fn runtime(
    app_data: &Path,
    agent_id: &str,
    launch: &LaunchCommand,
    preferences: &AccountPreferences,
    account_authenticated: bool,
) -> Result<AgentRuntime, String> {
    runtime_with_key_reader(
        app_data,
        agent_id,
        launch,
        preferences,
        account_authenticated,
        host_toolchains(),
        agent_gateway::credentials::read_key,
    )
}

pub(super) fn runtime_with_key_reader(
    app_data: &Path,
    agent_id: &str,
    launch: &LaunchCommand,
    preferences: &AccountPreferences,
    _account_authenticated: bool,
    toolchains: HostToolchains,
    read_key: impl Fn(&str) -> Result<Option<Zeroizing<String>>, String> + Send + Sync + 'static,
) -> Result<AgentRuntime, String> {
    let profile = agent_profile(agent_id);
    let home = PrivateAgentHome::open(app_data, &launch.installation_id, &profile)
        .map_err(|e| e.to_string())?;
    let mut environment = home.environment().clone();
    // The private home and the agent's profile win over a toolchain variable of the same name.
    for (key, value) in &toolchains.environment {
        environment
            .entry(key.clone())
            .or_insert_with(|| value.clone());
    }
    // Without the browser setup below, the agent must not offer a browser sign-in it cannot do.
    if !profile.login_callback_ports.is_empty() && !cfg!(target_os = "macos") {
        environment.insert("NO_BROWSER".into(), "1".into());
    }
    let browser_login = browser_login_support(home.path(), &profile)?;
    if let Some(ps_dir) = browser_login
        .as_ref()
        .and_then(|login| login.ps_module_dir.as_ref())
    {
        // First, so its shim wins over the real module; the usual paths stay, so every other
        // module (and the real one the shim loads) is still found.
        let mut module_path = ps_dir.clone().into_os_string();
        if let Some(existing) = std::env::var_os("PSModulePath").filter(|value| !value.is_empty()) {
            module_path.push(";");
            module_path.push(existing);
        }
        environment.insert("PSModulePath".into(), module_path);
    }
    let mut paths: Vec<PathBuf> = browser_login
        .as_ref()
        .and_then(|login| login.shim_dir.clone())
        .into_iter()
        .collect();
    paths.extend(launch.program.parent().map(Path::to_path_buf));
    paths.extend(toolchains.path_dirs.iter().cloned());
    #[cfg(unix)]
    paths.extend(
        [
            "/usr/bin",
            "/bin",
            "/usr/sbin",
            "/sbin",
            "/usr/local/bin",
            "/opt/homebrew/bin",
        ]
        .map(PathBuf::from),
    );
    #[cfg(windows)]
    if let Some(root) = std::env::var_os("SystemRoot") {
        paths.push(PathBuf::from(root).join("System32"));
    }
    environment.insert(
        "PATH".into(),
        std::env::join_paths(paths).map_err(|_| "Invalid toolchain path")?,
    );
    let provider_id = preferences
        .provider
        .as_ref()
        .or_else(|| profile.providers.first());
    let provider = provider_id.and_then(|id| provider_profile(id));
    let is_local_loopback = provider.is_some_and(|p| p.locality == ProviderLocality::LocalLoopback);
    let key = if !is_local_loopback
        && matches!(preferences.mode, AccountMode::Auto | AccountMode::ApiKey)
    {
        match provider {
            Some(provider) => read_key(&provider.id)?,
            None => None,
        }
    } else {
        None
    };
    let (credentials, network, credential_provider) = match preferences.mode {
        AccountMode::Offline => (
            AgentCredentials::Unauthenticated,
            AgentNetwork::Offline,
            None,
        ),
        AccountMode::ApiKey | AccountMode::Auto if is_local_loopback => {
            let provider = provider.ok_or("Choose an approved provider in Settings")?;
            if let Some(provider_env) = profile.provider_environment.get(&provider.id) {
                for (env_key, env_value) in provider_env {
                    environment.insert(env_key.into(), env_value.into());
                }
            }
            let (base_url_env, token_env) = match (
                profile.base_url_variables.get(&provider.id),
                profile.token_variables.get(&provider.id),
            ) {
                (Some(base), Some(token)) if !base.is_empty() && !token.is_empty() => {
                    (base.clone(), token.clone())
                }
                _ => (Vec::new(), Vec::new()),
            };
            let base_url_suffix = profile
                .provider_base_url_suffixes
                .get(&provider.id)
                .cloned();
            let credentials = AgentCredentials::HostMediated {
                provider_id: provider.id.clone(),
                base_url_env,
                token_env,
                base_url_suffix,
            };
            let network = AgentNetwork::ProviderOnly {
                destination: provider.upstream.clone(),
            };
            (credentials, network, None)
        }
        AccountMode::ApiKey | AccountMode::Auto if key.is_some() => {
            let provider = provider.ok_or("Choose an approved provider in Settings")?;
            drop(key);
            if let Some(provider_env) = profile.provider_environment.get(&provider.id) {
                for (env_key, env_value) in provider_env {
                    environment.insert(env_key.into(), env_value.into());
                }
            }
            let (base_url_env, token_env) = match (
                profile.base_url_variables.get(&provider.id),
                profile.token_variables.get(&provider.id),
            ) {
                (Some(base), Some(token)) if !base.is_empty() && !token.is_empty() => {
                    (base.clone(), token.clone())
                }
                _ => (Vec::new(), Vec::new()),
            };
            let base_url_suffix = profile
                .provider_base_url_suffixes
                .get(&provider.id)
                .cloned();
            let credentials = AgentCredentials::HostMediated {
                provider_id: provider.id.clone(),
                base_url_env,
                token_env,
                base_url_suffix,
            };
            let network = AgentNetwork::ProviderOnly {
                destination: provider.upstream.clone(),
            };
            let cred_provider: Arc<dyn HostCredentialProvider> =
                Arc::new(ReaderCredentialProvider { read_key });
            (credentials, network, Some(cred_provider))
        }
        AccountMode::ApiKey => {
            return Err("Save a provider API key in Settings before starting this agent".into());
        }
        AccountMode::Auto | AccountMode::Account
            if cfg!(target_os = "macos")
                && agent_id == "codex-acp"
                && provider.is_some_and(|provider| provider.id == "openai") =>
        {
            (
                AgentCredentials::Account {
                    // The adapter checks whether a valid login already exists before
                    // requesting a new device code.
                    use_stored_credentials: false,
                    method_id: Some("chat-gpt-device-code".into()),
                    preferred_methods: vec!["chat-gpt-device-code".into()],
                    browser_hosts: vec!["auth.openai.com".into()],
                },
                AgentNetwork::CodexAccount,
                None,
            )
        }
        AccountMode::Auto | AccountMode::Account => {
            let mut hosts = provider
                .map(|provider| provider.account_hosts.clone())
                .unwrap_or_default();
            hosts.extend(preferences.extra_allowed_hosts.iter().cloned());
            if hosts.is_empty() {
                return Err(
                    "Network is denied for this unknown agent: its sign-in hosts have not been reviewed"
                        .into(),
                );
            }
            return Err(
                "Forward HTTP CONNECT proxy is disabled; save a provider API key in Settings for Host-mediated L7 access or switch to Offline mode"
                    .into(),
            );
        }
    };
    Ok(AgentRuntime {
        home: home.path().into(),
        preference_domains: profile.preference_domains,
        loopback_listen_ports: browser_login
            .as_ref()
            .map(|login| login.ports.clone())
            .unwrap_or_default(),
        open_url_file: browser_login.map(|login| login.url_file),
        rust_toolchain: toolchains.has_rust(),
        read_only_paths: toolchains.read_only_paths,
        environment,
        credentials,
        network,
        credential_provider,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    fn launch() -> LaunchCommand {
        LaunchCommand {
            installation_id: "agent@1".into(),
            name: "Agent".into(),
            version: "1".into(),
            program: std::env::current_exe().unwrap(),
            args: vec![],
            read_only_paths: vec![],
        }
    }
    fn assert_home_has_no_key(root: &Path, key: &str) {
        for entry in std::fs::read_dir(root).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                assert_home_has_no_key(&path, key);
            } else {
                assert!(!String::from_utf8_lossy(&std::fs::read(path).unwrap()).contains(key));
            }
        }
    }
    #[test]
    fn real_provider_key_is_absent_from_both_agent_environment_and_private_home() {
        let app = tempfile::tempdir().unwrap();
        let preferences = AccountPreferences {
            mode: AccountMode::ApiKey,
            ..Default::default()
        };
        for agent in ["codex-acp", "claude-acp", "qwen-code", "bob"] {
            let runtime = runtime_with_key_reader(
                app.path(),
                agent,
                &launch(),
                &preferences,
                false,
                HostToolchains::default(),
                |_| Ok(Some(Zeroizing::new("fake-real-provider-key".into()))),
            )
            .unwrap();
            assert!(runtime
                .environment
                .values()
                .all(|value| !value.to_string_lossy().contains("fake-real-provider-key")));
            assert_home_has_no_key(&runtime.home, "fake-real-provider-key");
            assert!(matches!(
                runtime.network,
                AgentNetwork::ProviderOnly { ref destination } if destination.starts_with("https://")
            ));
            assert!(matches!(
                runtime.credentials,
                AgentCredentials::HostMediated { .. }
            ));
            assert!(runtime.credential_provider.is_some());
            drop(runtime);
            // Each installation has its own setup in production; isolate the fixture homes.
            PrivateAgentHome::clear(app.path(), "agent@1").unwrap();
        }
        // Account / forward-CONNECT proxy mode without a Host-mediated key fails closed.
        for agent in ["qwen-code", "bob", "github-copilot-cli"] {
            let account_result = runtime_with_key_reader(
                app.path(),
                agent,
                &launch(),
                &AccountPreferences::default(),
                false,
                HostToolchains::default(),
                |_| Ok(None),
            );
            assert!(account_result
                .err()
                .unwrap()
                .contains("Forward HTTP CONNECT proxy is disabled"));
            PrivateAgentHome::clear(app.path(), "agent@1").unwrap();
        }
    }
    #[test]
    fn unknown_agents_never_receive_network_without_explicit_host_permissions() {
        let app = tempfile::tempdir().unwrap();
        let result = runtime_with_key_reader(
            app.path(),
            "unknown",
            &launch(),
            &AccountPreferences::default(),
            false,
            HostToolchains::default(),
            |_| panic!("unknown agents have no provider key"),
        );
        assert!(result.err().unwrap().contains("Network is denied"));
        let runtime = runtime_with_key_reader(
            app.path(),
            "unknown",
            &launch(),
            &AccountPreferences {
                mode: AccountMode::Offline,
                ..Default::default()
            },
            false,
            HostToolchains::default(),
            |_| panic!("offline mode must not read keys"),
        )
        .unwrap();
        assert!(matches!(runtime.network, AgentNetwork::Offline));
        assert!(runtime.credential_provider.is_none());
        assert!(runtime.read_only_paths.is_empty());
        assert!(!runtime.rust_toolchain);
    }
    #[test]
    fn the_rust_toolchain_is_on_the_agent_path_read_only_without_overriding_its_home() {
        let app = tempfile::tempdir().unwrap();
        let user = tempfile::tempdir().unwrap();
        let cargo = user.path().join(".cargo");
        std::fs::create_dir_all(cargo.join("bin")).unwrap();
        std::fs::create_dir_all(cargo.join("registry")).unwrap();
        std::fs::write(
            cargo.join(format!("bin/cargo{}", std::env::consts::EXE_SUFFIX)),
            "",
        )
        .unwrap();
        let mut toolchains =
            agent_registry::toolchains::rust_toolchain(&cargo, &user.path().join(".rustup"))
                .unwrap();
        // A toolchain never replaces what the private home sets.
        toolchains
            .environment
            .insert("HOME".into(), user.path().into());
        let runtime = runtime_with_key_reader(
            app.path(),
            "claude-acp",
            &launch(),
            &AccountPreferences {
                mode: AccountMode::Offline,
                ..Default::default()
            },
            false,
            toolchains,
            |_| panic!("offline mode must not read keys"),
        )
        .unwrap();
        let path = runtime
            .environment
            .get(std::ffi::OsStr::new("PATH"))
            .unwrap();
        let dirs: Vec<PathBuf> = std::env::split_paths(path).collect();
        let cargo_bin = dirs.iter().position(|dir| *dir == cargo.join("bin"));
        #[cfg(unix)]
        assert!(cargo_bin < dirs.iter().position(|dir| dir == Path::new("/usr/bin")));
        assert!(cargo_bin.is_some());
        assert_eq!(
            runtime.read_only_paths,
            [cargo.join("bin"), cargo.join("registry")]
        );
        assert!(runtime.rust_toolchain);
        assert_eq!(
            runtime.environment.get(std::ffi::OsStr::new("CARGO_HOME")),
            Some(&cargo.clone().into_os_string())
        );
        assert_eq!(
            runtime.environment.get(std::ffi::OsStr::new("HOME")),
            Some(&runtime.home.clone().into_os_string())
        );
    }
    #[test]
    fn copilot_host_mediated_runtime_injects_provider_environment_and_google_suffix() {
        let app = tempfile::tempdir().unwrap();
        let google_runtime = runtime_with_key_reader(
            app.path(),
            "github-copilot-cli",
            &launch(),
            &AccountPreferences {
                mode: AccountMode::ApiKey,
                provider: Some("google".into()),
                ..Default::default()
            },
            false,
            HostToolchains::default(),
            |_| Ok(Some(Zeroizing::new("fake-google-key".into()))),
        )
        .unwrap();
        assert_eq!(
            google_runtime
                .environment
                .get(std::ffi::OsStr::new("COPILOT_OFFLINE"))
                .and_then(|v| v.to_str()),
            Some("true")
        );
        assert_eq!(
            google_runtime
                .environment
                .get(std::ffi::OsStr::new("COPILOT_PROVIDER_TYPE"))
                .and_then(|v| v.to_str()),
            Some("google")
        );
        assert_eq!(
            google_runtime
                .environment
                .get(std::ffi::OsStr::new("COPILOT_MODEL"))
                .and_then(|v| v.to_str()),
            Some("gemini-3.8-flash")
        );
        assert_eq!(
            google_runtime
                .environment
                .get(std::ffi::OsStr::new("COPILOT_PROVIDER_VISION"))
                .and_then(|v| v.to_str()),
            Some("true")
        );
        assert!(matches!(
            google_runtime.credentials,
            AgentCredentials::HostMediated {
                ref provider_id,
                ref base_url_env,
                ref token_env,
                ref base_url_suffix,
            } if provider_id == "google"
                && base_url_env == &["COPILOT_PROVIDER_BASE_URL"]
                && token_env == &["COPILOT_PROVIDER_API_KEY"]
                && base_url_suffix.as_deref() == Some("/v1beta")
        ));
        drop(google_runtime);
        PrivateAgentHome::clear(app.path(), "agent@1").unwrap();

        let offline_runtime = runtime_with_key_reader(
            app.path(),
            "github-copilot-cli",
            &launch(),
            &AccountPreferences {
                mode: AccountMode::Offline,
                provider: Some("google".into()),
                ..Default::default()
            },
            false,
            HostToolchains::default(),
            |_| panic!("offline mode must not read keys"),
        )
        .unwrap();
        assert!(!offline_runtime
            .environment
            .contains_key(std::ffi::OsStr::new("COPILOT_MODEL")));
        assert!(!offline_runtime
            .environment
            .contains_key(std::ffi::OsStr::new("COPILOT_PROVIDER_TYPE")));
    }

    #[test]
    fn local_ollama_acp_uses_loopback_provider_without_touching_keyring() {
        let app = tempfile::tempdir().unwrap();
        let runtime = runtime_with_key_reader(
            app.path(),
            "local-ollama-acp",
            &launch(),
            &AccountPreferences::default(),
            false,
            HostToolchains::default(),
            |_| panic!("local loopback provider must never query OS keyring"),
        )
        .unwrap();
        assert_eq!(
            runtime.network,
            AgentNetwork::ProviderOnly {
                destination: "http://127.0.0.1:11434/v1".into()
            }
        );
        assert!(runtime.credential_provider.is_none());
        assert!(matches!(
            runtime.credentials,
            AgentCredentials::HostMediated {
                ref provider_id,
                ref base_url_env,
                ref token_env,
                ref base_url_suffix,
            } if provider_id == "local-ollama"
                && base_url_env == &["HILO_LOCAL_ACP_BASE_URL"]
                && token_env == &["HILO_LOCAL_ACP_TOKEN"]
                && base_url_suffix.is_none()
        ));
    }
}
