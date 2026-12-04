//! Generic ACP v1 authentication negotiation. Provider and agent knowledge comes from the Host.
use super::protocol::{bad, AcpError};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;

#[derive(Clone, Default)]
pub enum AgentCredentials {
    #[default]
    Unauthenticated,
    /// Host-mediated L7 authentication: the Host resolves the real secret through
    /// `HostCredentialProvider` and injects only the local loopback URL and ephemeral
    /// `ProxyBearerToken` into the session.
    HostMediated {
        provider_id: String,
        /// Reviewed env variable names from `AgentProfile::base_url_variables`.
        base_url_env: Vec<String>,
        /// Reviewed env variable names from `AgentProfile::token_variables`.
        token_env: Vec<String>,
        /// Reviewed path suffix appended to the session gateway base URL (e.g. `"/v1beta"`).
        base_url_suffix: Option<String>,
    },
    Gateway {
        protocol: String,
        base_url: String,
        headers: BTreeMap<String, String>,
        provider_name: String,
        /// A reviewed profile has already configured the base URL and session-token env.
        environment_fallback: bool,
    },
    Account {
        use_stored_credentials: bool,
        method_id: Option<String>,
        preferred_methods: Vec<String>,
        browser_hosts: Vec<String>,
    },
}

pub(crate) fn valid_gateway_env_name(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= 128
        && key
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
        && !key.starts_with("LD_")
        && !key.starts_with("DYLD_")
        && !key.contains("PROXY")
        && !key.contains("CERT")
        && ![
            "PATH",
            "HOME",
            "USERPROFILE",
            "APPDATA",
            "LOCALAPPDATA",
            "ENV",
            "BASH_ENV",
            "ZDOTDIR",
            "SHELL",
            "NODE_OPTIONS",
            "NODE_PATH",
            "PYTHONPATH",
            "PYTHONHOME",
            "PERL5LIB",
            "RUBYOPT",
            "RUBYLIB",
            "GIT_CONFIG",
            "GIT_CONFIG_SYSTEM",
            "GIT_CONFIG_GLOBAL",
            "TMP",
            "TEMP",
            "TMPDIR",
        ]
        .contains(&key)
}

pub(crate) fn valid_gateway_base_url_suffix(suffix: &str) -> bool {
    if suffix.is_empty()
        || suffix.len() > 128
        || !suffix.starts_with('/')
        || suffix.ends_with('/')
        || suffix.contains("//")
        || !suffix.bytes().all(|b| b.is_ascii_graphic())
        || suffix.contains(['\\', '?', '#', '@', '\0'])
    {
        return false;
    }
    if suffix
        .split('/')
        .skip(1)
        .any(|seg| seg.is_empty() || seg == "." || seg == "..")
    {
        return false;
    }
    let lower = suffix.to_ascii_lowercase();
    !(lower.contains("%2e")
        || lower.contains("%2f")
        || lower.contains("%5c")
        || lower.contains("%00"))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthMethod {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default, rename = "type")]
    pub kind: Option<String>,
    #[serde(default, rename = "_meta")]
    pub meta: Value,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
}

pub(crate) enum AuthenticationPlan {
    Skip,
    Request(Value),
    Terminal(AuthMethod),
}

pub(crate) fn methods(value: &Value) -> Result<Vec<AuthMethod>, AcpError> {
    if value.is_null() {
        return Ok(Vec::new());
    }
    let mut methods: Vec<AuthMethod> =
        serde_json::from_value(value.clone()).map_err(|_| bad("invalid authMethods"))?;
    for method in &mut methods {
        if method.kind.is_none() {
            if let Some(kind) = method.meta.get("type").and_then(Value::as_str) {
                method.kind = Some(kind.to_owned());
            } else if method.meta.get("terminal-auth").is_some() {
                method.kind = Some("terminal".to_owned());
            }
        }
        if method.args.is_empty() {
            let meta_args = method
                .meta
                .get("args")
                .or_else(|| method.meta.get("terminal-auth").and_then(|v| v.get("args")));
            if let Some(args) = meta_args {
                if let Ok(parsed) = serde_json::from_value::<Vec<String>>(args.clone()) {
                    method.args = parsed;
                }
            }
        }
        if method.env.is_empty() {
            let meta_env = method
                .meta
                .get("env")
                .or_else(|| method.meta.get("terminal-auth").and_then(|v| v.get("env")));
            if let Some(env) = meta_env {
                if let Ok(parsed) = serde_json::from_value::<BTreeMap<String, String>>(env.clone())
                {
                    method.env = parsed;
                }
            }
        }
    }
    let mut ids = std::collections::BTreeSet::new();
    if methods.len() > 32
        || methods.iter().any(|m| {
            m.id.is_empty() || m.id.len() > 256 || m.name.len() > 512 || !ids.insert(&m.id)
        })
    {
        return Err(bad("invalid authMethods count, identifier or duplicate"));
    }
    Ok(methods)
}

pub(crate) fn authentication(
    credentials: &AgentCredentials,
    methods: &[AuthMethod],
) -> Result<AuthenticationPlan, AcpError> {
    match credentials {
        AgentCredentials::Unauthenticated => Ok(AuthenticationPlan::Skip),
        AgentCredentials::HostMediated { .. } => Err(bad("authentication requires a Host proxy")),
        AgentCredentials::Gateway {
            protocol,
            base_url,
            headers,
            provider_name,
            environment_fallback,
        } => {
            let method = methods.iter().find(|m| {
                m.meta["gateway"]["protocol"] == *protocol
                    && m.kind.as_deref().unwrap_or("agent") == "agent"
            });
            match method {
                Some(method) => Ok(AuthenticationPlan::Request(json!({"methodId":method.id,"_meta":{"gateway":{"baseUrl":base_url,"headers":headers,"providerName":provider_name}}}))),
                None if *environment_fallback => Ok(AuthenticationPlan::Skip),
                None => Err(bad("agent does not advertise a compatible gateway and has no reviewed environment fallback")),
            }
        }
        AgentCredentials::Account {
            method_id,
            preferred_methods,
            ..
        } => {
            let method = match method_id {
                Some(id) => methods.iter().find(|m| &m.id == id),
                None => preferred_methods
                    .iter()
                    .find_map(|id| methods.iter().find(|m| &m.id == id)),
            }
            .ok_or_else(|| bad("agent does not advertise the selected account login"))?;
            match method.kind.as_deref().unwrap_or("agent") {
                "agent" => Ok(AuthenticationPlan::Request(json!({"methodId":method.id}))),
                "terminal" => Ok(AuthenticationPlan::Terminal(method.clone())),
                _ => Err(bad("unsupported authentication method type")),
            }
        }
    }
}

pub(crate) fn browser_url(credentials: &AgentCredentials, url: &str) -> Result<(), AcpError> {
    let AgentCredentials::Account { browser_hosts, .. } = credentials else {
        return Err(bad("URL authentication is unavailable in this mode"));
    };
    let url = url::Url::parse(url).map_err(|_| bad("invalid authentication URL"))?;
    if url.scheme() != "https"
        || url.port_or_known_default() != Some(443)
        || !url.username().is_empty()
        || url.password().is_some()
        || !url
            .host_str()
            .is_some_and(|host| browser_hosts.iter().any(|allowed| host == allowed))
    {
        return Err(bad("authentication URL host is not approved"));
    }
    Ok(())
}

pub(crate) fn terminal_spec(
    base: &sandbox_runner::SandboxSpec,
    method: &AuthMethod,
) -> Result<sandbox_runner::SandboxSpec, AcpError> {
    if method.args.len() > 64
        || method.args.iter().map(String::len).sum::<usize>() > 24 * 1024
        || method.args.iter().any(|arg| arg.contains('\0'))
        || method.env.len() > 32
    {
        return Err(bad("terminal login descriptor exceeds limits"));
    }
    let mut spec = base.clone();
    for (key, value) in &method.env {
        let upper = key.to_ascii_uppercase();
        if base
            .env
            .keys()
            .any(|existing| existing.to_string_lossy().eq_ignore_ascii_case(key))
            || upper.contains("PROXY")
            || upper.contains("CERT")
            || upper.starts_with("LD_")
            || upper.starts_with("DYLD_")
            || [
                "PATH",
                "HOME",
                "USERPROFILE",
                "APPDATA",
                "LOCALAPPDATA",
                "ENV",
                "BASH_ENV",
                "ZDOTDIR",
                "SHELL",
                "NODE_OPTIONS",
                "NODE_PATH",
                "PYTHONPATH",
                "PYTHONHOME",
                "PERL5LIB",
                "RUBYOPT",
                "RUBYLIB",
                "GIT_CONFIG",
                "GIT_CONFIG_SYSTEM",
                "GIT_CONFIG_GLOBAL",
            ]
            .contains(&upper.as_str())
            || key.is_empty()
            || !key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
            || value.len() > 8192
            || value.contains('\0')
        {
            return Err(bad(
                "terminal login cannot override home, interpreter, proxy or TLS configuration",
            ));
        }
        spec.env.insert(key.into(), value.into());
    }
    // Launches are either the agent executable followed by mode switches, or Node followed
    // by its entry script and mode switches. Only remove switches in that leading mode slot:
    // after another option, an ACP-looking token could be that option's value; after `--`
    // it is positional. Unknown command-line grammars must keep their arguments intact.
    let node_entry = base.program.file_name().is_some_and(|name| {
        name.eq_ignore_ascii_case("node") || name.eq_ignore_ascii_case("node.exe")
    }) && spec
        .args
        .first()
        .is_some_and(|arg| !arg.to_string_lossy().starts_with('-'));
    let start = usize::from(node_entry);
    let end = start
        + spec.args[start..]
            .iter()
            .take_while(|arg| *arg == "--acp" || *arg == "--experimental-acp")
            .count();
    spec.args.drain(start..end);
    spec.args.extend(method.args.iter().map(Into::into));
    spec.env.insert("TERM".into(), "xterm-256color".into());
    spec.env.insert("TERM_PROGRAM".into(), "Hilo".into());
    Ok(spec)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn terminal_login_preserves_option_values_and_positionals_that_look_like_modes() {
        let method = methods(&json!([{"id":"login", "name":"Login", "args":["login"]}]))
            .unwrap()
            .remove(0);
        for program in ["/bin/agent", "/bin/node"] {
            let mut base = sandbox_runner::SandboxSpec::new(".", program);
            let entry: Vec<std::ffi::OsString> = if program.ends_with("node") {
                vec!["entry.js".into()]
            } else {
                vec![]
            };
            for (tail, kept) in [
                (
                    vec!["--acp", "--experimental-acp", "--label", "--acp"],
                    vec!["--label", "--acp"],
                ),
                (
                    vec!["--acp", "--", "--experimental-acp"],
                    vec!["--", "--experimental-acp"],
                ),
                (
                    vec!["--label", "--experimental-acp"],
                    vec!["--label", "--experimental-acp"],
                ),
                (vec!["prompt", "--acp"], vec!["prompt", "--acp"]),
                (vec![], vec![]),
            ] {
                base.args = entry
                    .iter()
                    .cloned()
                    .chain(tail.iter().map(Into::into))
                    .collect();
                let expected: Vec<std::ffi::OsString> = entry
                    .iter()
                    .cloned()
                    .chain(kept.iter().map(Into::into))
                    .chain(["login".into()])
                    .collect();
                assert_eq!(terminal_spec(&base, &method).unwrap().args, expected);
            }
        }
    }
    #[test]
    fn gateway_selection_uses_protocol_metadata_never_an_agent_or_method_name() {
        let methods = methods(&json!([
            {"id":"other", "name":"Other", "_meta":{"gateway":{"protocol":"anthropic"}}},
            {"id":"custom-name", "name":"Gateway", "_meta":{"gateway":{"protocol":"openai"}}}
        ]))
        .unwrap();
        let credentials = AgentCredentials::Gateway {
            protocol: "openai".into(),
            base_url: "http://127.0.0.1:123/openai".into(),
            headers: BTreeMap::from([("x-hilo-session".into(), "session-only".into())]),
            provider_name: "Provider".into(),
            environment_fallback: false,
        };
        let AuthenticationPlan::Request(request) = authentication(&credentials, &methods).unwrap()
        else {
            panic!("missing gateway request")
        };
        assert_eq!(request["methodId"], "custom-name");
        assert_eq!(
            request["_meta"]["gateway"]["headers"]["x-hilo-session"],
            "session-only"
        );
        assert!(authentication(&credentials, &[]).is_err());
    }
    #[test]
    fn account_selection_is_explicit_and_unknown_methods_and_urls_fail_closed() {
        let methods = methods(&json!([{ "id":"login", "name":"Login" }, {"id":"interactive", "name":"Terminal", "type":"terminal", "args":["--login"]}])).unwrap();
        let mut credentials = AgentCredentials::Account {
            use_stored_credentials: false,
            method_id: None,
            preferred_methods: vec!["login".into()],
            browser_hosts: vec!["auth.example.com".into()],
        };
        let AuthenticationPlan::Request(request) = authentication(&credentials, &methods).unwrap()
        else {
            panic!("missing login request")
        };
        assert_eq!(request["methodId"], "login");
        assert!(browser_url(&credentials, "https://auth.example.com/device").is_ok());
        for url in [
            "http://auth.example.com",
            "https://auth.example.com.evil.com",
            "https://auth.example.com@evil.com",
            "https://127.0.0.1",
            "https://auth.example.com:8443",
        ] {
            assert!(browser_url(&credentials, url).is_err());
        }
        if let AgentCredentials::Account { method_id, .. } = &mut credentials {
            *method_id = Some("interactive".into());
        }
        assert!(matches!(
            authentication(&credentials, &methods).unwrap(),
            AuthenticationPlan::Terminal(_)
        ));
        let meta_terminal = super::methods(&json!([{
            "id": "openai",
            "name": "Use OpenAI API key",
            "_meta": {
                "type": "terminal",
                "args": ["--auth-type=openai"]
            }
        }]))
        .unwrap();
        assert_eq!(meta_terminal[0].kind.as_deref(), Some("terminal"));
        assert_eq!(meta_terminal[0].args, vec!["--auth-type=openai"]);
        let mut base = sandbox_runner::SandboxSpec::new(".", "/bin/node");
        base.args = vec!["cli-entry.js".into(), "--acp".into()];
        let login_spec = terminal_spec(&base, &meta_terminal[0]).unwrap();
        assert_eq!(
            login_spec.args,
            vec![
                std::ffi::OsString::from("cli-entry.js"),
                std::ffi::OsString::from("--auth-type=openai")
            ]
        );
    }
    #[test]
    fn gateway_base_url_suffix_validation_fails_closed() {
        for valid in ["/v1beta", "/v1", "/api/v1beta"] {
            assert!(valid_gateway_base_url_suffix(valid), "{valid}");
        }
        for invalid in [
            "",
            "/",
            "v1beta",
            "/v1beta/",
            "//evil.example",
            "/v1/../secret",
            "/v1/./x",
            "/v1/%2e%2e",
            "/v1?key=1",
            "/v1#frag",
            "/v1@host",
            "/v1\\evil",
            "/v1 beta",
        ] {
            assert!(!valid_gateway_base_url_suffix(invalid), "{invalid}");
        }
    }
}
